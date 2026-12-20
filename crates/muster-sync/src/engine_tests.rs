//! Engine tests against the `fixture` provider served by `wiremock` and a real (temp) SQLite
//! store: outbox FIFO, coalescing, debounce with an injected clock, the retry policy per status
//! code, retry exhaustion, auth expiry, rate limits, conflicts, pull routing / merge / full
//! reconcile, and secret redaction (SPEC §9, §9.4; ticket 16 V1).

use std::sync::Arc;

use jiff::Timestamp;
use muster_core::{
    AccountConfig, AuditActor, Config, ExternalRef, ProviderIntegration, RouteRuleConfig,
    SecretString, TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{
    AuthState, NewTask, OutboxStatus, Resolution, Store, SyncRepo, TaskFilter, TasksRepo,
    WorkspacesRepo,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::engine::{DrainClock, SyncEngine, SyncOptions};
use crate::retry::FixedJitter;
use crate::secrets::{MemoryStore, SecretStore, token_key};

const TOKEN: &str = "tok-fixture-SECRET-1234";

fn t(s: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + s).unwrap()
}

fn config(base: &str, push_status: bool) -> Config {
    let mut cfg = Config::default();
    let account = AccountConfig {
        base_url: Some(base.to_owned()),
        push_status,
        default_workspace: Some("personal".to_owned()),
        rules: vec![
            RouteRuleConfig {
                pattern: "acme/*".to_owned(),
                workspace: Some("acme".to_owned()),
                auto_accept: true,
                ..RouteRuleConfig::default()
            },
            RouteRuleConfig {
                pattern: "*".to_owned(),
                ..RouteRuleConfig::default()
            },
        ],
        ..AccountConfig::default()
    };
    let mut integration = ProviderIntegration::default();
    integration.accounts.insert("a".to_owned(), account);
    cfg.integrations.insert("fixture".to_owned(), integration);
    cfg
}

fn secrets(with_token: bool) -> Arc<dyn SecretStore> {
    if with_token {
        Arc::new(MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]))
    } else {
        Arc::new(MemoryStore::new())
    }
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    engine: SyncEngine,
}

fn env(base: &str, push_status: bool, with_token: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    store.seed_defaults(t(0)).unwrap();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, t(0)).unwrap();
    store
        .batch(AuditActor::User, t(0), |b| WorkspacesRepo::create(b, &acme))
        .unwrap();
    let cfg = config(base, push_status);
    // A frozen drain clock: stamps equal the `now` each test passes (exact assertions).
    let engine = SyncEngine::from_config(&cfg, &secrets(with_token))
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(ManualClock::default()));
    engine.register_accounts(&store, t(0)).unwrap();
    Env {
        _dir: dir,
        store,
        engine,
    }
}

/// Create a linked External task and change its status `n` times as the user.
fn linked_task(store: &mut Store, remote_id: &str, at: i64) -> muster_core::TaskId {
    linked_task_for(store, "a", remote_id, at)
}

/// [`linked_task`] for a given fixture account.
fn linked_task_for(
    store: &mut Store,
    account: &str,
    remote_id: &str,
    at: i64,
) -> muster_core::TaskId {
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    let (task, _) = store
        .batch(
            AuditActor::Sync {
                provider: "fixture".into(),
            },
            t(at),
            |b| {
                let mut input = NewTask::new(format!("Item {remote_id}"), ws.id);
                input.status = TaskStatus::Todo;
                input.external_ref = Some(ExternalRef {
                    provider: "fixture".into(),
                    account_id: Some(account.into()),
                    id: remote_id.into(),
                    url: None,
                    synced_at: None,
                    remote_status: Some("open".into()),
                    remote_mapped: None,
                    assigned_to_me: true,
                });
                TasksRepo::create(b, input)
            },
        )
        .unwrap();
    task.id
}

fn set_status(store: &mut Store, id: muster_core::TaskId, to: TaskStatus, at: i64) {
    store
        .batch(AuditActor::User, t(at), |b| {
            TasksRepo::transition_status(b, id, to)
        })
        .unwrap();
}

fn ops(store: &Store) -> Vec<muster_store::OutboxOp> {
    let mut v = SyncRepo::pending_for_account(store.connection(), "fixture", Some("a")).unwrap();
    let conn = store.connection();
    let mut stmt = conn
        .prepare("SELECT id FROM sync_outbox WHERE status != 'pending' ORDER BY rowid")
        .unwrap();
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for id in ids {
        v.push(SyncRepo::get_op(conn, &id).unwrap().unwrap());
    }
    v
}

/// Responds with a scripted sequence of statuses, recording request bodies.
#[derive(Clone)]
struct Script {
    seq: Arc<std::sync::Mutex<Vec<ResponseTemplate>>>,
    seen: Arc<std::sync::Mutex<Vec<Value>>>,
}

impl Script {
    fn new(seq: Vec<ResponseTemplate>) -> Self {
        Self {
            seq: Arc::new(std::sync::Mutex::new(seq)),
            seen: Arc::default(),
        }
    }
    fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

impl Respond for Script {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        self.seen
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&req.body).unwrap_or(Value::Null));
        let mut seq = self.seq.lock().unwrap();
        if seq.len() > 1 {
            seq.remove(0)
        } else {
            seq[0].clone()
        }
    }
}

async fn push_server(script: &Script) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(script.clone())
        .mount(&server)
        .await;
    server
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"remote_id": "r"}))
}

fn flush() -> SyncOptions {
    SyncOptions {
        flush: true,
        ..SyncOptions::default()
    }
}

#[tokio::test]
async fn user_status_change_enqueues_only_with_push_status() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), false, true);
    let id = linked_task(&mut e.store, "r1", 1);
    set_status(&mut e.store, id, TaskStatus::Done, 2);
    assert!(
        ops(&e.store).is_empty(),
        "push_status = false: nothing queued"
    );

    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    set_status(&mut e.store, id, TaskStatus::Done, 2);
    let q = ops(&e.store);
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].operation, "status");
    assert_eq!(q[0].account_id.as_deref(), Some("a"));
    assert_eq!(q[0].payload()["to"], "done");
    // The sync actor never echoes its own writes back into the outbox.
    e.store
        .batch(
            AuditActor::Sync {
                provider: "fixture".into(),
            },
            t(3),
            |b| TasksRepo::transition_status(b, id, TaskStatus::Todo),
        )
        .unwrap();
    assert_eq!(ops(&e.store).len(), 1);
}

#[tokio::test]
async fn undo_removes_the_queued_push() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    let (_, token) = e
        .store
        .batch(AuditActor::User, t(2), |b| {
            TasksRepo::transition_status(b, id, TaskStatus::Done)
        })
        .unwrap();
    assert_eq!(ops(&e.store).len(), 1);
    e.store.undo(&token, &AuditActor::User, t(3)).unwrap();
    assert!(ops(&e.store).is_empty());
}

#[tokio::test]
async fn coalesces_and_sends_one_push_after_debounce() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::InProgress, 10);
    set_status(&mut e.store, id, TaskStatus::Waiting, 11);
    set_status(&mut e.store, id, TaskStatus::Done, 12);
    assert_eq!(ops(&e.store).len(), 3);

    // Inside the 2 s debounce window (newest edit at t=12): coalesced but not sent.
    let r = e.engine.drain(&mut e.store, false, t(13)).await.unwrap();
    assert_eq!(r.accounts[0].coalesced, 2);
    assert_eq!(r.pushed(), 0);
    assert!(script.seen().is_empty());
    // Debounce elapsed: exactly one push carrying the net change.
    let r = e.engine.drain(&mut e.store, false, t(14)).await.unwrap();
    assert_eq!(r.pushed(), 1);
    let seen = script.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["kind"]["kind"], "status");
    assert_eq!(seen[0]["kind"]["from"], "todo");
    assert_eq!(seen[0]["kind"]["to"], "done");
    assert_eq!(seen[0]["remote_id"], "r1");
    let all = ops(&e.store);
    assert!(all.iter().all(|o| o.status == OutboxStatus::Completed));
    assert_eq!(
        all.iter()
            .filter(|o| o
                .last_error
                .as_deref()
                .is_some_and(|m| m.starts_with("coalesced into")))
            .count(),
        2
    );
}

#[tokio::test]
async fn flush_skips_debounce_and_fifo_order_is_kept() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let a = linked_task(&mut e.store, "r1", 0);
    let b = linked_task(&mut e.store, "r2", 0);
    set_status(&mut e.store, b, TaskStatus::Done, 5);
    set_status(&mut e.store, a, TaskStatus::Done, 6);
    // `muster sync` / `R`: immediate flush, no debounce wait.
    let r = e.engine.drain(&mut e.store, true, t(6)).await.unwrap();
    assert_eq!(r.pushed(), 2);
    let order: Vec<String> = script
        .seen()
        .iter()
        .map(|v| v["remote_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order, vec!["r2", "r1"]);
}

#[tokio::test]
async fn transient_errors_back_off_then_exhaust_after_five_retries() {
    let script = Script::new(vec![ResponseTemplate::new(503)]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let expected_waits = [5, 30, 120, 600, 1800];
    let mut now = 10;
    for (i, wait) in expected_waits.iter().enumerate() {
        let r = e.engine.drain(&mut e.store, true, t(now)).await.unwrap();
        assert_eq!(r.accounts[0].retrying, 1, "attempt {i}");
        let op = &ops(&e.store)[0];
        assert_eq!(op.status, OutboxStatus::Pending);
        assert_eq!(op.retries, u32::try_from(i + 1).unwrap());
        let next = op.next_retry_at.unwrap();
        assert_eq!(next.as_second() - t(now).as_second(), *wait, "attempt {i}");
        // Before the retry time nothing is sent, even on an explicit flush.
        let before = script.seen().len();
        e.engine
            .drain(&mut e.store, true, t(now + wait - 1))
            .await
            .unwrap();
        assert_eq!(script.seen().len(), before);
        now += wait;
    }
    // Sixth failure: budget exhausted.
    let r = e.engine.drain(&mut e.store, true, t(now)).await.unwrap();
    assert_eq!(r.failed(), 1);
    let op = &ops(&e.store)[0];
    assert_eq!(op.status, OutboxStatus::Failed);
    assert_eq!(op.attempts, 6);
    assert!(
        op.last_error
            .as_deref()
            .unwrap()
            .contains("gave up after 5 retries")
    );
    assert_eq!(script.seen().len(), 6);
}

#[tokio::test]
async fn permanent_statuses_fail_immediately() {
    for status in [400_u16, 404, 422] {
        let script = Script::new(vec![ResponseTemplate::new(status)]);
        let server = push_server(&script).await;
        let mut e = env(&server.uri(), true, true);
        let id = linked_task(&mut e.store, "r1", 0);
        set_status(&mut e.store, id, TaskStatus::Done, 1);
        let r = e.engine.drain(&mut e.store, true, t(5)).await.unwrap();
        assert_eq!(r.failed(), 1, "{status}");
        let op = &ops(&e.store)[0];
        assert_eq!(op.status, OutboxStatus::Failed, "{status}");
        assert_eq!(op.retries, 0, "{status}");
        let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
            .unwrap()
            .unwrap();
        assert_ne!(acct.auth_state, AuthState::Expired, "{status}");
    }
}

#[tokio::test]
async fn auth_errors_fail_and_mark_account_expired() {
    for status in [401_u16, 403] {
        let script = Script::new(vec![
            ResponseTemplate::new(status)
                .set_body_string(format!("bad credentials: Bearer {TOKEN}")),
        ]);
        let server = push_server(&script).await;
        let mut e = env(&server.uri(), true, true);
        let a = linked_task(&mut e.store, "r1", 0);
        let b = linked_task(&mut e.store, "r2", 0);
        set_status(&mut e.store, a, TaskStatus::Done, 1);
        set_status(&mut e.store, b, TaskStatus::Done, 2);
        let r = e.engine.drain(&mut e.store, true, t(5)).await.unwrap();
        assert_eq!(r.accounts[0].state, "auth_expired");
        assert_eq!(script.seen().len(), 1, "later ops wait for re-auth");
        let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
            .unwrap()
            .unwrap();
        assert_eq!(acct.auth_state, AuthState::Expired);
        // Background drains skip the account; the failed op's error never stores the token.
        let r = e.engine.drain(&mut e.store, true, t(6)).await.unwrap();
        assert_eq!(r.accounts[0].state, "auth_expired");
        assert_eq!(script.seen().len(), 1);
        let q = ops(&e.store);
        let failed = q.iter().find(|o| o.status == OutboxStatus::Failed).unwrap();
        assert!(!failed.last_error.as_deref().unwrap().contains(TOKEN));
        // Retry All lifts the auth block.
        SyncRepo::retry_all(e.store.connection(), t(7)).unwrap();
        let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
            .unwrap()
            .unwrap();
        assert_eq!(acct.auth_state, AuthState::Unknown);
    }
}

#[tokio::test]
async fn rate_limit_honours_retry_after_without_consuming_retries() {
    let script = Script::new(vec![
        ResponseTemplate::new(429).insert_header("Retry-After", "90"),
        ok(),
    ]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(r.accounts[0].state, "rate_limited");
    let op = &ops(&e.store)[0];
    assert_eq!(op.retries, 0);
    assert_eq!(op.next_retry_at, Some(t(100)));
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.rate_limited_until, Some(t(100)));
    // While the window is open the account is skipped entirely.
    let r = e.engine.drain(&mut e.store, true, t(50)).await.unwrap();
    assert_eq!(r.accounts[0].state, "rate_limited");
    assert_eq!(script.seen().len(), 1);
    let r = e.engine.drain(&mut e.store, true, t(100)).await.unwrap();
    assert_eq!(r.pushed(), 1);
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(
        acct.rate_limited_until, None,
        "window closed by the next response"
    );
    assert_eq!(acct.last_error, None);
}

#[tokio::test]
async fn non_429_after_rate_limit_clears_the_stale_window() {
    let script = Script::new(vec![
        ResponseTemplate::new(429).insert_header("Retry-After", "5"),
        ResponseTemplate::new(404),
    ]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    e.engine.drain(&mut e.store, true, t(15)).await.unwrap();
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.rate_limited_until, None);
    assert_eq!(acct.last_error, None, "no stale `HTTP 429` on the account");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Failed);
}

#[tokio::test]
async fn rate_limit_reset_header_and_412_conflict_resolution() {
    let reset = t(300).as_second().to_string();
    let script = Script::new(vec![
        ResponseTemplate::new(429).insert_header("X-RateLimit-Reset", reset.as_str()),
        ResponseTemplate::new(412).set_body_string("etag mismatch"),
        ok(),
    ]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(ops(&e.store)[0].next_retry_at, Some(t(300)));
    let r = e.engine.drain(&mut e.store, true, t(300)).await.unwrap();
    assert_eq!(r.accounts[0].conflicts, 1);
    let conflicts = SyncRepo::open_conflicts(e.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Failed);
    // Keep Local re-queues the op with `force`, and the next flush sends it.
    assert!(
        SyncRepo::resolve_conflict(
            e.store.connection(),
            &conflicts[0].id,
            Resolution::KeepLocal,
            t(301)
        )
        .unwrap()
    );
    assert!(
        SyncRepo::open_conflicts(e.store.connection())
            .unwrap()
            .is_empty()
    );
    let r = e.engine.drain(&mut e.store, true, t(302)).await.unwrap();
    assert_eq!(r.pushed(), 1);
    assert_eq!(script.seen().last().unwrap()["force"], true);
}

#[tokio::test]
async fn keep_remote_drops_the_local_change() {
    let script = Script::new(vec![ResponseTemplate::new(412)]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(5)).await.unwrap();
    let c = &SyncRepo::open_conflicts(e.store.connection()).unwrap()[0];
    SyncRepo::resolve_conflict(e.store.connection(), &c.id, Resolution::KeepRemote, t(6)).unwrap();
    let op = &ops(&e.store)[0];
    assert_eq!(op.status, OutboxStatus::Completed);
    let r = e.engine.drain(&mut e.store, true, t(7)).await.unwrap();
    assert_eq!(r.pushed(), 0);
}

#[tokio::test]
async fn missing_credential_blocks_without_network() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, false);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let r = e.engine.sync(&mut e.store, &flush(), t(5)).await.unwrap();
    assert_eq!(r.accounts[0].state, "auth_missing");
    assert!(script.seen().is_empty());
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Pending);
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state, AuthState::Missing);
}

async fn pull_server(items: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items": items, "cursor": "c-next"})),
        )
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn pull_routes_first_match_and_respects_auto_accept() {
    let server = pull_server(json!([
        {"id": "r1", "title": "Acme bug", "status": "in_progress", "scope": "acme/web", "labels": ["bug"]},
        {"id": "r2", "title": "Side thing", "status": "open", "scope": "zeta/x"},
        {"id": "r3", "title": "Already done", "status": "closed", "scope": "zeta/x"}
    ]))
    .await;
    let mut e = env(&server.uri(), true, true);
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    let a = &r.accounts[0];
    assert_eq!(
        (a.state.as_str(), a.pulled, a.applied.created, a.full),
        ("ok", Some(3), 2, true)
    );
    let tasks = TasksRepo::list(e.store.connection(), &TaskFilter::default()).unwrap();
    let acme = WorkspacesRepo::get_by_slug(e.store.connection(), "acme")
        .unwrap()
        .unwrap();
    let personal = WorkspacesRepo::get_by_slug(e.store.connection(), "personal")
        .unwrap()
        .unwrap();
    let r1 = tasks.iter().find(|t| t.title == "Acme bug").unwrap();
    assert_eq!(r1.workspace_id, acme.id, "first rule acme/* matched");
    assert_eq!(r1.status, TaskStatus::InProgress, "auto_accept = true");
    assert_eq!(r1.tags.len(), 1);
    let r2 = tasks.iter().find(|t| t.title == "Side thing").unwrap();
    assert_eq!(
        r2.workspace_id, personal.id,
        "catch-all rule without workspace: default"
    );
    assert_eq!(
        r2.status,
        TaskStatus::Inbox,
        "auto_accept = false lands in Inbox"
    );
    assert!(!tasks.iter().any(|t| t.title == "Already done"));
    assert_eq!(
        SyncRepo::get_cursor(e.store.connection(), "fixture", "a")
            .unwrap()
            .as_deref(),
        Some("c-next")
    );
    // A second pull dedupes by external ref.
    let r = e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(r.accounts[0].applied.created, 0);
    assert!(
        !r.accounts[0].full,
        "incremental until the 6 h reconcile is due"
    );
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state, AuthState::Ok);
    assert_eq!(acct.last_full_at, Some(t(10)));
    assert_eq!(acct.last_pull_at, Some(t(20)));
}

#[tokio::test]
async fn full_reconcile_cancels_removed_and_reassigned_items() {
    let server = MockServer::start().await;
    let mut e = env(&server.uri(), true, true);
    let gone = linked_task(&mut e.store, "gone", 0);
    let moved = linked_task(&mut e.store, "moved", 0);
    let kept = linked_task(&mut e.store, "kept", 0);
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": [
            {"id": "kept", "title": "Item kept", "status": "open"},
            {"id": "moved", "title": "Item moved", "status": "open", "assigned": false}
        ]})))
        .mount(&server)
        .await;
    let opts = SyncOptions {
        full: true,
        flush: true,
        ..SyncOptions::default()
    };
    let r = e.engine.sync(&mut e.store, &opts, t(10)).await.unwrap();
    assert_eq!(r.accounts[0].applied.removed, 2);
    let get = |id| TasksRepo::get(e.store.connection(), id).unwrap().unwrap();
    let g = get(gone);
    assert_eq!(g.status, TaskStatus::Cancelled);
    assert!(g.description.contains("Removed remotely on fixture"));
    let m = get(moved);
    assert_eq!(m.status, TaskStatus::Cancelled);
    assert!(m.description.contains("Reassigned remotely"));
    assert_eq!(get(kept).status, TaskStatus::Todo);
    assert!(
        ops(&e.store).is_empty(),
        "sync-made status changes never queue pushes"
    );
}

#[tokio::test]
async fn secrets_never_reach_sqlite_or_reports() {
    let script = Script::new(vec![
        ResponseTemplate::new(401).set_body_string(format!("token {TOKEN} rejected")),
    ]);
    let server = push_server(&script).await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!("echo {TOKEN}")))
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let r = e.engine.sync(&mut e.store, &flush(), t(5)).await.unwrap();
    let report_json = serde_json::to_string(&r).unwrap();
    assert!(!report_json.contains(TOKEN), "{report_json}");
    assert!(!format!("{:?}", e.engine).contains(TOKEN));
    let health = SyncRepo::health(e.store.connection()).unwrap();
    assert!(!serde_json::to_string(&health).unwrap().contains(TOKEN));
    // Raw scan of every text column in every table.
    let conn = e.store.connection();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for table in tables {
        let sql = format!("SELECT * FROM \"{table}\"");
        let mut stmt = conn.prepare(&sql).unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..n {
                if let Ok(Some(v)) = row.get::<_, Option<String>>(i) {
                    assert!(!v.contains(TOKEN), "{table} column {i} leaks the token");
                }
            }
        }
    }
    let _ = SecretString::new("unused");
}

/// A second store + engine on the same database file (another process or thread).
fn second_drainer(e: &Env, base: &str) -> (Store, SyncEngine) {
    let store = Store::open(e._dir.path().join("muster.db")).unwrap();
    let engine = SyncEngine::from_config(&config(base, true), &secrets(true))
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(ManualClock::default()));
    (store, engine)
}

fn pushed_ids(script: &Script) -> Vec<String> {
    script
        .seen()
        .iter()
        .map(|v| v["remote_id"].as_str().unwrap_or("?").to_owned())
        .collect()
}

/// R1-1 regression: two drainers interleaving on one database (two inline `muster sync`, or
/// one next to the scheduler) send every op exactly once, in per-account FIFO order.
#[tokio::test]
async fn concurrent_drainers_send_each_op_once_in_fifo_order() {
    let script = Script::new(vec![ok().set_delay(std::time::Duration::from_millis(150))]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    for (i, rid) in ["r1", "r2", "r3"].iter().enumerate() {
        let at = i64::try_from(i).unwrap() * 2;
        let id = linked_task(&mut e.store, rid, at);
        set_status(&mut e.store, id, TaskStatus::Done, at + 1);
    }
    let (mut store_b, mut engine_b) = second_drainer(&e, &server.uri());
    let (ra, rb) = tokio::join!(
        e.engine.drain(&mut e.store, true, t(20)),
        engine_b.drain(&mut store_b, true, t(20)),
    );
    let pushed = ra.unwrap().pushed() + rb.unwrap().pushed();
    assert_eq!(pushed_ids(&script), vec!["r1", "r2", "r3"]);
    assert_eq!(pushed, 3);
    for op in ops(&e.store) {
        assert_eq!(op.status, OutboxStatus::Completed, "{op:?}");
        assert_eq!(op.attempts, 1, "{op:?}");
    }
    let locks: i64 = e
        .store
        .connection()
        .query_row("SELECT COUNT(*) FROM sync_drain_locks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(locks, 0, "drain leases are released");
}

/// Same race on real OS threads, each with its own runtime and connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_drainers_on_threads_send_each_op_once() {
    let script = Script::new(vec![ok().set_delay(std::time::Duration::from_millis(100))]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    for (i, rid) in ["r1", "r2", "r3", "r4"].iter().enumerate() {
        let at = i64::try_from(i).unwrap() * 2;
        let id = linked_task(&mut e.store, rid, at);
        set_status(&mut e.store, id, TaskStatus::Done, at + 1);
    }
    let path = e._dir.path().join("muster.db");
    let uri = server.uri();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let (path, uri, barrier) = (path.clone(), uri.clone(), barrier.clone());
            std::thread::spawn(move || {
                let mut store = Store::open(path).unwrap();
                let mut engine = SyncEngine::from_config(&config(&uri, true), &secrets(true))
                    .with_jitter(Box::new(FixedJitter(0.5)))
                    .with_clock(Box::new(ManualClock::default()));
                barrier.wait();
                engine
                    .drain_blocking(&mut store, true, t(20))
                    .unwrap()
                    .pushed()
            })
        })
        .collect();
    let pushed: usize =
        tokio::task::spawn_blocking(move || handles.into_iter().map(|h| h.join().unwrap()).sum())
            .await
            .unwrap();
    assert_eq!(pushed_ids(&script), vec!["r1", "r2", "r3", "r4"]);
    assert_eq!(pushed, 4);
    assert!(ops(&e.store).iter().all(|o| o.attempts == 1));
}

/// A live lease held by another drainer blocks; a crashed holder's expired lease and its
/// abandoned in-flight row are recovered.
#[tokio::test]
async fn drain_lease_blocks_live_holder_and_recovers_after_crash() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let conn = e.store.connection();
    assert!(SyncRepo::claim_drain(conn, "fixture", "a", "other", t(310), t(10)).unwrap());
    let op_id = ops(&e.store)[0].id.clone();
    assert!(SyncRepo::mark_in_flight(e.store.connection(), &op_id, t(10)).unwrap());
    assert!(
        !SyncRepo::mark_in_flight(e.store.connection(), &op_id, t(10)).unwrap(),
        "a claimed row cannot be claimed twice"
    );
    // The holder is alive: nothing is sent.
    e.engine.drain(&mut e.store, true, t(20)).await.unwrap();
    assert!(script.seen().is_empty());
    // The holder crashed: after the lease and the in-flight row go stale, the op is sent once.
    let r = e.engine.drain(&mut e.store, true, t(311)).await.unwrap();
    assert_eq!(r.pushed(), 1);
    assert_eq!(pushed_ids(&script), vec!["r1"]);
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Completed);
}

/// A [`DrainClock`] the test advances by hand (shared with responders).
#[derive(Clone, Default)]
struct ManualClock(Arc<std::sync::atomic::AtomicU64>);

impl ManualClock {
    fn advance(&self, secs: u64) {
        self.0.fetch_add(secs, std::sync::atomic::Ordering::SeqCst);
    }
}

impl DrainClock for ManualClock {
    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.0.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// Records pushes per account; account `a`'s push takes "longer than the lease" (advances the
/// clock 400 s), account `b`'s push is slow in real time and flags when it starts.
struct LongRun {
    clock: ManualClock,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
    b_started: Arc<std::sync::atomic::AtomicBool>,
}

impl Respond for LongRun {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let rid = body["remote_id"].as_str().unwrap_or("?").to_owned();
        self.seen.lock().unwrap().push(rid);
        if req.url.path() == "/a/push" {
            self.clock.advance(400);
            ok()
        } else {
            self.b_started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            ok().set_delay(std::time::Duration::from_millis(400))
        }
    }
}

/// R2-1 regression: a run that spends longer than the drain lease on an earlier account still
/// takes a live lease (and stamps its in-flight row) for the next one, so a second drainer
/// starting mid-push skips the account instead of resetting the row and pushing it again.
#[tokio::test]
async fn long_run_takes_a_live_lease_for_later_accounts() {
    let clock = ManualClock::default();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let b_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(LongRun {
            clock: clock.clone(),
            seen: seen.clone(),
            b_started: b_started.clone(),
        })
        .mount(&server)
        .await;
    let mut cfg = config(&server.uri(), true);
    let integration = cfg.integrations.get_mut("fixture").unwrap();
    let account_b = integration.accounts["a"].clone();
    integration.accounts.insert("b".to_owned(), account_b);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::with(&[
        (&token_key("fixture", "a"), TOKEN),
        (&token_key("fixture", "b"), TOKEN),
    ]));
    let mut e = env(&server.uri(), true, true);
    let mut engine = SyncEngine::from_config(&cfg, &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    engine.register_accounts(&e.store, t(0)).unwrap();
    let a1 = linked_task(&mut e.store, "a1", 0);
    set_status(&mut e.store, a1, TaskStatus::Done, 1);
    let b1 = linked_task_for(&mut e.store, "b", "b1", 2);
    set_status(&mut e.store, b1, TaskStatus::Done, 3);
    assert_eq!(
        SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("b"))
            .unwrap()
            .len(),
        1,
        "b1 is queued for account b"
    );

    let mut store_b = Store::open(e._dir.path().join("muster.db")).unwrap();
    let mut engine_b = SyncEngine::from_config(&cfg, &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    let second = async {
        while !b_started.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The second drainer starts at the real time: the first run's start + 400 s + 5 s.
        engine_b.drain(&mut store_b, true, t(425)).await
    };
    let (ra, rb) = tokio::join!(engine.drain(&mut e.store, true, t(20)), second);
    let pushed = ra.unwrap().pushed() + rb.unwrap().pushed();
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["a1", "b1"],
        "each op pushed once"
    );
    assert_eq!(pushed, 2);
    let conn = e.store.connection();
    for acct in ["a", "b"] {
        let done: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE account_id = ?1 \
                 AND status = 'completed' AND attempts = 1",
                [acct],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(done, 1, "account {acct}: one completed op, one attempt");
    }
}

/// R1-2: once the provider answers again (a successful pull), ops waiting out a 5xx/network
/// backoff are sent in the same run instead of after their timer; the retry count is kept.
#[tokio::test]
async fn reconnect_flushes_ops_held_by_transient_backoff() {
    let script = Script::new(vec![ResponseTemplate::new(503), ok()]);
    let server = push_server(&script).await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items": [], "cursor": "c1"})),
        )
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    let op = &ops(&e.store)[0];
    assert_eq!(op.next_retry_at, Some(t(15)));
    assert_eq!(op.retries, 1);
    // Ticket 28 P-63: only a network failure is a reconnect hold (a push-only 5xx keeps its
    // backoff, see `p63_push_only_5xx_keeps_its_backoff_after_a_good_pull`).
    mark_network_error(&e.store, &op.id);
    // A scheduled (non-flush, non-manual) run before the retry time and inside the debounce
    // window of the retried row: the pull succeeds, so the held op goes out now.
    let r = e
        .engine
        .sync(&mut e.store, &SyncOptions::default(), t(11))
        .await
        .unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    let op = &ops(&e.store)[0];
    assert_eq!(op.status, OutboxStatus::Completed);
    assert_eq!(op.retries, 1);
    assert_eq!(script.seen().len(), 2);
}

/// Reconnect never overrides a rate-limit window or an auth-expired hold.
#[tokio::test]
async fn reconnect_keeps_rate_limit_and_auth_holds() {
    let script = Script::new(vec![ResponseTemplate::new(503)]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    let conn = e.store.connection();
    assert_eq!(ops(&e.store)[0].next_retry_at, Some(t(15)));

    SyncRepo::set_rate_limited(conn, "fixture", "a", t(100), "HTTP 429", t(11)).unwrap();
    assert_eq!(
        SyncRepo::release_backoff(conn, "fixture", "a", t(11)).unwrap(),
        0
    );
    SyncRepo::clear_rate_limit(conn, "fixture", "a", t(11)).unwrap();

    SyncRepo::set_auth_state(conn, "fixture", "a", AuthState::Expired, None, t(11)).unwrap();
    assert_eq!(
        SyncRepo::release_backoff(conn, "fixture", "a", t(11)).unwrap(),
        0
    );
    SyncRepo::set_auth_state(conn, "fixture", "a", AuthState::Ok, None, t(11)).unwrap();

    // An op waiting out a 429 window (no transient retries) is not a backoff hold either.
    let op_id = ops(&e.store)[0].id.clone();
    conn.execute(
        "UPDATE sync_outbox SET retries = 0 WHERE id = ?1",
        rusqlite::params![op_id],
    )
    .unwrap();
    assert_eq!(
        SyncRepo::release_backoff(conn, "fixture", "a", t(11)).unwrap(),
        0
    );
    conn.execute(
        "UPDATE sync_outbox SET retries = 1 WHERE id = ?1",
        rusqlite::params![op_id],
    )
    .unwrap();
    // Ticket 28 P-63: the 503 hold is kept; a network failure is released.
    assert_eq!(
        SyncRepo::release_backoff(conn, "fixture", "a", t(11)).unwrap(),
        0
    );
    mark_network_error(&e.store, &op_id);
    let conn = e.store.connection();
    assert_eq!(
        SyncRepo::release_backoff(conn, "fixture", "a", t(11)).unwrap(),
        1
    );
    assert_eq!(ops(&e.store)[0].next_retry_at, None);
}

/// Record a transport failure as the op's last error (a reconnect hold, ticket 28 P-63).
fn mark_network_error(store: &Store, op_id: &str) {
    store
        .connection()
        .execute(
            "UPDATE sync_outbox SET last_error = 'network error: connection refused' WHERE id = ?1",
            rusqlite::params![op_id],
        )
        .unwrap();
}

/// How [`LateAnswer`] answers account `b`.
#[derive(Clone, Copy)]
enum BAnswer {
    /// Push succeeds slowly (real time) and flags when it starts.
    SlowOk,
    /// Push answers `429` with `Retry-After: 60`.
    RateLimited,
    /// Push answers `503` (transient backoff).
    Unavailable,
    /// Pull answers `429` with `Retry-After: 60`.
    PullRateLimited,
}

/// Account `a` takes "longer than the lease": its push, and its pull when `slow_a_pull`,
/// advances the clock 400 s. Account `b` answers per [`BAnswer`]. Records pushed remote ids.
struct LateAnswer {
    clock: ManualClock,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
    b_started: Arc<std::sync::atomic::AtomicBool>,
    b: BAnswer,
    slow_a_pull: bool,
}

impl Respond for LateAnswer {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let path = req.url.path();
        if req.method.as_str() == "GET" {
            if path == "/a/pull" && self.slow_a_pull {
                self.clock.advance(400);
            }
            if path == "/b/pull" && matches!(self.b, BAnswer::PullRateLimited) {
                return ResponseTemplate::new(429).insert_header("Retry-After", "60");
            }
            return ResponseTemplate::new(200).set_body_json(json!({"items": [], "cursor": "c"}));
        }
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        self.seen
            .lock()
            .unwrap()
            .push(body["remote_id"].as_str().unwrap_or("?").to_owned());
        if path == "/a/push" {
            self.clock.advance(400);
            return ok();
        }
        match self.b {
            BAnswer::RateLimited => ResponseTemplate::new(429).insert_header("Retry-After", "60"),
            BAnswer::Unavailable => ResponseTemplate::new(503),
            BAnswer::SlowOk | BAnswer::PullRateLimited => {
                self.b_started
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                ok().set_delay(std::time::Duration::from_millis(400))
            }
        }
    }
}

struct LateEnv {
    _server: MockServer,
    cfg: Config,
    secrets: Arc<dyn SecretStore>,
    clock: ManualClock,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
    b_started: Arc<std::sync::atomic::AtomicBool>,
    e: Env,
}

impl LateEnv {
    async fn new(b: BAnswer, slow_a_pull: bool) -> Self {
        let clock = ManualClock::default();
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let b_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(LateAnswer {
                clock: clock.clone(),
                seen: seen.clone(),
                b_started: b_started.clone(),
                b,
                slow_a_pull,
            })
            .mount(&server)
            .await;
        let mut cfg = config(&server.uri(), true);
        let integration = cfg.integrations.get_mut("fixture").unwrap();
        let account_b = integration.accounts["a"].clone();
        integration.accounts.insert("b".to_owned(), account_b);
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::with(&[
            (&token_key("fixture", "a"), TOKEN),
            (&token_key("fixture", "b"), TOKEN),
        ]));
        let e = env(&server.uri(), true, true);
        Self {
            _server: server,
            cfg,
            secrets,
            clock,
            seen,
            b_started,
            e,
        }
    }

    fn engine(&self) -> SyncEngine {
        SyncEngine::from_config(&self.cfg, &self.secrets)
            .with_jitter(Box::new(FixedJitter(0.5)))
            .with_clock(Box::new(self.clock.clone()))
    }

    /// Queue `a1` on account `a` and `b1` on account `b`.
    fn queue_a1_b1(&mut self, engine: &SyncEngine) {
        engine.register_accounts(&self.e.store, t(0)).unwrap();
        let a1 = linked_task(&mut self.e.store, "a1", 0);
        set_status(&mut self.e.store, a1, TaskStatus::Done, 1);
        let b1 = linked_task_for(&mut self.e.store, "b", "b1", 2);
        set_status(&mut self.e.store, b1, TaskStatus::Done, 3);
    }

    fn b_op(&self) -> muster_store::OutboxOp {
        SyncRepo::pending_for_account(self.e.store.connection(), "fixture", Some("b"))
            .unwrap()
            .remove(0)
    }

    fn b_rate_limited_until(&self) -> Option<Timestamp> {
        SyncRepo::get_account(self.e.store.connection(), "fixture", "b")
            .unwrap()
            .unwrap()
            .rate_limited_until
    }
}

/// R3-2: a scheduler tick drains and then syncs with the same tick `now`. When the drain spends
/// longer than the lease, the sync must still lease (and stamp in-flight rows) from the real
/// time, so a second drainer starting mid-push skips the account instead of pushing again.
#[tokio::test]
async fn drain_then_sync_with_one_stale_now_still_takes_a_live_lease() {
    let mut l = LateEnv::new(BAnswer::SlowOk, false).await;
    let mut engine = l.engine();
    l.queue_a1_b1(&engine);
    // b1 waits out a network-error backoff; the sync's good pull releases it.
    l.e.store
        .connection()
        .execute(
            "UPDATE sync_outbox SET retries = 1, attempts = 1, next_retry_at = ?1, \
             last_error = 'network error: connection reset' WHERE account_id = 'b'",
            [muster_store::repo::ts_to_sql(t(10_000))],
        )
        .unwrap();
    let mut store_b = Store::open(l.e._dir.path().join("muster.db")).unwrap();
    let mut engine_b = l.engine();
    let b_started = l.b_started.clone();
    let store_a = &mut l.e.store;
    let tick = async {
        // Same `now` for both calls, as `Scheduler::tick_sync` takes it once per tick.
        let d = engine.drain(store_a, false, t(20)).await.unwrap();
        let s = engine
            .sync(store_a, &SyncOptions::default(), t(20))
            .await
            .unwrap();
        d.pushed() + s.pushed()
    };
    let second = async {
        while !b_started.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The real time: the tick's `now` + the 400 s drain + 5 s.
        engine_b
            .drain(&mut store_b, true, t(425))
            .await
            .unwrap()
            .pushed()
    };
    let (first, other) = tokio::join!(tick, second);
    assert_eq!(
        *l.seen.lock().unwrap(),
        vec!["a1", "b1"],
        "each op pushed once"
    );
    assert_eq!((first, other), (2, 0));
}

/// R3-1: a `Retry-After` received 400 s into a run holds the op and the account for 60 s from
/// when the answer arrived, not from the run's start.
#[tokio::test]
async fn push_retry_after_counts_from_when_the_429_arrived() {
    let mut l = LateEnv::new(BAnswer::RateLimited, false).await;
    let mut engine = l.engine();
    l.queue_a1_b1(&engine);
    engine.drain(&mut l.e.store, true, t(20)).await.unwrap();
    // a1 answered at t(420); b1's 429 arrived then.
    assert_eq!(l.b_op().next_retry_at, Some(t(480)));
    assert_eq!(l.b_rate_limited_until(), Some(t(480)));
}

/// R3-1: a 5xx received 400 s into a run backs off from when the answer arrived.
#[tokio::test]
async fn push_backoff_counts_from_when_the_5xx_arrived() {
    let mut l = LateEnv::new(BAnswer::Unavailable, false).await;
    let mut engine = l.engine();
    l.queue_a1_b1(&engine);
    engine.drain(&mut l.e.store, true, t(20)).await.unwrap();
    let b = l.b_op();
    assert_eq!(b.retries, 1);
    // First backoff step is 5 s (centred jitter), from t(420).
    assert_eq!(b.next_retry_at, Some(t(425)));
}

/// R3-1: a pull `429` received 400 s into a run rate-limits the account from when it arrived.
#[tokio::test]
async fn pull_retry_after_counts_from_when_the_429_arrived() {
    let mut l = LateEnv::new(BAnswer::PullRateLimited, true).await;
    let mut engine = l.engine();
    l.queue_a1_b1(&engine);
    engine
        .sync(&mut l.e.store, &SyncOptions::default(), t(20))
        .await
        .unwrap();
    // a's pull (t(420)) and push (t(820)) both ran before b's pull answered 429.
    assert_eq!(l.b_rate_limited_until(), Some(t(880)));
}

/// Push acknowledgement that reports the remote status the change left (fixture protocol):
/// `done` → `closed`, `cancelled` → `not_planned`, anything else → no status.
struct AckWithStatus;

impl Respond for AckWithStatus {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let status = match body["kind"]["to"].as_str() {
            Some("done") => json!("closed"),
            Some("cancelled") => json!("not_planned"),
            _ => Value::Null,
        };
        ResponseTemplate::new(200)
            .set_body_json(json!({"remote_id": body["remote_id"], "remote_status": status}))
    }
}

async fn mount_pull_and_ack(server: &MockServer, items: Value) {
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items": items, "cursor": "c-next"})),
        )
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(AckWithStatus)
        .mount(server)
        .await;
}

fn remote_status(store: &Store, id: muster_core::TaskId) -> Option<String> {
    TasksRepo::get(store.connection(), id)
        .unwrap()
        .unwrap()
        .external_ref
        .unwrap()
        .remote_status
}

fn status_of(store: &Store, id: muster_core::TaskId) -> TaskStatus {
    TasksRepo::get(store.connection(), id)
        .unwrap()
        .unwrap()
        .status
}

/// R3-1: a close pushed from Muster is recorded on ack, so a later remote reopen is a change
/// (the done task is no longer in the open linked set and the listing omits closed items).
#[tokio::test]
async fn acked_push_records_remote_status_so_a_remote_reopen_wins() {
    let server = MockServer::start().await;
    mount_pull_and_ack(&server, json!([])).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    set_status(&mut e.store, id, TaskStatus::Done, 2);
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    assert_eq!(status_of(&e.store, id), TaskStatus::Done);
    assert_eq!(
        remote_status(&e.store, id).as_deref(),
        Some("closed"),
        "the pushed state is recorded on ack"
    );

    // Reopened remotely: the listing returns it open again.
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "open"}]),
    )
    .await;
    e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(
        status_of(&e.store, id),
        TaskStatus::Todo,
        "remote reopen wins"
    );
    assert_eq!(remote_status(&e.store, id).as_deref(), Some("open"));
    assert!(
        ops(&e.store)
            .iter()
            .all(|o| o.status != OutboxStatus::Pending)
    );
}

/// A provider ack without a status leaves `remote_status` untouched (default `push_with_state`).
#[tokio::test]
async fn ack_without_status_keeps_the_last_synced_remote_status() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    set_status(&mut e.store, id, TaskStatus::Done, 2);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(r.pushed(), 1);
    assert_eq!(remote_status(&e.store, id).as_deref(), Some("open"));
}

/// Fix-2 deferral + R3-1: a local done / cancel whose remote close reason differed is deferred
/// (cursor kept), then the ack records what was pushed, and a later remote reopen still wins.
#[tokio::test]
async fn deferred_close_with_a_different_reason_records_the_push_and_reopens() {
    let server = MockServer::start().await;
    let mut e = env(&server.uri(), true, true);
    let cancelled = linked_task(&mut e.store, "r2", 1);
    let done = linked_task(&mut e.store, "r3", 1);
    set_status(&mut e.store, cancelled, TaskStatus::Cancelled, 2);
    set_status(&mut e.store, done, TaskStatus::Done, 2);
    // Remotely closed with the other reason while the pushes are pending.
    mount_pull_and_ack(
        &server,
        json!([
            {"id": "r2", "title": "Item r2", "status": "closed"},
            {"id": "r3", "title": "Item r3", "status": "not_planned"}
        ]),
    )
    .await;
    SyncRepo::set_cursor(e.store.connection(), "fixture", "a", Some("c-old"), t(3)).unwrap();
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    // done → cancelled is held back (deferred); cancelled → done is not a valid transition,
    // so that remote state is recorded at once and the ack then overwrites it.
    assert_eq!(r.accounts[0].applied.deferred, 1, "{r:?}");
    assert_eq!(r.pushed(), 2);
    assert_eq!(
        SyncRepo::get_cursor(e.store.connection(), "fixture", "a")
            .unwrap()
            .as_deref(),
        Some("c-old"),
        "cursor kept behind the deferral"
    );
    assert_eq!(status_of(&e.store, cancelled), TaskStatus::Cancelled);
    assert_eq!(status_of(&e.store, done), TaskStatus::Done);
    assert_eq!(
        remote_status(&e.store, cancelled).as_deref(),
        Some("not_planned")
    );
    assert_eq!(remote_status(&e.store, done).as_deref(), Some("closed"));

    // The re-pull sees the remote as the pushes left it: nothing changes.
    mount_pull_and_ack(
        &server,
        json!([
            {"id": "r2", "title": "Item r2", "status": "not_planned"},
            {"id": "r3", "title": "Item r3", "status": "closed"}
        ]),
    )
    .await;
    let r = e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(r.accounts[0].applied.deferred, 0);
    assert_eq!(status_of(&e.store, cancelled), TaskStatus::Cancelled);
    assert_eq!(status_of(&e.store, done), TaskStatus::Done);

    // Both reopened remotely: both reopen locally.
    mount_pull_and_ack(
        &server,
        json!([
            {"id": "r2", "title": "Item r2", "status": "open"},
            {"id": "r3", "title": "Item r3", "status": "open"}
        ]),
    )
    .await;
    e.engine.sync(&mut e.store, &flush(), t(30)).await.unwrap();
    assert_eq!(status_of(&e.store, cancelled), TaskStatus::Todo);
    assert_eq!(status_of(&e.store, done), TaskStatus::Todo);
}

// ------------------------------------------------------------ ticket 28 (batch d)

/// P-55: a push that ends in a 409/412 conflict makes the run report errors (exit 3).
#[tokio::test]
async fn p55_conflict_counts_as_a_sync_error() {
    let script = Script::new(vec![ResponseTemplate::new(412)]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(r.accounts[0].conflicts, 1, "{r:?}");
    assert!(r.has_errors(), "a new conflict is an error: {r:?}");
}

/// A pid that belonged to a process that has already exited.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// P-62: a live owner's drain lease is reported as `busy` (not `ok`); a lease left by a process
/// that no longer runs is reclaimed at once, with its abandoned in-flight op.
#[tokio::test]
async fn p62_live_lease_reports_busy_and_a_dead_owner_is_reclaimed() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    let live = format!("pid{}-999", std::process::id());
    assert!(
        SyncRepo::claim_drain(e.store.connection(), "fixture", "a", &live, t(310), t(10)).unwrap()
    );
    let r = e.engine.drain(&mut e.store, true, t(20)).await.unwrap();
    let a = r
        .accounts
        .iter()
        .find(|a| a.account_id == "a")
        .unwrap_or_else(|| panic!("skipped account reported: {r:?}"));
    assert_eq!(a.state, "busy", "{r:?}");
    assert!(
        a.error
            .as_deref()
            .unwrap_or("")
            .contains("draining elsewhere"),
        "{r:?}"
    );
    assert!(script.seen().is_empty());
    SyncRepo::release_drain(e.store.connection(), "fixture", "a", &live).unwrap();

    // A drainer that died mid-push (SIGKILL, Ctrl-C): lease and in-flight row stay behind.
    let dead = format!("pid{}-0", dead_pid());
    assert!(
        SyncRepo::claim_drain(e.store.connection(), "fixture", "a", &dead, t(330), t(30)).unwrap()
    );
    let op_id = ops(&e.store)[0].id.clone();
    assert!(SyncRepo::mark_in_flight(e.store.connection(), &op_id, t(30)).unwrap());
    let r = e.engine.drain(&mut e.store, true, t(40)).await.unwrap();
    assert_eq!(r.pushed(), 1, "dead owner's lease reclaimed at once: {r:?}");
    assert_eq!(pushed_ids(&script), vec!["r1"]);
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Completed);
}

/// P-63: a successful pull releases only ops held by a network error; an op backing off from a
/// push-only `5xx` (write API down, reads fine) keeps its backoff schedule.
#[tokio::test]
async fn p63_push_only_5xx_keeps_its_backoff_after_a_good_pull() {
    let script = Script::new(vec![ResponseTemplate::new(503), ok()]);
    let server = push_server(&script).await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items": [], "cursor": "c1"})),
        )
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(ops(&e.store)[0].next_retry_at, Some(t(15)));
    let r = e
        .engine
        .sync(&mut e.store, &SyncOptions::default(), t(11))
        .await
        .unwrap();
    assert_eq!(r.pushed(), 0, "{r:?}");
    let op = &ops(&e.store)[0];
    assert_eq!(op.next_retry_at, Some(t(15)), "5xx backoff kept");
    assert_eq!(op.retries, 1);
    assert_eq!(script.seen().len(), 1);
}

/// P-64: after a backward wall-clock step, a long-lived engine re-bases on the caller's `now`
/// instead of stamping leases and Retry-After windows ahead by the step size.
#[tokio::test]
async fn p64_backward_wall_clock_step_rebases_the_engine_clock() {
    let mut l = LateEnv::new(BAnswer::RateLimited, false).await;
    let mut engine = l.engine();
    engine.register_accounts(&l.e.store, t(0)).unwrap();
    // A run at t(5000) with nothing queued; then the wall clock steps back to t(20).
    engine.drain(&mut l.e.store, true, t(5000)).await.unwrap();
    l.queue_a1_b1(&engine);
    engine.drain(&mut l.e.store, true, t(20)).await.unwrap();
    // a1 answered at t(420) (400 s push); b1's 429 Retry-After 60 counts from then.
    assert_eq!(l.b_rate_limited_until(), Some(t(480)));
    assert_eq!(l.b_op().next_retry_at, Some(t(480)));
}

/// P-58: credentials are re-read on every sync run, so a token stored (or rotated) while the
/// daemon / TUI scheduler runs is used without a restart.
#[tokio::test]
async fn p58_a_token_stored_while_running_is_used_by_the_next_sync() {
    let server = pull_server(json!([])).await;
    let mut e = env(&server.uri(), true, false);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(ManualClock::default()));
    let r = engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.accounts[0].state, "auth_missing", "{r:?}");
    secrets
        .set(&token_key("fixture", "a"), &SecretString::new(TOKEN))
        .unwrap();
    let r = engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{r:?}");
    assert_eq!(r.accounts[0].pulled, Some(0));
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state, AuthState::Ok);
    // Removing it again is noticed too.
    secrets.delete(&token_key("fixture", "a")).unwrap();
    let r = engine.sync(&mut e.store, &flush(), t(30)).await.unwrap();
    assert_eq!(r.accounts[0].state, "auth_missing", "{r:?}");
}

/// P-58 (review R1-1): the drain tick re-reads credentials too. An account expired with a held
/// op is re-authorised while the daemon runs (new token in the secret store, `auth_state = ok`,
/// as `muster auth <provider>` does); the next drain sends the held op with the new token and
/// the account stays authorised, instead of failing it with the stale one.
#[tokio::test]
async fn p58_a_token_rotated_while_running_is_used_by_the_next_drain() {
    use wiremock::matchers::header;
    const NEW: &str = "tok-fixture-ROTATED-5678";
    let server = MockServer::start().await;
    let stale = format!("Bearer {TOKEN}");
    let fresh = format!("Bearer {NEW}");
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .and(header("authorization", stale.as_str()))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .and(header("authorization", stale.as_str()))
        .respond_with(ResponseTemplate::new(401))
        .expect(0)
        .named("push with the stale token")
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .and(header("authorization", fresh.as_str()))
        .respond_with(ok())
        .expect(1)
        .named("push with the rotated token")
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, false);
    let secrets: Arc<dyn SecretStore> =
        Arc::new(MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]));
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(ManualClock::default()));
    let r = engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.accounts[0].state, "auth_expired", "{r:?}");
    let id = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, id, TaskStatus::Done, 12);
    // Held while expired: a scheduled drain does not send it.
    let r = engine.drain(&mut e.store, true, t(20)).await.unwrap();
    assert_eq!(r.pushed(), 0, "{r:?}");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Pending);
    // Re-auth while the engine keeps running.
    secrets
        .set(&token_key("fixture", "a"), &SecretString::new(NEW))
        .unwrap();
    SyncRepo::set_auth_state(
        e.store.connection(),
        "fixture",
        "a",
        AuthState::Ok,
        None,
        t(25),
    )
    .unwrap();
    let r = engine.drain(&mut e.store, true, t(30)).await.unwrap();
    assert_eq!(r.pushed(), 1, "held op sent with the rotated token: {r:?}");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Completed);
    let acct = SyncRepo::get_account(e.store.connection(), "fixture", "a")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state, AuthState::Ok);
    server.verify().await;
}

/// A [`SecretStore`] that counts `get` calls (P-58, review R2-1).
struct CountingStore {
    inner: MemoryStore,
    gets: std::sync::atomic::AtomicUsize,
}

impl CountingStore {
    fn reads(&self) -> usize {
        self.gets.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl SecretStore for CountingStore {
    fn kind(&self) -> &'static str {
        "memory"
    }
    fn get(&self, key: &str) -> Result<Option<SecretString>, crate::secrets::SecretError> {
        self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), crate::secrets::SecretError> {
        self.inner.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), crate::secrets::SecretError> {
        self.inner.delete(key)
    }
    fn health(&self) -> crate::secrets::StoreHealth {
        self.inner.health()
    }
}

/// P-58 (review R2-1): while an account is gated (`expired` here, `missing` below) and holds a
/// queued op, the 1 s drain ticks read the secret store at most once per
/// [`crate::engine::CREDENTIAL_RECHECK`] (60 s), not on every tick. A re-auth (`muster auth`
/// stores the token, then sets `ok`) is still picked up by the very next tick, and the held op
/// goes out with the new bearer.
#[tokio::test]
async fn p58_a_held_expired_account_reads_the_secret_store_at_most_once_a_minute() {
    use wiremock::matchers::header;
    const NEW: &str = "tok-fixture-ROTATED-5678";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .and(header("authorization", format!("Bearer {NEW}").as_str()))
        .respond_with(ok())
        .expect(1)
        .named("push with the re-authorised token")
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, false);
    let counting = Arc::new(CountingStore {
        inner: MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let secrets: Arc<dyn SecretStore> = counting.clone();
    let clock = ManualClock::default();
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    let r = engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.accounts[0].state, "auth_expired", "{r:?}");
    let id = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, id, TaskStatus::Done, 12);
    let before = counting.reads();
    // 300 scheduler ticks, one second apart, with the op held.
    for tick in 0..300_i64 {
        clock.advance(1);
        let r = engine
            .drain(&mut e.store, true, t(20 + tick))
            .await
            .unwrap();
        assert_eq!(r.pushed(), 0, "{r:?}");
    }
    let held_reads = counting.reads() - before;
    assert!(
        held_reads <= 5,
        "at most one read per 60 s over 300 s, got {held_reads}"
    );
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Pending);
    // Re-auth: the very next tick reads once and sends the held op with the new token.
    secrets
        .set(&token_key("fixture", "a"), &SecretString::new(NEW))
        .unwrap();
    SyncRepo::set_auth_state(
        e.store.connection(),
        "fixture",
        "a",
        AuthState::Ok,
        None,
        t(330),
    )
    .unwrap();
    let before = counting.reads();
    clock.advance(1);
    let r = engine.drain(&mut e.store, true, t(331)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    assert_eq!(counting.reads() - before, 1, "one read for the re-auth");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Completed);
    // Idle again: no reads.
    let before = counting.reads();
    for tick in 0..120_i64 {
        clock.advance(1);
        engine
            .drain(&mut e.store, true, t(332 + tick))
            .await
            .unwrap();
    }
    assert_eq!(counting.reads(), before, "an idle account is never read");
    server.verify().await;
}

/// P-58 (review R2-1): the same bound for an account whose credential is missing; `muster auth`
/// (token stored, then `ok`) is used by the next tick even though the drain's gate keeps
/// resetting the row to `missing` while it waits.
#[tokio::test]
async fn p58_a_held_missing_account_reads_the_secret_store_at_most_once_a_minute() {
    use wiremock::matchers::header;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ok())
        .expect(1)
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, false);
    let counting = Arc::new(CountingStore {
        inner: MemoryStore::new(),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let secrets: Arc<dyn SecretStore> = counting.clone();
    let clock = ManualClock::default();
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    engine.register_accounts(&e.store, t(10)).unwrap();
    let id = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, id, TaskStatus::Done, 12);
    let before = counting.reads();
    for tick in 0..300_i64 {
        clock.advance(1);
        let r = engine
            .drain(&mut e.store, true, t(20 + tick))
            .await
            .unwrap();
        assert_eq!(r.pushed(), 0, "{r:?}");
    }
    let held_reads = counting.reads() - before;
    assert!(
        held_reads <= 6,
        "at most one read per 60 s over 300 s, got {held_reads}"
    );
    secrets
        .set(&token_key("fixture", "a"), &SecretString::new(TOKEN))
        .unwrap();
    SyncRepo::set_auth_state(
        e.store.connection(),
        "fixture",
        "a",
        AuthState::Ok,
        None,
        t(330),
    )
    .unwrap();
    clock.advance(1);
    let r = engine.drain(&mut e.store, true, t(331)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Completed);
    server.verify().await;
}

/// P-58 (t28d review R3-1): the outbox is FIFO per account, so a head op waiting out a retry
/// backoff blocks the ops queued behind it. A later op that is already due must not make the
/// 1 s scheduler tick drain (`has_due_ops`) or read the secret store: every read is followed by
/// a push attempt. Ticks run like the daemon's: drain only when `has_due_ops` says so.
#[tokio::test]
async fn p58_a_head_op_in_backoff_blocks_ticks_and_secret_reads_behind_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(ok())
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let counting = Arc::new(CountingStore {
        inner: MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let secrets: Arc<dyn SecretStore> = counting.clone();
    let clock = ManualClock::default();
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    engine.register_accounts(&e.store, t(10)).unwrap();
    SyncRepo::set_auth_state(
        e.store.connection(),
        "fixture",
        "a",
        AuthState::Ok,
        None,
        t(10),
    )
    .unwrap();
    let head = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, head, TaskStatus::Done, 12);
    let before = counting.reads();
    let r = engine.drain(&mut e.store, false, t(20)).await.unwrap();
    assert_eq!(r.pushed(), 0, "{r:?}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(ops(&e.store)[0].next_retry_at, Some(t(25)), "5 s backoff");
    // A second linked task changes behind the waiting head; it is due from t(23).
    let behind = linked_task(&mut e.store, "r2", 21);
    set_status(&mut e.store, behind, TaskStatus::Done, 21);
    let mut drains_that_pushed = 1;
    for now in 22..=70_i64 {
        clock.advance(1);
        let sent = server.received_requests().await.unwrap().len();
        if engine.has_due_ops(&e.store, t(now)).unwrap() {
            engine.drain(&mut e.store, false, t(now)).await.unwrap();
        }
        if server.received_requests().await.unwrap().len() > sent {
            drains_that_pushed += 1;
        }
    }
    // t(20) 503 (retry t(25)), t(25) 503 (retry t(55)), t(55) both ops sent.
    assert_eq!(drains_that_pushed, 3);
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    assert!(
        ops(&e.store)
            .iter()
            .all(|o| o.status == OutboxStatus::Completed)
    );
    assert_eq!(
        counting.reads() - before,
        drains_that_pushed,
        "one secret-store read per drain that pushes, none while the head waits"
    );
}

/// P-58 (t28d review R3-1): a direct `drain` call (`R`, tests) during the head's backoff reads
/// nothing either: "will push" follows the same FIFO head rule as the drain itself.
#[tokio::test]
async fn p58_a_direct_drain_during_the_heads_backoff_reads_no_secret() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let counting = Arc::new(CountingStore {
        inner: MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let secrets: Arc<dyn SecretStore> = counting.clone();
    let clock = ManualClock::default();
    let mut engine = SyncEngine::from_config(&config(&server.uri(), true), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    engine.register_accounts(&e.store, t(10)).unwrap();
    SyncRepo::set_auth_state(
        e.store.connection(),
        "fixture",
        "a",
        AuthState::Ok,
        None,
        t(10),
    )
    .unwrap();
    let head = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, head, TaskStatus::Done, 12);
    engine.drain(&mut e.store, true, t(20)).await.unwrap();
    let behind = linked_task(&mut e.store, "r2", 21);
    set_status(&mut e.store, behind, TaskStatus::Done, 21);
    let before = counting.reads();
    for now in 22..25_i64 {
        clock.advance(1);
        engine.drain(&mut e.store, true, t(now)).await.unwrap();
    }
    assert_eq!(counting.reads(), before, "the head waits until t(25)");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// P-58 (t28d review R3-2): an account without a client (its provider is not in this build, or
/// its config is invalid) cannot become usable through the secret store: every provider builds
/// its client without a token, so only a config change (engine rebuild) helps. The scheduler
/// tick skips it and no drain reads its token.
#[tokio::test]
async fn p58_an_account_without_a_client_is_never_read_by_drains() {
    let server = MockServer::start().await;
    let mut e = env(&server.uri(), true, true);
    // Queue an op while the account is usable, then rebuild the engine from a broken config.
    let id = linked_task(&mut e.store, "r1", 11);
    set_status(&mut e.store, id, TaskStatus::Done, 12);
    let mut broken = config(&server.uri(), true);
    for i in broken.integrations.values_mut() {
        for a in i.accounts.values_mut() {
            a.base_url = None;
        }
    }
    let counting = Arc::new(CountingStore {
        inner: MemoryStore::with(&[(&token_key("fixture", "a"), TOKEN)]),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let secrets: Arc<dyn SecretStore> = counting.clone();
    let clock = ManualClock::default();
    let mut engine = SyncEngine::from_config(&broken, &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(clock.clone()));
    assert!(!engine.accounts()[0].available());
    let before = counting.reads();
    for tick in 0..300_i64 {
        clock.advance(1);
        assert!(!engine.has_due_ops(&e.store, t(20 + tick)).unwrap());
        engine
            .drain(&mut e.store, true, t(20 + tick))
            .await
            .unwrap();
    }
    assert_eq!(counting.reads(), before, "no read can make it available");
    assert_eq!(ops(&e.store)[0].status, OutboxStatus::Pending);
}

/// P-60: the full reconcile becomes due on its own after `full_reconcile_hours` (6 h): earlier
/// scheduled pulls stay incremental, and the due one runs the reconcile removals.
#[tokio::test]
async fn p60_full_reconcile_becomes_due_after_full_reconcile_hours() {
    let server = pull_server(json!([{"id": "kept", "title": "Item kept", "status": "open"}])).await;
    let mut e = env(&server.uri(), true, true);
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert!(r.accounts[0].full, "first sync is a full reconcile");
    let gone = linked_task(&mut e.store, "gone", 11);
    let r = e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert!(!r.accounts[0].full);
    let r = e
        .engine
        .sync(&mut e.store, &flush(), t(10 + 6 * 3600 - 1))
        .await
        .unwrap();
    assert!(!r.accounts[0].full, "not due one second early");
    assert_eq!(status_of(&e.store, gone), TaskStatus::Todo);
    let r = e
        .engine
        .sync(&mut e.store, &flush(), t(10 + 6 * 3600))
        .await
        .unwrap();
    assert!(r.accounts[0].full, "due after full_reconcile_hours: {r:?}");
    assert_eq!(r.accounts[0].applied.removed, 1);
    assert_eq!(status_of(&e.store, gone), TaskStatus::Cancelled);
}

/// P-56: undo after the status push was sent queues a compensating push instead of silently
/// diverging from the remote; redo then re-queues the change.
#[tokio::test]
async fn p56_undo_after_the_push_was_sent_queues_a_compensating_push() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    let (_, token) = e
        .store
        .batch(AuditActor::User, t(2), |b| {
            TasksRepo::transition_status(b, id, TaskStatus::Done)
        })
        .unwrap();
    assert_eq!(
        e.engine
            .drain(&mut e.store, true, t(10))
            .await
            .unwrap()
            .pushed(),
        1
    );
    e.store.undo(&token, &AuditActor::User, t(11)).unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Todo);
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("a")).unwrap();
    assert_eq!(pending.len(), 1, "compensating push queued: {pending:?}");
    let p = pending[0].payload();
    assert_eq!(
        (p["from"].as_str(), p["to"].as_str()),
        (Some("done"), Some("todo"))
    );
    assert_eq!(p["remote_id"], "r1");
    assert_eq!(
        e.engine
            .drain(&mut e.store, true, t(20))
            .await
            .unwrap()
            .pushed(),
        1
    );
    assert_eq!(script.seen().last().unwrap()["kind"]["to"], "todo");

    // Redo re-queues the change (the sent row is kept, so it cannot be re-inserted as is).
    e.store.redo(&token, &AuditActor::User, t(21)).unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Done);
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("a")).unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].payload()["to"], "done");
}

/// Record what a pull saw for `id`'s remote item at `at` (what `merge` writes to the
/// external ref), without touching the local status.
fn record_pull(store: &Store, id: muster_core::TaskId, remote: &str, mapped: TaskStatus, at: i64) {
    store
        .connection()
        .execute(
            "UPDATE tasks SET external_ref_json = json_set(external_ref_json,
                 '$.remote_status', ?2, '$.remote_mapped', ?3, '$.synced_at', ?4)
             WHERE id = ?1;",
            rusqlite::params![id.to_string(), remote, mapped.as_str(), t(at).to_string()],
        )
        .unwrap();
}

/// P-129: an undo's compensating push starts from the remote status a pull recorded after the
/// last push was sent (the remote moved on since), not from that push's target. A pull older
/// than the push still yields the push's target (P-56).
#[tokio::test]
async fn p129_undo_starts_from_a_status_pulled_after_the_last_push() {
    let script = Script::new(vec![ok(), ok()]);
    let server = push_server(&script).await;
    for (pulled_at, want_from) in [(15, "in_progress"), (5, "done")] {
        let mut e = env(&server.uri(), true, true);
        let id = linked_task(&mut e.store, "r1", 1);
        let token = status_batch(&mut e.store, id, TaskStatus::Done, 2);
        assert_eq!(
            e.engine
                .drain(&mut e.store, true, t(10))
                .await
                .unwrap()
                .pushed(),
            1
        );
        record_pull(
            &e.store,
            id,
            "In Progress",
            TaskStatus::InProgress,
            pulled_at,
        );
        e.store.undo(&token, &AuditActor::User, t(16)).unwrap();
        let pending =
            SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("a")).unwrap();
        assert_eq!(pending.len(), 1, "pulled at {pulled_at}: {pending:?}");
        let p = pending[0].payload();
        assert_eq!(
            (p["from"].as_str(), p["to"].as_str()),
            (Some(want_from), Some("todo")),
            "pulled at {pulled_at}"
        );
    }
}

/// A user status change as its own undoable batch.
fn status_batch(
    store: &mut Store,
    id: muster_core::TaskId,
    to: TaskStatus,
    at: i64,
) -> muster_store::UndoToken {
    store
        .batch(AuditActor::User, t(at), |b| {
            TasksRepo::transition_status(b, id, to)
        })
        .unwrap()
        .1
}

/// P-56 (review R1-2): undo of a status change that went out folded into a coalesced push
/// (start, then done inside the debounce: one `todo → done` push) queues a push from what the
/// remote now has (`done`) to the status the undo restores (`in_progress`).
#[tokio::test]
async fn p56_undo_of_a_coalesced_change_queues_a_compensating_push() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    status_batch(&mut e.store, id, TaskStatus::InProgress, 2);
    let done = status_batch(&mut e.store, id, TaskStatus::Done, 3);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!((r.pushed(), r.accounts[0].coalesced), (1, 1), "{r:?}");
    assert_eq!(script.seen().len(), 1);
    assert_eq!(script.seen()[0]["kind"]["to"], "done");

    e.store.undo(&done, &AuditActor::User, t(11)).unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::InProgress);
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("a")).unwrap();
    assert_eq!(pending.len(), 1, "compensating push queued: {pending:?}");
    let p = pending[0].payload();
    assert_eq!(
        (p["from"].as_str(), p["to"].as_str()),
        (Some("done"), Some("in_progress"))
    );
    let r = e.engine.drain(&mut e.store, true, t(20)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    assert_eq!(script.seen().last().unwrap()["kind"]["to"], "in_progress");
}

/// P-56 (review R1-2): undo of the last change of a run dropped as a net no-op (done, then back
/// to todo inside the debounce: nothing pushed, the remote stays `todo`) queues `todo → done`.
#[tokio::test]
async fn p56_undo_inside_a_net_no_op_run_queues_a_compensating_push() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    status_batch(&mut e.store, id, TaskStatus::Done, 2);
    let back = status_batch(&mut e.store, id, TaskStatus::Todo, 3);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!(r.pushed(), 0, "{r:?}");
    assert!(script.seen().is_empty());

    e.store.undo(&back, &AuditActor::User, t(11)).unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Done);
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), "fixture", Some("a")).unwrap();
    assert_eq!(pending.len(), 1, "compensating push queued: {pending:?}");
    let p = pending[0].payload();
    assert_eq!(
        (p["from"].as_str(), p["to"].as_str()),
        (Some("todo"), Some("done"))
    );
    assert_eq!(
        e.engine
            .drain(&mut e.store, true, t(20))
            .await
            .unwrap()
            .pushed(),
        1
    );
    assert_eq!(script.seen().last().unwrap()["kind"]["to"], "done");
}

/// P-56: undo of a change folded into a push that is still queued leaves a net push of what
/// remains (the compensating row coalesces with the queued one), never the undone status.
#[tokio::test]
async fn p56_undo_of_a_change_merged_into_a_queued_push_sends_the_net_change() {
    let script = Script::new(vec![ok()]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    status_batch(&mut e.store, id, TaskStatus::InProgress, 2);
    let done = status_batch(&mut e.store, id, TaskStatus::Done, 3);
    // Not flushed and inside the debounce: the run coalesces but nothing is sent yet.
    let r = e.engine.drain(&mut e.store, false, t(4)).await.unwrap();
    assert_eq!((r.pushed(), r.accounts[0].coalesced), (0, 1), "{r:?}");
    e.store.undo(&done, &AuditActor::User, t(5)).unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::InProgress);
    let r = e.engine.drain(&mut e.store, true, t(20)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    let sent = script.seen();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["kind"]["to"], "in_progress");
}

/// A remote with GitHub issue semantics (`github/mod.rs` `push_with_state`): `done` or
/// `cancelled` closes the issue; any other `to` reopens it only when the pushed `from` is closed.
#[derive(Clone, Default)]
struct IssueRemote {
    closed: Arc<std::sync::atomic::AtomicBool>,
    pushes: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl IssueRemote {
    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Respond for IssueRemote {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let side = |k: &str| body["kind"][k].as_str().unwrap_or_default().to_owned();
        let (from, to) = (side("from"), side("to"));
        let shut = |s: &str| matches!(s, "done" | "cancelled");
        if shut(&to) {
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        } else if shut(&from) {
            self.closed
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        self.pushes.lock().unwrap().push((from, to));
        ok()
    }
}

/// P-56 (review R2-2): every compensating (undo) and redone push starts from the status last
/// sent or queued for the task, not from the status recorded with the original change. Run
/// `in_progress -> done -> todo` coalesced into one push, then undo twice and redo twice; after
/// each drain the issue is closed exactly when the task is done. With the old `from`, the second
/// undo pushed `todo -> in_progress` while the issue was closed, so it stayed closed.
#[tokio::test]
async fn p56_undo_twice_and_redo_keep_a_github_like_remote_in_step() {
    let remote = IssueRemote::default();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(remote.clone())
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    status_batch(&mut e.store, id, TaskStatus::InProgress, 2);
    e.engine.drain(&mut e.store, true, t(5)).await.unwrap();
    assert!(!remote.is_closed());
    let done = status_batch(&mut e.store, id, TaskStatus::Done, 6);
    let back = status_batch(&mut e.store, id, TaskStatus::Todo, 7);
    let r = e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    assert_eq!((r.pushed(), r.accounts[0].coalesced), (1, 1), "{r:?}");
    assert!(!remote.is_closed());

    e.store.undo(&back, &AuditActor::User, t(11)).unwrap();
    e.engine.drain(&mut e.store, true, t(20)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Done);
    assert!(remote.is_closed(), "undo of `todo` closes the issue again");
    e.store.undo(&done, &AuditActor::User, t(21)).unwrap();
    e.engine.drain(&mut e.store, true, t(30)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::InProgress);
    assert!(!remote.is_closed(), "undo of `done` reopens the issue");
    e.store.redo(&done, &AuditActor::User, t(31)).unwrap();
    e.engine.drain(&mut e.store, true, t(40)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Done);
    assert!(remote.is_closed(), "redo of `done` closes it");
    e.store.redo(&back, &AuditActor::User, t(41)).unwrap();
    e.engine.drain(&mut e.store, true, t(50)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Todo);
    assert!(!remote.is_closed(), "redo of `todo` reopens it");
    let pushes = remote.pushes.lock().unwrap().clone();
    let pairs: Vec<(&str, &str)> = pushes
        .iter()
        .map(|(f, t)| (f.as_str(), t.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("todo", "in_progress"),
            ("in_progress", "todo"),
            ("todo", "done"),
            ("done", "in_progress"),
            ("in_progress", "done"),
            ("done", "todo"),
        ],
        "each push starts where the previous one left the remote"
    );
}

fn linked_id(store: &Store, remote: &str) -> muster_core::TaskId {
    SyncRepo::find_linked_task(store.connection(), "fixture", "a", remote)
        .unwrap()
        .unwrap()
}

/// P-103 (review R1-5): the first pull after the upgrade backfills `remote_mapped` on refs that
/// predate it without an audited update or an "updated" count; the backfilled mapping still lets
/// a later remote move back demote a local start.
#[tokio::test]
async fn p103_remote_mapped_backfill_is_not_an_update() {
    let server = MockServer::start().await;
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "in_progress"}]),
    )
    .await;
    let mut e = env(&server.uri(), true, true);
    // A legacy linked task: no `remote_mapped`, remote state recorded as in progress.
    let id = linked_task(&mut e.store, "r1", 1);
    e.store
        .connection()
        .execute(
            "UPDATE tasks SET status = 'in_progress',
                 external_ref_json = json_set(external_ref_json, '$.remote_status', 'in_progress')
             WHERE id = ?1;",
            [id.to_string()],
        )
        .unwrap();
    let audited = |store: &Store| -> i64 {
        store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE entity_id = ?1;",
                [id.to_string()],
                |r| r.get(0),
            )
            .unwrap()
    };
    let before = audited(&e.store);
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.accounts[0].applied.updated, 0, "{r:?}");
    assert_eq!(audited(&e.store), before, "backfill is not audited");
    let ext = TasksRepo::get(e.store.connection(), id)
        .unwrap()
        .unwrap()
        .external_ref
        .unwrap();
    assert_eq!(
        ext.remote_mapped,
        Some(TaskStatus::InProgress),
        "backfilled"
    );
    // The next pull is a no-op too.
    let r = e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(r.accounts[0].applied.updated, 0, "{r:?}");
    // A real remote move back still demotes the local start.
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "open"}]),
    )
    .await;
    let r = e.engine.sync(&mut e.store, &flush(), t(30)).await.unwrap();
    assert_eq!(r.accounts[0].applied.updated, 1, "{r:?}");
    assert_eq!(status_of(&e.store, id), TaskStatus::Todo);
}

/// P-103 (decision: remote change wins): a remote In Progress → To Do move demotes the local
/// `in_progress`; an unchanged remote To Do still keeps a later local start.
#[tokio::test]
async fn p103_remote_move_back_to_todo_demotes_a_local_in_progress() {
    let server = MockServer::start().await;
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "in_progress", "scope": "acme/web"}]),
    )
    .await;
    let mut e = env(&server.uri(), true, true);
    e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    let id = linked_id(&e.store, "r1");
    assert_eq!(status_of(&e.store, id), TaskStatus::InProgress);
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "open", "scope": "acme/web"}]),
    )
    .await;
    e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(
        status_of(&e.store, id),
        TaskStatus::Todo,
        "remote change wins"
    );
    // Started locally again while the remote stays To Do: unchanged remote state never demotes.
    set_status(&mut e.store, id, TaskStatus::InProgress, 21);
    e.engine.sync(&mut e.store, &flush(), t(30)).await.unwrap();
    e.engine.sync(&mut e.store, &flush(), t(40)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::InProgress);
}

/// Push acknowledgement that reports `in_progress` for a start (Jira / Linear record the state
/// a transition left, e.g. `In Progress`).
struct AckStarted;

impl Respond for AckStarted {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let status = match body["kind"]["to"].as_str() {
            Some("in_progress") => json!("in_progress"),
            _ => Value::Null,
        };
        ResponseTemplate::new(200)
            .set_body_json(json!({"remote_id": body["remote_id"], "remote_status": status}))
    }
}

/// P-103 trigger: `push_status = true`, `muster start` pushed (the ack records In Progress), then
/// the issue is moved back to To Do remotely: the next pull demotes the task.
#[tokio::test]
async fn p103_pushed_start_then_remote_back_to_todo_demotes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"items": [{"id": "r1", "title": "Item r1", "status": "open"}], "cursor": "c"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/a/push"))
        .respond_with(AckStarted)
        .mount(&server)
        .await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 1);
    set_status(&mut e.store, id, TaskStatus::InProgress, 2);
    let r = e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    assert_eq!(r.pushed(), 1, "{r:?}");
    assert_eq!(remote_status(&e.store, id).as_deref(), Some("in_progress"));
    mount_pull_and_ack(
        &server,
        json!([{"id": "r1", "title": "Item r1", "status": "open"}]),
    )
    .await;
    e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(status_of(&e.store, id), TaskStatus::Todo);
}

/// P-103 keeps the protection for local-only `next` / `someday` moves and for remote changes
/// within the todo family (Backlog ↔ To Do) under a local start that was never pushed.
#[tokio::test]
async fn p103_local_only_moves_and_same_family_changes_stay_protected() {
    let server = MockServer::start().await;
    mount_pull_and_ack(
        &server,
        json!([
            {"id": "r1", "title": "Item r1", "status": "in_progress", "scope": "acme/web"},
            {"id": "r2", "title": "Item r2", "status": "open", "scope": "acme/web"},
            {"id": "r3", "title": "Item r3", "status": "waiting", "scope": "acme/web"}
        ]),
    )
    .await;
    let mut e = env(&server.uri(), false, true);
    e.engine.sync(&mut e.store, &flush(), t(10)).await.unwrap();
    let (r1, r2, r3) = (
        linked_id(&e.store, "r1"),
        linked_id(&e.store, "r2"),
        linked_id(&e.store, "r3"),
    );
    set_status(&mut e.store, r1, TaskStatus::Next, 11);
    set_status(&mut e.store, r2, TaskStatus::InProgress, 11);
    set_status(&mut e.store, r3, TaskStatus::Someday, 11);
    mount_pull_and_ack(
        &server,
        json!([
            {"id": "r1", "title": "Item r1", "status": "open", "scope": "acme/web"},
            {"id": "r2", "title": "Item r2", "status": "backlog", "scope": "acme/web"},
            {"id": "r3", "title": "Item r3", "status": "open", "scope": "acme/web"}
        ]),
    )
    .await;
    e.engine.sync(&mut e.store, &flush(), t(20)).await.unwrap();
    assert_eq!(status_of(&e.store, r1), TaskStatus::Next);
    assert_eq!(status_of(&e.store, r2), TaskStatus::InProgress);
    assert_eq!(status_of(&e.store, r3), TaskStatus::Someday);
}

/// P-54: a 409/412 conflict is one problem: the conflicted op is listed and counted once (as
/// the conflict), not again as a failed op, so the pill reads `1 sync error`.
#[tokio::test]
async fn p54_conflict_is_counted_once_in_health_and_pill() {
    let script = Script::new(vec![ResponseTemplate::new(412)]);
    let server = push_server(&script).await;
    let mut e = env(&server.uri(), true, true);
    let id = linked_task(&mut e.store, "r1", 0);
    set_status(&mut e.store, id, TaskStatus::Done, 1);
    e.engine.drain(&mut e.store, true, t(10)).await.unwrap();
    let health = SyncRepo::health(e.store.connection()).unwrap();
    assert_eq!(health.conflicts.len(), 1);
    assert_eq!(health.failed, 0, "{health:?}");
    assert!(health.ops.is_empty(), "{:?}", health.ops);
    assert_eq!(
        crate::status::pill_state(&health, t(11), false),
        crate::status::PillState::Errors(1)
    );
    // Keep Local re-queues it: the op is open again and listed.
    let c = health.conflicts[0].id.clone();
    SyncRepo::resolve_conflict(e.store.connection(), &c, Resolution::KeepLocal, t(12)).unwrap();
    let health = SyncRepo::health(e.store.connection()).unwrap();
    assert_eq!((health.pending, health.ops.len()), (1, 1));
}

/// P-65: the production drain clock counts time the machine slept (the wall-clock delta) when
/// the monotonic clock did not advance, and ignores a backward wall-clock step.
#[test]
fn p65_system_drain_clock_counts_sleep_and_ignores_backward_steps() {
    use crate::engine::SystemDrainClock;
    use std::time::{Duration, SystemTime};
    let clock = SystemDrainClock::started_before(Duration::from_secs(2));
    // Slept 400 s: the wall clock moved 402 s while the monotonic clock moved ~2 s.
    let woke = SystemTime::now() + Duration::from_secs(400);
    assert!(clock.elapsed_at(woke) >= Duration::from_secs(401));
    // Wall clock stepped back an hour: the monotonic time is used.
    let back = SystemTime::now() - Duration::from_secs(3600);
    let e = clock.elapsed_at(back);
    assert!(
        e >= Duration::from_secs(2) && e < Duration::from_secs(60),
        "{e:?}"
    );
}
