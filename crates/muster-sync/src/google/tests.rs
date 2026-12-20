//! Google Calendar sync against a stateful fake Google served by `wiremock` and a real (temp)
//! SQLite store (ticket 17 V1): OAuth refresh, two accounts' `syncToken` pulls, `410 Gone`,
//! `visible` / `blocks_planner`, debounced `If-Match` writes, `412` conflicts with Keep Local /
//! Keep Remote, every §8.2 lifecycle transition, organizer-only edits, no RRULE pushed, the
//! ticket 21 planner rows, ICS subscriptions and per-provider cadences. No live network.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AccountConfig, AuditActor, Config, Event, EventId, Interval, ProviderIntegration, TaskId,
    TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{
    CalendarSyncRepo, EventsRepo, NewLocalEvent, NewTask, OutboxStatus, PlanBlocksRepo,
    PlannedBlock, Resolution, Store, SyncRepo, TasksRepo, TimeBlocksRepo, WorkspacesRepo,
};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::oauth::{self, BrowserOpener, Endpoints, GoogleCredential};
use crate::engine::{Cadence, DrainClock, SyncEngine, SyncOptions};
use crate::retry::FixedJitter;
use crate::secrets::{MemoryStore, SecretStore, token_key};

const REFRESH: &str = "rt-good-SECRET-REFRESH";
const CLIENT_SECRET: &str = "cs-SECRET-client";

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

// ----------------------------------------------------------------- fake Google

#[derive(Debug, Clone)]
struct FakeCal {
    id: String,
    summary: String,
    primary: bool,
    role: String,
    events: BTreeMap<String, Value>,
    /// `(version, event id)` change log for `syncToken` pulls.
    log: Vec<(u64, String)>,
}

impl FakeCal {
    fn new(id: &str, summary: &str, primary: bool, role: &str) -> Self {
        Self {
            id: id.into(),
            summary: summary.into(),
            primary,
            role: role.into(),
            events: BTreeMap::new(),
            log: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct FakeState {
    cals: Vec<FakeCal>,
    version: u64,
    next: u64,
    /// The next incremental pull of this calendar answers `410 Gone`.
    gone: Option<String>,
    refresh_calls: usize,
    refresh_valid: bool,
    access_counter: u64,
    page_size: usize,
    /// Full listings honour `timeMin` / `timeMax` (by `start.dateTime`), as Google does.
    window_filter: bool,
    /// How a PATCH of a cancelled event is answered.
    patch_cancelled: PatchCancelled,
}

/// The fake's answer to a PATCH of a cancelled (deleted) event.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PatchCancelled {
    /// `410 Gone`.
    #[default]
    Gone,
    /// `200`: the patch is applied, `status` included.
    Apply,
    /// `200`: the patch is applied but the event stays cancelled.
    StayCancelled,
}

impl FakeState {
    fn bump(&mut self) -> u64 {
        self.version += 1;
        self.version
    }
    fn cal(&mut self, id: &str) -> Option<&mut FakeCal> {
        self.cals.iter_mut().find(|c| c.id == id)
    }
    fn new_etag(&mut self) -> String {
        self.next += 1;
        format!("\"etag-{}\"", self.next)
    }
}

#[derive(Clone)]
struct Fake(Arc<Mutex<FakeState>>);

fn decode(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len() + 1
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn json_resp(status: u16, v: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(v.to_string(), "application/json")
}

impl Fake {
    fn token(st: &mut FakeState, req: &Request) -> ResponseTemplate {
        let form: BTreeMap<String, String> = url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect();
        match form.get("grant_type").map(String::as_str) {
            Some("refresh_token") => {
                st.refresh_calls += 1;
                if st.refresh_valid
                    && form.get("refresh_token").map(String::as_str) == Some(REFRESH)
                {
                    st.access_counter += 1;
                    json_resp(
                        200,
                        &json!({"access_token": format!("at-{}", st.access_counter), "expires_in": 3600}),
                    )
                } else {
                    json_resp(
                        400,
                        &json!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."}),
                    )
                }
            }
            Some("authorization_code") => {
                let ok = form.get("code").map(String::as_str) == Some("code-123")
                    && form.get("code_verifier").is_some_and(|v| v.len() >= 43)
                    && form
                        .get("redirect_uri")
                        .is_some_and(|r| r.starts_with("http://127.0.0.1:"));
                if ok {
                    json_resp(
                        200,
                        &json!({"access_token": "at-0", "refresh_token": REFRESH, "expires_in": 3600}),
                    )
                } else {
                    json_resp(400, &json!({"error": "invalid_grant"}))
                }
            }
            _ => json_resp(400, &json!({"error": "unsupported_grant_type"})),
        }
    }

    fn events(
        st: &mut FakeState,
        req: &Request,
        segs: &[String],
        query: &BTreeMap<String, String>,
    ) -> ResponseTemplate {
        let method = req.method.as_str();
        let cal_id = segs[1].clone();
        if st.cal(&cal_id).is_none() {
            return json_resp(404, &json!({"error": {"message": "calendar not found"}}));
        }
        if segs.len() == 3 && method == "GET" {
            if let Some(tok) = query.get("syncToken") {
                if st.gone.as_deref() == Some(cal_id.as_str()) {
                    st.gone = None;
                    return json_resp(
                        410,
                        &json!({"error": {"message": "Sync token is no longer valid"}}),
                    );
                }
                let since: u64 = tok.trim_start_matches('v').parse().unwrap_or(0);
                let version = st.version;
                let cal = st.cal(&cal_id).unwrap();
                let mut ids: Vec<String> = Vec::new();
                for (v, id) in &cal.log {
                    if *v > since && !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
                let items: Vec<Value> = ids
                    .iter()
                    .filter_map(|id| cal.events.get(id).cloned())
                    .collect();
                return json_resp(
                    200,
                    &json!({"items": items, "nextSyncToken": format!("v{version}")}),
                );
            }
            assert!(query.contains_key("timeMin") && query.contains_key("timeMax"));
            let version = st.version;
            let page_size = if st.page_size == 0 { 100 } else { st.page_size };
            let window_filter = st.window_filter;
            let cal = st.cal(&cal_id).unwrap();
            let in_window = |e: &Value| {
                let start = e["start"]["dateTime"].as_str().unwrap_or_default();
                !window_filter
                    || (start >= query["timeMin"].as_str() && start <= query["timeMax"].as_str())
            };
            let all: Vec<Value> = cal
                .events
                .values()
                .filter(|e| e["status"] != "cancelled" && in_window(e))
                .cloned()
                .collect();
            let offset: usize = query
                .get("pageToken")
                .and_then(|p| p.parse().ok())
                .unwrap_or(0);
            let page: Vec<Value> = all.iter().skip(offset).take(page_size).cloned().collect();
            return if offset + page_size < all.len() {
                json_resp(
                    200,
                    &json!({"items": page, "nextPageToken": (offset + page_size).to_string()}),
                )
            } else {
                json_resp(
                    200,
                    &json!({"items": page, "nextSyncToken": format!("v{version}")}),
                )
            };
        }
        if segs.len() == 3 && method == "POST" {
            let mut body: Value = req.body_json().unwrap();
            st.next += 1;
            let id = format!("ev-{}", st.next);
            let etag = st.new_etag();
            body["id"] = json!(id);
            body["etag"] = json!(etag);
            body["status"] = json!("confirmed");
            body["organizer"] = json!({"self": true});
            let v = st.bump();
            let cal = st.cal(&cal_id).unwrap();
            cal.events.insert(id.clone(), body.clone());
            cal.log.push((v, id));
            return json_resp(200, &body);
        }
        if segs.len() != 4 {
            return json_resp(404, &json!({}));
        }
        let if_match = req
            .headers
            .get("if-match")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let ev_id = segs[3].clone();
        if method == "GET" {
            // Google answers a GET of a deleted event with the event, status `cancelled`.
            return match st.cal(&cal_id).unwrap().events.get(&ev_id) {
                Some(cur) => json_resp(200, cur),
                None => json_resp(404, &json!({"error": {"message": "Not Found"}})),
            };
        }
        let patch_cancelled = st.patch_cancelled;
        let etag = st.new_etag();
        let v = st.bump();
        let cal = st.cal(&cal_id).unwrap();
        let Some(cur) = cal.events.get(&ev_id).cloned() else {
            return json_resp(404, &json!({"error": {"message": "Not Found"}}));
        };
        if cur["status"] == "cancelled"
            && (method != "PATCH" || patch_cancelled == PatchCancelled::Gone)
        {
            return json_resp(
                410,
                &json!({"error": {"message": "Resource has been deleted"}}),
            );
        }
        if let Some(m) = &if_match
            && Some(m.as_str()) != cur["etag"].as_str()
        {
            return json_resp(412, &json!({"error": {"message": "Precondition Failed"}}));
        }
        let mut next = cur.clone();
        if method == "PATCH" {
            let patch: Value = req.body_json().unwrap();
            for (k, val) in patch.as_object().unwrap() {
                next[k] = val.clone();
            }
            if cur["status"] == "cancelled" && patch_cancelled == PatchCancelled::StayCancelled {
                next["status"] = json!("cancelled");
            }
        } else {
            next["status"] = json!("cancelled");
        }
        next["etag"] = json!(etag);
        cal.events.insert(ev_id.clone(), next.clone());
        cal.log.push((v, ev_id));
        if method == "DELETE" {
            ResponseTemplate::new(204)
        } else {
            json_resp(200, &next)
        }
    }
}

impl Respond for Fake {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut st = self.0.lock().unwrap();
        let path = req.url.path().to_owned();
        let query: BTreeMap<String, String> = req.url.query_pairs().into_owned().collect();
        if path == "/token" {
            return Self::token(&mut st, req);
        }
        if path == "/auth" {
            let redirect = query.get("redirect_uri").cloned().unwrap_or_default();
            let state = query.get("state").cloned().unwrap_or_default();
            let ok = query.get("code_challenge_method").map(String::as_str) == Some("S256")
                && query
                    .get("scope")
                    .is_some_and(|s| s.contains("calendar.app.created"));
            let code = if ok { "code-123" } else { "bad" };
            return ResponseTemplate::new(302).insert_header(
                "location",
                format!("{redirect}/?code={code}&state={state}").as_str(),
            );
        }
        let authed = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("Bearer at-"));
        if !authed {
            return json_resp(401, &json!({"error": {"message": "Invalid Credentials"}}));
        }
        if path == "/users/me/calendarList" {
            let items: Vec<Value> = st
                .cals
                .iter()
                .map(|c| json!({"id": c.id, "summary": c.summary, "primary": c.primary, "accessRole": c.role}))
                .collect();
            return json_resp(200, &json!({ "items": items }));
        }
        if path == "/calendars" && req.method.as_str() == "POST" {
            let body: Value = req.body_json().unwrap();
            st.next += 1;
            let id = format!("muster-{}@group.example", st.next);
            st.cals.push(FakeCal::new(
                &id,
                body["summary"].as_str().unwrap(),
                false,
                "owner",
            ));
            return json_resp(200, &json!({ "id": id }));
        }
        let segs: Vec<String> = path
            .trim_start_matches('/')
            .split('/')
            .map(decode)
            .collect();
        if segs.len() >= 3 && segs[0] == "calendars" && segs[2] == "events" {
            return Self::events(&mut st, req, &segs, &query);
        }
        json_resp(
            404,
            &json!({"error": {"message": format!("no route {path}")}}),
        )
    }
}

struct Google {
    server: MockServer,
    fake: Fake,
}

impl Google {
    async fn start() -> Self {
        let server = MockServer::start().await;
        let fake = Fake(Arc::new(Mutex::new(FakeState {
            refresh_valid: true,
            ..FakeState::default()
        })));
        {
            let mut st = fake.0.lock().unwrap();
            st.cals.push(FakeCal::new(
                "me@example.com",
                "me@example.com",
                true,
                "owner",
            ));
            st.cals
                .push(FakeCal::new("team@group.example", "Team", false, "reader"));
        }
        Mock::given(wiremock::matchers::any())
            .respond_with(fake.clone())
            .mount(&server)
            .await;
        Self { server, fake }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.fake.0.lock().unwrap()
    }

    /// Add / replace an event remotely (as another client would).
    fn put(&self, cal: &str, mut ev: Value) {
        let mut st = self.st();
        let etag = st.new_etag();
        ev["etag"] = json!(etag);
        if ev.get("status").is_none() {
            ev["status"] = json!("confirmed");
        }
        let v = st.bump();
        let id = ev["id"].as_str().unwrap().to_owned();
        let c = st.cal(cal).unwrap();
        c.events.insert(id.clone(), ev);
        c.log.push((v, id));
    }

    /// Modify an existing event remotely.
    fn modify(&self, cal: &str, id: &str, f: impl FnOnce(&mut Value)) {
        let mut ev = self.st().cal(cal).unwrap().events[id].clone();
        f(&mut ev);
        self.put(cal, ev);
    }

    fn event(&self, cal: &str, id: &str) -> Value {
        self.st().cal(cal).unwrap().events[id].clone()
    }

    fn muster_cal(&self) -> String {
        self.st()
            .cals
            .iter()
            .find(|c| c.summary == "Muster")
            .map(|c| c.id.clone())
            .unwrap()
    }

    async fn requests(&self, method: &str, path_contains: &str) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == method && r.url.path().contains(path_contains))
            .collect()
    }

    async fn event_writes(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| matches!(r.method.as_str(), "POST" | "PATCH" | "DELETE"))
            .filter(|r| r.url.path().contains("/events"))
            .count()
    }
}

fn account(server: &MockServer, workspace: &str, extra: &[(&str, toml::Value)]) -> AccountConfig {
    let mut a = AccountConfig {
        base_url: Some(server.uri()),
        default_workspace: Some(workspace.to_owned()),
        ..AccountConfig::default()
    };
    a.extra.insert(
        "token_url".into(),
        toml::Value::String(format!("{}/token", server.uri())),
    );
    for (k, v) in extra {
        a.extra.insert((*k).to_owned(), v.clone());
    }
    a
}

fn credential() -> String {
    GoogleCredential {
        client_id: "client-example".into(),
        client_secret: Some(CLIENT_SECRET.into()),
        refresh_token: REFRESH.into(),
        access_token: None,
        expires_at: None,
    }
    .to_secret()
    .expose()
    .to_owned()
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    engine: SyncEngine,
    cfg: Config,
}

fn store_with_workspaces() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    store.seed_defaults(t(0)).unwrap();
    for (name, slug) in [("Acme", "acme"), ("Home", "home")] {
        let ws = Workspace::new(name, slug, WorkspaceKind::Company, None, t(0)).unwrap();
        store
            .batch(AuditActor::User, t(0), |b| WorkspacesRepo::create(b, &ws))
            .unwrap();
    }
    let acme = WorkspacesRepo::get_by_slug(store.connection(), "acme")
        .unwrap()
        .unwrap();
    let child = Workspace::new(
        "Client A",
        "client-a",
        WorkspaceKind::Company,
        Some(acme.id),
        t(0),
    )
    .unwrap();
    store
        .batch(AuditActor::User, t(0), |b| {
            WorkspacesRepo::create(b, &child)
        })
        .unwrap();
    (dir, store)
}

fn engine_for(cfg: &Config, secrets: &Arc<dyn SecretStore>) -> SyncEngine {
    SyncEngine::from_config(cfg, secrets)
        .with_jitter(Box::new(FixedJitter(0.5)))
        .with_clock(Box::new(FrozenClock))
}

fn google_secrets(ids: &[&str]) -> Arc<dyn SecretStore> {
    let cred = credential();
    let keys: Vec<String> = ids.iter().map(|id| token_key("google", id)).collect();
    let pairs: Vec<(&str, &str)> = keys.iter().map(|k| (k.as_str(), cred.as_str())).collect();
    Arc::new(MemoryStore::with(&pairs))
}

fn env_with(accounts: Vec<(&str, AccountConfig)>) -> Env {
    let (dir, store) = store_with_workspaces();
    let mut cfg = Config::default();
    let mut integration = ProviderIntegration::default();
    let ids: Vec<&str> = accounts.iter().map(|(id, _)| *id).collect();
    let secrets = google_secrets(&ids);
    for (id, a) in accounts {
        integration.accounts.insert(id.to_owned(), a);
    }
    cfg.integrations.insert("google".into(), integration);
    let engine = engine_for(&cfg, &secrets);
    Env {
        _dir: dir,
        store,
        engine,
        cfg,
    }
}

async fn sync(env: &mut Env, at: i64) -> crate::SyncReport {
    env.engine
        .sync(&mut env.store, &SyncOptions::default(), t(at))
        .await
        .unwrap()
}

async fn drain(env: &mut Env, at: i64) -> crate::SyncReport {
    env.engine
        .drain(&mut env.store, false, t(at))
        .await
        .unwrap()
}

fn ws(store: &Store, slug: &str) -> muster_core::WorkspaceId {
    WorkspacesRepo::get_by_slug(store.connection(), slug)
        .unwrap()
        .unwrap()
        .id
}

fn new_block(store: &mut Store, slug: &str, title: &str, start: i64, mins: i64, at: i64) -> TaskId {
    let w = ws(store, slug);
    let (task, _) = store
        .batch(AuditActor::User, t(at), |b| {
            let mut input = NewTask::new(title, w);
            input.status = TaskStatus::Todo;
            input.start_at = Some(t(start));
            input.end_at = Some(t(start + mins * 60));
            TasksRepo::create(b, input)
        })
        .unwrap();
    task.id
}

fn edit(store: &mut Store, id: TaskId, at: i64, f: impl FnOnce(&mut muster_core::Task)) {
    store
        .batch(AuditActor::User, t(at), |b| {
            let mut task = TasksRepo::get(b.tx(), id)?.unwrap();
            f(&mut task);
            TasksRepo::update(b, &task)
        })
        .unwrap();
}

fn retime(store: &mut Store, id: TaskId, at: i64, start: i64, end: i64) {
    edit(store, id, at, |task| {
        task.start_at = Some(t(start));
        task.end_at = Some(t(end));
    });
}

fn pending(store: &Store) -> Vec<muster_store::OutboxOp> {
    SyncRepo::health(store.connection())
        .unwrap()
        .ops
        .into_iter()
        .filter(|o| o.status == OutboxStatus::Pending)
        .collect()
}

fn task(store: &Store, id: TaskId) -> muster_core::Task {
    TasksRepo::get(store.connection(), id).unwrap().unwrap()
}

fn link(store: &Store, id: TaskId) -> Option<muster_store::TaskBlockLink> {
    CalendarSyncRepo::link_for_task(store.connection(), id).unwrap()
}

fn plus_30m(e: &Event) -> Interval {
    let d = SignedDuration::from_mins(30);
    Interval::new(
        e.start.checked_add(d).unwrap(),
        e.end.checked_add(d).unwrap(),
    )
    .unwrap()
}

// ------------------------------------------------------------------------ OAuth

/// Fake browser: follows the consent redirect back to the loopback listener.
struct TestOpener;

impl BrowserOpener for TestOpener {
    fn open(&self, url: &str) -> Result<(), String> {
        assert!(url.contains("code_challenge="), "PKCE challenge in {url}");
        oauth::FetchOpener.open(url)
    }
}

/// Sends a forged redirect (wrong `state`) to the loopback listener.
struct WrongState;

impl BrowserOpener for WrongState {
    fn open(&self, url: &str) -> Result<(), String> {
        let u = url::Url::parse(url).unwrap();
        let redirect = u
            .query_pairs()
            .find(|(k, _)| k == "redirect_uri")
            .unwrap()
            .1
            .into_owned();
        std::thread::spawn(move || {
            use std::io::Write;
            let addr = redirect.trim_start_matches("http://").to_owned();
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            let _ = s.write_all(b"GET /?code=code-123&state=forged HTTP/1.1\r\nhost: x\r\n\r\n");
        });
        Ok(())
    }
}

#[tokio::test]
async fn oauth_loopback_pkce_code_exchange_and_state_check() {
    let g = Google::start().await;
    let endpoints = Endpoints {
        auth_url: format!("{}/auth", g.server.uri()),
        token_url: format!("{}/token", g.server.uri()),
        api_base: g.server.uri(),
    };
    let client = oauth::parse_client_json(
        r#"{"installed":{"client_id":"client-example","client_secret":"cs-SECRET-client"}}"#,
    )
    .unwrap();
    let done = oauth::authorize(
        &endpoints,
        &client,
        &TestOpener,
        Duration::from_secs(10),
        None,
    )
    .await
    .unwrap();
    assert!(done.redirect_uri.starts_with("http://127.0.0.1:"));
    assert_eq!(done.credential.refresh_token, REFRESH);
    assert_eq!(done.credential.client_id, "client-example");
    let tokens = g.requests("POST", "/token").await;
    assert_eq!(tokens.len(), 1);
    let body = String::from_utf8(tokens[0].body.clone()).unwrap();
    assert!(body.contains("grant_type=authorization_code") && body.contains("code_verifier="));

    let err = oauth::authorize(
        &endpoints,
        &client,
        &WrongState,
        Duration::from_secs(10),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err, oauth::AuthError::StateMismatch);
}

#[tokio::test]
async fn refresh_once_per_engine_and_invalid_grant_marks_auth_expired() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    let r = sync(&mut env, 0).await;
    assert_eq!(r.accounts[0].state, "ok", "{r:?}");
    sync(&mut env, 60).await;
    assert_eq!(
        g.st().refresh_calls,
        1,
        "access token is cached between runs"
    );
    // Every API call carried the refreshed bearer token.
    assert!(!g.requests("GET", "/calendarList").await.is_empty());

    // Revoked refresh token: auth expired, nothing leaks.
    g.st().refresh_valid = false;
    let mut fresh = engine_for(&env.cfg, &google_secrets(&["work"]));
    let r = fresh
        .sync(&mut env.store, &SyncOptions::default(), t(120))
        .await
        .unwrap();
    assert_eq!(r.accounts[0].state, "auth_expired");
    let err = r.accounts[0].error.clone().unwrap();
    assert!(
        err.contains("invalid_grant") && err.contains("muster auth google work"),
        "{err}"
    );
    let dump = serde_json::to_string(&SyncRepo::health(env.store.connection()).unwrap()).unwrap();
    for secret in [REFRESH, CLIENT_SECRET] {
        assert!(!dump.contains(secret) && !err.contains(secret));
    }
}

// ------------------------------------------------------------------------- pull

#[tokio::test]
async fn two_accounts_pull_incrementally_with_sync_tokens() {
    let work = Google::start().await;
    let home = Google::start().await;
    work.put(
        "me@example.com",
        json!({"id": "w1", "summary": "Standup", "start": {"dateTime": "2027-01-15T09:00:00Z"}, "end": {"dateTime": "2027-01-15T09:15:00Z"}, "organizer": {"self": true}, "hangoutLink": "https://meet.example/abc"}),
    );
    work.put(
        "team@group.example",
        json!({"id": "t1", "summary": "Team offsite", "start": {"date": "2027-01-20"}, "end": {"date": "2027-01-21"}}),
    );
    home.put(
        "me@example.com",
        json!({"id": "h1", "summary": "Dentist", "start": {"dateTime": "2027-01-16T15:00:00+01:00"}, "end": {"dateTime": "2027-01-16T16:00:00+01:00"}, "organizer": {"email": "clinic@example.com"}}),
    );
    let mut env = env_with(vec![
        ("home", account(&home.server, "home", &[])),
        ("work", account(&work.server, "acme", &[])),
    ]);
    let r = sync(&mut env, 0).await;
    assert!(r.accounts.iter().all(|a| a.state == "ok"), "{r:?}");

    let cals = CalendarSyncRepo::list_calendars(env.store.connection()).unwrap();
    // primary + Muster enabled, Team opt-in (disabled) on each account; Muster auto-created.
    assert_eq!(cals.len(), 6);
    for c in &cals {
        assert_eq!(c.enabled, c.is_primary || c.name == "Muster", "{c:?}");
    }
    let creates = work.requests("POST", "/calendars").await;
    assert_eq!(
        creates
            .iter()
            .filter(|r| r.url.path() == "/calendars")
            .count(),
        1
    );

    let events = TimeBlocksRepo::list_events(env.store.connection()).unwrap();
    let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Standup", "Dentist"], "team calendar is opt-in");
    assert_eq!(events[0].workspace_id, ws(&env.store, "acme"));
    assert_eq!(
        events[0].meet_url.as_deref(),
        Some("https://meet.example/abc")
    );
    assert_eq!(events[1].workspace_id, ws(&env.store, "home"));
    assert_eq!(
        events[1].start,
        "2027-01-16T14:00:00Z".parse::<Timestamp>().unwrap()
    );

    // Second pull: syncToken (no window), applying a change and a remote delete.
    work.modify("me@example.com", "w1", |e| {
        e["summary"] = json!("Standup (moved)");
    });
    home.modify("me@example.com", "h1", |e| e["status"] = json!("cancelled"));
    let r = sync(&mut env, 200).await;
    assert!(r.accounts.iter().all(|a| a.state == "ok"), "{r:?}");
    let titles: Vec<String> = TimeBlocksRepo::list_events(env.store.connection())
        .unwrap()
        .into_iter()
        .map(|e| e.title)
        .collect();
    assert_eq!(titles, ["Standup (moved)"]);
    let gets = work
        .requests("GET", "/calendars/me%40example.com/events")
        .await;
    assert!(gets[0].url.query().unwrap().contains("timeMin"));
    let last = gets.last().unwrap().url.query().unwrap().to_owned();
    assert!(last.contains("syncToken=") && !last.contains("timeMin"));
}

#[tokio::test]
async fn gone_410_clears_the_calendar_and_resyncs_with_paging() {
    let g = Google::start().await;
    for i in 0..5 {
        g.put(
            "me@example.com",
            json!({"id": format!("e{i}"), "summary": format!("E{i}"), "start": {"dateTime": format!("2027-01-1{i}T09:00:00Z")}, "end": {"dateTime": format!("2027-01-1{i}T10:00:00Z")}}),
        );
    }
    g.st().page_size = 2;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    assert_eq!(
        TimeBlocksRepo::list_events(env.store.connection())
            .unwrap()
            .len(),
        5
    );

    // While the token is invalid, an event disappears without a tombstone.
    g.st().cal("me@example.com").unwrap().events.remove("e3");
    g.st().gone = Some("me@example.com".into());
    let r = sync(&mut env, 200).await;
    assert_eq!(r.accounts[0].state, "ok", "{r:?}");
    let ids: Vec<String> = TimeBlocksRepo::list_events(env.store.connection())
        .unwrap()
        .into_iter()
        .map(|e| e.provider_id)
        .collect();
    assert_eq!(ids, ["e0", "e1", "e2", "e4"]);
    let cal = CalendarSyncRepo::get_calendar(env.store.connection(), "google:work:me@example.com")
        .unwrap()
        .unwrap();
    assert!(cal.sync_token.is_some(), "a fresh token after the resync");
}

#[tokio::test]
async fn visible_and_blocks_planner_flags_apply_per_calendar() {
    let g = Google::start().await;
    g.put(
        "team@group.example",
        json!({"id": "t1", "summary": "Team review", "start": {"dateTime": "2027-01-15T13:00:00Z"}, "end": {"dateTime": "2027-01-15T14:00:00Z"}}),
    );
    g.put(
        "me@example.com",
        json!({"id": "p1", "summary": "Lunch", "start": {"dateTime": "2027-01-15T12:00:00Z"}, "end": {"dateTime": "2027-01-15T13:00:00Z"}}),
    );
    let mut calendars = toml::Table::new();
    let mut team = toml::Table::new();
    team.insert("enabled".into(), true.into());
    team.insert("visible".into(), false.into());
    calendars.insert("team@group.example".into(), team.into());
    let mut primary = toml::Table::new();
    primary.insert("blocks_planner".into(), false.into());
    calendars.insert("primary".into(), primary.into());
    let mut env = env_with(vec![(
        "work",
        account(&g.server, "acme", &[("calendars", calendars.into())]),
    )]);
    sync(&mut env, 0).await;
    let all = TimeBlocksRepo::list_events(env.store.connection()).unwrap();
    let team = all.iter().find(|e| e.provider_id == "t1").unwrap();
    assert!(
        !team.visible && team.blocks_planner,
        "hidden but still busy for the planner"
    );
    let lunch = all.iter().find(|e| e.provider_id == "p1").unwrap();
    assert!(lunch.visible && !lunch.blocks_planner);
    // Display read paths hide invisible calendars.
    let shown = EventsRepo::list_range(env.store.connection(), t(-86_400), t(86_400 * 10)).unwrap();
    assert!(shown.iter().all(|e| e.provider_id != "t1"));
    assert!(shown.iter().any(|e| e.provider_id == "p1"));
}

// ------------------------------------------------------------------- time blocks

#[tokio::test]
async fn time_block_push_is_debounced_single_and_uses_if_match() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let id = new_block(&mut env.store, "acme", "Write report", 3600, 60, 10);
    // Rapid nudges within the debounce coalesce into the one pending op.
    retime(&mut env.store, id, 11, 4500, 8100);
    retime(&mut env.store, id, 12, 4500, 9900);
    assert_eq!(pending(&env.store).len(), 1);
    assert_eq!(pending(&env.store)[0].account_id.as_deref(), Some("work"));
    let r = drain(&mut env, 13).await;
    assert_eq!(r.pushed(), 0, "still inside the 2 s debounce");
    let r = drain(&mut env, 14).await;
    assert_eq!(r.pushed(), 1);
    let posts = g.requests("POST", "/events").await;
    assert_eq!(posts.len(), 1);
    let body: Value = posts[0].body_json().unwrap();
    let muster = g.muster_cal();
    assert!(
        posts[0].url.path().contains(&muster.replace('@', "%40")),
        "default target is the Muster calendar"
    );
    assert_eq!(body["summary"], "Write report");
    assert_eq!(body["description"], "");
    assert_eq!(body["start"]["dateTime"], t(4500).to_string());
    assert_eq!(body["end"]["dateTime"], t(9900).to_string());
    assert_eq!(body["reminders"]["useDefault"], false);
    assert_eq!(body["transparency"], "opaque");
    assert_eq!(body["visibility"], "default");
    assert_eq!(
        body["extendedProperties"]["private"]["muster_task_id"],
        id.to_string()
    );
    assert_eq!(
        body["extendedProperties"]["private"]["muster_workspace"],
        "acme"
    );
    assert!(body.get("recurrence").is_none());
    let l = link(&env.store, id).unwrap();

    // Move: one PATCH with If-Match of the stored etag.
    retime(&mut env.store, id, 20, 7200, 9000);
    drain(&mut env, 23).await;
    let patches = g.requests("PATCH", "/events/").await;
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0]
            .headers
            .get("if-match")
            .unwrap()
            .to_str()
            .unwrap(),
        l.etag.as_deref().unwrap()
    );
    let ev = g.event(&muster, &l.event_id);
    assert_eq!(ev["start"]["dateTime"], t(7200).to_string());
    assert_ne!(
        link(&env.store, id).unwrap().etag,
        l.etag,
        "new etag stored"
    );
    // A pull does not echo our own write back.
    sync(&mut env, 200).await;
    assert_eq!(task(&env.store, id).start_at, Some(t(7200)));
    assert!(pending(&env.store).is_empty());
    assert_eq!(g.requests("PATCH", "/events/").await.len(), 1);
}

#[tokio::test]
async fn conflict_412_pauses_then_keep_local_and_keep_remote_resolve() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let id = new_block(&mut env.store, "acme", "Deep work", 3600, 60, 10);
    drain(&mut env, 20).await;
    let l = link(&env.store, id).unwrap();
    let muster = g.muster_cal();

    // Remote edit we have not pulled yet + a local move: the PATCH gets 412.
    g.modify(&muster, &l.event_id, |e| {
        e["start"]["dateTime"] = json!(t(5400).to_string());
    });
    retime(&mut env.store, id, 30, 7200, 10_800);
    let r = drain(&mut env, 40).await;
    assert_eq!(r.accounts[0].conflicts, 1, "{r:?}");
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].entity_id, id.to_string());
    assert_eq!(drain(&mut env, 60).await.pushed(), 0, "paused");

    // Keep Local: re-push without If-Match, overriding the remote.
    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepLocal,
        t(70),
    )
    .unwrap();
    env.engine.drain(&mut env.store, true, t(71)).await.unwrap();
    let patches = g.requests("PATCH", "/events/").await;
    assert!(patches.last().unwrap().headers.get("if-match").is_none());
    assert_eq!(
        g.event(&muster, &l.event_id)["start"]["dateTime"],
        t(7200).to_string()
    );

    // Second conflict, detected by the pull (newer etag while a push is pending), resolved
    // with Keep Remote: the next pull applies the remote time.
    g.modify(&muster, &l.event_id, |e| {
        e["start"]["dateTime"] = json!(t(14_400).to_string());
        e["end"]["dateTime"] = json!(t(18_000).to_string());
    });
    edit(&mut env.store, id, 100, |task| {
        task.title = "Deep work (renamed)".into();
    });
    sync(&mut env, 101).await;
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(
        task(&env.store, id).start_at,
        Some(t(7200)),
        "paused, not applied"
    );
    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepRemote,
        t(110),
    )
    .unwrap();
    sync(&mut env, 400).await;
    let after = task(&env.store, id);
    assert_eq!(
        (after.start_at, after.end_at),
        (Some(t(14_400)), Some(t(18_000)))
    );
    assert_eq!(
        after.title, "Deep work (renamed)",
        "titles never flow Google -> Muster"
    );
}

#[tokio::test]
async fn lifecycle_transitions_follow_spec() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let muster = g.muster_cal();
    let id = new_block(&mut env.store, "acme", "Review PR", 3600, 30, 10);
    drain(&mut env, 20).await;
    let ev_id = link(&env.store, id).unwrap().event_id;

    // done -> "✓ " prefix (kept as history); reopen strips it.
    edit(&mut env.store, id, 30, |task| {
        task.status = TaskStatus::Done
    });
    drain(&mut env, 40).await;
    assert_eq!(g.event(&muster, &ev_id)["summary"], "✓ Review PR");
    edit(&mut env.store, id, 50, |task| {
        task.status = TaskStatus::Todo
    });
    drain(&mut env, 60).await;
    assert_eq!(g.event(&muster, &ev_id)["summary"], "Review PR");

    // Trash deletes the event; restore while scheduled recreates it.
    env.store
        .batch(AuditActor::User, t(70), |b| TasksRepo::soft_delete(b, id))
        .unwrap();
    drain(&mut env, 80).await;
    assert_eq!(g.event(&muster, &ev_id)["status"], "cancelled");
    assert!(link(&env.store, id).is_none());
    env.store
        .batch(AuditActor::User, t(90), |b| TasksRepo::restore(b, id))
        .unwrap();
    drain(&mut env, 100).await;
    let recreated = link(&env.store, id).unwrap().event_id;
    assert_ne!(recreated, ev_id);

    // Unschedule deletes the event.
    edit(&mut env.store, id, 110, |task| {
        task.start_at = None;
        task.end_at = None;
    });
    drain(&mut env, 120).await;
    assert_eq!(g.event(&muster, &recreated)["status"], "cancelled");

    // cancelled: future block deleted, past block left as history.
    let future = new_block(&mut env.store, "acme", "Future", 7200, 30, 130);
    let past = new_block(&mut env.store, "acme", "Past", 140, 1, 130);
    drain(&mut env, 135).await;
    let fe = link(&env.store, future).unwrap().event_id;
    let pe = link(&env.store, past).unwrap().event_id;
    let writes_before = g.event_writes().await;
    edit(&mut env.store, future, 300, |task| {
        task.status = TaskStatus::Cancelled;
    });
    edit(&mut env.store, past, 300, |task| {
        task.status = TaskStatus::Cancelled;
    });
    drain(&mut env, 310).await;
    assert_eq!(g.event(&muster, &fe)["status"], "cancelled");
    assert_eq!(g.event(&muster, &pe)["status"], "confirmed");
    assert_eq!(
        g.event_writes().await,
        writes_before + 1,
        "no request for the past block"
    );

    // Remote delete unschedules the local task without deleting or cancelling it.
    let remote = new_block(&mut env.store, "acme", "Remote delete", 9000, 30, 400);
    drain(&mut env, 410).await;
    let re = link(&env.store, remote).unwrap().event_id;
    g.modify(&muster, &re, |e| e["status"] = json!("cancelled"));
    sync(&mut env, 500).await;
    let tk = task(&env.store, remote);
    assert_eq!(
        (tk.start_at, tk.end_at, tk.status, tk.deleted_at),
        (None, None, TaskStatus::Todo, None)
    );
    assert!(
        pending(&env.store).is_empty(),
        "sync writes never echo into the outbox"
    );

    // Remote move applies (time is two-way); the remote title does not.
    let moved = new_block(&mut env.store, "acme", "Remote move", 9000, 30, 600);
    drain(&mut env, 610).await;
    let me = link(&env.store, moved).unwrap().event_id;
    g.modify(&muster, &me, |e| {
        e["start"]["dateTime"] = json!(t(12_000).to_string());
        e["end"]["dateTime"] = json!(t(13_800).to_string());
        e["summary"] = json!("Renamed remotely");
    });
    sync(&mut env, 700).await;
    let tk = task(&env.store, moved);
    assert_eq!((tk.start_at, tk.end_at), (Some(t(12_000)), Some(t(13_800))));
    assert_eq!(tk.title, "Remote move");
}

#[tokio::test]
async fn cross_account_move_migrates_future_blocks_only() {
    let work = Google::start().await;
    let home = Google::start().await;
    let mut env = env_with(vec![
        ("home", account(&home.server, "home", &[])),
        ("work", account(&work.server, "acme", &[])),
    ]);
    sync(&mut env, 0).await;
    let id = new_block(&mut env.store, "acme", "Plan", 3600, 30, 10);
    let past = new_block(&mut env.store, "acme", "Done earlier", 20, 1, 10);
    drain(&mut env, 15).await;
    let old = link(&env.store, id).unwrap();
    let home_ws = ws(&env.store, "home");
    edit(&mut env.store, id, 200, |task| task.workspace_id = home_ws);
    edit(&mut env.store, past, 200, |task| {
        task.workspace_id = home_ws
    });
    drain(&mut env, 210).await;
    assert_eq!(
        work.event(&work.muster_cal(), &old.event_id)["status"],
        "cancelled"
    );
    let new = link(&env.store, id).unwrap();
    assert_eq!(new.account_id, "home");
    assert_eq!(
        home.event(&home.muster_cal(), &new.event_id)["summary"],
        "Plan"
    );
    // The past block stays on the old account as history.
    let p = link(&env.store, past).unwrap();
    assert_eq!(p.account_id, "work");
    assert_eq!(
        work.event(&work.muster_cal(), &p.event_id)["status"],
        "confirmed"
    );
    assert_eq!(home.requests("POST", "/events").await.len(), 1);
}

/// A-3 (ticket 26): blocks created before the account's first sync (no binding yet, so the
/// write hook queued nothing) are pushed by that first sync, plain or `--full`, exactly once.
/// Past blocks, cancelled blocks and blocks in unbound workspaces stay local.
#[tokio::test]
async fn a3_blocks_created_before_the_first_sync_are_pushed_once() {
    for full in [false, true] {
        let g = Google::start().await;
        let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
        // Before any sync: no binding, so the write hook queues nothing.
        let early = new_block(&mut env.store, "acme", "Early block", 3600, 60, 10);
        let child = new_block(&mut env.store, "client-a", "Child block", 7200, 30, 10);
        let past = new_block(&mut env.store, "acme", "Already over", 20, 1, 10);
        let cancelled = new_block(&mut env.store, "acme", "Called off", 9000, 30, 10);
        edit(&mut env.store, cancelled, 11, |task| {
            task.status = TaskStatus::Cancelled;
        });
        let unbound = new_block(&mut env.store, "home", "Local only", 3600, 30, 10);
        assert!(
            pending(&env.store).is_empty(),
            "nothing queued before binding"
        );

        let opts = SyncOptions {
            full,
            flush: true,
            ..SyncOptions::default()
        };
        let r = env
            .engine
            .sync(&mut env.store, &opts, t(120))
            .await
            .unwrap();
        assert_eq!(r.accounts[0].state, "ok", "{r:?}");
        assert_eq!(r.pushed(), 2, "full = {full}: {r:?}");
        let posts = g.requests("POST", "/events").await;
        assert_eq!(posts.len(), 2, "full = {full}");
        let muster = g.muster_cal();
        for (id, title) in [(early, "Early block"), (child, "Child block")] {
            let l = link(&env.store, id).unwrap_or_else(|| panic!("{title} linked"));
            assert_eq!(l.account_id, "work");
            assert_eq!(g.event(&muster, &l.event_id)["summary"], title);
        }
        for id in [past, cancelled, unbound] {
            assert!(link(&env.store, id).is_none());
        }
        assert!(pending(&env.store).is_empty());

        // Later syncs (plain and full) never push the same blocks again.
        sync(&mut env, 200).await;
        let again = SyncOptions {
            full: true,
            flush: true,
            ..SyncOptions::default()
        };
        env.engine
            .sync(&mut env.store, &again, t(300))
            .await
            .unwrap();
        drain(&mut env, 400).await;
        assert_eq!(
            g.event_writes().await,
            2,
            "full = {full}: no duplicate push"
        );
        assert!(pending(&env.store).is_empty());
    }
}

#[tokio::test]
async fn child_workspace_inherits_binding_and_override_targets_primary() {
    let g = Google::start().await;
    let mut wc = toml::Table::new();
    wc.insert("client-a".into(), "primary".into());
    let mut env = env_with(vec![(
        "work",
        account(&g.server, "acme", &[("workspace_calendars", wc.into())]),
    )]);
    sync(&mut env, 0).await;
    let child = new_block(&mut env.store, "client-a", "Client call prep", 3600, 30, 10);
    let unbound = new_block(&mut env.store, "personal", "Local only", 3600, 30, 10);
    drain(&mut env, 20).await;
    let posts = g.requests("POST", "/events").await;
    assert_eq!(posts.len(), 1, "unlinked workspaces stay local-only");
    assert!(posts[0].url.path().contains("me%40example.com"));
    assert!(link(&env.store, child).is_some());
    assert!(link(&env.store, unbound).is_none());
}

#[tokio::test]
async fn recurring_task_pushes_only_the_current_instance_without_rrule() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let w = ws(&env.store, "acme");
    let (id, _) = env
        .store
        .batch(AuditActor::User, t(10), |b| {
            let series = b.create_recurrence_series(
                "FREQ=DAILY",
                muster_core::RecurrenceMode::Fixed,
                t(3600),
            )?;
            let mut input = NewTask::new("Daily review", w);
            input.status = TaskStatus::Todo;
            input.series_id = Some(series);
            input.start_at = Some(t(3600));
            input.end_at = Some(t(5400));
            TasksRepo::create(b, input).map(|t| t.id)
        })
        .unwrap();
    drain(&mut env, 20).await;
    let posts = g.requests("POST", "/events").await;
    assert_eq!(posts.len(), 1);
    let raw = String::from_utf8(posts[0].body.clone()).unwrap();
    assert!(
        !raw.contains("recurrence") && !raw.contains("RRULE"),
        "{raw}"
    );
    assert!(link(&env.store, id).is_some());
}

#[tokio::test]
async fn plain_events_are_organizer_only_and_created_on_the_target_calendar() {
    let g = Google::start().await;
    g.put(
        "me@example.com",
        json!({"id": "mine", "summary": "My 1:1", "start": {"dateTime": "2027-01-15T10:00:00Z"}, "end": {"dateTime": "2027-01-15T10:30:00Z"}, "organizer": {"self": true}}),
    );
    g.put(
        "me@example.com",
        json!({"id": "invite", "summary": "All hands", "start": {"dateTime": "2027-01-15T11:00:00Z"}, "end": {"dateTime": "2027-01-15T12:00:00Z"}, "organizer": {"email": "lead@example.com"}}),
    );
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let events = TimeBlocksRepo::list_events(env.store.connection()).unwrap();
    let own = events
        .iter()
        .find(|e| e.provider_id == "mine")
        .unwrap()
        .clone();
    let inv = events
        .iter()
        .find(|e| e.provider_id == "invite")
        .unwrap()
        .clone();

    // Someone else's invite is read-only.
    let err = env
        .store
        .batch(AuditActor::User, t(10), |b| {
            TimeBlocksRepo::set_event_block(b, inv.id, plus_30m(&inv))
        })
        .unwrap_err();
    assert!(err.to_string().contains("organizer"), "{err}");
    let err = env
        .store
        .batch(AuditActor::User, t(10), |b| EventsRepo::delete(b, inv.id))
        .unwrap_err();
    assert!(err.to_string().contains("organizer"));

    // Our own event moves with If-Match.
    let etag = own.etag.clone().unwrap();
    env.store
        .batch(AuditActor::User, t(10), |b| {
            TimeBlocksRepo::set_event_block(b, own.id, plus_30m(&own))
        })
        .unwrap();
    drain(&mut env, 20).await;
    let patches = g.requests("PATCH", "/events/mine").await;
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0]
            .headers
            .get("if-match")
            .unwrap()
            .to_str()
            .unwrap(),
        etag
    );
    assert_eq!(
        g.event("me@example.com", "mine")["start"]["dateTime"],
        "2027-01-15T10:30:00Z"
    );

    // A new plain event in a bound workspace is created on the writable target calendar.
    let acme = ws(&env.store, "acme");
    let (created, _) = env
        .store
        .batch(AuditActor::User, t(30), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: acme,
                    title: "Focus".into(),
                    block: Interval::new(t(3600), t(7200)).unwrap(),
                    meet_url: None,
                },
            )
        })
        .unwrap();
    drain(&mut env, 40).await;
    let muster = g.muster_cal();
    let posts = g
        .requests(
            "POST",
            &format!("/calendars/{}", muster.replace('@', "%40")),
        )
        .await;
    assert_eq!(posts.len(), 1);
    let stored = EventsRepo::get(env.store.connection(), created.id)
        .unwrap()
        .unwrap();
    assert!(stored.etag.is_some() && stored.provider_id.starts_with("ev-"));
}

#[tokio::test]
async fn planner_rows_are_not_duplicated_and_account_less_rows_are_adopted() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let w = ws(&env.store, "acme");
    let (task_id, _) = env
        .store
        .batch(AuditActor::User, t(40), |b| {
            let mut input = NewTask::new("Planned", w);
            input.status = TaskStatus::Todo;
            TasksRepo::create(b, input).map(|t| t.id)
        })
        .unwrap();
    env.store
        .batch(AuditActor::User, t(41), |b| {
            PlanBlocksRepo::apply(
                b,
                &[PlannedBlock {
                    task_id,
                    block: Interval::new(t(10_800), t(12_600)).unwrap(),
                    scheduled_for: "2027-01-15".parse().unwrap(),
                }],
            )
        })
        .unwrap();
    let ops = pending(&env.store);
    assert_eq!(
        ops.iter()
            .filter(|o| o.entity_id == task_id.to_string())
            .count(),
        1,
        "one row, not two"
    );
    // A pre-ticket-17 planner row (no account) is adopted on the next pull and pushed.
    env.store
        .connection()
        .execute(
            "UPDATE sync_outbox SET account_id = NULL WHERE entity_id = ?1",
            [task_id.to_string()],
        )
        .unwrap();
    let opts = SyncOptions {
        flush: true,
        manual: true,
        ..SyncOptions::default()
    };
    env.engine
        .sync(&mut env.store, &opts, t(100))
        .await
        .unwrap();
    assert!(link(&env.store, task_id).is_some(), "planner block pushed");
}

#[tokio::test]
async fn pull_detected_conflict_on_pending_plain_event() {
    let g = Google::start().await;
    g.put(
        "me@example.com",
        json!({"id": "mine", "summary": "Sync", "start": {"dateTime": "2027-01-15T10:00:00Z"}, "end": {"dateTime": "2027-01-15T10:30:00Z"}, "organizer": {"self": true}}),
    );
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let ev = TimeBlocksRepo::list_events(env.store.connection())
        .unwrap()
        .remove(0);
    env.store
        .batch(AuditActor::User, t(10), |b| {
            TimeBlocksRepo::set_event_block(b, ev.id, Interval::new(t(3600), t(5400)).unwrap())
        })
        .unwrap();
    g.modify("me@example.com", "mine", |e| {
        e["summary"] = json!("Sync (remote)");
    });
    // Within the debounce: the pull sees the newer etag first.
    sync(&mut env, 11).await;
    let c = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].entity_type, "event");
    assert!(g.requests("PATCH", "/events/mine").await.is_empty());
}

// ------------------------------------------------------------------ ICS + cadence

#[tokio::test]
async fn ics_subscription_polls_on_its_own_cadence_read_only() {
    let server = MockServer::start().await;
    let feed = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:hol-1\r\nDTSTART;VALUE=DATE:20270118\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let hits = Arc::new(Mutex::new(0_usize));
    let h = hits.clone();
    Mock::given(wiremock::matchers::path("/h.ics"))
        .respond_with(move |req: &Request| {
            *h.lock().unwrap() += 1;
            if req
                .headers
                .get("if-none-match")
                .and_then(|v| v.to_str().ok())
                == Some("\"v1\"")
            {
                ResponseTemplate::new(304)
            } else {
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v1\"")
                    .set_body_raw(feed, "text/calendar")
            }
        })
        .mount(&server)
        .await;
    let (_dir, mut store) = store_with_workspaces();
    let mut cfg = Config::default();
    let mut acct = AccountConfig::default();
    acct.extra
        .insert("url".into(), format!("{}/h.ics", server.uri()).into());
    acct.extra.insert("blocks_planner".into(), false.into());
    let mut integ = ProviderIntegration::default();
    integ.accounts.insert("holidays".into(), acct);
    cfg.integrations.insert("ics".into(), integ);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let mut engine = engine_for(&cfg, &secrets).with_cadence(Cadence::Daemon);
    assert_eq!(
        engine.min_pull_interval(Cadence::Daemon),
        Some(Duration::from_secs(3600))
    );
    let opts = SyncOptions::default();
    let r = engine.sync(&mut store, &opts, t(0)).await.unwrap();
    assert_eq!(r.accounts[0].state, "ok", "no credential needed: {r:?}");
    let ev = TimeBlocksRepo::list_events(store.connection()).unwrap();
    assert_eq!(ev.len(), 1);
    assert!(ev[0].all_day && !ev[0].blocks_planner && ev[0].visible);
    // Injected clock: 59 min later nothing is fetched, 60 min later a conditional GET.
    engine.sync(&mut store, &opts, t(59 * 60)).await.unwrap();
    assert_eq!(*hits.lock().unwrap(), 1);
    engine.sync(&mut store, &opts, t(60 * 60)).await.unwrap();
    assert_eq!(*hits.lock().unwrap(), 2);
    assert_eq!(
        TimeBlocksRepo::list_events(store.connection())
            .unwrap()
            .len(),
        1,
        "304 keeps events"
    );
    // Manual `muster sync` ignores the cadence.
    let manual = SyncOptions {
        manual: true,
        ..SyncOptions::default()
    };
    engine
        .sync(&mut store, &manual, t(60 * 60 + 1))
        .await
        .unwrap();
    assert_eq!(*hits.lock().unwrap(), 3);
    // Read-only: edits are refused.
    let id: EventId = ev[0].id;
    let err = store
        .batch(AuditActor::User, t(10), |b| EventsRepo::delete(b, id))
        .unwrap_err();
    assert!(err.to_string().contains("read-only"));
}

#[tokio::test]
async fn google_cadence_two_minutes_in_tui_ten_in_daemon() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    assert_eq!(
        env.engine.min_pull_interval(Cadence::Tui),
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        env.engine.min_pull_interval(Cadence::Daemon),
        Some(Duration::from_secs(600))
    );
    env.engine.set_cadence(Cadence::Tui);
    sync(&mut env, 0).await;
    assert_eq!(g.requests("GET", "/users/me/calendarList").await.len(), 1);
    let r = sync(&mut env, 119).await;
    assert_eq!(r.accounts[0].state, "skipped");
    assert_eq!(g.requests("GET", "/users/me/calendarList").await.len(), 1);
    sync(&mut env, 120).await;
    assert_eq!(g.requests("GET", "/users/me/calendarList").await.len(), 2);
}

// ------------------------------------------------------------ ticket 28 P-66 / P-69

/// Shared setup: a pushed block, then a remote delete (tombstone) and a local move that is
/// still pending when the pull runs.
async fn deleted_remotely_while_a_move_is_pending() -> (Google, Env, TaskId, String) {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let id = new_block(&mut env.store, "acme", "Deep work", 3600, 60, 10);
    drain(&mut env, 20).await;
    let l = link(&env.store, id).unwrap();
    let muster = g.muster_cal();
    g.modify(&muster, &l.event_id, |e| e["status"] = json!("cancelled"));
    retime(&mut env.store, id, 30, 7200, 10_800);
    sync(&mut env, 31).await;
    (g, env, id, l.event_id)
}

/// P-66: a remote delete of a linked block while a local move is pending is a two-sided
/// conflict (SPEC §8.2), not a silent unschedule. Keep Local re-creates the event at the local
/// time.
#[tokio::test]
async fn p66_remote_delete_with_a_pending_move_conflicts_and_keep_local_recreates() {
    let (g, mut env, id, old_event) = deleted_remotely_while_a_move_is_pending().await;
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1, "a conflict, not a silent unschedule");
    assert_eq!(conflicts[0].entity_id, id.to_string());
    assert!(conflicts[0].summary.contains("deleted"), "{conflicts:?}");
    let kept = task(&env.store, id);
    assert_eq!(
        (kept.start_at, kept.end_at),
        (Some(t(7200)), Some(t(10_800))),
        "the local move is kept while the conflict is open"
    );
    assert!(link(&env.store, id).is_some());
    assert_eq!(drain(&mut env, 60).await.pushed(), 0, "paused");

    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepLocal,
        t(70),
    )
    .unwrap();
    env.engine.drain(&mut env.store, true, t(71)).await.unwrap();
    let l = link(&env.store, id).expect("re-created block is linked");
    assert_ne!(
        l.event_id, old_event,
        "a new event replaces the deleted one"
    );
    let ev = g.event(&g.muster_cal(), &l.event_id);
    assert_eq!(ev["status"], "confirmed");
    assert_eq!(ev["start"]["dateTime"], t(7200).to_string());
    assert_eq!(task(&env.store, id).start_at, Some(t(7200)));
}

/// P-66 + P-69: Keep Remote on a remote delete re-reads the calendar; the full listing no
/// longer has the event, so the task is unscheduled (not deleted) and the link dropped.
#[tokio::test]
async fn p66_remote_delete_with_a_pending_move_keep_remote_unschedules() {
    let (_g, mut env, id, _old) = deleted_remotely_while_a_move_is_pending().await;
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1);
    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepRemote,
        t(70),
    )
    .unwrap();
    sync(&mut env, 400).await;
    let after = task(&env.store, id);
    assert_eq!((after.start_at, after.end_at), (None, None));
    assert!(!after.is_deleted() && after.status.is_open());
    assert!(link(&env.store, id).is_none());
    assert!(pending(&env.store).is_empty());
}

/// P-69: a linked block that vanished with no tombstone (here: deleted while the sync token
/// was invalid, so the `410 Gone` resync lists the calendar without it) unschedules its task.
/// A vanished block with a pending local move becomes a conflict instead (P-66), and a linked
/// block outside the listed window is left alone.
#[tokio::test]
async fn p69_a_linked_block_missing_from_a_full_listing_unschedules_its_task() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let gone = new_block(&mut env.store, "acme", "Gone block", 3600, 60, 10);
    let moved = new_block(&mut env.store, "acme", "Moved block", 7200, 60, 10);
    // Beyond the 180-day window of the full listing.
    let far = new_block(&mut env.store, "acme", "Far block", 200 * 86_400, 60, 10);
    drain(&mut env, 20).await;
    let muster = g.muster_cal();
    for id in [gone, moved, far] {
        let l = link(&env.store, id).unwrap();
        g.st().cal(&muster).unwrap().events.remove(&l.event_id);
    }
    retime(&mut env.store, moved, 30, 9000, 12_600);
    g.st().gone = Some(muster.clone());
    let r = sync(&mut env, 31).await;
    assert_eq!(r.accounts[0].state, "ok", "{r:?}");
    let after = task(&env.store, gone);
    assert_eq!((after.start_at, after.end_at), (None, None), "unscheduled");
    assert!(
        !after.is_deleted() && after.status.is_open(),
        "never deleted"
    );
    assert!(link(&env.store, gone).is_none());
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].entity_id, moved.to_string());
    assert_eq!(task(&env.store, moved).start_at, Some(t(9000)));
    assert!(
        link(&env.store, far).is_some(),
        "outside the window: unknown, kept"
    );
    assert_eq!(task(&env.store, far).start_at, Some(t(200 * 86_400)));
}

/// t28e R1-2 (P-69): a linked block that moved remotely out of the listed window is missing
/// from the full listing but not deleted. The provider asks for the event and applies the
/// move; only a block that is really gone (404 here) is unscheduled.
#[tokio::test]
async fn r1_2_a_block_moved_out_of_the_window_is_moved_not_unscheduled() {
    let g = Google::start().await;
    g.st().window_filter = true;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let moved = new_block(&mut env.store, "acme", "Moved far", 3600, 60, 10);
    let gone = new_block(&mut env.store, "acme", "Gone block", 7200, 60, 10);
    drain(&mut env, 20).await;
    let muster = g.muster_cal();
    let moved_link = link(&env.store, moved).unwrap();
    let far = 210 * 86_400;
    g.modify(&muster, &moved_link.event_id, |e| {
        e["start"]["dateTime"] = json!(t(far).to_string());
        e["end"]["dateTime"] = json!(t(far + 3600).to_string());
    });
    let gone_link = link(&env.store, gone).unwrap();
    g.st()
        .cal(&muster)
        .unwrap()
        .events
        .remove(&gone_link.event_id);
    g.st().gone = Some(muster.clone());
    let r = sync(&mut env, 31).await;
    assert_eq!(r.accounts[0].state, "ok", "{r:?}");
    let after = task(&env.store, moved);
    assert_eq!(
        (after.start_at, after.end_at),
        (Some(t(far)), Some(t(far + 3600))),
        "applied as a move"
    );
    let l = link(&env.store, moved).expect("still linked");
    assert_eq!(l.event_id, moved_link.event_id);
    assert_eq!(g.event(&muster, &l.event_id)["status"], "confirmed");
    assert_eq!(
        task(&env.store, gone).start_at,
        None,
        "really gone: unscheduled"
    );
    assert!(link(&env.store, gone).is_none());
    assert!(
        SyncRepo::open_conflicts(env.store.connection())
            .unwrap()
            .is_empty()
    );
}

/// t28e R1-5 (P-66): Keep Local's forced PATCH sends `status: confirmed`, so a Google that
/// accepts a PATCH of the deleted event restores it (same event, at the local time).
#[tokio::test]
async fn r1_5_keep_local_restores_an_event_google_lets_us_patch() {
    let (g, mut env, id, old_event) = deleted_remotely_while_a_move_is_pending().await;
    g.st().patch_cancelled = PatchCancelled::Apply;
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    assert_eq!(conflicts.len(), 1);
    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepLocal,
        t(70),
    )
    .unwrap();
    env.engine.drain(&mut env.store, true, t(71)).await.unwrap();
    let l = link(&env.store, id).expect("linked");
    assert_eq!(l.event_id, old_event, "the deleted event is restored");
    let ev = g.event(&g.muster_cal(), &old_event);
    assert_eq!(ev["status"], "confirmed");
    assert_eq!(ev["start"]["dateTime"], t(7200).to_string());
}

/// t28e R1-5 (P-66): a `200` whose event is still `cancelled` counts as gone, so Keep Local
/// creates the event again instead of keeping a link to a deleted event.
#[tokio::test]
async fn r1_5_keep_local_recreates_when_the_patched_event_stays_cancelled() {
    let (g, mut env, id, old_event) = deleted_remotely_while_a_move_is_pending().await;
    g.st().patch_cancelled = PatchCancelled::StayCancelled;
    let conflicts = SyncRepo::open_conflicts(env.store.connection()).unwrap();
    SyncRepo::resolve_conflict(
        env.store.connection(),
        &conflicts[0].id,
        Resolution::KeepLocal,
        t(70),
    )
    .unwrap();
    env.engine.drain(&mut env.store, true, t(71)).await.unwrap();
    let l = link(&env.store, id).expect("re-created block is linked");
    assert_ne!(l.event_id, old_event);
    let muster = g.muster_cal();
    assert_eq!(g.event(&muster, &old_event)["status"], "cancelled");
    let ev = g.event(&muster, &l.event_id);
    assert_eq!(ev["status"], "confirmed");
    assert_eq!(ev["start"]["dateTime"], t(7200).to_string());
}

/// P-74: undo (and redo) of a block move that was already pushed queues the push again at once,
/// so the event follows without waiting for the next pull's drift scan.
#[tokio::test]
async fn p74_undo_and_redo_of_a_pushed_move_repush_without_a_pull() {
    let g = Google::start().await;
    let mut env = env_with(vec![("work", account(&g.server, "acme", &[]))]);
    sync(&mut env, 0).await;
    let id = new_block(&mut env.store, "acme", "Deep work", 3600, 60, 10);
    drain(&mut env, 20).await;
    let l = link(&env.store, id).unwrap();
    let muster = g.muster_cal();
    let (_, moved) = env
        .store
        .batch(AuditActor::User, t(30), |b| {
            let mut task = TasksRepo::get(b.tx(), id)?.unwrap();
            task.start_at = Some(t(7200));
            task.end_at = Some(t(10_800));
            TasksRepo::update(b, &task)
        })
        .unwrap();
    drain(&mut env, 40).await;
    assert_eq!(
        g.event(&muster, &l.event_id)["start"]["dateTime"],
        t(7200).to_string()
    );
    env.store.undo(&moved, &AuditActor::User, t(50)).unwrap();
    assert_eq!(task(&env.store, id).start_at, Some(t(3600)));
    assert_eq!(pending(&env.store).len(), 1, "the undo queues the push");
    assert_eq!(drain(&mut env, 60).await.pushed(), 1);
    assert_eq!(
        g.event(&muster, &l.event_id)["start"]["dateTime"],
        t(3600).to_string(),
        "remote follows the undo before any pull"
    );
    env.store.redo(&moved, &AuditActor::User, t(70)).unwrap();
    assert_eq!(drain(&mut env, 80).await.pushed(), 1);
    assert_eq!(
        g.event(&muster, &l.event_id)["start"]["dateTime"],
        t(7200).to_string(),
        "and the redo"
    );
}

/// P-70: a calendar both accounts can see (same Google calendar id) is mirrored per account,
/// but display read paths show each of its events once. A hidden copy never hides a visible
/// one.
#[tokio::test]
async fn p70_a_calendar_shared_by_two_accounts_shows_each_event_once() {
    let g = Google::start().await;
    g.put(
        "me@example.com",
        json!({"id": "s1", "summary": "Shared review", "start": {"dateTime": "2027-01-15T13:00:00Z"}, "end": {"dateTime": "2027-01-15T14:00:00Z"}}),
    );
    let mut hidden = toml::Table::new();
    let mut flags = toml::Table::new();
    flags.insert("visible".into(), false.into());
    hidden.insert("primary".into(), flags.into());
    let mut env = env_with(vec![
        (
            "alpha",
            account(&g.server, "acme", &[("calendars", hidden.into())]),
        ),
        ("beta", account(&g.server, "home", &[])),
    ]);
    let r = sync(&mut env, 0).await;
    assert!(r.accounts.iter().all(|a| a.state == "ok"), "{r:?}");
    let conn = env.store.connection();
    let mirrored: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE provider_id = 's1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mirrored, 2, "one mirror row per account");
    let all: Vec<_> = TimeBlocksRepo::list_events(conn)
        .unwrap()
        .into_iter()
        .filter(|e| e.provider_id == "s1")
        .collect();
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].visible, "the visible copy wins over the hidden one");
    // The TUI snapshot's bounded window (P-10) dedupes the same way.
    let windowed: Vec<_> = TimeBlocksRepo::list_events_between(conn, t(-86_400), t(86_400 * 400))
        .unwrap()
        .into_iter()
        .filter(|e| e.provider_id == "s1")
        .collect();
    assert_eq!(windowed.len(), 1, "{windowed:?}");
    assert!(windowed[0].visible, "{windowed:?}");
    let shown: Vec<_> = EventsRepo::list_range(conn, t(-86_400), t(86_400 * 400))
        .unwrap()
        .into_iter()
        .filter(|e| e.provider_id == "s1")
        .collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let found = EventsRepo::search_fts(conn, "Shared").unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
}
