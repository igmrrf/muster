//! Job 1 (integration sync & outbox flush) tests for ticket 16 (V2): pull cadence per role with
//! an injected clock, the per-tick debounced drain, and `sync` over IPC delegating to the real
//! engine hook with the `fixture` provider served by a local `wiremock` server. Temp dirs only;
//! the in-memory secret store; no Keychain, no real network.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::{
    AccountConfig, AuditActor, ExternalRef, MusterConfig, MusterPaths, ProviderIntegration,
    TaskStatus,
};
use muster_daemon::daemon::{self, DaemonOptions, ReadyInfo};
use muster_daemon::ipc::{Request, request_once};
use muster_daemon::scheduler::{
    JobError, Role, Scheduler, SchedulerSettings, SyncHook, SyncOutcome, SyncRequest,
};
use muster_daemon::sync_hook::EngineSyncHook;
use muster_daemon::{FakeClock, RecordingNotifier};
use muster_store::{NewTask, Store, SyncRepo, TasksRepo, WorkspacesRepo};
use muster_sync::secrets::{MemoryStore, SecretStore};
use serde_json::json;

#[derive(Clone, Default)]
struct Calls {
    runs: Arc<Mutex<Vec<(Timestamp, SyncRequest)>>>,
    drains: Arc<Mutex<Vec<Timestamp>>>,
}

struct FakeHook(Calls);

impl SyncHook for FakeHook {
    fn integrations(&self) -> usize {
        1
    }
    fn run(
        &mut self,
        _store: &mut Store,
        req: &SyncRequest,
        now: Timestamp,
    ) -> Result<SyncOutcome, JobError> {
        self.0.runs.lock().unwrap().push((now, req.clone()));
        Ok(SyncOutcome {
            integrations: 1,
            message: "fake ok".into(),
            ok: true,
            report: json!({"accounts": []}),
        })
    }
    fn drain(
        &mut self,
        _store: &mut Store,
        now: Timestamp,
    ) -> Result<Option<SyncOutcome>, JobError> {
        self.0.drains.lock().unwrap().push(now);
        Ok(None)
    }
}

struct NoFeeds;
impl muster_daemon::scheduler::FeedRefresher for NoFeeds {
    fn refresh(
        &mut self,
        _conn: &mut rusqlite::Connection,
        _cfg: &muster_core::FeedsConfig,
        _opts: &muster_feeds::RefreshOptions,
    ) -> Result<muster_feeds::RefreshReport, muster_feeds::FeedError> {
        Ok(muster_feeds::RefreshReport::default())
    }
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn paths_in(dir: &Path) -> MusterPaths {
    MusterPaths::from_roots(dir.join("c"), dir.join("d"), dir.join("s"))
}

fn open_store(paths: &MusterPaths) -> Store {
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let mut store = Store::open(paths.db_file()).unwrap();
    store.seed_defaults(Timestamp::now()).unwrap();
    store
}

fn cadence(role: Role, expected_minutes: i64) {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let start = ts("2027-05-01T10:00:00Z");
    let clock = FakeClock::new(start);
    let calls = Calls::default();
    let mut s = Scheduler::new(
        SchedulerSettings::from_config(role, &MusterConfig::default()),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(FakeHook(calls.clone())),
        Box::new(NoFeeds),
        "test",
    );
    // Tick every 30 s for 40 minutes.
    for _ in 0..80 {
        s.tick(&mut store);
        clock.advance_secs(30);
    }
    let runs = calls.runs.lock().unwrap().clone();
    let secs: Vec<i64> = runs
        .iter()
        .map(|(t, _)| t.as_second() - start.as_second())
        .collect();
    assert_eq!(secs[0], 0, "first tick pulls immediately");
    // Each pull follows the previous one after the cadence, within one tick (30 s here; the
    // real scheduler ticks every second).
    for w in secs.windows(2) {
        let gap = w[1] - w[0];
        assert!(
            (expected_minutes * 60..=expected_minutes * 60 + 30).contains(&gap),
            "{role:?} pull gap {gap}s in {secs:?}"
        );
    }
    assert_eq!(
        i64::try_from(secs.len()).unwrap(),
        40 / expected_minutes - i64::from(40 % expected_minutes == 0) + 1,
        "{role:?} pulls in 40 min: {secs:?}"
    );
    assert!(
        runs.iter()
            .all(|(_, r)| !r.manual && !r.full && r.provider.is_none())
    );
    // The debounced drain is offered on every tick.
    assert_eq!(calls.drains.lock().unwrap().len(), 80);
}

#[test]
fn tui_pulls_every_5_minutes() {
    cadence(Role::Tui, 5);
}

#[test]
fn daemon_pulls_every_15_minutes() {
    cadence(Role::Daemon, 15);
}

#[test]
fn manual_sync_now_is_a_flushing_manual_request() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let clock = FakeClock::new(ts("2027-05-01T10:00:00Z"));
    let calls = Calls::default();
    let mut s = Scheduler::new(
        SchedulerSettings::from_config(Role::Daemon, &MusterConfig::default()),
        Arc::new(clock),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(FakeHook(calls.clone())),
        Box::new(NoFeeds),
        "test",
    );
    let (outcome, events) = s.sync_now(&mut store, Some("fixture"), true).unwrap();
    assert!(outcome.ok);
    assert!(
        events
            .iter()
            .any(|e| e.kind == muster_daemon::ipc::EventKind::SyncStatus
                && e.data["trigger"] == "manual")
    );
    let runs = calls.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].1.manual && runs[0].1.full);
    assert_eq!(runs[0].1.provider.as_deref(), Some("fixture"));
}

#[test]
fn ipc_sync_delegates_to_the_engine_and_pushes_the_outbox() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/alpha/pull"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"items": [{"id": "r9", "title": "Pulled item", "status": "open"}], "cursor": "c1"}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/alpha/push"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"remote_id": "r1"})))
            .expect(1)
            .mount(&server)
            .await;
        server
    });
    let dir = tempfile::tempdir().unwrap();
    // Short socket path (sun_path limit).
    let sock_root = tempfile::Builder::new()
        .prefix("m16t")
        .tempdir_in("/tmp")
        .unwrap();
    let paths = MusterPaths::from_roots(
        dir.path().join("c"),
        dir.path().join("d"),
        sock_root.path().to_path_buf(),
    );
    let mut store = open_store(&paths);
    let mut config = MusterConfig::default();
    let mut integration = ProviderIntegration::default();
    integration.accounts.insert(
        "alpha".into(),
        AccountConfig {
            base_url: Some(server.uri()),
            push_status: true,
            ..AccountConfig::default()
        },
    );
    config
        .config
        .integrations
        .insert("fixture".into(), integration);
    config.config.notifications.enabled = false;
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::with(&[(
        "fixture_alpha_token",
        "tok-daemon-1",
    )]));
    let hook = EngineSyncHook::from_config(&config, &secrets);
    // Register accounts so the local status change below queues a push.
    muster_sync::SyncEngine::from_config(&config.config, &secrets)
        .register_accounts(&store, Timestamp::now())
        .unwrap();
    let t0 = Timestamp::now();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    let (task, _) = store
        .batch(
            AuditActor::Sync {
                provider: "fixture".into(),
            },
            t0,
            |b| {
                let mut input = NewTask::new("Linked", ws.id);
                input.status = TaskStatus::Todo;
                input.external_ref = Some(ExternalRef {
                    provider: "fixture".into(),
                    account_id: Some("alpha".into()),
                    id: "r1".into(),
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
    store
        .batch(AuditActor::User, t0, |b| {
            TasksRepo::transition_status(b, task.id, TaskStatus::Done)
        })
        .unwrap();
    drop(store);

    let mut opts = DaemonOptions::production(paths.clone(), config);
    // Frozen clock: the first tick's pull runs, but its drain never passes the 2 s debounce,
    // so the push below is the IPC request's immediate flush.
    opts.clock = Arc::new(FakeClock::new(t0));
    opts.sync = Box::new(hook);
    opts.feeds = Box::new(NoFeeds);
    opts.notifier = Box::new(RecordingNotifier::new());
    opts.tick = Duration::from_secs(3600); // only the IPC request syncs
    opts.lease_retry = Duration::from_millis(50);
    opts.handle_signals = false;
    let shutdown: Arc<AtomicBool> = Arc::clone(&opts.shutdown);
    let (tx, rx) = mpsc::channel();
    opts.on_ready = Some(Box::new(move |info: &ReadyInfo| {
        let _ = tx.send(info.clone());
    }));
    let handle = std::thread::spawn(move || daemon::run(opts));
    let ready = rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let reply = request_once(
        &ready.socket,
        Request::Sync {
            provider: None,
            full: false,
        },
        Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(reply["integrations"], 1);
    assert_eq!(reply["ok"], true, "{reply}");
    let acct = &reply["report"]["accounts"][0];
    assert_eq!(acct["provider"], "fixture");
    assert_eq!(acct["pushed"], 1, "{reply}");
    assert_eq!(
        acct["created"], 0,
        "the first scheduled tick already pulled: {reply}"
    );
    assert_eq!(
        acct["updated"], 0,
        "unchanged items are not rewritten: {reply}"
    );
    assert!(!reply.to_string().contains("tok-daemon-1"));

    shutdown.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
    let store = Store::open(paths.db_file()).unwrap();
    let health = SyncRepo::health(store.connection()).unwrap();
    assert_eq!(health.pending + health.failed, 0);
    assert_eq!(health.accounts[0].auth_state, muster_store::AuthState::Ok);
    let pulled =
        muster_store::SyncRepo::find_linked_task(store.connection(), "fixture", "alpha", "r9")
            .unwrap()
            .and_then(|id| TasksRepo::get(store.connection(), id).unwrap())
            .unwrap();
    assert_eq!(pulled.status, TaskStatus::Inbox);
    drop(rt);
    drop(server);
}

/// Hook whose drain takes `secs` of (fake) time, like a slow push.
struct SlowDrainHook {
    calls: Calls,
    clock: FakeClock,
    secs: i64,
}

impl SyncHook for SlowDrainHook {
    fn integrations(&self) -> usize {
        1
    }
    fn run(
        &mut self,
        store: &mut Store,
        req: &SyncRequest,
        now: Timestamp,
    ) -> Result<SyncOutcome, JobError> {
        FakeHook(self.calls.clone()).run(store, req, now)
    }
    fn drain(
        &mut self,
        _store: &mut Store,
        now: Timestamp,
    ) -> Result<Option<SyncOutcome>, JobError> {
        self.calls.drains.lock().unwrap().push(now);
        self.clock.advance_secs(self.secs);
        Ok(None)
    }
}

/// R3-2: the tick's sync run starts from the clock after the drain, not the tick's start.
#[test]
fn tick_runs_the_sync_at_the_time_after_the_drain() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let start = ts("2027-05-01T10:00:00Z");
    let clock = FakeClock::new(start);
    let calls = Calls::default();
    let mut s = Scheduler::new(
        SchedulerSettings::from_config(Role::Tui, &MusterConfig::default()),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(SlowDrainHook {
            calls: calls.clone(),
            clock,
            secs: 400,
        }),
        Box::new(NoFeeds),
        "test",
    );
    s.tick(&mut store);
    assert_eq!(*calls.drains.lock().unwrap(), vec![start]);
    let runs = calls.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0, ts("2027-05-01T10:06:40Z"), "start + 400 s drain");
}

/// [`muster_sync::engine::DrainClock`] the test advances together with the scheduler clock.
#[derive(Clone, Default)]
struct SharedDrainClock(Arc<std::sync::atomic::AtomicU64>);

impl muster_sync::engine::DrainClock for SharedDrainClock {
    fn elapsed(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

/// `alpha`'s push takes 400 s (both clocks advance); `beta`'s push is slow in real time and
/// flags when it starts. Records pushed remote ids.
struct LongTick {
    clock: FakeClock,
    drain_clock: SharedDrainClock,
    seen: Arc<Mutex<Vec<String>>>,
    beta_started: Arc<AtomicBool>,
}

impl wiremock::Respond for LongTick {
    fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
        use wiremock::ResponseTemplate;
        if req.method.as_str() == "GET" {
            return ResponseTemplate::new(200).set_body_json(json!({"items": [], "cursor": "c"}));
        }
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let rid = body["remote_id"].as_str().unwrap_or("?").to_owned();
        self.seen.lock().unwrap().push(rid.clone());
        if req.url.path() == "/alpha/push" {
            self.clock.advance_secs(400);
            self.drain_clock.0.fetch_add(400, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({"remote_id": rid}))
        } else {
            self.beta_started.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .set_body_json(json!({"remote_id": rid}))
                .set_delay(Duration::from_millis(400))
        }
    }
}

/// Create a task linked to `remote_id` on fixture `account` and complete it (queues a push).
fn linked_done(store: &mut Store, account: &str, remote_id: &str, at: Timestamp) {
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    let (task, _) = store
        .batch(
            AuditActor::Sync {
                provider: "fixture".into(),
            },
            at,
            |b| {
                let mut input = NewTask::new("Linked", ws.id);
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
    store
        .batch(AuditActor::User, at, |b| {
            TasksRepo::transition_status(b, task.id, TaskStatus::Done)
        })
        .unwrap();
}

/// R3-2 end to end: a scheduler tick whose drain spends longer than the drain lease (400 s on
/// `alpha`) then runs the scheduled sync, which pushes `beta`'s op (released from backoff by
/// the good pull). A concurrent drainer (an inline `muster sync`) starting mid-push at the
/// real time must see a live lease and skip, so every op reaches the provider once.
#[test]
fn long_tick_drain_then_sync_pushes_each_op_once_with_a_concurrent_drainer() {
    let clock = FakeClock::new(ts("2027-05-01T10:00:00Z"));
    let drain_clock = SharedDrainClock::default();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let beta_started = Arc::new(AtomicBool::new(false));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(LongTick {
                clock: clock.clone(),
                drain_clock: drain_clock.clone(),
                seen: seen.clone(),
                beta_started: beta_started.clone(),
            })
            .mount(&server)
            .await;
        server
    });
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let mut config = MusterConfig::default();
    let mut integration = ProviderIntegration::default();
    for account in ["alpha", "beta"] {
        integration.accounts.insert(
            account.into(),
            AccountConfig {
                base_url: Some(server.uri()),
                push_status: true,
                ..AccountConfig::default()
            },
        );
    }
    config
        .config
        .integrations
        .insert("fixture".into(), integration);
    config.config.notifications.enabled = false;
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::with(&[
        ("fixture_alpha_token", "tok-tick-a"),
        ("fixture_beta_token", "tok-tick-b"),
    ]));
    let t0 = ts("2027-05-01T09:59:00Z");
    muster_sync::SyncEngine::from_config(&config.config, &secrets)
        .register_accounts(&store, t0)
        .unwrap();
    linked_done(&mut store, "alpha", "a1", t0);
    linked_done(&mut store, "beta", "b1", t0);
    // b1 waits out a network-error backoff; the scheduled sync's good pull releases it (a 5xx
    // backoff keeps its schedule, ticket 28 P-63).
    store
        .connection()
        .execute(
            "UPDATE sync_outbox SET retries = 1, attempts = 1, next_retry_at = ?1, \
             last_error = 'network error: connection reset' WHERE account_id = 'beta'",
            [muster_store::repo::ts_to_sql(ts("2027-05-02T00:00:00Z"))],
        )
        .unwrap();

    let engine = muster_sync::SyncEngine::from_config(&config.config, &secrets)
        .with_clock(Box::new(drain_clock.clone()));
    let mut s = Scheduler::new(
        SchedulerSettings::from_config(Role::Tui, &config),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(EngineSyncHook::new(engine)),
        Box::new(NoFeeds),
        "test",
    );
    let db = paths.db_file();
    let (cfg2, secrets2, started) = (config.config.clone(), secrets.clone(), beta_started.clone());
    let second = std::thread::spawn(move || {
        while !started.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut store_b = Store::open(db).unwrap();
        let mut other = muster_sync::SyncEngine::from_config(&cfg2, &secrets2)
            .with_clock(Box::new(SharedDrainClock::default()));
        // The real time: the tick's start + the 400 s drain + 25 s.
        other
            .drain_blocking(&mut store_b, true, ts("2027-05-01T10:07:05Z"))
            .unwrap()
            .pushed()
    });
    s.tick(&mut store);
    let other_pushed = second.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["a1", "b1"],
        "each op pushed once"
    );
    assert_eq!(other_pushed, 0, "the concurrent drainer saw a live lease");
    let done: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sync_outbox WHERE status = 'completed' AND attempts IN (1, 2)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(done, 2);
    drop(rt);
    drop(server);
}

/// Ticket 17: a hook reporting a shorter per-provider cadence (Google: 2 min in the TUI,
/// 10 min in the daemon) drives the sync job's interval; the `[daemon]` cadence stays the cap.
struct CadenceHook {
    calls: Calls,
    role: Option<Role>,
}

impl SyncHook for CadenceHook {
    fn integrations(&self) -> usize {
        1
    }
    fn set_role(&mut self, role: Role) {
        self.role = Some(role);
    }
    fn pull_interval(&self) -> Option<Duration> {
        self.role.map(|r| match r {
            Role::Tui => Duration::from_secs(120),
            Role::Daemon => Duration::from_secs(600),
        })
    }
    fn run(
        &mut self,
        _store: &mut Store,
        req: &SyncRequest,
        now: Timestamp,
    ) -> Result<SyncOutcome, JobError> {
        self.calls.runs.lock().unwrap().push((now, req.clone()));
        Ok(SyncOutcome {
            integrations: 1,
            message: "ok".into(),
            ok: true,
            report: json!({"accounts": []}),
        })
    }
}

fn provider_cadence(role: Role, expected_secs: i64) {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let start = ts("2027-05-01T10:00:00Z");
    let clock = FakeClock::new(start);
    let calls = Calls::default();
    let mut s = Scheduler::new(
        SchedulerSettings::from_config(role, &MusterConfig::default()),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(CadenceHook {
            calls: calls.clone(),
            role: None,
        }),
        Box::new(NoFeeds),
        "test",
    );
    assert_eq!(
        s.sync_interval(),
        Duration::from_secs(expected_secs.unsigned_abs())
    );
    for _ in 0..80 {
        s.tick(&mut store);
        clock.advance_secs(30);
    }
    let secs: Vec<i64> = calls
        .runs
        .lock()
        .unwrap()
        .iter()
        .map(|(t, _)| t.as_second() - start.as_second())
        .collect();
    for w in secs.windows(2) {
        assert!(
            (expected_secs..=expected_secs + 30).contains(&(w[1] - w[0])),
            "{role:?}: {secs:?}"
        );
    }
}

#[test]
fn provider_cadence_overrides_the_daemon_interval() {
    provider_cadence(Role::Tui, 120);
    provider_cadence(Role::Daemon, 600);
}

#[test]
fn engine_hook_reports_google_and_ics_cadences() {
    let mut config = MusterConfig::default();
    let mut google = ProviderIntegration::default();
    google
        .accounts
        .insert("work".into(), AccountConfig::default());
    config.config.integrations.insert("google".into(), google);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let mut hook = EngineSyncHook::from_config(&config, &secrets);
    assert_eq!(hook.pull_interval(), None, "no role yet");
    hook.set_role(Role::Tui);
    assert_eq!(hook.pull_interval(), Some(Duration::from_secs(120)));
    hook.set_role(Role::Daemon);
    assert_eq!(hook.pull_interval(), Some(Duration::from_secs(600)));

    let mut ics_only = MusterConfig::default();
    let mut ics = ProviderIntegration::default();
    let mut acct = AccountConfig::default();
    acct.extra
        .insert("url".into(), "https://example.com/h.ics".into());
    acct.extra.insert("poll_minutes".into(), 30.into());
    ics.accounts.insert("holidays".into(), acct);
    ics_only.config.integrations.insert("ics".into(), ics);
    let mut hook = EngineSyncHook::from_config(&ics_only, &secrets);
    hook.set_role(Role::Daemon);
    assert_eq!(hook.pull_interval(), Some(Duration::from_secs(1800)));
}
