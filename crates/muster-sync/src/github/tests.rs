//! GitHub provider tests against `wiremock` and a temp SQLite store: dedupe, routing into
//! Inbox, labels / milestones, CI badges, conditional `304` pulls, the status map with GTD
//! preservation, remote close / not planned / deletion / reassignment and reassign-back,
//! read-safe push (issues close, PRs never), explicit comments, notifications,
//! mentions-as-tasks, rate limits and the `muster auth github` sign-in paths. No live network.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AccountConfig, AuditActor, Config, ProviderIntegration, RouteRuleConfig, SecretString, Task,
    TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{
    GithubRepo, NewOutboxOp, OP_COMMENT, Store, SyncRepo, TagsRepo, TaskFilter, TasksRepo,
    WorkspacesRepo,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::token::{DEFAULT_ACCOUNT, Origin, SignInError, TokenSource, sign_in};
use crate::engine::{SyncEngine, SyncOptions};
use crate::retry::FixedJitter;
use crate::secrets::{MemoryStore, SecretStore, token_key};

const TOKEN: &str = "ghp-fixture-SECRET-0000";

fn at(base: Timestamp, s: i64) -> Timestamp {
    base.checked_add(SignedDuration::from_secs(s)).unwrap()
}

#[derive(Default, Clone)]
struct Opts {
    push_status: bool,
    mark_read: bool,
    mentions: bool,
}

fn config(base: &str, o: &Opts) -> Config {
    let mut account = AccountConfig {
        base_url: Some(base.to_owned()),
        push_status: o.push_status,
        mark_notifications_read: o.mark_read,
        rules: vec![RouteRuleConfig {
            pattern: "acme/*".to_owned(),
            workspace: Some("acme".to_owned()),
            ..RouteRuleConfig::default()
        }],
        ..AccountConfig::default()
    };
    account.extra.insert(
        "pulse_repos".to_owned(),
        toml::Value::Array(vec![toml::Value::String("acme/web".to_owned())]),
    );
    if o.mentions {
        account.extra.insert(
            "include_mentions_as_tasks".to_owned(),
            toml::Value::Boolean(true),
        );
    }
    let mut integration = ProviderIntegration::default();
    integration.accounts.insert("work".to_owned(), account);
    let mut cfg = Config::default();
    cfg.integrations.insert("github".to_owned(), integration);
    cfg
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    engine: SyncEngine,
    now: Timestamp,
}

fn env(server: &MockServer, o: &Opts) -> Env {
    let now = Timestamp::now();
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    store.seed_defaults(now).unwrap();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
    store
        .batch(AuditActor::User, now, |b| WorkspacesRepo::create(b, &acme))
        .unwrap();
    let secrets: Arc<dyn SecretStore> =
        Arc::new(MemoryStore::with(&[(&token_key("github", "work"), TOKEN)]));
    let engine = SyncEngine::from_config(&config(&server.uri(), o), &secrets)
        .with_jitter(Box::new(FixedJitter(0.5)));
    engine.register_accounts(&store, now).unwrap();
    Env {
        _dir: dir,
        store,
        engine,
        now,
    }
}

fn issue(node: &str, repo: &str, number: u64) -> Value {
    json!({
        "node_id": node, "number": number, "title": format!("Issue {number}"),
        "body": "Steps to reproduce",
        "html_url": format!("https://example.invalid/{repo}/issues/{number}"),
        "state": "open", "state_reason": null, "labels": [{"name": "bug"}],
        "milestone": {"due_on": "2027-03-01T08:00:00Z"},
        "repository_url": format!("https://api.example.invalid/repos/{repo}"),
        "updated_at": "2026-12-01T10:00:00Z"
    })
}

fn pr(node: &str, repo: &str, number: u64) -> Value {
    json!({
        "node_id": node, "number": number, "title": format!("PR {number}"), "body": null,
        "html_url": format!("https://example.invalid/{repo}/pull/{number}"),
        "state": "open", "labels": [], "milestone": null,
        "repository_url": format!("https://api.example.invalid/repos/{repo}"),
        "pull_request": {"merged_at": null}, "updated_at": "2026-12-02T10:00:00Z"
    })
}

fn search(items: &[Value]) -> Value {
    json!({ "total_count": items.len(), "incomplete_results": false, "items": items })
}

async fn mount_search(server: &MockServer, q: &str, items: &[Value], etag: &str) {
    // Conditional request carrying the stored validator → 304.
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .and(query_param("q", q))
        .and(header("if-none-match", etag))
        .respond_with(ResponseTemplate::new(304))
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .and(query_param("q", q))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", etag)
                .set_body_json(search(items)),
        )
        .with_priority(5)
        .mount(server)
        .await;
}

/// Side endpoints every pull touches: notifications, CI for PRs 7 / 8, repo pulse.
async fn mount_side(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/notifications"))
        .and(header_exists("if-modified-since"))
        .respond_with(ResponseTemplate::new(304))
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/notifications"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("last-modified", "Tue, 01 Dec 2026 10:00:00 GMT")
                .set_body_json(json!([
                    {"id": "101", "unread": true, "reason": "mention", "updated_at": "2026-12-01T09:00:00Z",
                     "subject": {"title": "Ping about cache", "url": "https://api.example.invalid/repos/acme/web/issues/1", "type": "Issue"},
                     "repository": {"full_name": "acme/web"}},
                    {"id": "102", "unread": true, "reason": "review_requested", "updated_at": "2026-12-01T08:00:00Z",
                     "subject": {"title": "PR 8", "url": "https://api.example.invalid/repos/example/lib/pulls/8", "type": "PullRequest"},
                     "repository": {"full_name": "example/lib"}}
                ])),
        )
        .with_priority(5)
        .mount(server)
        .await;
    let get = |p: &'static str, body: Value| {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
    };
    get(
        "/repos/acme/web/pulls/7",
        json!({"head": {"sha": "abc123"}}),
    )
    .mount(server)
    .await;
    get(
        "/repos/acme/web/commits/abc123/check-runs",
        json!({"check_runs": [
            {"status": "completed", "conclusion": "success"},
            {"status": "completed", "conclusion": "failure"}
        ]}),
    )
    .mount(server)
    .await;
    get(
        "/repos/example/lib/pulls/8",
        json!({"head": {"sha": "def456"}}),
    )
    .mount(server)
    .await;
    get(
        "/repos/example/lib/commits/def456/check-runs",
        json!({"check_runs": [{"status": "queued", "conclusion": null}]}),
    )
    .mount(server)
    .await;
    get(
        "/repos/acme/web",
        json!({"full_name": "acme/web", "stargazers_count": 42, "open_issues_count": 9}),
    )
    .mount(server)
    .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .and(query_param("q", "repo:acme/web is:pr is:open"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"total_count": 4, "items": []})),
        )
        .mount(server)
        .await;
}

fn opts(full: bool) -> SyncOptions {
    SyncOptions {
        full,
        flush: true,
        manual: true,
        ..SyncOptions::default()
    }
}

fn tasks(store: &Store) -> Vec<Task> {
    TasksRepo::list(store.connection(), &TaskFilter::default()).unwrap()
}

fn by_remote(store: &Store, node: &str) -> Vec<Task> {
    tasks(store)
        .into_iter()
        .filter(|t| t.external_ref.as_ref().is_some_and(|e| e.id == node))
        .collect()
}

fn one(store: &Store, node: &str) -> Task {
    let v = by_remote(store, node);
    assert_eq!(v.len(), 1, "exactly one task for {node}");
    v.into_iter().next().unwrap()
}

fn set_status(store: &mut Store, node: &str, to: TaskStatus, now: Timestamp) {
    let id = one(store, node).id;
    store
        .batch(AuditActor::User, now, |b| {
            TasksRepo::transition_status(b, id, to)
        })
        .unwrap();
}

fn tag_id(store: &Store, name: &str) -> muster_core::TagId {
    TagsRepo::list(store.connection())
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .map(|t| t.id)
        .expect("tag exists")
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap_or_default()
}

fn graphql_node(kind: &str, repo: &str, number: u64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"data": {"node": {
        "__typename": kind, "number": number, "state": "OPEN",
        "repository": {"nameWithOwner": repo}
    }}}))
}

async fn mount_queries(server: &MockServer, assigned: &[Value], tag: &str) {
    mount_search(server, "is:open assignee:@me", assigned, tag).await;
    mount_search(server, "is:open is:pr author:@me", &[], "\"a\"").await;
    mount_search(server, "is:open is:pr review-requested:@me", &[], "\"r\"").await;
    mount_side(server).await;
}

#[tokio::test]
async fn pull_dedupes_routes_badges_and_caches_side_data() {
    let server = MockServer::start().await;
    // PR 7 is both authored and assigned: one task.
    mount_search(
        &server,
        "is:open assignee:@me",
        &[issue("I_1", "acme/web", 1), pr("PR_7", "acme/web", 7)],
        "\"e-assigned\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"e-authored\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"e-review\"",
    )
    .await;
    mount_side(&server).await;
    let mut e = env(&server, &Opts::default());

    let r = e
        .engine
        .sync(&mut e.store, &opts(false), e.now)
        .await
        .unwrap();
    let a = &r.accounts[0];
    assert_eq!(a.state, "ok", "{a:?}");
    assert!(a.full, "first sync is a full reconcile");
    assert_eq!((a.pulled, a.applied.created), (Some(3), 3));
    assert_eq!(tasks(&e.store).len(), 3, "deduplicated by node id");

    let i1 = one(&e.store, "I_1");
    assert_eq!(i1.status, TaskStatus::Inbox, "auto_accept = false → Inbox");
    let acme = WorkspacesRepo::get_by_slug(e.store.connection(), "acme")
        .unwrap()
        .unwrap();
    assert_eq!(i1.workspace_id, acme.id, "acme/* rule routes to @acme");
    assert!(i1.tags.contains(&tag_id(&e.store, "bug")), "labels → tags");
    assert_eq!(
        i1.due_at,
        Some("2027-03-01T08:00:00Z".parse().unwrap()),
        "milestone due → due_at"
    );
    let ext = i1.external_ref.unwrap();
    assert_eq!(
        (ext.provider.as_str(), ext.remote_status.as_deref()),
        ("github", Some("open"))
    );
    let p8 = one(&e.store, "PR_8");
    let personal = WorkspacesRepo::get_by_slug(e.store.connection(), "personal")
        .unwrap()
        .unwrap();
    assert_eq!(
        p8.workspace_id, personal.id,
        "unmatched repo → default workspace"
    );

    let badges = GithubRepo::badges(e.store.connection()).unwrap();
    assert_eq!(badges["PR_7"], "PR ✗ acme/web#7");
    assert_eq!(badges["PR_8"], "PR ● example/lib#8");
    assert_eq!(badges["I_1"], "issue acme/web#1");
    let items = GithubRepo::items(e.store.connection()).unwrap();
    let p7 = items.iter().find(|i| i.node_id == "PR_7").unwrap();
    assert!(p7.assigned && p7.authored && !p7.review_requested);
    let cache = GithubRepo::cache(
        e.store.connection(),
        jiff::civil::Date::constant(2000, 1, 1),
    )
    .unwrap();
    assert_eq!(cache.notifications.len(), 2, "notifications are cached");
    assert_eq!(cache.pulse.len(), 1);
    assert_eq!(
        (
            cache.pulse[0].stars,
            cache.pulse[0].open_issues,
            cache.pulse[0].open_prs
        ),
        (42, 5, 4)
    );
    assert!(
        by_remote(&e.store, "101").is_empty() && by_remote(&e.store, "102").is_empty(),
        "notifications never become tasks by default"
    );

    // Triage locally, then an incremental pull: every query answers 304 → nothing changes, and
    // the local GTD status survives.
    set_status(&mut e.store, "I_1", TaskStatus::Next, at(e.now, 60));
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 120))
        .await
        .unwrap();
    let a = &r.accounts[0];
    assert!(!a.full);
    assert_eq!(
        (a.pulled, a.applied.created, a.applied.updated),
        (Some(0), 0, 0)
    );
    assert_eq!(one(&e.store, "I_1").status, TaskStatus::Next);
    let reqs = requests(&server).await;
    let conditional = reqs
        .iter()
        .filter(|r| r.url.path() == "/search/issues" && r.headers.contains_key("if-none-match"))
        .count();
    assert_eq!(conditional, 3, "incremental pulls send the stored ETags");
    assert!(
        reqs.iter().any(
            |r| r.url.path() == "/notifications" && r.headers.contains_key("if-modified-since")
        ),
        "notifications use If-Modified-Since"
    );
    assert!(
        reqs.iter().all(|r| r
            .headers
            .get("authorization")
            .is_some_and(|v| v.to_str().unwrap() == format!("Bearer {TOKEN}"))),
        "every request is authenticated"
    );
    // CI is refreshed even when the queries were unchanged.
    let ci_calls = reqs
        .iter()
        .filter(|r| r.url.path() == "/repos/acme/web/pulls/7")
        .count();
    assert_eq!(ci_calls, 2);

    // A full reconcile with the item still open never yanks it back into Inbox.
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), at(e.now, 180))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].applied.created, 0);
    assert_eq!(one(&e.store, "I_1").status, TaskStatus::Next);
    // Secrets never reach SQLite.
    let cursors: String = e
        .store
        .connection()
        .query_row(
            "SELECT IFNULL(group_concat(IFNULL(cursor, ''), '|'), '') FROM sync_cursors",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(cursors.contains("e-assigned"), "ETags live in the cursor");
    assert!(!cursors.contains(TOKEN));
}

#[tokio::test]
async fn remote_close_not_planned_deleted_reassigned_and_back() {
    let server = MockServer::start().await;
    let all = [
        issue("I_1", "acme/web", 1),
        issue("I_2", "acme/web", 2),
        issue("I_3", "acme/web", 3),
        issue("I_4", "acme/web", 4),
    ];
    mount_queries(&server, &all, "\"v1\"").await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    for (i, node) in ["I_1", "I_2", "I_3", "I_4"].iter().enumerate() {
        set_status(
            &mut e.store,
            node,
            TaskStatus::Todo,
            at(e.now, 10 + i as i64),
        );
    }

    // Nothing is assigned any more; GraphQL reports what happened to each linked item.
    server.reset().await;
    mount_queries(&server, &[], "\"v2\"").await;
    let node = |id: &str, state: &str, reason: Value, assignee: &str| {
        json!({"__typename": "Issue", "id": id, "number": 1, "title": format!("Issue {id}"),
               "state": state, "stateReason": reason, "repository": {"nameWithOwner": "acme/web"},
               "labels": {"nodes": []}, "assignees": {"nodes": [{"login": assignee}]}})
    };
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"viewer": {"login": "me"}, "nodes": [
                node("I_1", "CLOSED", json!("COMPLETED"), "me"),
                node("I_2", "CLOSED", json!("NOT_PLANNED"), "me"),
                node("I_3", "OPEN", Value::Null, "someone-else"),
                null
            ]},
            "errors": [{"type": "NOT_FOUND", "message": "Could not resolve to a node"}]
        })))
        .mount(&server)
        .await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
    assert_eq!(
        one(&e.store, "I_1").status,
        TaskStatus::Done,
        "completed → done"
    );
    let i2 = one(&e.store, "I_2");
    assert_eq!(i2.status, TaskStatus::Cancelled, "not_planned → cancelled");
    assert!(i2.description.contains("Cancelled remotely on github"));
    let i3 = one(&e.store, "I_3");
    assert_eq!(i3.status, TaskStatus::Cancelled);
    assert!(i3.description.contains("Reassigned remotely"));
    let i4 = one(&e.store, "I_4");
    assert_eq!(i4.status, TaskStatus::Cancelled);
    assert!(i4.description.contains("Removed remotely on github"));
    assert!(
        SyncRepo::pending_for_account(e.store.connection(), "github", Some("work"))
            .unwrap()
            .is_empty(),
        "sync-made changes never queue pushes"
    );

    // Reassigned back: the same task reopens, no duplicate.
    server.reset().await;
    mount_queries(&server, &[issue("I_3", "acme/web", 3)], "\"v3\"").await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 120))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].applied.created, 0);
    let i3 = one(&e.store, "I_3");
    assert_eq!(i3.status, TaskStatus::Todo, "reopened by external_ref id");
    assert!(i3.external_ref.unwrap().assigned_to_me);
}

#[tokio::test]
async fn reassigned_away_while_waiting_stays_waiting_and_never_imports() {
    let server = MockServer::start().await;
    mount_queries(&server, &[issue("I_5", "acme/web", 5)], "\"v1\"").await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    set_status(&mut e.store, "I_5", TaskStatus::Todo, at(e.now, 1));
    set_status(&mut e.store, "I_5", TaskStatus::Waiting, at(e.now, 2));

    server.reset().await;
    mount_queries(&server, &[], "\"v2\"").await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
            "viewer": {"login": "me"},
            "nodes": [{"__typename": "Issue", "id": "I_5", "number": 5, "title": "Issue 5",
                       "state": "OPEN", "repository": {"nameWithOwner": "acme/web"},
                       "assignees": {"nodes": []}}]
        }})))
        .mount(&server)
        .await;
    e.engine
        .sync(&mut e.store, &opts(true), at(e.now, 60))
        .await
        .unwrap();
    let t = one(&e.store, "I_5");
    assert_eq!(t.status, TaskStatus::Waiting);
    assert_eq!(t.waiting_on.as_deref(), Some("Reassigned remotely"));
    assert_eq!(tasks(&e.store).len(), 1);

    // Assigned back: still waiting (a local GTD state), the sync note is cleared.
    server.reset().await;
    mount_queries(&server, &[issue("I_5", "acme/web", 5)], "\"v3\"").await;
    e.engine
        .sync(&mut e.store, &opts(false), at(e.now, 90))
        .await
        .unwrap();
    let t = one(&e.store, "I_5");
    assert_eq!((t.status, t.waiting_on), (TaskStatus::Waiting, None));
}

async fn push_env(o: &Opts) -> (MockServer, Env) {
    let server = MockServer::start().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[issue("I_1", "acme/web", 1)],
        "\"v\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"r\"",
    )
    .await;
    mount_side(&server).await;
    for (node, kind, repo, n) in [
        ("I_1", "Issue", "acme/web", 1),
        ("PR_7", "PullRequest", "acme/web", 7),
        ("PR_8", "PullRequest", "example/lib", 8),
    ] {
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains(node))
            .respond_with(graphql_node(kind, repo, n))
            .mount(&server)
            .await;
    }
    for p in ["/repos/acme/web/issues/1", "/notifications/threads/101"] {
        Mock::given(method("PATCH"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/repos/acme/web/issues/7/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
        .mount(&server)
        .await;
    let mut e = env(&server, o);
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    for (i, node) in ["I_1", "PR_7", "PR_8"].iter().enumerate() {
        set_status(
            &mut e.store,
            node,
            TaskStatus::Todo,
            at(e.now, 1 + i as i64),
        );
    }
    (server, e)
}

fn writes(reqs: &[Request]) -> Vec<(String, String, Value)> {
    reqs.iter()
        .filter(|r| r.method.as_str() != "GET" && r.url.path() != "/graphql")
        .map(|r| {
            (
                r.method.to_string(),
                r.url.path().to_owned(),
                serde_json::from_slice(&r.body).unwrap_or(Value::Null),
            )
        })
        .collect()
}

#[tokio::test]
async fn push_status_is_off_by_default() {
    let (server, mut e) = push_env(&Opts::default()).await;
    for node in ["I_1", "PR_7"] {
        set_status(&mut e.store, node, TaskStatus::Done, at(e.now, 30));
    }
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), "github", Some("work")).unwrap();
    assert!(pending.is_empty(), "read-safe default queues nothing");
    e.engine
        .sync(&mut e.store, &opts(false), at(e.now, 40))
        .await
        .unwrap();
    assert!(
        writes(&requests(&server).await).is_empty(),
        "no remote writes"
    );
}

#[tokio::test]
async fn push_status_closes_and_reopens_issues_but_never_prs() {
    let o = Opts {
        push_status: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    // Triage (inbox → todo) is not a remote transition: nothing is written.
    e.engine
        .drain(&mut e.store, true, at(e.now, 20))
        .await
        .unwrap();
    assert!(writes(&requests(&server).await).is_empty());

    for node in ["I_1", "PR_7", "PR_8"] {
        set_status(&mut e.store, node, TaskStatus::Done, at(e.now, 30));
    }
    let r = e
        .engine
        .drain(&mut e.store, true, at(e.now, 40))
        .await
        .unwrap();
    assert_eq!((r.pushed(), r.failed()), (3, 0), "{r:?}");
    let w = writes(&requests(&server).await);
    assert_eq!(
        w,
        vec![(
            "PATCH".to_owned(),
            "/repos/acme/web/issues/1".to_owned(),
            json!({"state": "closed", "state_reason": "completed"})
        )],
        "only the issue is closed; PRs are never closed or merged"
    );

    // Reopen from done reopens the issue; reopening a PR task writes nothing.
    for node in ["I_1", "PR_7"] {
        set_status(&mut e.store, node, TaskStatus::Todo, at(e.now, 50));
    }
    e.engine
        .drain(&mut e.store, true, at(e.now, 60))
        .await
        .unwrap();
    let w = writes(&requests(&server).await);
    assert_eq!(w.len(), 2, "{w:?}");
    assert_eq!(w[1].1, "/repos/acme/web/issues/1");
    assert_eq!(w[1].2, json!({"state": "open"}));

    // Cancelled → closed as not planned.
    set_status(&mut e.store, "I_1", TaskStatus::Cancelled, at(e.now, 70));
    e.engine
        .drain(&mut e.store, true, at(e.now, 80))
        .await
        .unwrap();
    let w = writes(&requests(&server).await);
    assert_eq!(
        w[2].2,
        json!({"state": "closed", "state_reason": "not_planned"})
    );
    assert!(
        w.iter().all(|(_, p, _)| !p.contains("/pulls/")
            && !p.ends_with("/issues/7")
            && !p.ends_with("/issues/8")
            && !p.starts_with("/notifications")),
        "no PR endpoint written and notifications untouched by default: {w:?}"
    );
}

/// A remote close seen while a local open-state status push is pending must not be lost. The
/// pull defers it (`remote_status` and the cursor are kept), the push for the open-state move
/// writes nothing, and the next incremental pull re-delivers the close, which then wins.
#[tokio::test]
async fn remote_close_seen_behind_a_pending_start_is_applied_after_the_push() {
    let o = Opts {
        push_status: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    e.engine
        .drain(&mut e.store, true, at(e.now, 20))
        .await
        .unwrap();
    // `muster start`: a local open-state move queues a status op.
    set_status(&mut e.store, "I_1", TaskStatus::InProgress, at(e.now, 30));
    assert_eq!(
        SyncRepo::pending_for_account(e.store.connection(), "github", Some("work"))
            .unwrap()
            .len(),
        1
    );

    // Meanwhile the issue is closed remotely: it drops out of the assigned search.
    server.reset().await;
    mount_search(&server, "is:open assignee:@me", &[], "\"v2\"").await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"r\"",
    )
    .await;
    mount_side(&server).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"viewer": {"login": "me"}, "nodes": [
                {"__typename": "Issue", "id": "I_1", "number": 1, "title": "Issue 1",
                 "state": "CLOSED", "stateReason": "COMPLETED",
                 "repository": {"nameWithOwner": "acme/web"},
                 "labels": {"nodes": []}, "assignees": {"nodes": [{"login": "me"}]}}
            ]}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("node(id"))
        .respond_with(graphql_node("Issue", "acme/web", 1))
        .mount(&server)
        .await;

    // Pull (deferred behind the pending push), then drain (open → open writes nothing).
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!((r.pushed(), r.failed()), (1, 0), "{r:?}");
    assert!(
        writes(&requests(&server).await).is_empty(),
        "no remote write"
    );
    let t = one(&e.store, "I_1");
    assert_eq!(t.status, TaskStatus::InProgress, "local wins while pending");
    assert_eq!(
        t.external_ref.as_ref().unwrap().remote_status.as_deref(),
        Some("open"),
        "the remote close is not recorded as seen while it is held back"
    );

    // Next incremental pull: the kept cursor re-delivers the close, which now wins.
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 120))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
    let t = one(&e.store, "I_1");
    assert_eq!(t.status, TaskStatus::Done, "remote close applied: {t:?}");
    let remote_status = t.external_ref.unwrap().remote_status.unwrap_or_default();
    assert!(remote_status.starts_with("closed"), "{remote_status}");
    assert!(
        SyncRepo::pending_for_account(e.store.connection(), "github", Some("work"))
            .unwrap()
            .is_empty(),
        "the sync-made close queues no push"
    );
    assert!(
        writes(&requests(&server).await).is_empty(),
        "still no remote write"
    );
}

/// Mount the three work queries (assigned = `assigned`, authored PR 7, review PR 8) plus side data.
/// Fresh ETags (`n`) so every query answers `200`.
async fn mount_work(server: &MockServer, assigned: &[Value], n: u32) {
    server.reset().await;
    mount_search(
        server,
        "is:open assignee:@me",
        assigned,
        &format!("\"v{n}\""),
    )
    .await;
    mount_search(
        server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        &format!("\"a{n}\""),
    )
    .await;
    mount_search(
        server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        &format!("\"r{n}\""),
    )
    .await;
    mount_side(server).await;
}

async fn mount_closed_issue_lookup(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"viewer": {"login": "me"}, "nodes": [
                {"__typename": "Issue", "id": "I_1", "number": 1, "title": "Issue 1",
                 "state": "CLOSED", "stateReason": "COMPLETED",
                 "repository": {"nameWithOwner": "acme/web"},
                 "labels": {"nodes": []}, "assignees": {"nodes": [{"login": "me"}]}}
            ]}
        })))
        .mount(server)
        .await;
}

fn remote_status_of(store: &Store, node: &str) -> Option<String> {
    one(store, node).external_ref.unwrap().remote_status
}

/// Close in Muster, push, reopen remotely, pull: the task reopens (incremental and full).
#[tokio::test]
async fn issue_closed_from_muster_then_reopened_remotely_reopens_the_task() {
    let o = Opts {
        push_status: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    e.engine
        .drain(&mut e.store, true, at(e.now, 20))
        .await
        .unwrap();
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 30));
    let r = e
        .engine
        .drain(&mut e.store, true, at(e.now, 40))
        .await
        .unwrap();
    assert_eq!((r.pushed(), r.failed()), (1, 0), "{r:?}");
    assert_eq!(
        writes(&requests(&server).await),
        vec![(
            "PATCH".to_owned(),
            "/repos/acme/web/issues/1".to_owned(),
            json!({"state": "closed", "state_reason": "completed"})
        )]
    );
    assert_eq!(
        remote_status_of(&e.store, "I_1").as_deref(),
        Some("closed:completed"),
        "the pushed close is recorded on ack"
    );
    // PR status acks record nothing (PRs are never written).
    set_status(&mut e.store, "PR_7", TaskStatus::Done, at(e.now, 45));
    e.engine
        .drain(&mut e.store, true, at(e.now, 50))
        .await
        .unwrap();
    assert_eq!(remote_status_of(&e.store, "PR_7").as_deref(), Some("open"));

    // Reopened remotely: back in the assigned search.
    mount_work(&server, &[issue("I_1", "acme/web", 1)], 2).await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
    let t = one(&e.store, "I_1");
    assert_eq!(t.status, TaskStatus::Todo, "remote reopen wins: {t:?}");
    assert_eq!(remote_status_of(&e.store, "I_1").as_deref(), Some("open"));
    assert_eq!(
        one(&e.store, "PR_7").status,
        TaskStatus::Done,
        "an open PR marked done stays done"
    );
    for s in [120, 180] {
        e.engine
            .sync(&mut e.store, &opts(true), at(e.now, s))
            .await
            .unwrap();
        assert_eq!(one(&e.store, "I_1").status, TaskStatus::Todo, "full {s}");
    }
    assert!(
        writes(&requests(&server).await).is_empty(),
        "the sync-made reopen pushes nothing"
    );
}

/// Full pulls: a done task whose recorded remote state is still `open` (closed in Muster
/// without a recorded push, e.g. `push_status = false` or a pre-fix database) is looked up on
/// full pulls, so its real state is recorded and a later remote reopen is detected.
#[tokio::test]
async fn full_pull_rechecks_done_tasks_last_seen_open() {
    let (server, mut e) = push_env(&Opts::default()).await;
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 30));
    // Closed remotely: gone from the assigned search.
    mount_work(&server, &[], 2).await;
    mount_closed_issue_lookup(&server).await;
    e.engine
        .sync(&mut e.store, &opts(false), at(e.now, 60))
        .await
        .unwrap();
    let lookups = |reqs: &[Request]| {
        reqs.iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains("nodes(ids"))
            .count()
    };
    assert_eq!(
        lookups(&requests(&server).await),
        0,
        "incremental pulls never look up closed tasks"
    );
    assert_eq!(remote_status_of(&e.store, "I_1").as_deref(), Some("open"));

    e.engine
        .sync(&mut e.store, &opts(true), at(e.now, 120))
        .await
        .unwrap();
    assert_eq!(lookups(&requests(&server).await), 1);
    let t = one(&e.store, "I_1");
    assert_eq!(t.status, TaskStatus::Done);
    assert_eq!(
        t.external_ref.unwrap().remote_status.as_deref(),
        Some("closed:completed"),
        "full pull records the real remote state"
    );
    // Once recorded, the next full pull does not look it up again.
    e.engine
        .sync(&mut e.store, &opts(true), at(e.now, 150))
        .await
        .unwrap();
    assert_eq!(lookups(&requests(&server).await), 1, "looked up once");

    // Reopened remotely.
    mount_work(&server, &[issue("I_1", "acme/web", 1)], 3).await;
    e.engine
        .sync(&mut e.store, &opts(false), at(e.now, 180))
        .await
        .unwrap();
    assert_eq!(one(&e.store, "I_1").status, TaskStatus::Todo);
    assert!(writes(&requests(&server).await).is_empty(), "read-safe");
}

#[tokio::test]
async fn mark_notifications_read_is_opt_in() {
    let o = Opts {
        push_status: true,
        mark_read: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 30));
    e.engine
        .drain(&mut e.store, true, at(e.now, 40))
        .await
        .unwrap();
    let w = writes(&requests(&server).await);
    assert!(
        w.iter()
            .any(|(m, p, _)| m == "PATCH" && p == "/notifications/threads/101"),
        "{w:?}"
    );
    assert!(!w.iter().any(|(_, p, _)| p == "/notifications/threads/102"));
}

#[tokio::test]
async fn comments_push_only_on_explicit_action() {
    let o = Opts {
        push_status: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    // A status change on a PR never posts anything.
    set_status(&mut e.store, "PR_7", TaskStatus::Next, at(e.now, 20));
    e.engine
        .drain(&mut e.store, true, at(e.now, 25))
        .await
        .unwrap();
    assert!(writes(&requests(&server).await).is_empty());

    let task = one(&e.store, "PR_7");
    SyncRepo::enqueue(
        e.store.connection(),
        &NewOutboxOp {
            provider: "github".into(),
            account_id: Some("work".into()),
            entity_type: "task".into(),
            entity_id: task.id.to_string(),
            operation: OP_COMMENT.into(),
            payload: json!({"remote_id": "PR_7", "body": "Looks good, merging after CI."}),
        },
        at(e.now, 30),
    )
    .unwrap();
    let r = e
        .engine
        .drain(&mut e.store, true, at(e.now, 40))
        .await
        .unwrap();
    assert_eq!(r.pushed(), 1);
    assert_eq!(
        writes(&requests(&server).await),
        vec![(
            "POST".to_owned(),
            "/repos/acme/web/issues/7/comments".to_owned(),
            json!({"body": "Looks good, merging after CI."})
        )]
    );
}

#[tokio::test]
async fn mentions_become_tasks_only_with_the_flag() {
    for flag in [false, true] {
        let server = MockServer::start().await;
        mount_queries(&server, &[], "\"v\"").await;
        mount_search(
            &server,
            "is:open mentions:@me",
            &[issue("I_9", "acme/docs", 9)],
            "\"m\"",
        )
        .await;
        let mut e = env(
            &server,
            &Opts {
                mentions: flag,
                ..Opts::default()
            },
        );
        e.engine
            .sync(&mut e.store, &opts(true), e.now)
            .await
            .unwrap();
        assert_eq!(
            by_remote(&e.store, "I_9").len(),
            usize::from(flag),
            "flag = {flag}"
        );
        let mention_queries = requests(&server)
            .await
            .iter()
            .filter(|r| r.url.query().is_some_and(|q| q.contains("mentions")))
            .count();
        assert_eq!(mention_queries > 0, flag);
    }
}

#[tokio::test]
async fn rate_limit_403_pauses_and_401_expires_auth_without_leaking_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "4102444800")
                .set_body_json(json!({"message": "API rate limit exceeded"})),
        )
        .mount(&server)
        .await;
    let mut e = env(&server, &Opts::default());
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "rate_limited", "{:?}", r.accounts[0]);

    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"message": format!("Bad credentials {TOKEN}")})),
        )
        .mount(&server)
        .await;
    let mut e = env(&server, &Opts::default());
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "auth_expired");
    let err = r.accounts[0].error.clone().unwrap_or_default();
    assert!(!err.contains(TOKEN) && err.contains("[REDACTED]"), "{err}");
    let acct = SyncRepo::get_account(e.store.connection(), "github", "work")
        .unwrap()
        .unwrap();
    assert!(!acct.last_error.unwrap_or_default().contains(TOKEN));
}

/// A plain `403` (permission, not a rate limit: `X-RateLimit-Remaining` is not `0`).
fn forbidden() -> ResponseTemplate {
    ResponseTemplate::new(403)
        .insert_header("x-ratelimit-remaining", "4990")
        .set_body_json(json!({"message": "Resource not accessible by personal access token"}))
}

#[tokio::test]
async fn plain_403_or_404_on_side_data_skips_it_and_still_syncs_work_items() {
    let server = MockServer::start().await;
    // Side data the token cannot read: notifications (fine-grained PAT), CI (no Checks read),
    // repo pulse (not visible). Mounted at a higher priority than `mount_side`.
    for (p, resp) in [
        ("/notifications", forbidden()),
        ("/repos/acme/web/commits/abc123/check-runs", forbidden()),
        (
            "/repos/acme/web",
            ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(resp)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    mount_search(
        &server,
        "is:open assignee:@me",
        &[issue("I_1", "acme/web", 1)],
        "\"v1\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a\"",
    )
    .await;
    mount_search(&server, "is:open is:pr review-requested:@me", &[], "\"r\"").await;
    mount_side(&server).await;
    let mut e = env(&server, &Opts::default());

    let r = e
        .engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    let a = &r.accounts[0];
    assert_eq!(
        a.state, "ok",
        "a side-data 403 must not fail the account: {a:?}"
    );
    assert_eq!(a.applied.created, 2, "work items still sync");
    one(&e.store, "I_1");
    one(&e.store, "PR_7");
    let acct = SyncRepo::get_account(e.store.connection(), "github", "work")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state.as_str(), "ok");
    assert!(acct.last_error.is_none());

    // The skips are recorded (shown by `muster sync --status`), token-free.
    let skips = GithubRepo::skips(e.store.connection()).unwrap();
    let by: std::collections::HashMap<&str, &str> = skips
        .iter()
        .map(|s| (s.source.as_str(), s.message.as_str()))
        .collect();
    assert_eq!(by.len(), 3, "{skips:?}");
    assert!(by["notifications"].contains("HTTP 403"), "{by:?}");
    assert!(by["notifications"].contains("fine-grained tokens cannot read notifications"));
    assert!(by["ci"].contains("acme/web#7: HTTP 403"), "{by:?}");
    assert!(by["pulse"].contains("acme/web: HTTP 404"), "{by:?}");
    assert!(skips.iter().all(|s| !s.message.contains(TOKEN)));

    // Once the token can read them again, the next pull clears the skips.
    server.reset().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[issue("I_1", "acme/web", 1)],
        "\"v2\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a2\"",
    )
    .await;
    mount_search(&server, "is:open is:pr review-requested:@me", &[], "\"r2\"").await;
    mount_side(&server).await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok");
    assert!(GithubRepo::skips(e.store.connection()).unwrap().is_empty());
    assert_eq!(
        GithubRepo::notifications(e.store.connection())
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn side_data_401_and_rate_limit_still_abort_the_pull() {
    for (resp, want) in [
        (
            ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
            "auth_expired",
        ),
        (
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "4102444800")
                .set_body_json(json!({"message": "API rate limit exceeded"})),
            "rate_limited",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/notifications"))
            .respond_with(resp)
            .with_priority(1)
            .mount(&server)
            .await;
        mount_queries(&server, &[issue("I_1", "acme/web", 1)], "\"v1\"").await;
        let mut e = env(&server, &Opts::default());
        let r = e
            .engine
            .sync(&mut e.store, &opts(true), e.now)
            .await
            .unwrap();
        assert_eq!(r.accounts[0].state, want, "{:?}", r.accounts[0]);
    }
}

#[tokio::test]
async fn mark_notifications_read_403_does_not_fail_the_status_push() {
    let o = Opts {
        push_status: true,
        mark_read: true,
        ..Opts::default()
    };
    let (server, mut e) = push_env(&o).await;
    // A fine-grained token: the notifications API answers a plain 403.
    Mock::given(method("GET"))
        .and(path("/notifications"))
        .respond_with(forbidden())
        .with_priority(1)
        .mount(&server)
        .await;
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 30));
    let r = e
        .engine
        .drain(&mut e.store, true, at(e.now, 40))
        .await
        .unwrap();
    let a = &r.accounts[0];
    assert!(a.pushed >= 1 && a.failed == 0, "{a:?}");
    let w = writes(&requests(&server).await);
    assert!(
        w.iter()
            .any(|(m, p, _)| m == "PATCH" && p == "/repos/acme/web/issues/1"),
        "{w:?}"
    );
    let health = SyncRepo::health(e.store.connection()).unwrap();
    assert_eq!(health.failed, 0);
    let acct = SyncRepo::get_account(e.store.connection(), "github", "work")
        .unwrap()
        .unwrap();
    assert_eq!(acct.auth_state.as_str(), "ok");
}

/// GraphQL node of an open PR for the reconcile lookup.
fn open_pr_node(id: &str, number: u64, assignee: Option<&str>, review: Option<&str>) -> Value {
    json!({"__typename": "PullRequest", "id": id, "number": number, "title": format!("PR {number}"),
           "state": "OPEN", "merged": false, "repository": {"nameWithOwner": "example/lib"},
           "author": {"login": "someone-else"}, "labels": {"nodes": []},
           "assignees": {"nodes": assignee.map_or_else(Vec::new, |l| vec![json!({"login": l})])},
           "reviewRequests": {"nodes": []},
           "viewerLatestReview": review.map(|s| json!({"state": s}))})
}

#[tokio::test]
async fn submitted_review_completes_the_review_request_instead_of_reassigning() {
    let server = MockServer::start().await;
    let review = [
        pr("PR_8", "example/lib", 8),
        pr("PR_9", "example/lib", 9),
        pr("PR_10", "example/lib", 10),
        pr("PR_11", "example/lib", 11),
    ];
    mount_search(
        &server,
        "is:open assignee:@me",
        &[issue("I_3", "acme/web", 3), pr("PR_11", "example/lib", 11)],
        "\"v1\"",
    )
    .await;
    mount_search(&server, "is:open is:pr author:@me", &[], "\"a1\"").await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &review,
        "\"r1\"",
    )
    .await;
    mount_side(&server).await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    for (i, node) in ["I_3", "PR_8", "PR_9", "PR_10", "PR_11"].iter().enumerate() {
        set_status(
            &mut e.store,
            node,
            TaskStatus::Todo,
            at(e.now, 1 + i as i64),
        );
    }

    // I reviewed PR 8 (approved) and PR 11 (also assigned to me); PR 9's request was removed
    // without a review from me; PR 10 only has my unsubmitted (pending) review; issue 3 was
    // reassigned. The review query no longer returns any of them; the PRs stay open.
    server.reset().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[pr("PR_11", "example/lib", 11)],
        "\"v2\"",
    )
    .await;
    mount_search(&server, "is:open is:pr author:@me", &[], "\"a2\"").await;
    mount_search(&server, "is:open is:pr review-requested:@me", &[], "\"r2\"").await;
    mount_side(&server).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
            "viewer": {"login": "me"},
            "nodes": [
                {"__typename": "Issue", "id": "I_3", "number": 3, "title": "Issue 3",
                 "state": "OPEN", "repository": {"nameWithOwner": "acme/web"},
                 "assignees": {"nodes": [{"login": "someone-else"}]}},
                open_pr_node("PR_8", 8, None, Some("APPROVED")),
                open_pr_node("PR_9", 9, None, None),
                open_pr_node("PR_10", 10, None, Some("PENDING")),
            ]
        }})))
        .mount(&server)
        .await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);

    let pr8 = one(&e.store, "PR_8");
    assert_eq!(
        pr8.status,
        TaskStatus::Done,
        "review submitted → completed remotely"
    );
    assert!(
        !pr8.description.contains("Reassigned remotely"),
        "{}",
        pr8.description
    );
    let ext = pr8.external_ref.unwrap();
    assert_eq!(ext.remote_status.as_deref(), Some("reviewed"));
    assert!(ext.assigned_to_me);

    for node in ["PR_9", "PR_10", "I_3"] {
        let t = one(&e.store, node);
        assert_eq!(
            t.status,
            TaskStatus::Cancelled,
            "{node}: request removed / reassigned"
        );
        assert!(t.description.contains("Reassigned remotely"), "{node}");
    }
    assert_eq!(
        one(&e.store, "PR_11").status,
        TaskStatus::Todo,
        "still assigned to me: unchanged"
    );
    assert!(
        SyncRepo::pending_for_account(e.store.connection(), "github", Some("work"))
            .unwrap()
            .is_empty(),
        "sync-made changes never queue pushes"
    );
    let cached = GithubRepo::cache(e.store.connection(), jiff::civil::date(2000, 1, 1)).unwrap();
    assert!(
        !cached.items.iter().any(|i| i.node_id == "PR_8"),
        "a reviewed PR leaves the github_inbox widget"
    );

    // Review re-requested: the same task reopens.
    server.reset().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[pr("PR_11", "example/lib", 11)],
        "\"v3\"",
    )
    .await;
    mount_search(&server, "is:open is:pr author:@me", &[], "\"a3\"").await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"r3\"",
    )
    .await;
    mount_side(&server).await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), at(e.now, 120))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].applied.created, 0);
    assert_eq!(one(&e.store, "PR_8").status, TaskStatus::Todo);
}

// ---------------------------------------------------------------- `muster auth github`

struct FakeGh(Option<&'static str>, std::sync::Mutex<Vec<String>>);

impl TokenSource for FakeGh {
    fn name(&self) -> &str {
        "gh"
    }
    fn token(&self, host: &str) -> Option<SecretString> {
        self.1.lock().unwrap().push(host.to_owned());
        self.0.map(SecretString::new)
    }
}

fn user_server(rt: &tokio::runtime::Runtime, good: &'static str) -> MockServer {
    rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .and(header("authorization", format!("Bearer {good}").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"login": "octo-fixture"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
            )
            .with_priority(10)
            .mount(&server)
            .await;
        server
    })
}

#[test]
fn sign_in_reuses_gh_for_default_account() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = user_server(&rt, "gho-from-gh");
    let gh = FakeGh(Some("gho-from-gh"), std::sync::Mutex::default());
    let secrets = MemoryStore::new();
    let mut asked = false;
    let done = sign_in(
        DEFAULT_ACCOUNT,
        Some(&server.uri()),
        Some(&gh),
        &mut || {
            asked = true;
            Ok(None)
        },
        &secrets,
    )
    .unwrap();
    assert!(!asked, "no PAT prompt when gh has a valid token");
    assert_eq!(
        (done.login.as_str(), done.origin),
        ("octo-fixture", Origin::GhCli)
    );
    assert_eq!(done.key, "github_default_token");
    assert_eq!(gh.1.lock().unwrap().as_slice(), ["127.0.0.1"]);
    assert_eq!(
        secrets
            .get("github_default_token")
            .unwrap()
            .unwrap()
            .expose(),
        "gho-from-gh"
    );
}

#[test]
fn sign_in_reads_pat_for_named_accounts_and_rejects_bad_tokens() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = user_server(&rt, "ghp-good-pat");
    let gh = FakeGh(Some("gho-from-gh"), std::sync::Mutex::default());
    let secrets = MemoryStore::new();
    let done = sign_in(
        "work",
        Some(&server.uri()),
        Some(&gh),
        &mut || Ok(Some("  ghp-good-pat\n".to_owned())),
        &secrets,
    )
    .unwrap();
    assert_eq!(done.origin, Origin::Pat);
    assert!(
        gh.1.lock().unwrap().is_empty(),
        "gh is only consulted for the default account"
    );
    assert_eq!(
        secrets.get("github_work_token").unwrap().unwrap().expose(),
        "ghp-good-pat"
    );

    // A rejected gh token falls back to a PAT; a bad PAT stores nothing.
    let secrets = MemoryStore::new();
    let err = sign_in(
        DEFAULT_ACCOUNT,
        Some(&server.uri()),
        Some(&FakeGh(Some("gho-stale"), std::sync::Mutex::default())),
        &mut || Ok(Some("ghp-wrong".to_owned())),
        &secrets,
    )
    .unwrap_err();
    assert!(matches!(err, SignInError::Rejected(_)), "{err:?}");
    assert!(!err.to_string().contains("ghp-wrong"));
    assert!(secrets.get("github_default_token").unwrap().is_none());
    let err = sign_in(
        "work",
        Some(&server.uri()),
        None,
        &mut || Ok(None),
        &secrets,
    )
    .unwrap_err();
    assert_eq!(err, SignInError::NoToken);
}

/// An incremental pull where one query changed (200) and the others did not (304) keeps the
/// reasons the 304 queries last reported. PR 7 stays `authored` (its CI badge and the
/// failing-CI count survive), and PR 8, still in the unchanged review query, is not looked up
/// over GraphQL. Only I_1, which no query returns any more, is resolved.
#[tokio::test]
async fn p80_mixed_304_and_200_pull_keeps_reasons_and_skips_known_lookups() {
    let server = MockServer::start().await;
    mount_work(
        &server,
        &[issue("I_1", "acme/web", 1), pr("PR_7", "acme/web", 7)],
        1,
    )
    .await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    let flags = |e: &Env, node: &str| {
        let items = GithubRepo::items(e.store.connection()).unwrap();
        let i = items.iter().find(|i| i.node_id == node).unwrap().clone();
        (i.assigned, i.authored, i.review_requested)
    };
    assert_eq!(flags(&e, "PR_7"), (true, true, false));
    assert_eq!(flags(&e, "PR_8"), (false, false, true));

    // I_1 is reassigned away: only the assigned query changes. Authored and review stay 304.
    server.reset().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"v2\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a1\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"r1\"",
    )
    .await;
    mount_side(&server).await;
    mount_closed_issue_lookup(&server).await;
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), at(e.now, 60))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
    let reqs = requests(&server).await;
    let searches: Vec<u16> = reqs
        .iter()
        .filter(|r| r.url.path() == "/search/issues")
        .filter(|r| !r.url.query().unwrap_or_default().contains("repo%3A"))
        .map(|r| u16::from(r.headers.get("if-none-match").is_some()))
        .collect();
    assert_eq!(searches, [1, 1, 1], "all three asked conditionally");
    let lookups: Vec<String> = reqs
        .iter()
        .filter(|r| r.url.path() == "/graphql")
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    assert!(lookups[0].contains("I_1"), "{lookups:?}");
    assert!(
        !lookups[0].contains("PR_8"),
        "PR 8 is known from the unchanged review query: {lookups:?}"
    );
    assert_eq!(flags(&e, "PR_7"), (true, true, false), "still authored");
    assert_eq!(flags(&e, "PR_8"), (false, false, true), "still requested");
    assert_eq!(
        GithubRepo::badges(e.store.connection()).unwrap()["PR_7"],
        "PR ✗ acme/web#7"
    );
}

/// A query whose first page is full (more results on later pages) stores no `ETag`, so
/// the next pull fetches every page again instead of answering `304` for page 1 while
/// later pages changed.
#[tokio::test]
async fn p80_a_multi_page_query_is_never_answered_from_a_page_one_etag() {
    let server = MockServer::start().await;
    let many: Vec<Value> = (1..=100)
        .map(|n| issue(&format!("I_{n}"), "acme/web", n))
        .collect();
    mount_work(&server, &[], 1).await;
    // The assigned query: page 1 is full (100 of 101), page 2 has the last item.
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .and(query_param("q", "is:open assignee:@me"))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"big\"")
                .set_body_json(json!({"total_count": 101, "items": many})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .and(query_param("q", "is:open assignee:@me"))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"total_count": 101, "items": [issue("I_101", "acme/web", 101)]}),
            ),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    e.engine
        .sync(&mut e.store, &opts(false), at(e.now, 60))
        .await
        .unwrap();
    let assigned_page1: Vec<bool> = requests(&server)
        .await
        .iter()
        .filter(|r| {
            r.url.path() == "/search/issues"
                && r.url.query().unwrap_or_default().contains("assignee")
                && r.url.query_pairs().any(|(k, v)| k == "page" && v == "1")
        })
        .map(|r| r.headers.get("if-none-match").is_some())
        .collect();
    assert_eq!(
        assigned_page1,
        [false, false],
        "no page-1 ETag for a multi-page result"
    );
}

/// A done linked task whose issue GitHub can no longer resolve (`nodes` returns null: deleted,
/// transferred, not visible) is marked `deleted` on the first full pull and never looked up
/// again.
#[tokio::test]
async fn p81_closed_items_github_cannot_resolve_are_looked_up_once() {
    let server = MockServer::start().await;
    mount_work(&server, &[issue("I_1", "acme/web", 1)], 1).await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 10));
    assert_eq!(remote_status_of(&e.store, "I_1").as_deref(), Some("open"));
    // Gone from the search and unresolvable.
    mount_work(&server, &[], 2).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"viewer": {"login": "me"}, "nodes": [null]},
            "errors": [{"type": "NOT_FOUND", "path": ["nodes", 0],
                        "message": "Could not resolve to a node"}]
        })))
        .mount(&server)
        .await;
    let lookups = |reqs: &[Request]| {
        reqs.iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains("nodes(ids"))
            .count()
    };
    for (i, s) in [60, 120, 180].into_iter().enumerate() {
        let r = e
            .engine
            .sync(&mut e.store, &opts(true), at(e.now, s))
            .await
            .unwrap();
        assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
        assert_eq!(lookups(&requests(&server).await), 1, "full pull {i}");
    }
    let t = one(&e.store, "I_1");
    assert_eq!(t.status, TaskStatus::Done, "the task itself is untouched");
    assert_eq!(
        t.external_ref.unwrap().remote_status.as_deref(),
        Some("deleted")
    );
}

/// Only a `NOT_FOUND` error for that node marks a closed item gone. A null node GitHub
/// withholds (`FORBIDDEN`, e.g. SAML SSO not yet authorised for the token) is looked up
/// again on the next full pull, so a later reopen is still seen.
#[tokio::test]
async fn r1_3_a_forbidden_node_is_not_marked_gone() {
    let server = MockServer::start().await;
    mount_work(&server, &[issue("I_1", "acme/web", 1)], 1).await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    set_status(&mut e.store, "I_1", TaskStatus::Done, at(e.now, 10));
    mount_work(&server, &[], 2).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("nodes(ids"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"viewer": {"login": "me"}, "nodes": [null]},
            "errors": [{"type": "FORBIDDEN", "path": ["nodes", 0],
                        "message": "Resource protected by organization SAML enforcement"}]
        })))
        .mount(&server)
        .await;
    let lookups = |reqs: &[Request]| {
        reqs.iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains("nodes(ids"))
            .count()
    };
    for (i, s) in [60, 120].into_iter().enumerate() {
        let r = e
            .engine
            .sync(&mut e.store, &opts(true), at(e.now, s))
            .await
            .unwrap();
        assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
        assert_eq!(lookups(&requests(&server).await), i + 1, "full pull {i}");
    }
    assert_eq!(remote_status_of(&e.store, "I_1").as_deref(), Some("open"));
}

/// A cursor written before ids were cached has ETags but no ids. The first incremental pull asks
/// every query without `If-None-Match` (a `304` could not say which items it covers),
/// so a mixed change keeps every reason; the next pull is conditional again.
#[tokio::test]
async fn r1_6_a_cursor_without_ids_is_asked_unconditionally_once() {
    let server = MockServer::start().await;
    mount_work(
        &server,
        &[issue("I_1", "acme/web", 1), pr("PR_7", "acme/web", 7)],
        1,
    )
    .await;
    let mut e = env(&server, &Opts::default());
    e.engine
        .sync(&mut e.store, &opts(true), e.now)
        .await
        .unwrap();
    let stripped = e
        .store
        .connection()
        .execute(
            "UPDATE sync_cursors SET cursor = json_remove(cursor, '$.ids') \
             WHERE cursor LIKE '%\"ids\"%'",
            [],
        )
        .unwrap();
    assert_eq!(stripped, 1, "the GitHub cursor, as an older build wrote it");
    let flags = |e: &Env, node: &str| {
        let items = GithubRepo::items(e.store.connection()).unwrap();
        let i = items.iter().find(|i| i.node_id == node).unwrap().clone();
        (i.assigned, i.authored, i.review_requested)
    };
    // I_1 is reassigned away; the authored and review queries are unchanged.
    server.reset().await;
    mount_search(
        &server,
        "is:open assignee:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"v2\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr author:@me",
        &[pr("PR_7", "acme/web", 7)],
        "\"a1\"",
    )
    .await;
    mount_search(
        &server,
        "is:open is:pr review-requested:@me",
        &[pr("PR_8", "example/lib", 8)],
        "\"r1\"",
    )
    .await;
    mount_side(&server).await;
    mount_closed_issue_lookup(&server).await;
    let conditional = |reqs: &[Request]| -> Vec<u16> {
        reqs.iter()
            .filter(|r| r.url.path() == "/search/issues")
            .filter(|r| !r.url.query().unwrap_or_default().contains("repo%3A"))
            .map(|r| u16::from(r.headers.get("if-none-match").is_some()))
            .collect()
    };
    for (i, (s, want)) in [(60, [0, 0, 0]), (120, [1, 1, 1])].into_iter().enumerate() {
        let before = requests(&server).await.len();
        let r = e
            .engine
            .sync(&mut e.store, &opts(false), at(e.now, s))
            .await
            .unwrap();
        assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
        let reqs = requests(&server).await;
        assert_eq!(conditional(&reqs[before..]), want, "pull {i}");
        assert_eq!(
            flags(&e, "PR_7"),
            (true, true, false),
            "pull {i}: still authored"
        );
        assert_eq!(
            flags(&e, "PR_8"),
            (false, false, true),
            "pull {i}: still requested"
        );
    }
}

/// B4 (no real GitHub account available, so a fixture stands in for `GET /notifications`):
/// what the Notifications modal reads back has the right unread count, newest-first order, one
/// row per thread id, and parsed `updated_at` timestamps (a malformed one becomes `None`).
#[test]
fn notifications_cache_counts_unread_orders_newest_first_dedups_and_parses_times() {
    let fixture = json!([
        {"id": "201", "unread": true, "reason": "mention", "updated_at": "2026-12-01T09:00:00Z",
         "subject": {"title": "Old title", "url": null, "type": "Issue"},
         "repository": {"full_name": "acme/web"}},
        {"id": "202", "unread": true, "reason": "review_requested", "updated_at": "2026-12-01T11:00:00Z",
         "subject": {"title": "Newest", "url": null, "type": "PullRequest"},
         "repository": {"full_name": "acme/web"}},
        {"id": "201", "unread": true, "reason": "mention", "updated_at": "2026-12-01T10:00:00Z",
         "subject": {"title": "Updated title", "url": null, "type": "Issue"},
         "repository": {"full_name": "acme/web"}},
        {"id": "203", "unread": false, "reason": "subscribed", "updated_at": "2026-12-01T12:00:00Z",
         "subject": {"title": "Already read", "url": null, "type": "Issue"},
         "repository": {"full_name": "example/lib"}},
        {"id": "204", "unread": true, "reason": "assign", "updated_at": "yesterday",
         "subject": {"title": "Bad timestamp", "url": null, "type": "Issue"},
         "repository": {"full_name": "example/lib"}}
    ]);
    let threads: Vec<super::model::Thread> = serde_json::from_value(fixture).unwrap();
    let rows: Vec<_> = threads.iter().map(|t| t.cache_row("gh")).collect();

    let store = Store::open_in_memory().unwrap();
    let synced: Timestamp = "2026-12-01T08:00:00Z".parse().unwrap();
    GithubRepo::persist(
        store.connection(),
        &muster_store::GithubCacheUpdate {
            account_id: "gh".to_owned(),
            notifications: Some(rows),
            ..Default::default()
        },
        synced,
    )
    .unwrap();

    let list = GithubRepo::notifications(store.connection()).unwrap();
    let ids: Vec<&str> = list.iter().map(|n| n.thread_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["202", "201", "204"],
        "unread only, one row per id, newest first (no timestamp sorts by sync time)"
    );
    assert_eq!(list[1].title, "Updated title", "the later duplicate wins");
    assert_eq!(
        list[0].updated_at,
        Some("2026-12-01T11:00:00Z".parse().unwrap())
    );
    assert_eq!(list[2].updated_at, None, "malformed timestamp is dropped");
}
