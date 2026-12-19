//! Jira Cloud sync against a stateful fake Atlassian served by `wiremock` and a real (temp)
//! SQLite store (ticket 20 V1): the three auth modes side by side with `_edge/tenant_info` and
//! `accessible-resources` discovery, 3LO refresh-token rotation under concurrent refreshes,
//! `/search/jql` token pagination with the overlapping `updated` cursor and `reconcileIssues`,
//! the 6 h full reconcile, the status map with overrides, transitions, ADF comments and
//! idempotent worklogs. No live network.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use muster_core::{
    AccountConfig, AuditActor, Config, RouteRuleConfig, TaskId, TaskStatus, TimeEntrySource,
    Workspace, WorkspaceKind,
};
use muster_store::{
    AtlassianRepo, AuthState, NewOutboxOp, OP_COMMENT, OutboxStatus, Store, SyncRepo, TasksRepo,
    TimeEntriesRepo, WorklogsRepo, WorkspacesRepo,
};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::adf::validate_adf;
use super::oauth::{self, AuthEndpoints, OAuthClient, OAuthToken, client_key};
use super::{JiraProvider, PROVIDER};
use crate::engine::{AccountHandle, DrainClock, SyncEngine, SyncOptions};
use crate::google::oauth::{BrowserOpener, FetchOpener};
use crate::provider::Provider;
use crate::retry::FixedJitter;
use crate::secrets::{FileStore, MemoryStore, SecretStore, token_key};

const TOKEN_ACME: &str = "tok-SECRET-acme";
const TOKEN_BETA: &str = "tok-SECRET-beta";
const CLIENT_SECRET: &str = "cs-SECRET-app";
const ME: &str = "acct-me";

fn t(s: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + s).unwrap()
}

#[derive(Debug, Default)]
struct FrozenClock;

impl DrainClock for FrozenClock {
    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

// ------------------------------------------------------------------ fake Atlassian

#[derive(Debug, Clone)]
struct Rec {
    method: String,
    path: String,
    query: String,
    body: Value,
    auth: String,
}

#[derive(Debug, Default)]
struct State {
    /// cloud id -> issues.
    issues: BTreeMap<String, Vec<Value>>,
    /// site path prefix (`/acme`) -> cloud id (site-direct calls and tenant_info).
    prefixes: BTreeMap<String, String>,
    /// accessible-resources answer.
    resources: Vec<Value>,
    transitions: Vec<Value>,
    page_size: usize,
    worklog_status: u16,
    /// Worklogs created per issue path (`issue/1`), as Jira lists them.
    worklogs: BTreeMap<String, Vec<Value>>,
    next_id: u64,
    requests: Vec<Rec>,
    /// 3LO: the refresh token the server currently accepts.
    refresh_valid: String,
    refresh_calls: usize,
    refresh_delay_ms: u64,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<State>>);

fn json_resp(status: u16, v: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(v.to_string(), "application/json")
}

fn issue(id: &str, key: &str, summary: &str, status: (&str, &str), updated: &str) -> Value {
    json!({
        "id": id,
        "key": key,
        "fields": {
            "summary": summary,
            "status": {"name": status.0, "statusCategory": {"key": status.1}},
            "priority": {"name": "High"},
            "assignee": {"accountId": ME},
            "duedate": null,
            "labels": ["backend"],
            "project": {"key": key.split('-').next().unwrap()},
            "updated": updated,
            "description": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": format!("About {key}")}]}
            ]},
            "customfield_10020": [{"id": 7, "name": "Sprint 7", "state": "active", "endDate": "2027-01-15T00:00:00.000Z"}],
        }
    })
}

fn transition(id: &str, name: &str, to: &str, cat: &str) -> Value {
    json!({"id": id, "name": name, "to": {"name": to, "statusCategory": {"key": cat}}, "isAvailable": true})
}

/// Minimal JQL evaluation for the queries Muster sends.
fn select(issues: &[Value], jql: &str) -> Vec<Value> {
    if let Some(rest) = jql.strip_prefix("id in (") {
        let ids: Vec<&str> = rest.trim_end_matches(')').split(", ").collect();
        return issues
            .iter()
            .filter(|i| ids.contains(&i["id"].as_str().unwrap()))
            .cloned()
            .collect();
    }
    if jql.contains("openSprints()") {
        return issues.to_vec();
    }
    if let Some(pos) = jql.find("updated >= \"") {
        let raw = &jql[pos + 12..pos + 28];
        let since: Timestamp = format!("{}:00Z", raw.replace('/', "-").replace(' ', "T"))
            .parse()
            .unwrap();
        let linked: Vec<String> = jql
            .split("id in (")
            .nth(1)
            .map(|r| {
                r.split(')')
                    .next()
                    .unwrap()
                    .split(", ")
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        return issues
            .iter()
            .filter(|i| {
                let open = i["fields"]["status"]["statusCategory"]["key"] != "done";
                let mine = linked.iter().any(|l| l == i["id"].as_str().unwrap());
                let upd =
                    super::issues::parse_updated(i["fields"]["updated"].as_str().unwrap()).unwrap();
                (open || mine) && upd >= since
            })
            .cloned()
            .collect();
    }
    issues
        .iter()
        .filter(|i| i["fields"]["status"]["statusCategory"]["key"] != "done")
        .cloned()
        .collect()
}

impl Fake {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn requests(&self, needle: &str) -> Vec<Rec> {
        self.state()
            .requests
            .iter()
            .filter(|r| r.path.contains(needle))
            .cloned()
            .collect()
    }

    fn jira(
        s: &mut State,
        cloud: &str,
        method: &str,
        rest: &str,
        body: &Value,
    ) -> ResponseTemplate {
        let issues = s.issues.entry(cloud.to_owned()).or_default().clone();
        let find = |id: &str| issues.iter().position(|i| i["id"] == id || i["key"] == id);
        match (method, rest) {
            ("GET", "myself") => json_resp(
                200,
                &json!({"accountId": ME, "timeZone": "UTC", "emailAddress": "me@example.com"}),
            ),
            ("GET", "field") => json_resp(
                200,
                &json!([
                    {"id": "summary", "name": "Summary", "schema": {"type": "string"}},
                    {"id": "customfield_10020", "name": "Sprint", "schema": {"custom": "com.pyxis.greenhopper.jira:gh-sprint"}}
                ]),
            ),
            ("POST", "search/jql") => {
                let jql = body["jql"].as_str().unwrap_or_default();
                let all = select(&issues, jql);
                let size = s.page_size.max(1);
                let start: usize = body["nextPageToken"]
                    .as_str()
                    .map_or(0, |p| p.trim_start_matches("page-").parse().unwrap());
                let page: Vec<Value> = all.iter().skip(start).take(size).cloned().collect();
                let last = start + size >= all.len();
                let mut v = json!({"issues": page, "isLast": last});
                if !last {
                    v["nextPageToken"] = json!(format!("page-{}", start + size));
                }
                json_resp(200, &v)
            }
            ("GET", r) if r.starts_with("issue/") && !r[6..].contains('/') => match find(&r[6..]) {
                Some(i) => json_resp(200, &issues[i]),
                None => json_resp(404, &json!({"errorMessages": ["Issue does not exist"]})),
            },
            ("GET", r) if r.ends_with("/transitions") => {
                json_resp(200, &json!({"transitions": s.transitions}))
            }
            ("POST", r) if r.ends_with("/transitions") => {
                let id = r[6..].trim_end_matches("/transitions");
                let tid = body["transition"]["id"].as_str().unwrap_or_default();
                let Some(tr) = s.transitions.iter().find(|t| t["id"] == tid).cloned() else {
                    return json_resp(400, &json!({"errorMessages": ["bad transition"]}));
                };
                if let Some(idx) = find(id) {
                    let list = s.issues.get_mut(cloud).unwrap();
                    list[idx]["fields"]["status"] = json!({
                        "name": tr["to"]["name"], "statusCategory": tr["to"]["statusCategory"]
                    });
                }
                ResponseTemplate::new(204)
            }
            ("POST", r) if r.ends_with("/comment") => {
                s.next_id += 1;
                json_resp(201, &json!({"id": format!("c-{}", s.next_id)}))
            }
            ("POST", r) if r.ends_with("/worklog") => {
                if s.worklog_status != 201 {
                    return json_resp(
                        s.worklog_status,
                        &json!({"errorMessages": ["Time Tracking is disabled"]}),
                    );
                }
                s.next_id += 1;
                let wl = json!({
                    "id": format!("wl-{}", s.next_id),
                    "started": body["started"],
                    "timeSpentSeconds": body["timeSpentSeconds"],
                    "comment": body["comment"],
                });
                let issue = r.trim_end_matches("/worklog").to_owned();
                s.worklogs.entry(issue).or_default().push(wl.clone());
                json_resp(201, &wl)
            }
            ("GET", r) if r.ends_with("/worklog") => {
                let issue = r.trim_end_matches("/worklog");
                let list = s.worklogs.get(issue).cloned().unwrap_or_default();
                json_resp(
                    200,
                    &json!({"startAt": 0, "maxResults": 5000, "total": list.len(), "worklogs": list}),
                )
            }
            _ => json_resp(
                404,
                &json!({"errorMessages": [format!("no route {method} {rest}")]}),
            ),
        }
    }
}

impl Respond for Fake {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut s = self.0.lock().unwrap();
        let path = req.url.path().to_owned();
        let method = req.method.to_string();
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let auth = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        s.requests.push(Rec {
            method: method.clone(),
            path: path.clone(),
            query: req.url.query().unwrap_or_default().to_owned(),
            body: body.clone(),
            auth: auth.clone(),
        });
        if let Some(prefix) = path.strip_suffix("/_edge/tenant_info") {
            return match s.prefixes.get(prefix) {
                Some(c) => json_resp(200, &json!({"cloudId": c})),
                None => json_resp(404, &json!({})),
            };
        }
        if path == "/oauth/token/accessible-resources" {
            return json_resp(200, &Value::Array(s.resources.clone()));
        }
        if path == "/authorize" {
            let q: BTreeMap<String, String> = req.url.query_pairs().into_owned().collect();
            let loc = format!("{}?code=code-123&state={}", q["redirect_uri"], q["state"]);
            return ResponseTemplate::new(302).insert_header("location", loc.as_str());
        }
        if path == "/oauth/token" {
            let delay = s.refresh_delay_ms;
            let resp = match body["grant_type"].as_str() {
                Some("authorization_code") if body["code"] == "code-123" => json_resp(
                    200,
                    &json!({"access_token": "at-SECRET-0", "expires_in": 3600, "refresh_token": "rt-SECRET-1"}),
                ),
                Some("refresh_token") if body["client_secret"] == CLIENT_SECRET => {
                    if body["refresh_token"] == s.refresh_valid.as_str() {
                        s.refresh_calls += 1;
                        let n = s.refresh_calls;
                        s.refresh_valid = format!("rt-SECRET-{}", n + 1);
                        json_resp(
                            200,
                            &json!({"access_token": format!("at-SECRET-{n}"), "expires_in": 3600, "refresh_token": s.refresh_valid}),
                        )
                    } else {
                        json_resp(
                            403,
                            &json!({"error": "unauthorized_client", "error_description": "refresh_token is invalid"}),
                        )
                    }
                }
                _ => json_resp(401, &json!({"error": "access_denied"})),
            };
            return resp.set_delay(Duration::from_millis(delay));
        }
        let Some(idx) = path.find("/rest/api/3/") else {
            return json_resp(404, &json!({}));
        };
        let prefix = &path[..idx];
        let rest = path[idx + 12..].to_owned();
        let cloud = match prefix.strip_prefix("/ex/jira/") {
            Some(c) => c.to_owned(),
            None => match s.prefixes.get(prefix) {
                Some(c) => c.clone(),
                None => return json_resp(404, &json!({})),
            },
        };
        if auth.is_empty() {
            return json_resp(401, &json!({"errorMessages": ["unauthorized"]}));
        }
        Self::jira(&mut s, &cloud, &method, &rest, &body)
    }
}

async fn fake() -> (MockServer, Fake) {
    let server = MockServer::start().await;
    let fake = Fake(Arc::new(Mutex::new(State {
        page_size: 50,
        worklog_status: 201,
        refresh_valid: "rt-SECRET-1".into(),
        transitions: vec![
            transition("11", "Start", "In Progress", "indeterminate"),
            transition("21", "Review", "In Review", "indeterminate"),
            transition("31", "Done", "Done", "done"),
        ],
        ..State::default()
    })));
    Mock::given(wiremock::matchers::any())
        .respond_with(fake.clone())
        .mount(&server)
        .await;
    (server, fake)
}

// ------------------------------------------------------------------------ helpers

fn account(extra: &[(&str, toml::Value)]) -> AccountConfig {
    let mut a = AccountConfig::default();
    for (k, v) in extra {
        a.extra.insert((*k).to_owned(), v.clone());
    }
    a
}

fn s(v: &str) -> toml::Value {
    toml::Value::String(v.to_owned())
}

fn scoped(server: &MockServer) -> AccountConfig {
    let mut a = account(&[
        ("site", s("acme")),
        ("email", s("me@example.com")),
        ("site_base_url", s(&format!("{}/acme", server.uri()))),
    ]);
    a.base_url = Some(server.uri());
    a
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    store.seed_defaults(t(0)).unwrap();
    let ws = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, t(0)).unwrap();
    store
        .batch(AuditActor::User, t(0), |b| WorkspacesRepo::create(b, &ws))
        .unwrap();
    (dir, store)
}

struct Env {
    dir: tempfile::TempDir,
    store: Store,
    engine: SyncEngine,
}

fn provider(
    id: &str,
    cfg: &AccountConfig,
    secrets: &Arc<dyn SecretStore>,
    lock: PathBuf,
) -> JiraProvider {
    let token = secrets.get(&token_key(PROVIDER, id)).unwrap();
    JiraProvider::new(id, cfg, token, Arc::clone(secrets), lock).unwrap()
}

fn env(accounts: Vec<(&str, AccountConfig)>, secrets: &Arc<dyn SecretStore>) -> Env {
    let (dir, store) = store();
    let mut config = Config::default();
    let mut handles = Vec::new();
    for (id, cfg) in accounts {
        let p = provider(
            id,
            &cfg,
            secrets,
            dir.path().join(format!("atlassian-{id}.lock")),
        );
        handles.push(AccountHandle::with_client(cfg.clone(), Box::new(p), true));
        config
            .integrations
            .entry(PROVIDER.into())
            .or_default()
            .accounts
            .insert(id.into(), cfg);
    }
    let engine = SyncEngine::new(handles, &config)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(FrozenClock));
    Env { dir, store, engine }
}

async fn sync(env: &mut Env, at: i64) -> crate::SyncReport {
    env.engine
        .sync(
            &mut env.store,
            &SyncOptions {
                flush: true,
                ..SyncOptions::default()
            },
            t(at),
        )
        .await
        .unwrap()
}

fn linked(store: &Store, remote: &str) -> muster_core::Task {
    let id = ["acme", "beta", "gamma", "work"]
        .iter()
        .find_map(|a| SyncRepo::find_linked_task(store.connection(), PROVIDER, a, remote).unwrap())
        .unwrap_or_else(|| panic!("no task linked to {remote}"));
    TasksRepo::get(store.connection(), id).unwrap().unwrap()
}

fn oauth_secrets(store: &dyn SecretStore, id: &str, refresh: &str) {
    store
        .set(
            &client_key(id),
            &OAuthClient {
                client_id: "app-id".into(),
                client_secret: CLIENT_SECRET.into(),
            }
            .to_secret(),
        )
        .unwrap();
    store
        .set(
            &token_key(PROVIDER, id),
            &OAuthToken {
                refresh_token: refresh.into(),
                access_token: Some("at-SECRET-expired".into()),
                expires_at: Some(1),
            }
            .to_secret(),
        )
        .unwrap();
}

fn tok_store(id: &str, token: &str) -> Arc<dyn SecretStore> {
    Arc::new(MemoryStore::with(&[(&token_key(PROVIDER, id), token)]))
}

// -------------------------------------------------------------------------- tests

/// AC1: three accounts with the three auth modes sync side by side; scoped tokens route through
/// `/ex/jira/{cloudId}` after `tenant_info` discovery (cached), classic tokens hit the site
/// directly, 3LO discovers its sites through `accessible-resources`.
#[tokio::test]
async fn three_auth_modes_coexist_with_discovery() {
    let (server, fake) = fake().await;
    {
        let mut st = fake.state();
        st.prefixes.insert("/acme".into(), "cloud-acme".into());
        st.prefixes.insert("/beta".into(), "cloud-beta".into());
        st.resources = vec![
            json!({"id": "cloud-gamma", "url": "https://gamma.atlassian.net", "name": "gamma", "scopes": ["read:jira-work", "write:jira-work"]}),
            json!({"id": "cloud-wiki", "url": "https://wiki.atlassian.net", "name": "wiki", "scopes": ["read:confluence-content.all"]}),
        ];
        let at = "2027-01-15T08:00:00.000+0000";
        st.issues.insert(
            "cloud-acme".into(),
            vec![issue("101", "ENG-1", "Fix login", ("To Do", "new"), at)],
        );
        st.issues.insert(
            "cloud-beta".into(),
            vec![issue(
                "201",
                "OPS-1",
                "Rotate keys",
                ("In Progress", "indeterminate"),
                at,
            )],
        );
        st.issues.insert(
            "cloud-gamma".into(),
            vec![issue("301", "WEB-1", "Ship page", ("To Do", "new"), at)],
        );
    }
    let mut classic = account(&[
        ("auth_mode", s("classic_api_token")),
        ("site", s("beta")),
        ("email", s("me@example.com")),
        ("site_base_url", s(&format!("{}/beta", server.uri()))),
    ]);
    classic.base_url = Some(server.uri());
    let mut three = account(&[
        ("auth_mode", s("oauth_3lo")),
        ("token_url", s(&format!("{}/oauth/token", server.uri()))),
    ]);
    three.base_url = Some(server.uri());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::with(&[
        (&token_key(PROVIDER, "acme"), TOKEN_ACME),
        (&token_key(PROVIDER, "beta"), TOKEN_BETA),
    ]));
    oauth_secrets(secrets.as_ref(), "gamma", "rt-SECRET-1");
    let mut e = env(
        vec![
            ("acme", scoped(&server)),
            ("beta", classic),
            ("gamma", three),
        ],
        &secrets,
    );
    let report = sync(&mut e, 0).await;
    assert!(!report.has_errors(), "{}", report.summary());
    for (remote, title) in [
        ("cloud-acme/101", "Fix login"),
        ("cloud-beta/201", "Rotate keys"),
        ("cloud-gamma/301", "Ship page"),
    ] {
        let task = linked(&e.store, remote);
        assert_eq!(task.title, title);
        assert_eq!(task.status, TaskStatus::Inbox);
    }
    let gamma = linked(&e.store, "cloud-gamma/301");
    assert_eq!(
        gamma.external_ref.as_ref().unwrap().url.as_deref(),
        Some("https://gamma.atlassian.net/browse/WEB-1")
    );
    assert_eq!(gamma.description, "About WEB-1");
    // Routing: scoped -> gateway, classic -> site, 3LO -> gateway with a bearer token.
    let acme = fake.requests("/ex/jira/cloud-acme/rest/api/3/search/jql");
    assert!(!acme.is_empty() && acme.iter().all(|r| r.auth.starts_with("Basic ")));
    let beta = fake.requests("/beta/rest/api/3/search/jql");
    assert!(!beta.is_empty() && beta.iter().all(|r| r.auth.starts_with("Basic ")));
    assert!(fake.requests("/ex/jira/cloud-beta").is_empty());
    let gamma_reqs = fake.requests("/ex/jira/cloud-gamma/rest/api/3/search/jql");
    assert!(!gamma_reqs.is_empty());
    assert!(gamma_reqs.iter().all(|r| r.auth == "Bearer at-SECRET-1"));
    assert!(
        fake.requests("cloud-wiki").is_empty(),
        "Confluence-only site skipped"
    );
    // Search requests always carry explicit fields (the pull asks for the full set).
    assert!(
        acme.iter()
            .any(|r| r.body["fields"].as_array().is_some_and(|f| f.len() == 10))
    );
    assert!(
        acme.iter()
            .all(|r| r.body["fields"].as_array().is_some_and(|f| !f.is_empty()))
    );

    // Registry: three accounts, their sites, accountId and time zone.
    let conn = e.store.connection();
    let accounts = AtlassianRepo::list_accounts(conn).unwrap();
    let modes: Vec<(&str, &str)> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.auth_mode.as_str()))
        .collect();
    assert_eq!(
        modes,
        [
            ("acme", "scoped_api_token"),
            ("beta", "classic_api_token"),
            ("gamma", "oauth_3lo")
        ]
    );
    assert!(
        accounts
            .iter()
            .all(|a| a.cloud_account_id.as_deref() == Some(ME))
    );
    let gs = AtlassianRepo::sites(conn, "gamma").unwrap();
    assert_eq!(gs.len(), 1);
    assert_eq!(gs[0].cloud_id, "cloud-gamma");
    assert_eq!(gs[0].products, vec!["jira".to_owned()]);
    assert_eq!(gs[0].time_zone.as_deref(), Some("UTC"));
    assert_eq!(gs[0].sprint_field.as_deref(), Some("customfield_10020"));

    // tenant_info is cached in the registry: a second sync does not call it again.
    let before = fake.requests("tenant_info").len();
    assert_eq!(before, 2, "acme and beta discovered once each");
    let report = sync(&mut e, 60).await;
    assert!(!report.has_errors(), "{}", report.summary());
    assert_eq!(fake.requests("tenant_info").len(), before);

    // Widget cache per account, with sprint progress.
    let caches = AtlassianRepo::widget_caches(e.store.connection()).unwrap();
    assert_eq!(caches.len(), 3);
    let acme_cache = &caches[0].1;
    assert_eq!(acme_cache["issues"][0]["key"], "ENG-1");
    assert_eq!(acme_cache["sprint"]["name"], "Sprint 7");
    assert_eq!(acme_cache["sprint"]["total"], 1);

    // No secret ever reaches SQLite.
    let dump: String = e
        .store
        .connection()
        .query_row(
            "SELECT group_concat(payload_json) FROM atlassian_widget_cache",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for secret in [
        TOKEN_ACME,
        TOKEN_BETA,
        CLIENT_SECRET,
        "rt-SECRET",
        "at-SECRET",
    ] {
        assert!(!dump.contains(secret));
    }
}

/// AC1: an explicit `cloud_id` skips discovery; a missing API token is a missing credential.
#[tokio::test]
async fn cloud_id_override_and_missing_credential() {
    let (server, fake) = fake().await;
    fake.state().issues.insert(
        "cloud-x".into(),
        vec![issue(
            "1",
            "X-1",
            "One",
            ("To Do", "new"),
            "2027-01-15T08:00:00.000+0000",
        )],
    );
    let mut cfg = scoped(&server);
    cfg.extra.insert("cloud_id".into(), s("cloud-x"));
    let secrets = tok_store("acme", TOKEN_ACME);
    let mut e = env(vec![("acme", cfg)], &secrets);
    assert!(!sync(&mut e, 0).await.has_errors());
    assert!(fake.requests("tenant_info").is_empty());
    assert_eq!(linked(&e.store, "cloud-x/1").title, "One");

    let empty: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let p = provider(
        "acme",
        &scoped(&server),
        &empty,
        e.dir.path().join("l.lock"),
    );
    let err = p.pull(None).await.unwrap_err();
    assert!(
        matches!(err, crate::ProviderError::MissingCredential { .. }),
        "{err:?}"
    );
}

/// AC2: two refreshes racing on an expired access token (two threads, two provider instances,
/// one shared file store) rotate the refresh token exactly once and both get a valid token;
/// the stored refresh token is the newest one.
#[test]
fn rotating_refresh_token_survives_concurrent_refresh() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (server, fake) = rt.block_on(fake());
    fake.state().refresh_delay_ms = 300;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secrets.json");
    let lock = dir.path().join("state").join("atlassian-work.lock");
    oauth_secrets(&FileStore::new(&path), "work", "rt-SECRET-1");
    let mut cfg = account(&[
        ("auth_mode", s("oauth_3lo")),
        ("token_url", s(&format!("{}/oauth/token", server.uri()))),
    ]);
    cfg.base_url = Some(server.uri());
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let cfg = cfg.clone();
            let path = path.clone();
            let lock = lock.clone();
            std::thread::spawn(move || {
                let secrets: Arc<dyn SecretStore> = Arc::new(FileStore::new(&path));
                let p = provider("work", &cfg, &secrets, lock);
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(p.oauth_access(Timestamp::now()))
                    .map(|t| t.expose().to_owned())
            })
        })
        .collect();
    let tokens: Vec<String> = handles
        .into_iter()
        .map(|h| h.join().unwrap().expect("both refreshes succeed"))
        .collect();
    assert_eq!(
        tokens,
        vec!["at-SECRET-1".to_owned(), "at-SECRET-1".to_owned()]
    );
    assert_eq!(fake.state().refresh_calls, 1, "exactly one rotation");
    let stored = FileStore::new(&path)
        .get(&token_key(PROVIDER, "work"))
        .unwrap()
        .unwrap();
    let stored = OAuthToken::from_secret(&stored).unwrap();
    assert_eq!(stored.refresh_token, "rt-SECRET-2");
    assert_eq!(fake.state().refresh_valid, "rt-SECRET-2");
    assert!(lock.exists());

    // An expired access token rotates again from the stored (newest) refresh token.
    let mut expired = stored.clone();
    expired.expires_at = Some(1);
    FileStore::new(&path)
        .set(&token_key(PROVIDER, "work"), &expired.to_secret())
        .unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(FileStore::new(&path));
    let p = provider("work", &cfg, &secrets, lock);
    let tok = rt.block_on(p.oauth_access(Timestamp::now())).unwrap();
    assert_eq!(tok.expose(), "at-SECRET-2");
    assert_eq!(fake.state().refresh_calls, 2);

    // A revoked refresh token is an expired credential (401), never a retry loop.
    fake.state().refresh_valid = "rt-other".into();
    let mut gone = expired;
    gone.refresh_token = "rt-SECRET-3".into();
    gone.expires_at = Some(1);
    FileStore::new(&path)
        .set(&token_key(PROVIDER, "work"), &gone.to_secret())
        .unwrap();
    let p = provider("work", &cfg, &secrets, dir.path().join("l2.lock"));
    let err = rt.block_on(p.oauth_access(Timestamp::now())).unwrap_err();
    assert!(
        matches!(err, crate::ProviderError::Http { status: 401, .. }),
        "{err:?}"
    );
    assert!(!err.to_string().contains("rt-SECRET"));
}

/// 3LO sign-in through the fixed loopback callback with the fake browser.
#[tokio::test]
async fn oauth_3lo_sign_in_on_the_fixed_callback() {
    struct Check;
    impl BrowserOpener for Check {
        fn open(&self, url: &str) -> Result<(), String> {
            assert!(url.contains("audience=api.atlassian.com"));
            assert!(url.contains("offline_access"));
            assert!(url.contains("prompt=consent"));
            FetchOpener.open(url)
        }
    }
    let (server, _fake) = fake().await;
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let endpoints = AuthEndpoints {
        auth_url: format!("{}/authorize", server.uri()),
        token_url: format!("{}/oauth/token", server.uri()),
    };
    let client = OAuthClient {
        client_id: "app-id".into(),
        client_secret: CLIENT_SECRET.into(),
    };
    let done = oauth::authorize(
        &endpoints,
        &client,
        &format!("http://127.0.0.1:{port}/callback"),
        &Check,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(done.token.refresh_token, "rt-SECRET-1");
    assert_eq!(done.token.access_token.as_deref(), Some("at-SECRET-0"));
    assert_eq!(
        done.redirect_uri,
        format!("http://127.0.0.1:{port}/callback")
    );
}

/// AC3: token pagination, the 5-minute overlapping `updated` cursor in the user's time zone,
/// `reconcileIssues` for recently pushed issues, and the periodic full reconcile.
#[tokio::test]
async fn search_paginates_overlaps_the_cursor_and_reconciles() {
    let (server, fake) = fake().await;
    {
        let mut st = fake.state();
        st.prefixes.insert("/acme".into(), "cloud-acme".into());
        st.page_size = 2;
        let list = (1..=5)
            .map(|n| {
                let updated = if n == 5 {
                    "2027-01-15T07:00:00.000+0000".to_owned()
                } else {
                    format!("2027-01-15T06:0{n}:00.000+0000")
                };
                issue(
                    &format!("{n}"),
                    &format!("ENG-{n}"),
                    &format!("Issue {n}"),
                    ("To Do", "new"),
                    &updated,
                )
            })
            .collect();
        st.issues.insert("cloud-acme".into(), list);
    }
    let secrets = tok_store("acme", TOKEN_ACME);
    let mut e = env(vec![("acme", scoped(&server))], &secrets);
    let report = sync(&mut e, 0).await;
    assert_eq!(report.accounts[0].pulled, Some(5));
    assert!(report.accounts[0].full);
    // 3 pull pages (2 + 2 + 1); the widget refresh asks for one small page only.
    let pull_pages: Vec<Rec> = fake
        .requests("/search/jql")
        .into_iter()
        .filter(|r| {
            r.body["jql"] == muster_core::atlassian_config::DEFAULT_JQL
                && r.body["maxResults"] == 100
        })
        .collect();
    assert_eq!(pull_pages.len(), 3);
    assert_eq!(pull_pages[0].body.get("nextPageToken"), None);
    assert_eq!(pull_pages[1].body["nextPageToken"], "page-2");
    assert_eq!(pull_pages[2].body["nextPageToken"], "page-4");
    let cursor = SyncRepo::get_cursor(e.store.connection(), PROVIDER, "acme")
        .unwrap()
        .unwrap();
    assert!(cursor.contains("2027-01-15T07:00:00Z"), "{cursor}");

    // A pushed comment: the issue goes into reconcileIssues on the next search.
    let task = linked(&e.store, "cloud-acme/3");
    let op = SyncRepo::enqueue(
        e.store.connection(),
        &NewOutboxOp {
            provider: PROVIDER.into(),
            account_id: Some("acme".into()),
            entity_type: "task".into(),
            entity_id: task.id.to_string(),
            operation: OP_COMMENT.into(),
            payload: json!({"remote_id": "cloud-acme/3", "body": "noted"}),
        },
        t(10),
    )
    .unwrap();
    SyncRepo::mark_completed(e.store.connection(), &op, t(30)).unwrap();
    fake.state().requests.clear();
    // Edit one issue remotely.
    fake.state().issues.get_mut("cloud-acme").unwrap()[0]["fields"]["updated"] =
        json!("2027-01-15T09:30:00.000+0000");
    let report = sync(&mut e, 60).await;
    assert!(!report.accounts[0].full);
    let incr: Vec<Rec> = fake
        .requests("/search/jql")
        .into_iter()
        .filter(|r| r.body["jql"].as_str().unwrap().contains("updated >="))
        .collect();
    assert_eq!(incr.len(), 1);
    let jql = incr[0].body["jql"].as_str().unwrap();
    assert!(
        jql.contains("updated >= \"2027/01/15 06:55\""),
        "5 min overlap: {jql}"
    );
    assert!(
        jql.contains("OR id in (1, 2, 3, 4, 5)"),
        "linked ids: {jql}"
    );
    assert_eq!(incr[0].body["reconcileIssues"], json!([3]));
    // The edited issue plus the overlap re-delivery of the newest one.
    assert_eq!(report.accounts[0].pulled, Some(2));

    // 7 h later the 6 h full reconcile lists everything again (no `updated` clause).
    fake.state().requests.clear();
    let report = sync(&mut e, 7 * 3600).await;
    assert!(report.accounts[0].full);
    assert!(
        fake.requests("/search/jql")
            .iter()
            .all(|r| !r.body["jql"].as_str().unwrap().contains("updated >="))
    );
    assert_eq!(report.accounts[0].pulled, Some(5));
}

/// AC3: `statusCategory` mapping + per-project overrides; local GTD moves survive pulls that
/// do not change the remote status; a full reconcile closes linked issues that left the filter
/// (done remotely -> done, deleted -> cancelled).
#[tokio::test]
async fn status_map_overrides_and_gtd_preservation() {
    let (server, fake) = fake().await;
    {
        let mut st = fake.state();
        st.prefixes.insert("/acme".into(), "cloud-acme".into());
        let at = "2027-01-15T08:00:00.000+0000";
        st.issues.insert(
            "cloud-acme".into(),
            vec![
                issue("1", "ENG-1", "New one", ("To Do", "new"), at),
                issue("2", "ENG-2", "Doing", ("In Progress", "indeterminate"), at),
                issue(
                    "3",
                    "ENG-3",
                    "Reviewing",
                    ("In Review", "indeterminate"),
                    at,
                ),
                issue(
                    "4",
                    "OPS-4",
                    "Ops review",
                    ("In Review", "indeterminate"),
                    at,
                ),
                issue("5", "ENG-5", "Will vanish", ("To Do", "new"), at),
            ],
        );
    }
    let mut cfg = scoped(&server);
    let mut map = toml::map::Map::new();
    map.insert("ENG:In Review".into(), s("waiting"));
    cfg.extra
        .insert("status_map".into(), toml::Value::Table(map));
    cfg.rules = vec![RouteRuleConfig {
        pattern: "acme/ENG".into(),
        workspace: Some("acme".into()),
        auto_accept: true,
        ..RouteRuleConfig::default()
    }];
    let secrets = tok_store("acme", TOKEN_ACME);
    let mut e = env(vec![("acme", cfg)], &secrets);
    assert!(!sync(&mut e, 0).await.has_errors());
    assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Todo);
    assert_eq!(
        linked(&e.store, "cloud-acme/2").status,
        TaskStatus::InProgress
    );
    assert_eq!(linked(&e.store, "cloud-acme/3").status, TaskStatus::Waiting);
    // OPS has no override and no auto-accept rule: Inbox, raw status kept.
    let ops = linked(&e.store, "cloud-acme/4");
    assert_eq!(ops.status, TaskStatus::Inbox);
    assert_eq!(
        ops.external_ref.as_ref().unwrap().remote_status.as_deref(),
        Some("In Review")
    );
    let acme_ws = WorkspacesRepo::get_by_slug(e.store.connection(), "acme")
        .unwrap()
        .unwrap();
    assert_eq!(linked(&e.store, "cloud-acme/1").workspace_id, acme_ws.id);

    // Local GTD move: todo -> next. A pull with the same remote status keeps it.
    let mut one = linked(&e.store, "cloud-acme/1");
    one.transition_status(TaskStatus::Next, t(10)).unwrap();
    e.store
        .batch(AuditActor::User, t(10), |b| TasksRepo::update(b, &one))
        .unwrap();
    fake.state().issues.get_mut("cloud-acme").unwrap()[0]["fields"]["updated"] =
        json!("2027-01-15T09:00:00.000+0000");
    assert!(!sync(&mut e, 60).await.has_errors());
    assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Next);

    // Remote: ENG-2 done (leaves the default JQL), ENG-5 deleted.
    {
        let mut st = fake.state();
        let list = st.issues.get_mut("cloud-acme").unwrap();
        list[1]["fields"]["status"] = json!({"name": "Done", "statusCategory": {"key": "done"}});
        list.retain(|i| i["id"] != "5");
    }
    let report = sync(&mut e, 7 * 3600).await;
    assert!(report.accounts[0].full, "{}", report.summary());
    assert_eq!(linked(&e.store, "cloud-acme/2").status, TaskStatus::Done);
    let gone = linked(&e.store, "cloud-acme/5");
    assert_eq!(gone.status, TaskStatus::Cancelled);
    assert!(gone.description.contains("Removed remotely on atlassian"));
    // The done issue was looked up by id, not treated as deleted.
    assert!(
        fake.requests("/search/jql")
            .iter()
            .any(|r| r.body["jql"].as_str().unwrap().starts_with("id in ("))
    );
}

fn set_push(e: &Env, status: bool, worklogs: bool) {
    SyncRepo::upsert_account(
        e.store.connection(),
        &muster_store::AccountSettings {
            provider: PROVIDER.into(),
            account_id: "acme".into(),
            label: None,
            enabled: true,
            push_status: status,
            push_worklogs: worklogs,
        },
        t(0),
    )
    .unwrap();
}

async fn push_env(push_status: bool, push_worklogs: bool) -> (MockServer, Fake, Env) {
    push_env_with(push_status, push_worklogs, |_| {}).await
}

async fn push_env_with(
    push_status: bool,
    push_worklogs: bool,
    tweak: impl FnOnce(&mut AccountConfig),
) -> (MockServer, Fake, Env) {
    let (server, fake) = fake().await;
    {
        let mut st = fake.state();
        st.prefixes.insert("/acme".into(), "cloud-acme".into());
        st.issues.insert(
            "cloud-acme".into(),
            vec![issue(
                "1",
                "ENG-1",
                "Pushable",
                ("To Do", "new"),
                "2027-01-15T08:00:00.000+0000",
            )],
        );
    }
    let mut cfg = scoped(&server);
    cfg.push_status = push_status;
    cfg.push_worklogs = push_worklogs;
    cfg.rules = vec![RouteRuleConfig {
        pattern: "*".into(),
        auto_accept: true,
        ..RouteRuleConfig::default()
    }];
    tweak(&mut cfg);
    let secrets = tok_store("acme", TOKEN_ACME);
    let mut e = env(vec![("acme", cfg)], &secrets);
    assert!(!sync(&mut e, 0).await.has_errors());
    (server, fake, e)
}

fn set_status(e: &mut Env, id: TaskId, to: TaskStatus, at: i64) {
    let mut task = TasksRepo::get(e.store.connection(), id).unwrap().unwrap();
    task.transition_status(to, t(at)).unwrap();
    e.store
        .batch(AuditActor::User, t(at), |b| TasksRepo::update(b, &task))
        .unwrap();
}

/// AC4: a status push GETs the transitions and POSTs the matching one; with no match the op
/// fails cleanly listing the available transitions (no retry, no POST).
#[tokio::test]
async fn status_push_matches_a_transition_or_lists_the_available_ones() {
    let (_server, fake, mut e) = push_env(true, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    set_status(&mut e, task.id, TaskStatus::Done, 10);
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    let posts: Vec<Rec> = fake
        .requests("/issue/1/transitions")
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body, json!({"transition": {"id": "31"}}));
    assert_eq!(
        fake.state().issues["cloud-acme"][0]["fields"]["status"]["name"],
        "Done"
    );

    // Reopen locally, but the workflow offers no way back to a `new` status.
    fake.state().transitions = vec![transition("41", "Archive", "Archived", "done")];
    set_status(&mut e, task.id, TaskStatus::Todo, 30);
    let report = sync(&mut e, 40).await;
    assert_eq!(report.accounts[0].failed, 1, "{}", report.summary());
    let health = SyncRepo::health(e.store.connection()).unwrap();
    let failed = health
        .ops
        .iter()
        .find(|o| o.status == OutboxStatus::Failed)
        .unwrap();
    let err = failed.last_error.as_deref().unwrap();
    assert!(err.contains("no Jira transition from `Done`"), "{err}");
    assert!(err.contains("available: Archive -> Archived"), "{err}");
    assert_eq!(failed.retries, 0);
    let posts = fake
        .requests("/issue/1/transitions")
        .into_iter()
        .filter(|r| r.method == "POST")
        .count();
    assert_eq!(posts, 1, "no POST for the mismatch");
    assert_eq!(health.accounts[0].auth_state, AuthState::Ok);
}

/// AC4: explicit comments are sent as valid ADF.
#[tokio::test]
async fn comment_push_sends_valid_adf() {
    let (_server, fake, mut e) = push_env(false, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    SyncRepo::enqueue(
        e.store.connection(),
        &NewOutboxOp {
            provider: PROVIDER.into(),
            account_id: Some("acme".into()),
            entity_type: "task".into(),
            entity_id: task.id.to_string(),
            operation: OP_COMMENT.into(),
            payload: json!({"remote_id": "cloud-acme/1", "body": "Fixed in **v2**, see [notes](https://example.com/n).\n\n```\nok\n```"}),
        },
        t(5),
    )
    .unwrap();
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    let posts = fake.requests("/issue/1/comment");
    assert_eq!(posts.len(), 1);
    let body = &posts[0].body["body"];
    validate_adf(body).unwrap();
    assert_eq!(
        body["content"][0]["content"][1]["marks"][0]["type"],
        "strong"
    );
    assert_eq!(body["content"][1]["type"], "codeBlock");
}

fn track(e: &mut Env, task: TaskId, start: i64, secs: i64) -> muster_core::TimeEntryId {
    let (entry, _) = e
        .store
        .batch(AuditActor::User, t(start), |b| {
            TimeEntriesRepo::start(b, task, TimeEntrySource::Timer, None)
        })
        .unwrap();
    e.store
        .batch(
            AuditActor::User,
            t(start + secs),
            TimeEntriesRepo::stop_running,
        )
        .unwrap();
    entry.id
}

/// AC4: timer stop (>= 60 s) queues one worklog rounded up to the minute; the remote id is
/// stored on the entry so re-syncs and the explicit action never send it twice; short entries
/// are not pushed; 400 / 403 (time tracking disabled) fail at once without retry and without
/// expiring the account's auth.
#[tokio::test]
async fn worklog_push_is_idempotent_rounded_and_terminal_on_400_403() {
    let (_server, fake, mut e) = push_env(false, true).await;
    let task = linked(&e.store, "cloud-acme/1");
    let short = track(&mut e, task.id, 100, 59);
    let entry = track(&mut e, task.id, 200, 61);
    let ops = SyncRepo::pending_for_account(e.store.connection(), PROVIDER, Some("acme")).unwrap();
    assert_eq!(ops.len(), 1, "59 s entry not queued");
    assert_eq!(ops[0].payload()["seconds"], 120);
    let report = sync(&mut e, 400).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    let posts = fake.requests("/issue/1/worklog");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body["timeSpentSeconds"], 120);
    assert_eq!(posts[0].body["started"], super::worklog_started(t(200)));
    assert!(posts[0].query.contains("notifyUsers=false"));
    validate_adf(&posts[0].body["comment"]).unwrap();
    let remote = WorklogsRepo::remote_worklog_id(e.store.connection(), entry).unwrap();
    assert!(remote.as_deref().is_some_and(|r| r.starts_with("wl-")));
    assert_eq!(
        WorklogsRepo::remote_worklog_id(e.store.connection(), short).unwrap(),
        None
    );

    // Explicit action and a re-sync never duplicate it.
    let (n, _) = e
        .store
        .batch(AuditActor::User, t(500), |b| {
            WorklogsRepo::enqueue_task(b, task.id)
        })
        .unwrap();
    assert_eq!(n, 0);
    sync(&mut e, 600).await;
    assert_eq!(fake.requests("/issue/1/worklog").len(), 1);
    // A duplicate op for an already pushed entry is acknowledged without a request.
    SyncRepo::enqueue(
        e.store.connection(),
        &NewOutboxOp {
            provider: PROVIDER.into(),
            account_id: Some("acme".into()),
            entity_type: "task".into(),
            entity_id: task.id.to_string(),
            operation: "worklog".into(),
            payload: json!({"remote_id": "cloud-acme/1", "time_entry_id": entry.to_string(), "seconds": 120}),
        },
        t(650),
    )
    .unwrap();
    let report = sync(&mut e, 700).await;
    assert_eq!(report.accounts[0].pushed, 1);
    assert_eq!(fake.requests("/issue/1/worklog").len(), 1);

    // Time tracking disabled: 403 and 400 fail terminally, auth stays ok.
    for (round, status) in [(0_i64, 403_u16), (1, 400)] {
        fake.state().worklog_status = status;
        let before = fake.requests("/issue/1/worklog").len();
        let _ = track(&mut e, task.id, 1000 + round * 1000, 300);
        let report = sync(&mut e, 5000 + round * 1000).await;
        assert_eq!(report.accounts[0].failed, 1, "{}", report.summary());
        assert_eq!(report.accounts[0].retrying, 0);
        assert_eq!(fake.requests("/issue/1/worklog").len(), before + 1);
        let health = SyncRepo::health(e.store.connection()).unwrap();
        assert_eq!(health.accounts[0].auth_state, AuthState::Ok);
        let last = health
            .ops
            .iter()
            .rev()
            .find(|o| o.status == OutboxStatus::Failed)
            .unwrap();
        assert!(
            last.last_error
                .as_deref()
                .unwrap()
                .contains("time tracking may be disabled"),
            "{last:?}"
        );
        // Nothing is retried by a later sync.
        sync(&mut e, 5500 + round * 1000).await;
        assert_eq!(fake.requests("/issue/1/worklog").len(), before + 1);
    }
}

/// Worklogs only queue for opted-in accounts, and undo removes the queued push.
#[tokio::test]
async fn worklogs_need_opt_in_and_undo_drops_the_queued_push() {
    let (_server, _fake, mut e) = push_env(false, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    track(&mut e, task.id, 100, 600);
    let pending = |e: &Env| {
        SyncRepo::pending_for_account(e.store.connection(), PROVIDER, Some("acme"))
            .unwrap()
            .len()
    };
    assert_eq!(pending(&e), 0);
    set_push(&e, false, true);
    e.store
        .batch(AuditActor::User, t(1000), |b| {
            TimeEntriesRepo::start(b, task.id, TimeEntrySource::Timer, None)
        })
        .unwrap();
    let (_, undo) = e
        .store
        .batch(AuditActor::User, t(1300), TimeEntriesRepo::stop_running)
        .unwrap();
    assert_eq!(pending(&e), 1);
    e.store.undo(&undo, &AuditActor::User, t(1400)).unwrap();
    assert_eq!(pending(&e), 0);
}

/// 401 on the pull marks the account auth-expired and the message never carries the token.
#[tokio::test]
async fn unauthorized_pull_expires_auth_without_leaking() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(json_resp(
            401,
            &json!({"errorMessages": [format!("bad token {TOKEN_ACME}")]}),
        ))
        .mount(&server)
        .await;
    let mut cfg = scoped(&server);
    cfg.extra.insert("cloud_id".into(), s("cloud-acme"));
    let secrets = tok_store("acme", TOKEN_ACME);
    let mut e = env(vec![("acme", cfg)], &secrets);
    let report = sync(&mut e, 0).await;
    assert_eq!(report.accounts[0].state, "auth_expired");
    let err = report.accounts[0].error.clone().unwrap();
    assert!(!err.contains(TOKEN_ACME), "{err}");
    assert!(err.contains("[REDACTED]"), "{err}");
}

// ----------------------------------------------------------- pushed status recorded (R1-1)

async fn sync_full(env: &mut Env, at: i64) -> crate::SyncReport {
    env.engine
        .sync(
            &mut env.store,
            &SyncOptions {
                flush: true,
                full: true,
                ..SyncOptions::default()
            },
            t(at),
        )
        .await
        .unwrap()
}

fn remote_status(store: &Store, remote: &str) -> Option<String> {
    linked(store, remote).external_ref.unwrap().remote_status
}

/// Change the fake issue's status remotely (as another Jira user would), bumping `updated`.
fn remote_move(fake: &Fake, name: &str, cat: &str, updated: &str) {
    let mut st = fake.state();
    let issue = &mut st.issues.get_mut("cloud-acme").unwrap()[0];
    issue["fields"]["status"] = json!({"name": name, "statusCategory": {"key": cat}});
    issue["fields"]["updated"] = json!(updated);
}

/// A pushed `done` transition is recorded as the task's `remote_status`, so a later remote
/// reopen back to the pre-push status differs from it and reopens the task; full pulls keep it.
#[tokio::test]
async fn pushed_done_is_recorded_so_a_remote_reopen_wins() {
    let (_server, fake, mut e) = push_env(true, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("To Do")
    );
    set_status(&mut e, task.id, TaskStatus::Done, 10);
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("Done")
    );

    remote_move(&fake, "To Do", "new", "2027-01-15T09:00:00.000+0000");
    assert!(!sync(&mut e, 30).await.has_errors());
    let task = linked(&e.store, "cloud-acme/1");
    assert_eq!(task.status, TaskStatus::Todo);
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("To Do")
    );
    for at in [40, 50] {
        assert!(!sync_full(&mut e, at).await.has_errors());
        assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Todo);
    }
    let posts = fake
        .requests("/issue/1/transitions")
        .into_iter()
        .filter(|r| r.method == "POST")
        .count();
    assert_eq!(posts, 1, "the remote reopen is not pushed back");
}

/// A pushed `start` is recorded, so a remote revert to the pre-push status before the next
/// pull is applied instead of being mistaken for "unchanged". The pre-push status maps to
/// `someday` here; a plain To Do revert is covered by `p103_*` below.
#[tokio::test]
async fn pushed_start_is_recorded_so_a_remote_revert_wins() {
    let (_server, fake, mut e) = push_env_with(true, false, |cfg| {
        let mut map = toml::map::Map::new();
        map.insert("ENG:Backlog".into(), s("someday"));
        cfg.extra
            .insert("status_map".into(), toml::Value::Table(map));
    })
    .await;
    remote_move(&fake, "Backlog", "new", "2027-01-15T08:30:00.000+0000");
    assert!(!sync(&mut e, 5).await.has_errors());
    let task = linked(&e.store, "cloud-acme/1");
    assert_eq!(task.status, TaskStatus::Someday);
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("Backlog")
    );

    set_status(&mut e, task.id, TaskStatus::InProgress, 10);
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    assert_eq!(
        fake.state().issues["cloud-acme"][0]["fields"]["status"]["name"],
        "In Progress"
    );
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("In Progress")
    );

    remote_move(&fake, "Backlog", "new", "2027-01-15T09:00:00.000+0000");
    assert!(!sync(&mut e, 30).await.has_errors());
    assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Someday);
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("Backlog")
    );
}

/// The at-target no-op reports the issue's current status (no transition POST); comments
/// report none, so they leave the recorded status alone.
#[tokio::test]
async fn status_no_op_reports_the_current_status_and_comments_report_none() {
    let (server, fake) = fake().await;
    {
        let mut st = fake.state();
        st.prefixes.insert("/acme".into(), "cloud-acme".into());
        st.issues.insert(
            "cloud-acme".into(),
            vec![issue(
                "1",
                "ENG-1",
                "Closed already",
                ("Closed", "done"),
                "2027-01-15T08:00:00.000+0000",
            )],
        );
    }
    let secrets = tok_store("acme", TOKEN_ACME);
    let dir = tempfile::tempdir().unwrap();
    let p = provider(
        "acme",
        &scoped(&server),
        &secrets,
        dir.path().join("a.lock"),
    );
    let change = |kind| crate::provider::LocalChange {
        outbox_id: "op-1".into(),
        entity_id: "task-1".into(),
        remote_id: Some("cloud-acme/1".into()),
        kind,
        force: false,
        payload: Value::Null,
    };
    let done = p
        .push_with_state(&change(crate::provider::ChangeKind::Status {
            from: TaskStatus::Todo,
            to: TaskStatus::Done,
        }))
        .await
        .unwrap();
    assert_eq!(done.remote_status.as_deref(), Some("Closed"));
    assert!(
        fake.requests("/transitions").is_empty(),
        "no-op sends nothing"
    );

    let start = p
        .push_with_state(&change(crate::provider::ChangeKind::Status {
            from: TaskStatus::Done,
            to: TaskStatus::InProgress,
        }))
        .await
        .unwrap();
    assert_eq!(start.remote_status.as_deref(), Some("In Progress"));

    let comment = p
        .push_with_state(&change(crate::provider::ChangeKind::Comment {
            body: "hello".into(),
        }))
        .await
        .unwrap();
    assert_eq!(comment.remote_status, None);
    assert!(comment.ack.remote_id.is_some());
}

/// Comment ops go through the engine's `push_with_state` path and keep the recorded status.
#[tokio::test]
async fn comment_push_keeps_the_recorded_remote_status() {
    let (_server, fake, mut e) = push_env(true, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    SyncRepo::enqueue(
        e.store.connection(),
        &NewOutboxOp {
            provider: PROVIDER.into(),
            account_id: Some("acme".into()),
            entity_type: "task".into(),
            entity_id: task.id.to_string(),
            operation: OP_COMMENT.into(),
            payload: json!({"remote_id": "cloud-acme/1", "body": "note"}),
        },
        t(5),
    )
    .unwrap();
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    assert_eq!(fake.requests("/issue/1/comment").len(), 1);
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("To Do")
    );
}

/// R1-2: worklogs are only queued for Jira-linked tasks; another provider's `push_worklogs`
/// queues nothing (it would fail every op).
#[tokio::test]
async fn worklogs_are_only_queued_for_jira_tasks() {
    let (_server, _fake, mut e) = push_env(false, true).await;
    let task = linked(&e.store, "cloud-acme/1");
    SyncRepo::upsert_account(
        e.store.connection(),
        &muster_store::AccountSettings {
            provider: "github".into(),
            account_id: "acme".into(),
            label: None,
            enabled: true,
            push_status: false,
            push_worklogs: true,
        },
        t(0),
    )
    .unwrap();
    let mut gh = TasksRepo::get(e.store.connection(), task.id)
        .unwrap()
        .unwrap();
    gh.external_ref.as_mut().unwrap().provider = "github".into();
    e.store
        .batch(AuditActor::User, t(50), |b| TasksRepo::update(b, &gh))
        .unwrap();
    track(&mut e, task.id, 100, 600);
    let queued = |e: &Env, provider: &str| {
        SyncRepo::pending_for_account(e.store.connection(), provider, Some("acme"))
            .unwrap()
            .len()
    };
    assert_eq!(queued(&e, "github"), 0);
    let (n, _) = e
        .store
        .batch(AuditActor::User, t(800), |b| {
            WorklogsRepo::enqueue_task(b, task.id)
        })
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(queued(&e, "github"), 0);
}

/// Ticket 28 P-103 (decision: remote change wins), the item's trigger: `push_status = true`,
/// `muster start` on a To Do issue is pushed (In Progress recorded), then the issue is moved
/// back to To Do remotely: the next pull, and a full one, demote the task to `todo`. The
/// revert is not pushed back.
#[tokio::test]
async fn p103_remote_back_to_to_do_demotes_a_pushed_start() {
    let (_server, fake, mut e) = push_env(true, false).await;
    let task = linked(&e.store, "cloud-acme/1");
    assert_eq!(task.status, TaskStatus::Todo);
    set_status(&mut e, task.id, TaskStatus::InProgress, 10);
    let report = sync(&mut e, 20).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    assert_eq!(
        remote_status(&e.store, "cloud-acme/1").as_deref(),
        Some("In Progress")
    );
    remote_move(&fake, "To Do", "new", "2027-01-15T09:00:00.000+0000");
    assert!(!sync(&mut e, 30).await.has_errors());
    assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Todo);
    assert!(!sync_full(&mut e, 40).await.has_errors());
    assert_eq!(linked(&e.store, "cloud-acme/1").status, TaskStatus::Todo);
    let posts = fake
        .requests("/issue/1/transitions")
        .into_iter()
        .filter(|r| r.method == "POST")
        .count();
    assert_eq!(posts, 1, "the remote revert is not pushed back");
}

/// Ticket 28 P-101: the process dies after Jira answered `201` to a worklog but before the
/// worklog id was stored. The retried op finds the worklog it created (its comment carries the
/// time entry marker) instead of posting it a second time, and stores that id.
#[tokio::test]
async fn p101_a_retried_worklog_after_a_crash_is_not_posted_twice() {
    let (_server, fake, mut e) = push_env(false, true).await;
    let task = linked(&e.store, "cloud-acme/1");
    let entry = track(&mut e, task.id, 200, 61);
    let report = sync(&mut e, 400).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    let posted = WorklogsRepo::remote_worklog_id(e.store.connection(), entry)
        .unwrap()
        .unwrap();
    // The crash: the POST went through, the id never reached SQLite, and the op was left
    // `in_flight` (the stale-row reset puts it back to `pending`, attempts kept).
    e.store
        .connection()
        .execute(
            "UPDATE time_entries SET remote_worklog_id = NULL WHERE id = ?1",
            [entry.to_string()],
        )
        .unwrap();
    e.store
        .connection()
        .execute(
            "UPDATE sync_outbox SET status = 'pending' WHERE operation = 'worklog'",
            [],
        )
        .unwrap();
    let report = sync(&mut e, 500).await;
    assert_eq!(report.accounts[0].pushed, 1, "{}", report.summary());
    let posts: Vec<Rec> = fake
        .requests("/issue/1/worklog")
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(posts.len(), 1, "posted once");
    assert_eq!(
        WorklogsRepo::remote_worklog_id(e.store.connection(), entry)
            .unwrap()
            .as_deref(),
        Some(posted.as_str()),
        "the existing worklog's id is stored"
    );
}
