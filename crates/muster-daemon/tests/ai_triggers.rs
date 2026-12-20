//! Ticket 23 AC4: `ai.brief_on_launch` and `ai.digest_auto` stay off by default (zero AI
//! requests, no credential reads) and, when explicitly enabled, generate in the background
//! once per window, cache the reply and post "Daily Brief ready". Recording notifier and a
//! local wiremock provider only.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_ai::MapEnv;
use muster_ai::features::run::Background;
use muster_core::AuditActor;
use muster_core::MusterConfig;
use muster_core::config::AiProviderConfig;
use muster_daemon::ai_jobs::AiTriggers;
use muster_daemon::scheduler::{NoIntegrations, Role, Scheduler, SchedulerSettings};
use muster_daemon::{Clock, FakeClock, NotificationKind, RecordingNotifier};
use muster_store::{AiRepo, AiSummariesRepo, NewTask, Store, TasksRepo, WorkspacesRepo};
use muster_sync::secrets::MemoryStore;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY_ENV: &str = "MUSTER_T23_DAEMON_KEY";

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

fn config(server: &MockServer, brief: bool, digest: bool) -> MusterConfig {
    let mut c = MusterConfig::default();
    c.config.ai.provider = "fixture".into();
    c.config.ai.brief_on_launch = brief;
    c.config.ai.digest_auto = digest;
    c.config.ai.providers.insert(
        "fixture".into(),
        AiProviderConfig {
            kind: Some("openai_compat".into()),
            base_url: Some(format!("{}/v1", server.uri())),
            auth: Some("api_key".into()),
            api_key_env: Some(KEY_ENV.into()),
            default_model: Some("fx-model".into()),
            ..AiProviderConfig::default()
        },
    );
    c.config.notifications.enabled = true;
    c.config.notifications.daily_brief = true;
    c
}

fn scheduler(
    cfg: &MusterConfig,
    clock: &FakeClock,
    notifier: &RecordingNotifier,
    ai: Option<AiTriggers>,
) -> Scheduler {
    Scheduler::new(
        SchedulerSettings::from_config(Role::Daemon, cfg),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(notifier.clone()),
        Box::new(NoIntegrations),
        Box::new(NoFeeds),
        "test",
    )
    .with_ai(ai)
}

fn triggers(cfg: &MusterConfig) -> Option<AiTriggers> {
    AiTriggers::new(
        cfg,
        Arc::new(MapEnv::with(&[(KEY_ENV, "fixture-key-daemon-0001")])),
        Arc::new(MemoryStore::new()),
    )
}

fn sse() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Brief \"},\"finish_reason\":null}]}\n\n\
         data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ready.\"},\"finish_reason\":\"stop\"}]}\n\n\
         data: [DONE]\n\n",
        "text/event-stream",
    )
}

fn requests(rt: &tokio::runtime::Runtime, server: &MockServer) -> usize {
    rt.block_on(server.received_requests())
        .unwrap_or_default()
        .len()
}

#[test]
fn triggers_are_off_by_default_and_make_zero_requests() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(sse())
            .mount(&server),
    );
    // Defaults: both triggers false, so no trigger object exists (no credential reads).
    let defaults = MusterConfig::default();
    assert!(!defaults.config.ai.brief_on_launch && !defaults.config.ai.digest_auto);
    assert!(AiTriggers::from_config(&defaults).is_none());
    let cfg = config(&server, false, false);
    assert!(triggers(&cfg).is_none());
    // AI disabled wins over the triggers.
    let mut disabled = config(&server, true, true);
    disabled.config.ai.enabled = false;
    assert!(triggers(&disabled).is_none());

    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T07:00:00Z"));
    let notifier = RecordingNotifier::new();
    let mut s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    for _ in 0..5 {
        s.tick(&mut store);
        clock.advance_secs(3600);
    }
    assert_eq!(requests(&rt, &server), 0);
    assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 0);
    assert!(
        !notifier
            .sent()
            .iter()
            .any(|n| n.kind == NotificationKind::DailyBrief)
    );
}

#[test]
fn brief_on_launch_generates_once_a_day_caches_and_notifies() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(sse())
            .mount(&server),
    );
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T07:00:00Z"));
    let notifier = RecordingNotifier::new();
    let t = triggers(&cfg).unwrap();

    // Without a consent grant nothing is sent (background calls never prompt).
    let runs = t
        .tick(&store, clock.now(), &TimeZone::UTC, "test", 1)
        .unwrap();
    assert!(matches!(&runs[0].outcome, Background::Skipped(w) if w.contains("consent")));
    assert_eq!(requests(&rt, &server), 0);

    // Next day, with consent for the personal workspace.
    clock.advance_secs(24 * 3600);
    let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    AiRepo::grant_consent(store.connection(), "fixture", &[personal.id], clock.now()).unwrap();
    let mut s = scheduler(&cfg, &clock, &notifier, Some(t));
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);
    let rows = AiSummariesRepo::list(store.connection(), "brief", "2027-05-02").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "Brief ready.");
    let briefs: Vec<_> = notifier
        .sent()
        .into_iter()
        .filter(|n| n.kind == NotificationKind::DailyBrief)
        .collect();
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].title, "Daily Brief ready");

    // Same day: no second request.
    for _ in 0..3 {
        clock.advance_secs(1800);
        s.tick(&mut store);
        s.wait_ai(&store);
    }
    assert_eq!(requests(&rt, &server), 1);
}

#[test]
fn digest_auto_skips_without_unread_items() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    let cfg = config(&server, false, true);
    let store = Store::open_in_memory().unwrap();
    let t = triggers(&cfg).unwrap();
    let runs = t
        .tick(
            &store,
            ts("2027-05-01T07:00:00Z"),
            &TimeZone::UTC,
            "test",
            1,
        )
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert!(matches!(&runs[0].outcome, Background::Skipped(w) if w.contains("feed")));
    assert_eq!(requests(&rt, &server), 0);
}

fn mount_sse(rt: &tokio::runtime::Runtime, server: &MockServer, delay: Option<Duration>) {
    let mut resp = sse();
    if let Some(d) = delay {
        resp = resp.set_delay(d);
    }
    rt.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(resp)
            .mount(server),
    );
}

fn grant_personal(store: &Store, at: Timestamp) {
    let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    AiRepo::grant_consent(store.connection(), "fixture", &[personal.id], at).unwrap();
}

fn daily_briefs(notifier: &RecordingNotifier) -> usize {
    notifier
        .sent()
        .iter()
        .filter(|n| n.kind == NotificationKind::DailyBrief)
        .count()
}

/// R1-1: a daemon left running overnight does not generate (or announce) the brief at local
/// midnight; it does so on the first tick at or after the 06:00 morning boundary, once.
#[test]
fn overnight_daemon_waits_for_the_morning_boundary() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, None);
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    // Launched at 09:00 on day 1: that day's brief is generated at launch.
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    let notifier = RecordingNotifier::new();
    let mut s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);

    // Keep running through the night, ticking every 15 minutes up to 05:45 on day 2.
    clock.set(ts("2027-05-01T21:00:00Z"));
    while clock.now() < ts("2027-05-02T06:00:00Z") {
        s.tick(&mut store);
        s.wait_ai(&store);
        clock.advance_secs(15 * 60);
    }
    assert_eq!(
        requests(&rt, &server),
        1,
        "no brief at midnight or before 06:00"
    );
    assert!(
        AiSummariesRepo::list(store.connection(), "brief", "2027-05-02")
            .unwrap()
            .is_empty()
    );
    assert_eq!(daily_briefs(&notifier), 1, "no night notification");

    // 06:00: the morning boundary.
    assert_eq!(clock.now(), ts("2027-05-02T06:00:00Z"));
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 2);
    assert_eq!(
        AiSummariesRepo::list(store.connection(), "brief", "2027-05-02")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(daily_briefs(&notifier), 2, "announced at the boundary");

    // The rest of day 2: once only.
    while clock.now() < ts("2027-05-02T23:45:00Z") {
        clock.advance_secs(15 * 60);
        s.tick(&mut store);
        s.wait_ai(&store);
    }
    assert_eq!(requests(&rt, &server), 2);
    assert_eq!(daily_briefs(&notifier), 2);
}

/// R1-1: a launch at 09:00 generates the brief once; a later launch the same day (another
/// lease holder) does not repeat it.
#[test]
fn launch_at_nine_fires_once() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, None);
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    let notifier = RecordingNotifier::new();
    let mut s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    for _ in 0..6 {
        s.tick(&mut store);
        s.wait_ai(&store);
        clock.advance_secs(30 * 60);
    }
    assert_eq!(requests(&rt, &server), 1);
    assert_eq!(daily_briefs(&notifier), 1);

    // A second launch (e.g. the TUI after the daemon) the same day.
    let mut again = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    again.tick(&mut store);
    again.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);

    // A launch before the boundary on the next day waits for 06:00.
    clock.set(ts("2027-05-02T05:30:00Z"));
    let mut early = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    early.tick(&mut store);
    early.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);
    clock.set(ts("2027-05-02T06:05:00Z"));
    early.tick(&mut store);
    early.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 2);
}

/// R1-7: the provider call runs off the scheduler tick (and so off the daemon's core lock):
/// while a slow fixture provider is in flight, the lock is free for IPC and the next tick
/// still fires reminders. The reply is recorded by a later tick.
#[test]
fn slow_provider_does_not_hold_the_core_lock_or_stall_reminders() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, Some(Duration::from_secs(3)));
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    // A task due at 09:20 (reminder at 09:10 with the default 10-minute lead).
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    let mut task = NewTask::new("Ship release", ws);
    task.due_at = Some(ts("2027-05-01T09:20:00Z"));
    task.due_has_time = true;
    store
        .batch(AuditActor::User, clock.now(), |b| {
            TasksRepo::create(b, task)
        })
        .unwrap();

    let notifier = RecordingNotifier::new();
    let s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    // Same shape as the daemon: scheduler and store behind one core mutex.
    let core = Arc::new(Mutex::new((s, store)));

    let started = Instant::now();
    {
        let mut guard = core.lock().unwrap();
        let (s, store) = &mut *guard;
        s.tick(store);
        assert!(s.ai_in_flight(), "brief request handed to the worker");
    }
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "tick returned while the 3 s request is in flight ({:?})",
        started.elapsed()
    );

    // Wait until the fixture has received the request (it is now in flight).
    let deadline = Instant::now() + Duration::from_secs(2);
    while requests(&rt, &server) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(requests(&rt, &server), 1);

    // Another core user (an IPC call) gets the lock promptly.
    let ipc_core = Arc::clone(&core);
    let ipc = std::thread::spawn(move || {
        let t = Instant::now();
        let guard = ipc_core.lock().unwrap();
        let in_flight = guard.0.ai_in_flight();
        drop(guard);
        (t.elapsed(), in_flight)
    });
    let (waited, in_flight) = ipc.join().unwrap();
    assert!(in_flight);
    assert!(waited < Duration::from_millis(500), "IPC waited {waited:?}");

    // The reminder tick still runs during the call.
    clock.set(ts("2027-05-01T09:10:00Z"));
    {
        let mut guard = core.lock().unwrap();
        let (s, store) = &mut *guard;
        let t = Instant::now();
        s.tick(store);
        assert!(t.elapsed() < Duration::from_millis(1500));
        assert!(s.ai_in_flight(), "still waiting for the slow provider");
    }
    let sent = notifier.sent();
    assert!(sent.iter().any(|n| n.kind == NotificationKind::TaskDue));
    assert!(!sent.iter().any(|n| n.kind == NotificationKind::DailyBrief));

    // Ticks after the reply arrives record it, cache it and announce it.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        {
            let mut guard = core.lock().unwrap();
            let (s, store) = &mut *guard;
            s.tick(store);
            if !s.ai_in_flight() {
                break;
            }
        }
        assert!(Instant::now() < deadline, "reply never recorded");
        std::thread::sleep(Duration::from_millis(100));
    }
    let guard = core.lock().unwrap();
    assert_eq!(
        AiSummariesRepo::list(guard.1.connection(), "brief", "2027-05-01")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(daily_briefs(&notifier), 1);
    assert_eq!(requests(&rt, &server), 1);
}

/// P-106: the daemon stopped mid-call (the claimed brief run stays `running`, no finish). A
/// restart the same day within the call timeout does not double-send; once the run is stale
/// it is closed as interrupted and the day's brief is generated.
#[test]
fn interrupted_brief_run_is_closed_and_retried_the_same_day() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, None);
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    // The interrupted run: claimed, never finished.
    muster_store::SchedulerRunsRepo::claim(
        store.connection(),
        muster_daemon::ai_jobs::BRIEF_JOB,
        "old-daemon",
        4242,
        clock.now(),
        clock.now(),
    )
    .unwrap()
    .unwrap();
    let notifier = RecordingNotifier::new();

    clock.advance_secs(5 * 60);
    let mut s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(
        requests(&rt, &server),
        0,
        "a possibly live run is not repeated"
    );

    clock.advance_secs(20 * 60);
    let mut s = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1, "the lost brief is generated");
    assert_eq!(daily_briefs(&notifier), 1);
    let old: (String, Option<String>) = store
        .connection()
        .query_row(
            "SELECT outcome, detail FROM scheduler_runs WHERE holder = 'old-daemon'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(old.0, "error");
    assert_eq!(old.1.as_deref(), Some(muster_store::INTERRUPTED_DETAIL));

    // Same day afterwards: once only.
    clock.advance_secs(60 * 60);
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);
}

/// P-130: a lease hand-over while the brief request is in flight closes the claimed run as
/// interrupted at once, so the new holder generates the day's brief on its next tick instead
/// of after the 15-minute stale rule. The abandoned reply is dropped, not cached twice.
#[test]
fn lease_hand_over_abandons_the_in_flight_brief_run_at_once() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, Some(Duration::from_secs(2)));
    let cfg = config(&server, true, false);
    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    let notifier = RecordingNotifier::new();

    let mut old = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    old.tick(&mut store);
    assert!(old.ai_in_flight(), "brief request in flight");
    // The lease moves to another holder (here in the same process).
    old.abandon_ai(&store);
    assert!(!old.ai_in_flight(), "the old holder no longer waits for it");
    let first: (String, Option<String>) = store
        .connection()
        .query_row(
            "SELECT outcome, detail FROM scheduler_runs WHERE job = ?1 ORDER BY id LIMIT 1",
            [muster_daemon::ai_jobs::BRIEF_JOB],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(first.0, "error");
    assert_eq!(first.1.as_deref(), Some(muster_store::INTERRUPTED_DETAIL));

    // One minute later (far inside the 15-minute stale window) the new holder retries.
    clock.advance_secs(60);
    let mut new = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    new.tick(&mut store);
    assert!(
        new.ai_in_flight(),
        "the new holder claims the brief at once"
    );
    new.wait_ai(&store);
    assert_eq!(
        AiSummariesRepo::list(store.connection(), "brief", "2027-05-01")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(daily_briefs(&notifier), 1);
    // The old holder never records its late reply, even when ticked again.
    std::thread::sleep(Duration::from_millis(2500));
    old.tick(&mut store);
    old.wait_ai(&store);
    assert_eq!(daily_briefs(&notifier), 1);
}

fn usage_rows(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM ai_usage", [], |r| r.get(0))
        .unwrap()
}

/// Ticket 26 P-133: the request abandoned at a lease hand-over still reaches the provider, so
/// its token usage is recorded once it ends (the reply itself is not cached and its run stays
/// closed as interrupted). The monthly budget then counts both the abandoned request and the
/// new holder's retry.
#[test]
fn p133_abandoned_request_usage_is_recorded_once_it_ends() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, Some(Duration::from_millis(1500)));
    let cfg = config(&server, true, false);
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    let notifier = RecordingNotifier::new();

    let mut old = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    old.tick(&mut store);
    assert!(old.ai_in_flight());
    old.abandon_ai(&store);

    clock.advance_secs(60);
    let mut new = scheduler(&cfg, &clock, &notifier, triggers(&cfg));
    new.tick(&mut store);
    new.wait_ai(&store);
    assert!(usage_rows(&store) >= 1, "the new holder's request");

    // The abandoned request ends ~1.5 s after it was sent (about when the retry does); its
    // usage row follows from the reaper thread.
    let deadline = Instant::now() + Duration::from_secs(10);
    while usage_rows(&store) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(requests(&rt, &server), 2);
    assert_eq!(
        usage_rows(&store),
        2,
        "both requests count toward the budget"
    );
    // Only the new holder's reply is cached and announced.
    assert_eq!(
        AiSummariesRepo::list(store.connection(), "brief", "2027-05-01")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(daily_briefs(&notifier), 1);
    let first: (String, Option<String>) = store
        .connection()
        .query_row(
            "SELECT outcome, detail FROM scheduler_runs WHERE job = ?1 ORDER BY id LIMIT 1",
            [muster_daemon::ai_jobs::BRIEF_JOB],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(first.0, "error");
    assert_eq!(first.1.as_deref(), Some(muster_store::INTERRUPTED_DETAIL));
}

/// A provider that needs no key (`auth = "none"`), so triggers built from the process
/// environment (`AiTriggers::from_config`, as the daemon and the TUI build them) can send.
fn keyless_config(server: &MockServer, brief: bool, digest: bool) -> MusterConfig {
    let mut c = config(server, brief, digest);
    let p = c.config.ai.providers.get_mut("fixture").unwrap();
    p.auth = Some("none".into());
    p.api_key_env = None;
    c.config.notifications.enabled = false;
    c
}

fn brief_run(store: &Store) -> Option<(Option<String>, Option<String>)> {
    store
        .connection()
        .query_row(
            "SELECT outcome, detail FROM scheduler_runs WHERE job = ?1 ORDER BY id LIMIT 1",
            [muster_daemon::ai_jobs::BRIEF_JOB],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

/// Ticket 26 P-134: stopping the daemon while its background brief request is in flight closes
/// the claimed run as interrupted (the `abandon_ai` call in the daemon's shutdown path), so the
/// next lease holder retries it at once instead of after the 15-minute stale rule.
#[test]
fn p134_daemon_stop_with_a_slow_ai_reply_closes_the_run_as_interrupted() {
    use muster_daemon::daemon::{self, DaemonOptions};
    use std::sync::atomic::Ordering;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, Some(Duration::from_secs(20)));
    let cfg = keyless_config(&server, true, false);
    let dir = tempfile::tempdir().unwrap();
    let paths = muster_core::MusterPaths::from_roots(
        dir.path().join("c"),
        dir.path().join("d"),
        dir.path().join("s"),
    );
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    let store = Store::open(paths.db_file()).unwrap();
    grant_personal(&store, clock.now());

    let mut opts = DaemonOptions::production(paths.clone(), cfg);
    opts.clock = Arc::new(clock.clone());
    opts.tz = TimeZone::UTC;
    opts.notifier = Box::new(RecordingNotifier::new());
    opts.sync = Box::new(NoIntegrations);
    opts.feeds = Box::new(NoFeeds);
    opts.tick = Duration::from_millis(50);
    opts.lease_retry = Duration::from_millis(50);
    opts.handle_signals = false;
    let shutdown = Arc::clone(&opts.shutdown);
    let handle = std::thread::spawn(move || daemon::run(opts));

    // The brief request reaches the provider; its reply is 20 s away.
    let deadline = Instant::now() + Duration::from_secs(10);
    while requests(&rt, &server) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(requests(&rt, &server), 1, "brief request in flight");
    assert_eq!(
        brief_run(&store).map(|r| r.0),
        Some(Some("running".to_owned())),
        "run claimed, still open"
    );

    let stopped = Instant::now();
    shutdown.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
    assert!(
        stopped.elapsed() < Duration::from_secs(10),
        "stop does not wait for the reply"
    );
    assert_eq!(
        brief_run(&store),
        Some((
            Some("error".to_owned()),
            Some(muster_store::INTERRUPTED_DETAIL.to_owned())
        ))
    );
}

/// A long-running daemon applies `[workspaces.*]` privacy keys edited by hand in config.toml
/// before it prepares a background run, without a restart, and only re-reads the file after it
/// changed.
#[test]
fn hand_edited_workspace_privacy_applies_before_background_runs() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    let cfg = config(&server, true, false);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(&file, "[workspaces.personal]\nai = false\n").unwrap();

    let mut store = Store::open_in_memory().unwrap();
    let ai_of = |store: &Store| {
        WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .ai_enabled
    };
    assert_eq!(ai_of(&store), None);
    // Before the brief window: nothing is claimed, but the file is applied already.
    let clock = FakeClock::new(ts("2027-05-01T05:00:00Z"));
    let notifier = RecordingNotifier::new();
    let ai = triggers(&cfg).map(|t| t.with_config_file(file.clone()));
    let mut s = scheduler(&cfg, &clock, &notifier, ai);
    s.tick(&mut store);
    assert_eq!(ai_of(&store), Some(false));

    // Unchanged file: not re-applied (a Settings change in the DB would stand).
    let mut personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    personal.ai_enabled = Some(true);
    store
        .batch(AuditActor::User, Timestamp::now(), |b| {
            WorkspacesRepo::update(b, &personal)
        })
        .unwrap();
    s.tick(&mut store);
    assert_eq!(ai_of(&store), Some(true));

    // Edited again (different length, so the change is seen even within one mtime tick).
    std::fs::write(
        &file,
        "[workspaces.personal]\nkind = \"personal\"\nai = false\n",
    )
    .unwrap();
    s.tick(&mut store);
    assert_eq!(ai_of(&store), Some(false));
    assert_eq!(requests(&rt, &server), 0, "nothing sent before the window");
}

/// A running daemon whose config.toml was edited into a file that does not load prepares no
/// background run (the intended privacy keys are unknown) until the file loads again.
#[test]
fn unloadable_config_edit_pauses_background_runs_until_fixed() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    mount_sse(&rt, &server, None);
    let cfg = config(&server, true, false);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    // `ai = "no"` meant to turn AI off, but it is not a boolean: the file does not load.
    std::fs::write(&file, "[workspaces.personal]\nai = \"no\"\n").unwrap();

    let mut store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(ts("2027-05-01T09:00:00Z"));
    grant_personal(&store, clock.now());
    let notifier = RecordingNotifier::new();
    let ai = triggers(&cfg).map(|t| t.with_config_file(file.clone()));
    let mut s = scheduler(&cfg, &clock, &notifier, ai);
    for _ in 0..3 {
        s.tick(&mut store);
        s.wait_ai(&store);
        clock.advance_secs(60);
    }
    assert_eq!(
        requests(&rt, &server),
        0,
        "paused while config.toml does not load"
    );

    // Fixed (and still AI on for personal): the brief runs.
    std::fs::write(
        &file,
        "[workspaces.personal]\nkind = \"personal\"\nai = true\n",
    )
    .unwrap();
    s.tick(&mut store);
    s.wait_ai(&store);
    assert_eq!(requests(&rt, &server), 1);
}
