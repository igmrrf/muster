//! Linear provider tests (ticket 19 V1) against a fake GraphQL server on `wiremock` and a real
//! (temp) SQLite store: the raw `Authorization: <KEY>` header, full and `updatedAt` delta pulls
//! with `includeArchived`, UUID keying across a team move, the full reconcile (removed,
//! reassigned, closed), the state-type map with `status_map` overrides and GTD preservation,
//! `push_status` off by default then `issueUpdate(stateId)`, explicit `commentCreate`, rate
//! limits and two accounts. No live network.

use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use muster_core::{
    AccountConfig, AuditActor, Config, Priority, ProviderIntegration, RouteRuleConfig,
    SecretString, TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{
    LinearRepo, NewOutboxOp, OP_COMMENT, OutboxStatus, Store, SyncRepo, TaskFilter, TasksRepo,
    WorkspacesRepo,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::engine::{SyncEngine, SyncOptions};
use crate::retry::FixedJitter;
use crate::secrets::{MemoryStore, SecretStore, token_key};

const KEY: &str = "lin_api_TESTKEY-SECRET-0001";
const KEY_B: &str = "lin_api_TESTKEY-SECRET-0002";

fn t(s: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + s).unwrap()
}

fn iso(s: i64) -> String {
    t(s).to_string()
}

/// One remote issue of the fake workspace.
#[derive(Clone)]
struct Issue {
    id: String,
    identifier: String,
    title: String,
    team: (&'static str, &'static str),
    state: String,
    priority: u8,
    due: Option<&'static str>,
    labels: Vec<&'static str>,
    mine: bool,
    archived: bool,
    trashed: bool,
    updated: i64,
    cycle: bool,
}

fn issue(id: &str, identifier: &str, state: &str, updated: i64) -> Issue {
    Issue {
        id: id.into(),
        identifier: identifier.into(),
        title: format!("Fix {identifier}"),
        team: ("team-eng", "ENG"),
        state: state.into(),
        priority: 2,
        due: Some("2027-01-15"),
        labels: vec!["bug"],
        mine: true,
        archived: false,
        trashed: false,
        updated,
        cycle: true,
    }
}

/// Workflow states of every team: (id, name, type, position).
fn states(team: &str) -> Vec<(String, &'static str, &'static str, f64)> {
    [
        ("Triage", "triage", 0.0),
        ("Backlog", "backlog", 1.0),
        ("Todo", "unstarted", 2.0),
        ("In Progress", "started", 3.0),
        ("In Review", "started", 4.0),
        ("Done", "completed", 5.0),
        ("Canceled", "canceled", 6.0),
    ]
    .into_iter()
    .map(|(n, ty, p)| {
        (
            format!("{team}-{}", n.to_lowercase().replace(' ', "-")),
            n,
            ty,
            p,
        )
    })
    .collect()
}

fn state_json(team: &str, name: &str) -> Value {
    let (id, n, ty, p) = states(team)
        .into_iter()
        .find(|s| s.1 == name)
        .unwrap_or_else(|| panic!("no state {name}"));
    json!({"id": id, "name": n, "type": ty, "position": p})
}

fn node(i: &Issue) -> Value {
    json!({
        "id": i.id,
        "identifier": i.identifier,
        "title": i.title,
        "description": "Remote description",
        "url": format!("https://linear.example/acme/issue/{}", i.identifier),
        "priority": f64::from(i.priority),
        "dueDate": i.due,
        "updatedAt": iso(i.updated),
        "archivedAt": if i.archived { Value::from(iso(i.updated)) } else { Value::Null },
        "trashed": i.trashed,
        "assignee": {"id": if i.mine { "user-me" } else { "user-other" }, "isMe": i.mine},
        "state": state_json(i.team.0, &i.state),
        "team": {"id": i.team.0, "key": i.team.1},
        "cycle": if i.cycle {
            json!({"id": "cycle-1", "number": 12.0, "name": null,
                   "startsAt": iso(-86_400), "endsAt": iso(864_000), "isActive": true})
        } else { Value::Null },
        "labels": {"nodes": i.labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>()},
    })
}

/// A recorded GraphQL request.
#[derive(Debug, Clone)]
struct Seen {
    auth: String,
    op: String,
    query: String,
    vars: Value,
}

#[derive(Default)]
struct Inner {
    issues: Vec<Issue>,
    seen: Vec<Seen>,
    /// Answer the next requests with a rate limit (`true` = HTTP 429, `false` = GraphQL on 200).
    rate_limit: Vec<bool>,
    comments: Vec<Value>,
    page: usize,
}

/// Fake Linear GraphQL endpoint (one key per fake server).
#[derive(Clone)]
struct FakeLinear {
    key: String,
    inner: Arc<Mutex<Inner>>,
}

fn op_name(query: &str) -> String {
    query
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .split('(')
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn page(nodes: &[Value], after: &Value, size: usize) -> Value {
    let start: usize = after.as_str().and_then(|a| a.parse().ok()).unwrap_or(0);
    let end = (start + size).min(nodes.len());
    let slice = nodes.get(start..end).unwrap_or_default().to_vec();
    json!({"nodes": slice, "pageInfo": {"hasNextPage": end < nodes.len(),
           "endCursor": end.to_string()}})
}

impl Respond for FakeLinear {
    #[allow(clippy::too_many_lines)]
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let query = body["query"].as_str().unwrap_or_default().to_owned();
        let vars = body["variables"].clone();
        let auth = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let op = op_name(&query);
        let mut g = self.inner.lock().unwrap();
        g.seen.push(Seen {
            auth: auth.clone(),
            op: op.clone(),
            query: query.clone(),
            vars: vars.clone(),
        });
        if !g.rate_limit.is_empty() {
            let http = g.rate_limit.remove(0);
            let body = json!({"errors": [{"message": "Rate limit exceeded",
                "extensions": {"code": "RATELIMITED"}}]});
            return if http {
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "30")
                    .insert_header("x-ratelimit-requests-reset", "1800003600000")
                    .set_body_json(body)
            } else {
                ResponseTemplate::new(200).set_body_json(body)
            };
        }
        if auth != self.key {
            // Linear-style auth failure that echoes the header (the provider must scrub it).
            return ResponseTemplate::new(400).set_body_json(json!({"errors": [{
                "message": format!("Authentication required, not authenticated ({auth})"),
                "extensions": {"code": "AUTHENTICATION_ERROR"}}]}));
        }
        let size = g.page.max(1);
        let closed = |s: &str| ["completed", "canceled", "duplicate"].contains(&s);
        let state_type = |i: &Issue| {
            state_json(i.team.0, &i.state)["type"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let data = match op.as_str() {
            "MusterViewer" => json!({"viewer": {"id": "user-me", "name": "Test User"}}),
            "MusterAssigned" => {
                let nodes: Vec<Value> = g
                    .issues
                    .iter()
                    .filter(|i| i.mine && !i.archived && !i.trashed && !closed(&state_type(i)))
                    .map(node)
                    .collect();
                json!({"viewer": {"id": "user-me",
                    "assignedIssues": page(&nodes, &vars["after"], size)}})
            }
            "MusterDelta" | "MusterLinked" => {
                let since: Option<Timestamp> = vars["since"].as_str().map(|s| s.parse().unwrap());
                let ids: Option<Vec<String>> = vars["ids"]
                    .as_array()
                    .map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect());
                let nodes: Vec<Value> = g
                    .issues
                    .iter()
                    .filter(|i| since.is_none_or(|s| t(i.updated) >= s))
                    .filter(|i| match &ids {
                        Some(ids) => ids.contains(&i.id),
                        None => i.mine,
                    })
                    .map(node)
                    .collect();
                json!({"issues": page(&nodes, &vars["after"], size)})
            }
            "MusterIssueState" => {
                let id = vars["id"].as_str().unwrap();
                match g.issues.iter().find(|i| i.id == id) {
                    Some(i) => json!({"issue": {"id": i.id, "identifier": i.identifier,
                        "team": {"id": i.team.0, "key": i.team.1},
                        "state": state_json(i.team.0, &i.state)}}),
                    None => json!({"issue": null}),
                }
            }
            "MusterTeamStates" => {
                let team = vars["id"].as_str().unwrap();
                let nodes: Vec<Value> = states(team)
                    .into_iter()
                    .map(|(id, n, ty, p)| json!({"id": id, "name": n, "type": ty, "position": p}))
                    .collect();
                json!({"team": {"id": team, "states": {"nodes": nodes}}})
            }
            "MusterSetState" => {
                let id = vars["id"].as_str().unwrap().to_owned();
                let state_id = vars["stateId"].as_str().unwrap().to_owned();
                let i = g.issues.iter_mut().find(|i| i.id == id).unwrap();
                let (_, name, _, _) = states(i.team.0)
                    .into_iter()
                    .find(|s| s.0 == state_id)
                    .expect("stateId belongs to the issue's team");
                i.state = name.to_owned();
                i.updated += 1;
                let i = i.clone();
                json!({"issueUpdate": {"success": true, "issue": {"id": i.id,
                    "updatedAt": iso(i.updated), "state": state_json(i.team.0, &i.state)}}})
            }
            "MusterComment" => {
                g.comments.push(vars.clone());
                json!({"commentCreate": {"success": true,
                    "comment": {"id": vars["id"], "url": null}}})
            }
            other => panic!("unexpected operation {other}"),
        };
        ResponseTemplate::new(200).set_body_json(json!({"data": data}))
    }
}

impl FakeLinear {
    async fn start(key: &str, issues: Vec<Issue>) -> (Self, MockServer) {
        let fake = Self {
            key: key.to_owned(),
            inner: Arc::new(Mutex::new(Inner {
                issues,
                page: 2,
                ..Inner::default()
            })),
        };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(fake.clone())
            .mount(&server)
            .await;
        (fake, server)
    }

    fn seen(&self) -> Vec<Seen> {
        self.inner.lock().unwrap().seen.clone()
    }

    fn ops(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.op).collect()
    }

    fn clear(&self) {
        self.inner.lock().unwrap().seen.clear();
    }

    fn edit(&self, id: &str, f: impl FnOnce(&mut Issue)) {
        let mut g = self.inner.lock().unwrap();
        f(g.issues.iter_mut().find(|i| i.id == id).unwrap());
    }

    fn remove(&self, id: &str) {
        self.inner.lock().unwrap().issues.retain(|i| i.id != id);
    }

    fn issue_state(&self, id: &str) -> String {
        let g = self.inner.lock().unwrap();
        g.issues.iter().find(|i| i.id == id).unwrap().state.clone()
    }
}

fn account(base: &str, push_status: bool) -> AccountConfig {
    let mut acct = AccountConfig {
        base_url: Some(base.to_owned()),
        push_status,
        default_workspace: Some("personal".to_owned()),
        rules: vec![RouteRuleConfig {
            pattern: "ENG".to_owned(),
            workspace: Some("acme".to_owned()),
            ..RouteRuleConfig::default()
        }],
        ..AccountConfig::default()
    };
    let map: toml::Table = toml::from_str("[ENG]\n\"In Review\" = \"waiting\"\n").unwrap();
    acct.extra
        .insert("status_map".to_owned(), toml::Value::Table(map));
    acct
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    engine: SyncEngine,
}

fn env_with(accounts: Vec<(&str, AccountConfig, &str)>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    store.seed_defaults(t(0)).unwrap();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, t(0)).unwrap();
    store
        .batch(AuditActor::User, t(0), |b| WorkspacesRepo::create(b, &acme))
        .unwrap();
    let mut cfg = Config::default();
    let mut integration = ProviderIntegration::default();
    let secrets = MemoryStore::new();
    for (id, acct, key) in accounts {
        integration.accounts.insert(id.to_owned(), acct);
        secrets
            .set(&token_key(PROVIDER, id), &SecretString::new(key))
            .unwrap();
    }
    cfg.integrations.insert(PROVIDER.to_owned(), integration);
    let secrets: Arc<dyn SecretStore> = Arc::new(secrets);
    let engine = SyncEngine::from_config(&cfg, &secrets).with_jitter(Box::new(FixedJitter(0.5)));
    engine.register_accounts(&store, t(0)).unwrap();
    Env {
        _dir: dir,
        store,
        engine,
    }
}

fn env(base: &str, push_status: bool) -> Env {
    env_with(vec![("work", account(base, push_status), KEY)])
}

fn opts(full: bool) -> SyncOptions {
    SyncOptions {
        full,
        flush: true,
        manual: true,
        ..SyncOptions::default()
    }
}

fn tasks(store: &Store) -> Vec<muster_core::Task> {
    TasksRepo::list(store.connection(), &TaskFilter::default())
        .unwrap()
        .into_iter()
        .filter(|t| t.external_ref.is_some())
        .collect()
}

fn task_for(store: &Store, remote: &str) -> muster_core::Task {
    tasks(store)
        .into_iter()
        .find(|t| t.external_ref.as_ref().unwrap().id == remote)
        .unwrap_or_else(|| panic!("no task for {remote}"))
}

fn set_status(store: &mut Store, remote: &str, to: TaskStatus, at: i64) {
    let id = task_for(store, remote).id;
    store
        .batch(AuditActor::User, t(at), |b| {
            TasksRepo::transition_status(b, id, to)
        })
        .unwrap();
}

fn seen_op(fake: &FakeLinear, op: &str) -> Vec<Seen> {
    fake.seen().into_iter().filter(|s| s.op == op).collect()
}

#[tokio::test]
async fn full_pull_sends_raw_key_and_imports_by_uuid() {
    let mut a = issue("uuid-1", "ENG-1", "In Progress", 10);
    a.priority = 1;
    let mut b = issue("uuid-2", "OPS-2", "Todo", 11);
    b.team = ("team-ops", "OPS");
    b.cycle = false;
    b.due = None;
    let c = issue("uuid-4", "ENG-4", "Backlog", 9);
    let done = issue("uuid-3", "ENG-3", "Done", 12);
    let (fake, server) = FakeLinear::start(KEY, vec![a, b, c, done]).await;
    let mut e = env(&server.uri(), false);
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    let ar = &r.accounts[0];
    assert_eq!(ar.state, "ok", "{ar:?}");
    assert!(ar.full, "first pull is a full listing");
    assert_eq!(ar.applied.created, 3, "closed issues are not imported");
    // Exact header: the key itself, no `Bearer`.
    let seen = fake.seen();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|s| s.auth == KEY), "{seen:?}");
    // Paged (fake page size 2): the second page is requested with `after`.
    let pages = seen_op(&fake, "MusterAssigned");
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1].vars["after"], json!("2"));
    assert!(pages[0].query.contains("assignedIssues(first: 100"));

    let t1 = task_for(&e.store, "uuid-1");
    let ext = t1.external_ref.as_ref().unwrap();
    assert_eq!(ext.provider, "linear");
    assert_eq!(ext.account_id.as_deref(), Some("work"));
    assert_eq!(ext.remote_status.as_deref(), Some("In Progress"));
    assert!(ext.assigned_to_me);
    assert_eq!(
        t1.status,
        TaskStatus::Inbox,
        "auto_accept = false lands in Inbox"
    );
    assert_eq!(t1.priority, Priority::Urgent);
    let acme = WorkspacesRepo::get_by_slug(e.store.connection(), "acme")
        .unwrap()
        .unwrap();
    assert_eq!(t1.workspace_id, acme.id, "team key ENG routes to acme");
    let due = t1
        .due_at
        .unwrap()
        .to_zoned_datetime(TimeZone::system())
        .date();
    assert_eq!(due, jiff::civil::date(2027, 1, 15));
    assert!(!t1.due_has_time);
    assert_eq!(t1.tags.len(), 1, "label → tag");
    let t2 = task_for(&e.store, "uuid-2");
    assert_ne!(
        t2.workspace_id, acme.id,
        "OPS falls back to the default workspace"
    );
    assert_eq!(t2.priority, Priority::High);
    assert_eq!(t2.due_at, None);
    // Widget cache: identifier, cycle and team.
    let cache = LinearRepo::cache(e.store.connection()).unwrap();
    assert_eq!(cache.issues.len(), 3);
    let c1 = cache
        .issues
        .iter()
        .find(|i| i.issue_id == "uuid-1")
        .unwrap();
    assert_eq!(c1.identifier, "ENG-1");
    assert_eq!(c1.cycle.as_ref().unwrap().number, Some(12));
    // The stored cursor is the newest remote updatedAt seen.
    let cursor = SyncRepo::get_cursor(e.store.connection(), PROVIDER, "work").unwrap();
    assert_eq!(cursor.as_deref(), Some(iso(11).as_str()));
    // Secrets never reach SQLite.
    let dump: String = e
        .store
        .connection()
        .query_row(
            "SELECT group_concat(COALESCE(external_ref_json, '') || title, '|') FROM tasks",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!dump.contains(KEY));
}

#[tokio::test]
async fn delta_pull_uses_cursor_include_archived_and_keeps_uuid_across_team_move() {
    let a = issue("uuid-1", "ENG-1", "Todo", 10);
    let b = issue("uuid-2", "ENG-2", "Todo", 11);
    let (fake, server) = FakeLinear::start(KEY, vec![a, b]).await;
    let mut e = env(&server.uri(), false);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    // Triage both out of Inbox so remote state changes apply.
    set_status(&mut e.store, "uuid-1", TaskStatus::Todo, 101);
    set_status(&mut e.store, "uuid-2", TaskStatus::Todo, 101);
    let before = task_for(&e.store, "uuid-1");
    fake.clear();
    // ENG-1 moves to OPS and becomes OPS-9; ENG-2 is archived.
    fake.edit("uuid-1", |i| {
        i.team = ("team-ops", "OPS");
        i.identifier = "OPS-9".into();
        i.title = "Moved issue".into();
        i.updated = 50;
    });
    fake.edit("uuid-2", |i| {
        i.archived = true;
        i.updated = 51;
    });
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    let ar = &r.accounts[0];
    assert_eq!(ar.state, "ok", "{ar:?}");
    assert!(!ar.full);
    let delta = seen_op(&fake, "MusterDelta");
    assert_eq!(delta.len(), 1);
    assert_eq!(
        delta[0].vars["since"],
        json!(iso(11)),
        "cursor = max updatedAt"
    );
    assert!(delta[0].query.contains("includeArchived: true"));
    assert!(delta[0].query.contains("updatedAt: { gte: $since }"));
    assert!(delta[0].query.contains("isMe: { eq: true }"));
    // Same task, now OPS-9.
    let all = tasks(&e.store);
    assert_eq!(all.len(), 2, "no duplicate after the team move");
    let after = task_for(&e.store, "uuid-1");
    assert_eq!(after.id, before.id);
    assert_eq!(after.title, "Moved issue");
    let cached = LinearRepo::issue(e.store.connection(), "work", "uuid-1")
        .unwrap()
        .unwrap();
    assert_eq!(
        (cached.identifier.as_str(), cached.team_key.as_str()),
        ("OPS-9", "OPS")
    );
    // Archived open issue → cancelled with a note.
    let archived = task_for(&e.store, "uuid-2");
    assert_eq!(archived.status, TaskStatus::Cancelled);
    assert!(
        archived
            .description
            .contains("Cancelled remotely on linear"),
        "{}",
        archived.description
    );
    assert_eq!(
        SyncRepo::get_cursor(e.store.connection(), PROVIDER, "work")
            .unwrap()
            .as_deref(),
        Some(iso(51).as_str())
    );
    // A quiet delta keeps the cursor.
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert_eq!(
        SyncRepo::get_cursor(e.store.connection(), PROVIDER, "work")
            .unwrap()
            .as_deref(),
        Some(iso(51).as_str())
    );
}

#[tokio::test]
async fn full_reconcile_handles_removed_reassigned_and_closed() {
    let kept = issue("uuid-kept", "ENG-1", "Todo", 10);
    let moved = issue("uuid-moved", "ENG-2", "Todo", 10);
    let gone = issue("uuid-gone", "ENG-3", "Todo", 10);
    let closed = issue("uuid-closed", "ENG-4", "Todo", 10);
    let (fake, server) = FakeLinear::start(KEY, vec![kept, moved, gone, closed]).await;
    let mut e = env(&server.uri(), false);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    for id in ["uuid-kept", "uuid-moved", "uuid-gone", "uuid-closed"] {
        set_status(&mut e.store, id, TaskStatus::Todo, 101);
    }
    fake.edit("uuid-moved", |i| {
        i.mine = false;
        i.updated = 20;
    });
    fake.remove("uuid-gone");
    fake.edit("uuid-closed", |i| {
        i.state = "Done".into();
        i.updated = 21;
    });
    fake.clear();
    let r = e
        .engine
        .sync(&mut e.store, &opts(true), t(200))
        .await
        .unwrap();
    let ar = &r.accounts[0];
    assert!(ar.full);
    // The linked lookup asks for the three ids the listing did not return.
    let lookup = seen_op(&fake, "MusterLinked");
    assert_eq!(lookup.len(), 1);
    let mut ids: Vec<String> = lookup[0].vars["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    assert_eq!(ids, ["uuid-closed", "uuid-gone", "uuid-moved"]);
    assert!(lookup[0].query.contains("includeArchived: true"));

    assert_eq!(task_for(&e.store, "uuid-kept").status, TaskStatus::Todo);
    let moved = task_for(&e.store, "uuid-moved");
    assert_eq!(moved.status, TaskStatus::Cancelled);
    assert!(moved.description.contains("Reassigned remotely"));
    assert!(!moved.external_ref.as_ref().unwrap().assigned_to_me);
    let gone = task_for(&e.store, "uuid-gone");
    assert_eq!(gone.status, TaskStatus::Cancelled);
    assert!(gone.description.contains("Removed remotely on linear"));
    let closed = task_for(&e.store, "uuid-closed");
    assert_eq!(
        closed.status,
        TaskStatus::Done,
        "completed remotely, not 'removed'"
    );
    assert_eq!(ar.applied.removed, 2);
    // The cache only keeps what the full pull saw and is still open + mine.
    let cache = LinearRepo::cache(e.store.connection()).unwrap();
    let ids: Vec<&str> = cache.issues.iter().map(|i| i.issue_id.as_str()).collect();
    assert_eq!(ids, ["uuid-kept"]);
}

#[tokio::test]
async fn state_types_status_map_and_gtd_moves() {
    let i1 = issue("uuid-1", "ENG-1", "Todo", 10);
    let i2 = issue("uuid-2", "ENG-2", "In Review", 10);
    let i3 = issue("uuid-3", "ENG-3", "Backlog", 10);
    let (fake, server) = FakeLinear::start(KEY, vec![i1, i2, i3]).await;
    let mut acct = account(&server.uri(), false);
    acct.rules[0].auto_accept = true;
    let mut e = env_with(vec![("work", acct, KEY)]);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);
    assert_eq!(
        task_for(&e.store, "uuid-2").status,
        TaskStatus::Waiting,
        "status_map: ENG \"In Review\" → waiting"
    );
    assert_eq!(
        task_for(&e.store, "uuid-3").status,
        TaskStatus::Todo,
        "backlog → todo"
    );
    // Local GTD move survives a pull whose remote state did not change.
    set_status(&mut e.store, "uuid-1", TaskStatus::Next, 101);
    fake.edit("uuid-1", |i| {
        i.title = "Renamed".into();
        i.updated = 20;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    let t1 = task_for(&e.store, "uuid-1");
    assert_eq!(
        (t1.status, t1.title.as_str()),
        (TaskStatus::Next, "Renamed")
    );
    // A remote move to another `todo`-type state never demotes `next`.
    fake.edit("uuid-1", |i| {
        i.state = "Backlog".into();
        i.updated = 21;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(250))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Next);
    // Remote started → in_progress, canceled → cancelled, completed → done.
    fake.edit("uuid-1", |i| {
        i.state = "In Progress".into();
        i.updated = 30;
    });
    fake.edit("uuid-3", |i| {
        i.state = "Canceled".into();
        i.updated = 30;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::InProgress);
    assert_eq!(task_for(&e.store, "uuid-3").status, TaskStatus::Cancelled);
    fake.edit("uuid-1", |i| {
        i.state = "Done".into();
        i.updated = 40;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(400))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Done);
}

#[tokio::test]
async fn push_status_is_off_by_default_then_sends_issue_update() {
    let (fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    // Off (the default): a local status change queues nothing and nothing is sent.
    assert!(!AccountConfig::default().push_status);
    let mut e = env(&server.uri(), false);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::Done, 101);
    let pending =
        SyncRepo::pending_for_account(e.store.connection(), PROVIDER, Some("work")).unwrap();
    assert!(
        pending.is_empty(),
        "push_status = false queues no status push"
    );
    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    assert!(!fake.ops().iter().any(|o| o == "MusterSetState"));
    assert_eq!(fake.issue_state("uuid-1"), "Todo");

    // On: done → issueUpdate(stateId of the team's `Done` state).
    let (fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::Todo, 101);
    // GTD moves inside the todo family stay local (no mutation).
    set_status(&mut e.store, "uuid-1", TaskStatus::Next, 102);
    fake.clear();
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    assert!(
        !fake.ops().iter().any(|o| o == "MusterSetState"),
        "{:?}",
        fake.ops()
    );
    assert_eq!(r.accounts[0].failed, 0);
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 201);
    set_status(&mut e.store, "uuid-1", TaskStatus::Done, 202);
    fake.clear();
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].failed, 0, "{:?}", r.accounts[0]);
    let set = seen_op(&fake, "MusterSetState");
    assert_eq!(set.len(), 1, "in_progress → done coalesced into one push");
    assert_eq!(set[0].vars["id"], json!("uuid-1"));
    assert_eq!(set[0].vars["stateId"], json!("team-eng-done"));
    assert_eq!(fake.issue_state("uuid-1"), "Done");
    // States were fetched once and cached for the next push.
    assert_eq!(seen_op(&fake, "MusterTeamStates").len(), 1);
    assert_eq!(
        LinearRepo::team_states(e.store.connection(), "work", "team-eng")
            .unwrap()
            .len(),
        7
    );
    let cached = LinearRepo::issue(e.store.connection(), "work", "uuid-1")
        .unwrap()
        .unwrap();
    assert_eq!(cached.state_type, "completed");
    // Reopen locally (done → todo): the cached states resolve `Todo` (unstarted), no refetch.
    set_status(&mut e.store, "uuid-1", TaskStatus::Todo, 301);
    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(false), t(400))
        .await
        .unwrap();
    let ops = fake.ops();
    assert!(!ops.iter().any(|o| o == "MusterTeamStates"), "{ops:?}");
    assert_eq!(fake.issue_state("uuid-1"), "Todo");
    // waiting → the team's status_map state (`In Review`).
    set_status(&mut e.store, "uuid-1", TaskStatus::Waiting, 401);
    e.engine
        .sync(&mut e.store, &opts(false), t(500))
        .await
        .unwrap();
    assert_eq!(fake.issue_state("uuid-1"), "In Review");
    // The next pull sees the pushed state and keeps the local status.
    e.engine
        .sync(&mut e.store, &opts(false), t(600))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Waiting);
}

#[tokio::test]
async fn explicit_comment_pushes_comment_create_once() {
    let (fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    let mut e = env(&server.uri(), false);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    let task = task_for(&e.store, "uuid-1");
    let op = NewOutboxOp {
        provider: PROVIDER.to_owned(),
        account_id: Some("work".to_owned()),
        entity_type: "task".to_owned(),
        entity_id: task.id.to_string(),
        operation: OP_COMMENT.to_owned(),
        payload: json!({"remote_id": "uuid-1", "body": "Looks good **now**"}),
    };
    let op_id = SyncRepo::enqueue(e.store.connection(), &op, t(101)).unwrap();
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].pushed, 1, "{:?}", r.accounts[0]);
    let comments = fake.inner.lock().unwrap().comments.clone();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["issueId"], json!("uuid-1"));
    assert_eq!(comments[0]["body"], json!("Looks good **now**"));
    assert_eq!(comments[0]["id"], json!(comment_id("work", &op_id)));
    let row = SyncRepo::get_op(e.store.connection(), &op_id)
        .unwrap()
        .unwrap();
    assert_eq!(row.status, OutboxStatus::Completed);
    // Same outbox row, same comment id (idempotent retries).
    assert_ne!(comment_id("work", &op_id), comment_id("work", "other"));
    let id = comment_id("work", &op_id);
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4", "UUID v4 shape");
    // A comment is never a status push.
    assert!(!fake.ops().iter().any(|o| o == "MusterSetState"));
    // Nothing more is sent on the next run.
    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert!(!fake.ops().iter().any(|o| o == "MusterComment"));
}

#[tokio::test]
async fn rate_limits_map_to_429_with_reset() {
    let (fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    fake.inner.lock().unwrap().rate_limit = vec![true];
    let mut e = env(&server.uri(), false);
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    let ar = &r.accounts[0];
    assert_eq!(ar.state, "rate_limited", "{ar:?}");
    assert!(ar.rate_limited_until.is_some());
    assert!(tasks(&e.store).is_empty());
    let url = format!("{}/graphql", server.uri());
    let key = SecretString::new(KEY);
    // GraphQL RATELIMITED on HTTP 200 is a 429 too.
    fake.inner.lock().unwrap().rate_limit = vec![false];
    let err = verify_key(&url, &key).await.unwrap_err();
    assert!(
        matches!(err, ProviderError::Http { status: 429, .. }),
        "{err:?}"
    );
    // Retry-After and the epoch-millisecond reset header are parsed.
    fake.inner.lock().unwrap().rate_limit = vec![true];
    match verify_key(&url, &key).await {
        Err(ProviderError::Http {
            status: 429,
            retry_after,
            rate_limit_reset,
            ..
        }) => {
            assert_eq!(retry_after, Some(std::time::Duration::from_secs(30)));
            assert_eq!(
                rate_limit_reset,
                Some(Timestamp::from_second(1_800_003_600).unwrap())
            );
        }
        other => panic!("{other:?}"),
    }
    // After the window the account syncs normally.
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(10_000))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "ok", "{:?}", r.accounts[0]);
    assert_eq!(tasks(&e.store).len(), 1);
}

#[tokio::test]
async fn bad_key_is_auth_expired_and_scrubbed() {
    let (_fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    let mut e = env_with(vec![("work", account(&server.uri(), false), KEY_B)]);
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    let ar = &r.accounts[0];
    assert_eq!(ar.state, "auth_expired", "{ar:?}");
    let msg = ar.error.clone().unwrap();
    assert!(!msg.contains(KEY_B), "the echoed key is scrubbed: {msg}");
    assert!(msg.contains("[REDACTED]"), "{msg}");
    let viewer = verify_key(
        &format!("{}/graphql", server.uri()),
        &SecretString::new(KEY),
    )
    .await
    .unwrap();
    assert_eq!(viewer.id, "user-me");
}

#[tokio::test]
async fn two_accounts_use_their_own_keys() {
    let (fa, sa) = FakeLinear::start(KEY, vec![issue("uuid-a", "ENG-1", "Todo", 10)]).await;
    let mut ob = issue("uuid-b", "WEB-1", "In Progress", 10);
    ob.team = ("team-web", "WEB");
    let (fb, sb) = FakeLinear::start(KEY_B, vec![ob]).await;
    let mut e = env_with(vec![
        ("work", account(&sa.uri(), false), KEY),
        ("side", account(&sb.uri(), false), KEY_B),
    ]);
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    assert!(r.accounts.iter().all(|a| a.state == "ok"), "{r:?}");
    assert!(fa.seen().iter().all(|s| s.auth == KEY));
    assert!(fb.seen().iter().all(|s| s.auth == KEY_B));
    let a = task_for(&e.store, "uuid-a");
    let b = task_for(&e.store, "uuid-b");
    assert_eq!(a.external_ref.unwrap().account_id.as_deref(), Some("work"));
    assert_eq!(b.external_ref.unwrap().account_id.as_deref(), Some("side"));
    assert_eq!(LinearRepo::count(e.store.connection(), "side").unwrap(), 1);
    assert_eq!(LinearRepo::count(e.store.connection(), "work").unwrap(), 1);
    // Sync only one account.
    fa.clear();
    fb.clear();
    let one = SyncOptions {
        provider: Some("linear/side".to_owned()),
        ..opts(false)
    };
    e.engine.sync(&mut e.store, &one, t(200)).await.unwrap();
    assert!(fa.seen().is_empty());
    assert!(!fb.seen().is_empty());
}

#[test]
fn pick_state_prefers_mapping_then_type_rank_and_position() {
    let settings = LinearAccountSettings::from_account(&account("", false), "work", "c").unwrap();
    let team: Vec<LinearState> = states("t")
        .into_iter()
        .map(|(id, n, ty, p)| LinearState {
            id,
            name: n.into(),
            state_type: ty.into(),
            position: p,
        })
        .collect();
    let pick = |s| pick_state(&settings, "ENG", &team, s).map(|st| st.name.clone());
    assert_eq!(
        pick(TaskStatus::Todo).as_deref(),
        Some("Todo"),
        "unstarted first"
    );
    assert_eq!(pick(TaskStatus::Next).as_deref(), Some("Todo"));
    assert_eq!(pick(TaskStatus::InProgress).as_deref(), Some("In Progress"));
    assert_eq!(pick(TaskStatus::Waiting).as_deref(), Some("In Review"));
    assert_eq!(pick(TaskStatus::Done).as_deref(), Some("Done"));
    assert_eq!(pick(TaskStatus::Cancelled).as_deref(), Some("Canceled"));
    // Another team without an override: `In Review` is a plain started state, waiting has none.
    let pick_ops = |s| pick_state(&settings, "OPS", &team, s).map(|st| st.name.clone());
    assert_eq!(pick_ops(TaskStatus::Waiting), None);
    assert_eq!(
        pick_ops(TaskStatus::InProgress).as_deref(),
        Some("In Progress")
    );
    assert_eq!(priority_from_linear(0), Priority::None);
    assert_eq!(priority_from_linear(4), Priority::Low);
    assert_eq!(
        parse_reset("1800003600000"),
        Timestamp::from_second(1_800_003_600).ok()
    );
    assert_eq!(
        parse_reset("1800003600"),
        Timestamp::from_second(1_800_003_600).ok()
    );
}

#[test]
fn endpoint_override_only_in_dev_builds() {
    let acct = AccountConfig {
        base_url: Some("http://127.0.0.1:9/".into()),
        ..AccountConfig::default()
    };
    // Tests compile with the override honoured (cfg(test)); release builds always use API_URL.
    assert_eq!(api_url(Some(&acct)), "http://127.0.0.1:9/graphql");
    assert_eq!(api_url(None), API_URL);
    let p = LinearProvider::from_config("work", &acct, None).unwrap();
    assert_eq!(p.endpoint(), "http://127.0.0.1:9/graphql");
}

// ---------------------------------------------------------------- pushed state (review R1-1)

fn remote_status(store: &Store, remote: &str) -> Option<String> {
    task_for(store, remote).external_ref.unwrap().remote_status
}

fn linked_lookup_ids(fake: &FakeLinear) -> Vec<String> {
    seen_op(fake, "MusterLinked")
        .into_iter()
        .flat_map(|s| {
            s.vars["ids"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
        })
        .collect()
}

/// Close locally and push it (pull runs before the drain, so the pull of that run still sees
/// the pre-push state). Returns the server time of the push.
async fn close_and_push(e: &mut Env, fake: &FakeLinear, remote: &str, at: i64) {
    set_status(&mut e.store, remote, TaskStatus::Done, at);
    fake.clear();
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(at + 1))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].failed, 0, "{:?}", r.accounts[0]);
    assert_eq!(seen_op(fake, "MusterSetState").len(), 1, "{:?}", fake.ops());
    assert_eq!(fake.issue_state(remote), "Done");
}

/// Scenario A: close pushed, the remote goes back to the pre-push state before any pull saw
/// the close. Delta and full pulls must reopen the task.
#[tokio::test]
async fn pushed_close_then_remote_reopen_before_any_pull_reopens_the_task() {
    let (fake, server) =
        FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "In Progress", 10)]).await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 100);
    close_and_push(&mut e, &fake, "uuid-1", 101).await;
    // The ack recorded the pushed state (remote-owned `remote_status`).
    assert_eq!(remote_status(&e.store, "uuid-1").as_deref(), Some("Done"));
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Done);

    // Reopened remotely to exactly the pre-push state.
    fake.edit("uuid-1", |i| {
        i.state = "In Progress".into();
        i.updated = 50;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    let task = task_for(&e.store, "uuid-1");
    assert_eq!(task.status, TaskStatus::Todo, "delta pull reopens");
    assert_eq!(
        remote_status(&e.store, "uuid-1").as_deref(),
        Some("In Progress")
    );
    for at in [400, 500] {
        e.engine
            .sync(&mut e.store, &opts(true), t(at))
            .await
            .unwrap();
        assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);
    }
    // The reopen was a remote change: nothing was pushed back.
    assert_eq!(fake.issue_state("uuid-1"), "In Progress");
}

/// Scenario B: close pushed, then a full pull whose cursor passes the push (another issue
/// changed later) runs before any delta pull, then the remote goes back to the pre-push state.
#[tokio::test]
async fn pushed_close_then_full_pull_then_remote_reopen_reopens_the_task() {
    let (fake, server) = FakeLinear::start(
        KEY,
        vec![
            issue("uuid-1", "ENG-1", "Backlog", 10),
            issue("uuid-2", "ENG-2", "Todo", 10),
        ],
    )
    .await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 101);
    close_and_push(&mut e, &fake, "uuid-1", 102).await;
    assert_eq!(remote_status(&e.store, "uuid-1").as_deref(), Some("Done"));
    // Another issue moves on; the full pull's cursor passes the push.
    fake.edit("uuid-2", |i| {
        i.title = "Renamed".into();
        i.updated = 40;
    });
    e.engine
        .sync(&mut e.store, &opts(true), t(300))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Done);
    // Remote reopen to the pre-push state, seen by a full pull first.
    fake.edit("uuid-1", |i| {
        i.state = "Backlog".into();
        i.updated = 60;
    });
    e.engine
        .sync(&mut e.store, &opts(true), t(400))
        .await
        .unwrap();
    assert_eq!(
        task_for(&e.store, "uuid-1").status,
        TaskStatus::Todo,
        "full pull reopens"
    );
    e.engine
        .sync(&mut e.store, &opts(false), t(500))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);
    assert_eq!(fake.issue_state("uuid-1"), "Backlog");
}

/// Scenario B, delta variant: the reopen is first seen by an incremental pull.
#[tokio::test]
async fn pushed_close_then_full_pull_then_reopen_seen_by_delta_reopens_the_task() {
    let (fake, server) = FakeLinear::start(
        KEY,
        vec![
            issue("uuid-1", "ENG-1", "Backlog", 10),
            issue("uuid-2", "ENG-2", "Todo", 10),
        ],
    )
    .await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 101);
    close_and_push(&mut e, &fake, "uuid-1", 102).await;
    assert_eq!(remote_status(&e.store, "uuid-1").as_deref(), Some("Done"));
    fake.edit("uuid-2", |i| i.updated = 40);
    e.engine
        .sync(&mut e.store, &opts(true), t(300))
        .await
        .unwrap();
    fake.edit("uuid-1", |i| {
        i.state = "Backlog".into();
        i.updated = 60;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(400))
        .await
        .unwrap();
    assert_eq!(
        task_for(&e.store, "uuid-1").status,
        TaskStatus::Todo,
        "delta pull reopens"
    );
}

/// Control C: a pull between the push and the reopen sees the close; the reopen then wins.
/// Also: the no-op push path (remote already in a matching state) records the current state.
#[tokio::test]
async fn control_pull_between_push_and_reopen_and_noop_push_records_state() {
    let (fake, server) =
        FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "In Progress", 10)]).await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 100);
    close_and_push(&mut e, &fake, "uuid-1", 101).await;
    e.engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Done);
    assert_eq!(remote_status(&e.store, "uuid-1").as_deref(), Some("Done"));
    fake.edit("uuid-1", |i| {
        i.state = "In Progress".into();
        i.updated = 50;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);

    // No-op push: the remote already sits in a state mapping to the pushed status (moved there
    // after the last pull). Nothing is sent, but the current remote state is recorded.
    fake.edit("uuid-1", |i| {
        i.state = "In Review".into();
        i.updated = 60;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(400))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Waiting);
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 401);
    fake.edit("uuid-1", |i| {
        i.state = "In Progress".into();
        i.updated = 70;
    });
    fake.clear();
    // Drain only (no pull): the push finds the remote already `In Progress`.
    e.engine.drain(&mut e.store, true, t(500)).await.unwrap();
    assert!(
        seen_op(&fake, "MusterSetState").is_empty(),
        "{:?}",
        fake.ops()
    );
    assert_eq!(
        remote_status(&e.store, "uuid-1").as_deref(),
        Some("In Progress")
    );
}

/// Full pulls re-check done tasks whose recorded remote state is still open (rows written
/// before pushes recorded their state): one lookup records the real closed state, the next
/// full pull does not look it up again, and incremental pulls never do.
#[tokio::test]
async fn full_pull_rechecks_done_tasks_last_seen_open() {
    let (fake, server) = FakeLinear::start(
        KEY,
        vec![
            issue("uuid-1", "ENG-1", "Backlog", 10),
            issue("uuid-2", "ENG-2", "Todo", 10),
        ],
    )
    .await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::Todo, 100);
    close_and_push(&mut e, &fake, "uuid-1", 101).await;
    fake.edit("uuid-2", |i| i.updated = 40);
    e.engine
        .sync(&mut e.store, &opts(false), t(150))
        .await
        .unwrap();
    // Legacy row: the pre-fix build left the pre-push state recorded and a stale cache row.
    let task_id = task_for(&e.store, "uuid-1").id.to_string();
    SyncRepo::record_pushed_remote_status(e.store.connection(), &task_id, "uuid-1", "Backlog")
        .unwrap();
    e.store
        .connection()
        .execute("DELETE FROM linear_issues WHERE issue_id = 'uuid-1';", [])
        .unwrap();

    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(false), t(200))
        .await
        .unwrap();
    assert!(
        !linked_lookup_ids(&fake).contains(&"uuid-1".to_owned()),
        "incremental pulls do not re-check closed tasks"
    );
    assert_eq!(
        remote_status(&e.store, "uuid-1").as_deref(),
        Some("Backlog")
    );

    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(true), t(300))
        .await
        .unwrap();
    assert_eq!(linked_lookup_ids(&fake), vec!["uuid-1".to_owned()]);
    assert_eq!(remote_status(&e.store, "uuid-1").as_deref(), Some("Done"));
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Done);
    // The cached closed row is kept, so the next full pull needs no lookup.
    fake.clear();
    e.engine
        .sync(&mut e.store, &opts(true), t(400))
        .await
        .unwrap();
    assert!(linked_lookup_ids(&fake).is_empty(), "{:?}", fake.ops());
    let cached = LinearRepo::issue(e.store.connection(), "work", "uuid-1")
        .unwrap()
        .unwrap();
    assert_eq!(cached.state_type, "completed");
    // The widget cache still lists open issues only.
    let widget = LinearRepo::cache(e.store.connection()).unwrap();
    assert!(widget.issues.iter().all(|i| i.issue_id != "uuid-1"));

    // A remote reopen to the old state name is now a change.
    fake.edit("uuid-1", |i| {
        i.state = "Backlog".into();
        i.updated = 60;
    });
    e.engine
        .sync(&mut e.store, &opts(true), t(500))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);
}

/// Ticket 28 P-103 (decision: remote change wins): a start pushed to Linear (Todo → In
/// Progress, recorded with its mapping) then moved back to Todo remotely demotes the task; a
/// move within the todo family (Todo → Backlog) under a later local start keeps it.
#[tokio::test]
async fn p103_remote_back_to_todo_demotes_a_pushed_start() {
    let (fake, server) = FakeLinear::start(KEY, vec![issue("uuid-1", "ENG-1", "Todo", 10)]).await;
    let mut e = env(&server.uri(), true);
    e.engine
        .sync(&mut e.store, &opts(false), t(100))
        .await
        .unwrap();
    set_status(&mut e.store, "uuid-1", TaskStatus::InProgress, 100);
    let r = e
        .engine
        .sync(&mut e.store, &opts(false), t(101))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].pushed, 1, "{:?}", r.accounts[0]);
    assert_eq!(fake.issue_state("uuid-1"), "In Progress");
    assert_eq!(
        remote_status(&e.store, "uuid-1").as_deref(),
        Some("In Progress")
    );

    fake.edit("uuid-1", |i| {
        i.state = "Todo".into();
        i.updated = 200;
    });
    e.engine
        .sync(&mut e.store, &opts(false), t(300))
        .await
        .unwrap();
    assert_eq!(task_for(&e.store, "uuid-1").status, TaskStatus::Todo);
    assert_eq!(fake.issue_state("uuid-1"), "Todo", "not pushed back");
}
