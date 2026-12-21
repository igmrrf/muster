//! Integration tests for the daemon process loop, NDJSON socket IPC, flock leases, and the
//! shared scheduler. Everything runs in temp dirs with fake clocks, a recording notifier
//! and a fake feed refresher: no network, no launchd, no real user directories.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{AuditActor, FeedsConfig, MusterConfig, MusterPaths};
use muster_daemon::daemon::{self, DaemonError, DaemonExit, DaemonOptions, ReadyInfo};
use muster_daemon::ipc::{
    Client, EventKind, IpcError, MAX_LINE_BYTES, Request, ServerMessage, request_once,
};
use muster_daemon::lease::{LockProbe, SchedulerLease, probe};
use muster_daemon::scheduler::{
    FeedRefresher, Job, JobSet, NoIntegrations, Role, Scheduler, SchedulerSettings,
    daemon_due_sources, daemon_feed_interval,
};
use muster_daemon::{FakeClock, RecordingNotifier};
use muster_feeds::{FeedError, RefreshOptions, RefreshReport};
use muster_store::{FeedsRepo, NewTask, SchedulerRunsRepo, Store, TasksRepo, WorkspacesRepo};
use rusqlite::{Connection, params};

const T: Duration = Duration::from_secs(2);

/// Fake feed backend: counts calls, never touches the network.
#[derive(Clone, Default)]
struct FakeFeeds {
    calls: Arc<AtomicUsize>,
    last: Arc<Mutex<Option<RefreshOptions>>>,
}

impl FeedRefresher for FakeFeeds {
    fn refresh(
        &mut self,
        _conn: &mut Connection,
        _cfg: &FeedsConfig,
        opts: &RefreshOptions,
    ) -> Result<RefreshReport, FeedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut l) = self.last.lock() {
            *l = Some(opts.clone());
        }
        Ok(RefreshReport::default())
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

struct Running {
    handle: JoinHandle<Result<DaemonExit, DaemonError>>,
    shutdown: Arc<AtomicBool>,
    ready: ReadyInfo,
    feeds: FakeFeeds,
}

impl Running {
    fn stop(self) -> DaemonExit {
        self.shutdown.store(true, Ordering::SeqCst);
        self.handle.join().unwrap().unwrap()
    }
}

fn options(paths: &MusterPaths, clock: FakeClock) -> (DaemonOptions, FakeFeeds, RecordingNotifier) {
    let feeds = FakeFeeds::default();
    let notifier = RecordingNotifier::new();
    let mut opts = DaemonOptions::production(paths.clone(), MusterConfig::default());
    opts.clock = Arc::new(clock);
    opts.tz = TimeZone::UTC;
    opts.notifier = Box::new(notifier.clone());
    opts.sync = Box::new(NoIntegrations);
    opts.feeds = Box::new(feeds.clone());
    opts.tick = Duration::from_millis(100);
    opts.lease_retry = Duration::from_millis(50);
    opts.data_version_poll = Duration::from_millis(200);
    opts.handle_signals = false;
    (opts, feeds, notifier)
}

fn start(paths: &MusterPaths, clock: FakeClock) -> Running {
    let (mut opts, feeds, _notifier) = options(paths, clock);
    let shutdown = Arc::clone(&opts.shutdown);
    let (tx, rx) = mpsc::channel();
    opts.on_ready = Some(Box::new(move |info: &ReadyInfo| {
        let _ = tx.send(info.clone());
    }));
    let handle = std::thread::spawn(move || daemon::run(opts));
    let ready = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("daemon ready");
    Running {
        handle,
        shutdown,
        ready,
        feeds,
    }
}

fn wait_for(mut f: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    f()
}

#[test]
fn second_daemon_fails_cleanly_on_daemon_lock() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let first = start(&paths, FakeClock::new(Timestamp::now()));

    let (opts, _, _) = options(&paths, FakeClock::new(Timestamp::now()));
    let err = daemon::run(opts).unwrap_err();
    match &err {
        DaemonError::AlreadyRunning { holder, .. } => {
            assert_eq!(
                holder.as_deref(),
                Some(format!("daemon pid {}", std::process::id()).as_str())
            );
        }
        other => panic!("expected AlreadyRunning, got {other:?}"),
    }
    assert!(err.to_string().contains("already running"));
    // The first daemon is unaffected.
    assert!(request_once(&paths.socket_file(), Request::Ping, T).is_ok());
    first.stop();
}

#[test]
fn ipc_round_trips_every_command_and_cleans_up_on_stop() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    // The state dir usually pre-exists with a permissive mode (daemon.lock, logs): bind must
    // still make it private.
    std::fs::create_dir_all(sock_dir(&paths)).unwrap();
    std::fs::set_permissions(sock_dir(&paths), std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = start(&paths, FakeClock::new(Timestamp::now()));
    let sock = paths.socket_file();

    // Socket and its directory are private.
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let dir_mode = std::fs::metadata(sock_dir(&paths))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert!(!run.ready.stale_socket_replaced);

    let mut c = Client::connect(&sock).unwrap();
    let ping = c.request(Request::Ping, T).unwrap();
    assert!(ping.ok);
    assert_eq!(ping.cmd.as_deref(), Some("ping"));
    assert_eq!(ping.data["pong"], true);

    let n = c
        .request(
            Request::NotifyChanged {
                source: Some("test".into()),
            },
            T,
        )
        .unwrap();
    assert!(n.ok);

    let sync = c
        .request(
            Request::Sync {
                provider: None,
                full: false,
            },
            T,
        )
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(sync["integrations"], 0);
    assert_eq!(sync["message"], "no integrations configured");

    let before = run.feeds.calls.load(Ordering::SeqCst);
    let refresh = c
        .request(
            Request::Refresh {
                source: None,
                due: false,
            },
            T,
        )
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(refresh["polled"], 0);
    assert_eq!(run.feeds.calls.load(Ordering::SeqCst), before + 1);

    let unknown = c
        .request(
            Request::Refresh {
                source: Some("no-such-source-xyz".into()),
                due: false,
            },
            T,
        )
        .unwrap();
    assert!(!unknown.ok);
    assert_eq!(unknown.error.unwrap().code, "not_found");

    // Lease is acquired promptly when nobody else holds it.
    assert!(wait_for(
        || {
            request_once(&sock, Request::Status, T)
                .map(|s| s["lease"]["held"] == true)
                .unwrap_or(false)
        },
        Duration::from_secs(3)
    ));
    let status = c
        .request(Request::Status, T)
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], std::process::id());
    assert_eq!(status["socket"], sock.display().to_string());
    assert_eq!(
        status["lease"]["holder"],
        format!("daemon pid {}", std::process::id())
    );
    assert_eq!(
        status["integrations"]["message"],
        "no integrations configured"
    );
    assert!(
        status["jobs"]["housekeeping.prune"]["runs"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let stop = c.request(Request::Stop, T).unwrap();
    assert!(stop.ok);
    let exit = run.handle.join().unwrap().unwrap();
    assert_eq!(exit.reason, "stop request");
    assert!(!sock.exists(), "socket removed on shutdown");
    assert!(!paths.daemon_lock_file().exists(), "daemon.lock removed");
    assert!(!probe(&paths.scheduler_lock_file()).unwrap().is_held());
    assert!(matches!(
        Client::connect(&sock),
        Err(IpcError::NotRunning(_))
    ));
}

#[test]
fn db_changed_fans_out_to_every_subscriber() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let run = start(&paths, FakeClock::new(Timestamp::now()));
    let sock = paths.socket_file();

    let mut subs: Vec<Client> = (0..3)
        .map(|_| {
            let mut c = Client::connect(&sock).unwrap();
            c.subscribe(T).unwrap();
            c
        })
        .collect();
    assert!(wait_for(
        || request_once(&sock, Request::Status, T)
            .map(|s| s["subscribers"] == 3)
            .unwrap_or(false),
        T
    ));
    // A subscriber that disconnects is dropped without affecting the others.
    drop(subs.pop());

    let ack = request_once(
        &sock,
        Request::NotifyChanged {
            source: Some("cli".into()),
        },
        T,
    )
    .unwrap();
    assert!(ack["delivered"].as_u64().unwrap() >= 2);
    for sub in &mut subs {
        let ev = loop {
            let ev = sub.next_event(T).unwrap().expect("event");
            if ev.data["source"] == "cli" {
                break ev;
            }
        };
        assert_eq!(ev.event, EventKind::DbChanged);
    }

    // External writes (no notify) are detected via PRAGMA data_version and pushed too.
    let mut other = Store::open(paths.db_file()).unwrap();
    let ws = WorkspacesRepo::list(other.connection()).unwrap()[0].id;
    other
        .batch(AuditActor::User, Timestamp::now(), |tx| {
            TasksRepo::create(tx, NewTask::new("external write", ws))
        })
        .unwrap();
    let got = subs[0].next_event(Duration::from_secs(3)).unwrap();
    let ev = got.expect("db_changed after external write");
    assert_eq!(ev.event, EventKind::DbChanged);
    run.stop();
}

#[test]
fn malformed_and_oversized_lines_get_errors_without_killing_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let run = start(&paths, FakeClock::new(Timestamp::now()));
    let sock = paths.socket_file();

    let stream = UnixStream::connect(&sock).unwrap();
    stream.set_read_timeout(Some(T)).unwrap();
    let mut w = stream.try_clone().unwrap();
    let mut r = BufReader::new(stream);
    let mut read = || {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str::<ServerMessage>(&line).unwrap()
    };

    w.write_all(b"this is not json\n").unwrap();
    let ServerMessage::Response(resp) = read() else {
        panic!("expected response")
    };
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "malformed");

    w.write_all(b"{\"id\":9,\"cmd\":\"launch_missiles\"}\n")
        .unwrap();
    let ServerMessage::Response(resp) = read() else {
        panic!("expected response")
    };
    assert_eq!(resp.id, Some(9));
    assert_eq!(resp.error.unwrap().code, "malformed");

    let big = format!(
        "{{\"cmd\":\"ping\",\"pad\":\"{}\"}}\n",
        "x".repeat(MAX_LINE_BYTES + 10)
    );
    w.write_all(big.as_bytes()).unwrap();
    let ServerMessage::Response(resp) = read() else {
        panic!("expected response")
    };
    assert_eq!(resp.error.unwrap().code, "line_too_long");

    // Same connection still works afterwards.
    w.write_all(b"{\"id\":10,\"cmd\":\"ping\"}\n").unwrap();
    let ServerMessage::Response(resp) = read() else {
        panic!("expected response")
    };
    assert!(resp.ok);
    assert_eq!(resp.id, Some(10));

    // Abrupt disconnect mid-line is harmless.
    let mut half = UnixStream::connect(&sock).unwrap();
    half.write_all(b"{\"cmd\":\"pi").unwrap();
    drop(half);
    assert!(request_once(&sock, Request::Ping, T).is_ok());
    run.stop();
}

#[test]
fn stale_socket_from_a_crashed_daemon_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    std::fs::create_dir_all(&paths.state_dir).unwrap();
    // A bound-then-dropped listener leaves a socket file nobody listens on.
    drop(UnixListener::bind(paths.socket_file()).unwrap());
    assert!(paths.socket_file().exists());

    let run = start(&paths, FakeClock::new(Timestamp::now()));
    assert!(run.ready.stale_socket_replaced);
    assert!(request_once(&paths.socket_file(), Request::Ping, T).is_ok());
    run.stop();
    assert!(!paths.socket_file().exists());
}

#[test]
fn daemon_waits_for_tui_lease_then_takes_over_and_tui_reclaims_after_stop() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let mut tui = SchedulerLease::new(paths.scheduler_lock_file(), "tui pid 77");
    assert!(tui.try_acquire().unwrap());
    // The lease-holding TUI runs housekeeping in-process first.
    {
        let mut store = Store::open(paths.db_file()).unwrap();
        let clock = FakeClock::new(Timestamp::now());
        let mut s = scheduler(Role::Tui, &clock, "tui pid 77", FakeFeeds::default());
        s.tick(&mut store);
    }

    let run = start(&paths, FakeClock::new(Timestamp::now()));
    let sock = paths.socket_file();
    std::thread::sleep(Duration::from_millis(300));
    let status = request_once(&sock, Request::Status, T).unwrap();
    assert_eq!(status["lease"]["held"], false);
    assert_eq!(status["lease"]["holder"], "waiting: held by tui pid 77");
    // The daemon ran nothing while the TUI held the lease.
    assert_eq!(status["jobs"], serde_json::Value::Null);

    // The TUI sees the daemon and yields on its next tick.
    assert!(muster_daemon::ipc::daemon_alive(&sock));
    tui.release();
    assert!(wait_for(
        || request_once(&sock, Request::Status, T)
            .map(|s| s["lease"]["held"] == true)
            .unwrap_or(false),
        Duration::from_secs(3)
    ));
    assert_eq!(
        probe(&paths.scheduler_lock_file()).unwrap(),
        LockProbe::Held(Some(format!("daemon pid {}", std::process::id())))
    );
    assert!(!tui.try_acquire().unwrap());

    // After the handoff the daemon continues the cadence: housekeeping the TUI just ran is not
    // run again, and status shows who ran it last.
    assert!(wait_for(
        || request_once(&sock, Request::Status, T)
            .map(|s| s["jobs"]["housekeeping.prune"].is_object())
            .unwrap_or(false),
        Duration::from_secs(3)
    ));
    let status = request_once(&sock, Request::Status, T).unwrap();
    let prune = &status["jobs"]["housekeeping.prune"];
    assert_eq!(
        prune["runs_here"], 0,
        "the daemon did not rerun it: {prune}"
    );
    assert_eq!(
        prune["runs"], 1,
        "persisted runs from every holder: {prune}"
    );
    assert_eq!(prune["last_logged"]["holder"], "tui pid 77");
    {
        let store = Store::open(paths.db_file()).unwrap();
        for job in [Job::Rollover, Job::Urgency, Job::Prune] {
            assert_eq!(
                SchedulerRunsRepo::count(store.connection(), job.as_str()).unwrap(),
                1,
                "{job:?} ran once across the handoff"
            );
        }
    }

    run.stop();
    assert!(wait_for(
        || tui.try_acquire().unwrap(),
        Duration::from_secs(2)
    ));
}

fn settings(role: Role) -> SchedulerSettings {
    SchedulerSettings::from_config(role, &MusterConfig::default())
}

fn scheduler(role: Role, clock: &FakeClock, holder: &str, feeds: FakeFeeds) -> Scheduler {
    Scheduler::new(
        settings(role),
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(NoIntegrations),
        Box::new(feeds),
        holder,
    )
}

fn sql_ts(t: Timestamp) -> String {
    muster_store::repo::ts_to_sql(t)
}

#[test]
fn housekeeping_prunes_with_injected_clock() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let now = ts("2027-03-10T12:00:00Z");
    let ago = |d: i64| now.checked_sub(SignedDuration::from_hours(24 * d)).unwrap();
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;

    // Tasks: one deleted 31 days ago (purged), one deleted 10 days ago (kept).
    let (old_task, _) = store
        .batch(AuditActor::User, ago(100), |tx| {
            TasksRepo::create(tx, NewTask::new("ancient", ws))
        })
        .unwrap();
    let (recent_task, _) = store
        .batch(AuditActor::User, ago(40), |tx| {
            TasksRepo::create(tx, NewTask::new("recent", ws))
        })
        .unwrap();
    store
        .batch(AuditActor::User, ago(31), |tx| {
            TasksRepo::soft_delete(tx, old_task.id)
        })
        .unwrap();
    store
        .batch(AuditActor::User, ago(10), |tx| {
            TasksRepo::soft_delete(tx, recent_task.id)
        })
        .unwrap();
    let audit_before: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
        .unwrap();

    // Feeds: one source, three items.
    let conn = store.connection();
    conn.execute(
        "INSERT INTO feed_sources (id, name, kind, url, key, fetcher, last_fetched_at)
         VALUES ('src1', 'Local', 'rss', 'http://127.0.0.1:9/feed.xml', 'rss:local', 'rss', ?1)",
        params![sql_ts(now)],
    )
    .unwrap();
    for (id, fetched, saved) in [
        ("old-unsaved", ago(31), 0),
        ("fresh-unsaved", ago(1), 0),
        ("old-saved", ago(60), 1),
    ] {
        conn.execute(
            "INSERT INTO feed_items (id, source_id, canonical_url, title, fetched_at, is_saved)
             VALUES (?1, 'src1', ?2, ?1, ?3, ?4)",
            params![
                id,
                format!("http://127.0.0.1:9/{id}"),
                sql_ts(fetched),
                saved
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO feed_readability_cache (feed_item_id, content_markdown, fetched_at, expires_at)
             VALUES (?1, 'body', ?2, ?3)",
            params![id, sql_ts(ago(8)), sql_ts(ago(1))],
        )
        .unwrap();
    }

    let clock = FakeClock::new(now);
    let feeds = FakeFeeds::default();
    let mut s = scheduler(Role::Daemon, &clock, "daemon pid test", feeds.clone());
    s.tick(&mut store);

    let conn = store.connection();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert!(
        TasksRepo::get(conn, old_task.id).unwrap().is_none(),
        "31d trash purged"
    );
    assert!(
        TasksRepo::get(conn, recent_task.id).unwrap().is_some(),
        "10d trash kept"
    );
    let audit_after = count("SELECT COUNT(*) FROM audit_log");
    assert!(
        audit_after < audit_before,
        "audit rows older than 90d pruned"
    );
    assert_eq!(
        count(&format!(
            "SELECT COUNT(*) FROM audit_log WHERE timestamp < '{}'",
            sql_ts(ago(90))
        )),
        0
    );
    let items: Vec<String> = {
        let mut st = conn
            .prepare("SELECT id FROM feed_items ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(items, vec!["fresh-unsaved", "old-saved"]);
    let cached: Vec<String> = {
        let mut st = conn
            .prepare("SELECT feed_item_id FROM feed_readability_cache ORDER BY feed_item_id")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        cached,
        vec!["old-saved"],
        "7d unsaved readability cache pruned"
    );

    for job in [Job::Rollover, Job::Urgency, Job::Prune] {
        assert_eq!(
            SchedulerRunsRepo::count(conn, job.as_str()).unwrap(),
            1,
            "{job:?}"
        );
    }
    let prune = SchedulerRunsRepo::last(conn, Job::Prune.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(prune.outcome, "ok");
    assert!(prune.detail.unwrap().contains("trash 1"));

    // Within the same hour/day nothing re-runs; an hour later only urgency does; the next
    // local day rollover runs again.
    clock.advance_secs(60);
    s.tick(&mut store);
    clock.advance_secs(3600);
    s.tick(&mut store);
    let conn = store.connection();
    assert_eq!(
        SchedulerRunsRepo::count(conn, Job::Urgency.as_str()).unwrap(),
        2
    );
    assert_eq!(
        SchedulerRunsRepo::count(conn, Job::Prune.as_str()).unwrap(),
        1
    );
    assert_eq!(
        SchedulerRunsRepo::count(conn, Job::Rollover.as_str()).unwrap(),
        1
    );
    clock.set(ts("2027-03-11T00:00:30Z"));
    s.tick(&mut store);
    assert_eq!(
        SchedulerRunsRepo::count(store.connection(), Job::Rollover.as_str()).unwrap(),
        2
    );
    assert_eq!(
        SchedulerRunsRepo::count(store.connection(), Job::Prune.as_str()).unwrap(),
        1,
        "prune waits a full 24h"
    );
}

#[test]
fn midnight_rollover_moves_overdue_scheduled_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let (task, _) = store
        .batch(AuditActor::User, ts("2027-03-09T09:00:00Z"), |tx| {
            let mut t = NewTask::new("yesterday's plan", ws);
            t.scheduled_for = Some(jiff::civil::date(2027, 3, 9));
            TasksRepo::create(tx, t)
        })
        .unwrap();
    let clock = FakeClock::new(ts("2027-03-09T23:59:00Z"));
    let mut s = scheduler(
        Role::Daemon,
        &clock,
        "daemon pid test",
        FakeFeeds::default(),
    );
    s.tick(&mut store);
    let t = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(t.rollover_count, 0);
    clock.set(ts("2027-03-10T00:00:05Z"));
    let events = s.tick(&mut store);
    let t = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(t.scheduled_for, Some(jiff::civil::date(2027, 3, 10)));
    assert_eq!(t.rollover_count, 1);
    assert!(
        events
            .iter()
            .any(|e| e.kind == EventKind::DbChanged && e.data["source"] == "housekeeping.rollover")
    );
}

#[test]
fn jobs_run_once_under_lease_contention() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let now = ts("2027-05-01T10:00:00Z");
    let barrier = Arc::new(std::sync::Barrier::new(6));
    let ticks = Arc::new(AtomicUsize::new(0));
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let paths = paths.clone();
            let barrier = Arc::clone(&barrier);
            let ticks = Arc::clone(&ticks);
            std::thread::spawn(move || {
                let mut store = Store::open(paths.db_file()).unwrap();
                let clock = FakeClock::new(now);
                let holder = format!("holder {i}");
                let mut lease = SchedulerLease::new(paths.scheduler_lock_file(), holder.clone());
                let mut s = scheduler(
                    if i == 0 { Role::Daemon } else { Role::Tui },
                    &clock,
                    &holder,
                    FakeFeeds::default(),
                );
                barrier.wait();
                for _ in 0..20 {
                    if lease.try_acquire().unwrap() {
                        s.tick(&mut store);
                        ticks.fetch_add(1, Ordering::SeqCst);
                        lease.release();
                    }
                    std::thread::yield_now();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert!(ticks.load(Ordering::SeqCst) >= 1);
    let store = Store::open(paths.db_file()).unwrap();
    for job in [Job::Rollover, Job::Urgency, Job::Prune] {
        assert_eq!(
            SchedulerRunsRepo::count(store.connection(), job.as_str()).unwrap(),
            1,
            "{job:?} ran exactly once across all lease holders"
        );
    }
}

#[test]
fn run_claims_are_atomic_even_without_the_lease() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    drop(open_store(&paths));
    let now = ts("2027-05-01T10:00:00Z");
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let paths = paths.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut store = Store::open(paths.db_file()).unwrap();
                let clock = FakeClock::new(now);
                let mut s = scheduler(Role::Tui, &clock, &format!("t{i}"), FakeFeeds::default());
                barrier.wait();
                s.tick(&mut store);
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let store = Store::open(paths.db_file()).unwrap();
    assert_eq!(
        SchedulerRunsRepo::count(store.connection(), Job::Prune.as_str()).unwrap(),
        1
    );
}

#[test]
fn daemon_reminders_fire_once_and_emit_reminder_fired() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let now = ts("2027-06-01T08:58:00Z");
    store
        .batch(AuditActor::User, now, |tx| {
            let mut t = NewTask::new("Send the report", ws);
            t.due_at = Some(ts("2027-06-01T09:10:00Z"));
            t.due_has_time = true;
            TasksRepo::create(tx, t)
        })
        .unwrap();
    let clock = FakeClock::new(now);
    let notifier = RecordingNotifier::new();
    let mut s = Scheduler::new(
        SchedulerSettings {
            jobs: JobSet {
                sync: false,
                reminders: true,
                feeds: false,
                housekeeping: false,
            },
            ..settings(Role::Daemon)
        },
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(notifier.clone()),
        Box::new(NoIntegrations),
        Box::new(FakeFeeds::default()),
        "daemon pid test",
    );
    assert!(s.tick(&mut store).is_empty(), "not due yet");
    clock.set(ts("2027-06-01T09:00:45Z")); // default lead is 10 min before due
    let events = s.tick(&mut store);
    assert_eq!(notifier.sent().len(), 1);
    assert!(notifier.sent()[0].title.contains("Send the report"));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventKind::ReminderFired);
    assert!(
        events[0].data["title"]
            .as_str()
            .unwrap()
            .contains("Send the report")
    );
    clock.advance_secs(60);
    assert!(
        s.tick(&mut store).is_empty(),
        "claimed reminders never refire"
    );
    assert_eq!(notifier.sent().len(), 1);
    assert_eq!(
        SchedulerRunsRepo::count(store.connection(), Job::Reminders.as_str()).unwrap(),
        1
    );
}

#[test]
fn daemon_feed_cadence_is_doubled_with_a_floor() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let cfg = FeedsConfig::default();
    let now = ts("2027-06-01T12:00:00Z");
    muster_feeds::sync_config(store.connection_mut(), &cfg, now).unwrap();
    let sources = FeedsRepo::list_sources(store.connection()).unwrap();
    let hn = sources.iter().find(|s| s.fetcher == "hn").unwrap();
    let rss = sources
        .iter()
        .find(|s| s.fetcher == "rss" || s.fetcher == "releases" || s.fetcher == "arxiv");
    // Aggregators: TUI 15 min -> daemon max(30, 30) = 30 min.
    assert_eq!(daemon_feed_interval(hn, &cfg), Duration::from_secs(30 * 60));
    if let Some(rss) = rss {
        // RSS: TUI 60 min -> daemon 120 min.
        assert_eq!(
            daemon_feed_interval(rss, &cfg),
            Duration::from_secs(120 * 60)
        );
    }
    let mut floor_cfg = cfg.clone();
    floor_cfg.refresh.daemon_floor_minutes = 90;
    assert_eq!(
        daemon_feed_interval(hn, &floor_cfg),
        Duration::from_secs(90 * 60)
    );

    // Never-fetched sources are due; a source fetched 20 min ago is not due for the daemon.
    let due = daemon_due_sources(&sources, &cfg, now);
    assert!(due.contains(&hn.id));
    let mut fetched = hn.clone();
    fetched.last_fetched_at = Some(now.checked_sub(SignedDuration::from_mins(20)).unwrap());
    assert!(daemon_due_sources(std::slice::from_ref(&fetched), &cfg, now).is_empty());
    fetched.last_fetched_at = Some(now.checked_sub(SignedDuration::from_mins(31)).unwrap());
    assert_eq!(daemon_due_sources(&[fetched], &cfg, now).len(), 1);

    // The daemon scheduler only asks the refresher for due ids; the TUI uses Due mode for all.
    let clock = FakeClock::new(now);
    let feeds = FakeFeeds::default();
    let mut d = scheduler(Role::Daemon, &clock, "daemon", feeds.clone());
    d.tick(&mut store);
    let opts = feeds.last.lock().unwrap().clone().unwrap();
    assert_eq!(opts.mode, muster_feeds::RefreshMode::Due);
    assert!(opts.source_ids.unwrap().contains(&hn.id));
    // The TUI normally leaves scheduled refresh to its feed worker (JobSet::TUI.feeds = false);
    // with feeds enabled, the shared scheduler uses Due mode for all sources.
    const { assert!(!JobSet::TUI.feeds) };
    let tui_feeds = FakeFeeds::default();
    let mut t = Scheduler::new(
        SchedulerSettings {
            jobs: JobSet::ALL,
            ..settings(Role::Tui)
        },
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(NoIntegrations),
        Box::new(tui_feeds.clone()),
        "tui",
    );
    t.tick(&mut store);
    let opts = tui_feeds.last.lock().unwrap().clone().unwrap();
    assert_eq!(opts.source_ids, None);
    // Feed checks are paced by `feed_check_minutes` (5 min default).
    t.tick(&mut store);
    assert_eq!(tui_feeds.calls.load(Ordering::SeqCst), 1);
    clock.advance_secs(301);
    t.tick(&mut store);
    assert_eq!(tui_feeds.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn socket_path_too_long_is_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let deep = dir.path().join("x".repeat(90));
    let paths = MusterPaths::from_roots(deep.join("c"), deep.join("d"), deep.join("s"));
    let (opts, _, _) = options(&paths, FakeClock::new(Timestamp::now()));
    let err = daemon::run(opts).unwrap_err();
    assert!(matches!(err, DaemonError::SocketPath(_)), "{err:?}");
    assert!(err.to_string().contains("Unix socket limit"));
    assert!(!paths.daemon_lock_file().exists(), "no lock taken");
}

fn sock_dir(paths: &MusterPaths) -> std::path::PathBuf {
    paths.socket_file().parent().unwrap().to_path_buf()
}

/// A scheduled feed refresh that a TUI feed worker started (its `running` row in
/// `scheduler_runs`) holds the daemon's feed job back until it finishes, so a source is not
/// fetched twice when the daemon takes the lease mid-refresh.
#[test]
fn p53_daemon_feed_job_waits_for_an_in_flight_tui_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let now = ts("2027-06-01T12:00:00Z");
    muster_feeds::sync_config(store.connection_mut(), &FeedsConfig::default(), now).unwrap();
    let run = SchedulerRunsRepo::claim(
        store.connection(),
        Job::Feeds.as_str(),
        "tui pid 4242 (feeds)",
        4242,
        now,
        now,
    )
    .unwrap()
    .unwrap();
    let clock = FakeClock::new(now);
    let feeds = FakeFeeds::default();
    let mut d = scheduler(Role::Daemon, &clock, "daemon", feeds.clone());
    d.tick(&mut store);
    assert_eq!(
        feeds.calls.load(Ordering::SeqCst),
        0,
        "the TUI's refresh is still in flight"
    );
    clock.advance_secs(20);
    SchedulerRunsRepo::finish(
        store.connection(),
        run,
        muster_store::RunOutcome::Ok,
        None,
        muster_daemon::Clock::now(&clock),
    )
    .unwrap();
    clock.advance_secs(20);
    d.tick(&mut store);
    assert_eq!(
        feeds.calls.load(Ordering::SeqCst),
        1,
        "re-checked soon after the TUI finished, not a full check interval later"
    );
}

#[test]
fn reminders_job_records_runs_and_last_run_at_when_fired() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let created = ts("2027-03-10T08:00:00Z");
    let due_at = ts("2027-03-10T10:00:00Z");
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let mut task = NewTask::new("Call Alice", ws);
    task.due_at = Some(due_at);
    task.due_has_time = true;
    store
        .batch(AuditActor::User, created, |tx| TasksRepo::create(tx, task))
        .unwrap();

    let fire_time = ts("2027-03-10T09:50:00Z");
    let clock = FakeClock::new(fire_time);
    let mut d = scheduler(Role::Daemon, &clock, "daemon", FakeFeeds::default());
    let events = d.tick(&mut store);
    assert!(
        events
            .iter()
            .any(|e| e.kind == muster_daemon::ipc::EventKind::ReminderFired),
        "expected ReminderFired event, got {events:?}"
    );
    let stats = d.stats_json(Some(&store));
    let rem = &stats["reminders"];
    assert_eq!(rem["runs"], 1, "{rem}");
    assert!(rem["last_run_at"].is_string(), "{rem}");
    assert!(rem["last_logged"].is_object(), "{rem}");
}

/// B1 / B17: a daemon started after the TUI fired reminders reports those persisted runs, so
/// `runs` agrees with `last_logged` instead of showing `runs 0` next to a TUI-fired `last`.
#[test]
fn reminders_runs_count_persisted_rows_from_every_holder() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let mut store = open_store(&paths);
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let mut task = NewTask::new("Call Alice", ws);
    task.due_at = Some(ts("2027-03-10T10:00:00Z"));
    task.due_has_time = true;
    store
        .batch(AuditActor::User, ts("2027-03-10T08:00:00Z"), |tx| {
            TasksRepo::create(tx, task)
        })
        .unwrap();

    // The TUI's reminder poller fires and logs the run the way `time_db.rs` does.
    let fired_at = ts("2027-03-10T09:50:00Z");
    let fired = muster_daemon::due_notifications(
        &store,
        fired_at,
        &muster_core::config::NotificationsConfig::default(),
        &TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(fired.len(), 1, "{fired:?}");
    SchedulerRunsRepo::record(
        store.connection(),
        Job::Reminders.as_str(),
        "tui pid 42",
        42,
        fired_at,
        muster_store::RunOutcome::Ok,
        Some("1 notification(s)"),
    )
    .unwrap();

    // The daemon starts later: its own process never ran the job.
    let clock = FakeClock::new(ts("2027-03-10T09:55:00Z"));
    let d = scheduler(Role::Daemon, &clock, "daemon", FakeFeeds::default());
    let stats = d.stats_json(Some(&store));
    let rem = &stats["reminders"];
    assert_eq!(rem["runs"], 1, "persisted TUI run is counted: {rem}");
    assert_eq!(rem["runs_here"], 0, "{rem}");
    assert_eq!(rem["last_logged"]["holder"], "tui pid 42", "{rem}");
}
