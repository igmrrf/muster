//! `muster daemon start`: single-instance lock, socket server, scheduler lease, job loop and
//! clean `SIGTERM`/`SIGINT` shutdown (SPEC §6.8, §13.2; ADR-0004, ADR-0007).
//!
//! Lifecycle:
//!
//! 1. Validate the socket path length, then take `daemon.lock` (a second daemon exits with
//!    [`DaemonError::AlreadyRunning`]).
//! 2. Bind `muster.sock` (mode `0600`), replacing a stale socket left by a crashed daemon.
//! 3. Loop: take `scheduler.lock` as soon as the lease-holding TUI yields it (TUIs yield on
//!    their next tick once they see the socket), run due jobs, fan events out to subscribers,
//!    and watch `PRAGMA data_version` for writes made by other processes.
//! 4. On a signal or `stop` request: stop accepting, let in-flight requests finish, close
//!    SQLite, remove `muster.sock`, release the lease, and unlink + release `daemon.lock`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::{MusterConfig, MusterPaths};
use muster_store::{Store, StoreError};
use serde_json::{Value, json};
use thiserror::Error;

use crate::ipc::{EventKind, IpcError, Request, check_socket_path};
use crate::lease::{LeaseError, LockFile, SchedulerLease, probe};
use crate::notifier::Notifier;
use crate::reminders::Clock;
use crate::scheduler::{
    FeedRefresher, NO_INTEGRATIONS, Role, Scheduler, SchedulerEvent, SchedulerSettings, SyncHook,
};
use crate::server::{Handler, Hub, IpcServer, Reply, StaleSocket};

/// Errors that stop the daemon from starting or running.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// The socket path is too long for `sockaddr_un`.
    #[error(transparent)]
    SocketPath(IpcError),
    /// Another daemon holds `daemon.lock`.
    #[error("muster daemon is already running ({}); lock: {}", holder.as_deref().unwrap_or("holder unknown"), lock.display())]
    AlreadyRunning {
        holder: Option<String>,
        lock: PathBuf,
    },
    #[error(transparent)]
    Lock(LeaseError),
    #[error("cannot open the database: {0}")]
    Store(#[from] StoreError),
    #[error("cannot start the socket server: {0}")]
    Ipc(IpcError),
    #[error("cannot install signal handlers: {0}")]
    Signals(std::io::Error),
}

/// Information printed once the daemon is listening.
#[derive(Debug, Clone)]
pub struct ReadyInfo {
    pub pid: u32,
    pub socket: PathBuf,
    pub stale_socket_replaced: bool,
}

/// Callback invoked once the socket is bound.
pub type ReadyCallback = Box<dyn FnOnce(&ReadyInfo) + Send>;

/// Why and how the daemon stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonExit {
    /// `SIGTERM`, `SIGINT`, `stop request`, `parent process exited`, or `shutdown flag`.
    pub reason: String,
}

/// Everything [`run`] needs; production values come from [`DaemonOptions::production`].
pub struct DaemonOptions {
    pub paths: MusterPaths,
    pub config: MusterConfig,
    pub clock: Arc<dyn Clock>,
    pub tz: TimeZone,
    pub notifier: Box<dyn Notifier>,
    pub sync: Box<dyn SyncHook>,
    pub feeds: Box<dyn FeedRefresher>,
    /// Scheduler tick interval (default 1 s).
    pub tick: Duration,
    /// How often to retry `scheduler.lock` while a TUI still holds it (default 500 ms).
    pub lease_retry: Duration,
    /// How often to check `PRAGMA data_version` for external writes (default 2 s).
    pub data_version_poll: Duration,
    /// Install `SIGTERM`/`SIGINT` handlers (off for in-process tests).
    pub handle_signals: bool,
    /// External shutdown trigger (tests); also set by signals and `stop`.
    pub shutdown: Arc<AtomicBool>,
    /// Called once the socket is bound.
    pub on_ready: Option<ReadyCallback>,
    /// Shut down when the parent process is no longer this pid (it exited and the daemon was
    /// re-parented). Set by `muster daemon start` when `MUSTER_EXIT_WITH_PARENT=1`, so a daemon
    /// started by a test harness never outlives it, even when the harness is SIGKILLed (P-128).
    pub exit_with_parent: Option<u32>,
}

impl std::fmt::Debug for DaemonOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonOptions")
            .field("paths", &self.paths)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl DaemonOptions {
    /// Real clock, configured notifier, engine sync hook, network feed refresher, signals on.
    #[must_use]
    pub fn production(paths: MusterPaths, config: MusterConfig) -> Self {
        let notifier = crate::notifier::notifier_from_config(&config.config.notifications);
        let sync = crate::sync_hook::hook_from_config(&config);
        Self {
            paths,
            config,
            clock: Arc::new(crate::reminders::SystemClock),
            tz: TimeZone::system(),
            notifier,
            sync,
            feeds: Box::new(crate::scheduler::NetworkFeedRefresher),
            tick: Duration::from_secs(1),
            lease_retry: Duration::from_millis(500),
            data_version_poll: Duration::from_secs(2),
            handle_signals: true,
            shutdown: Arc::new(AtomicBool::new(false)),
            on_ready: None,
            exit_with_parent: None,
        }
    }
}

struct Core {
    scheduler: Scheduler,
    store: Store,
}

struct Shared {
    core: Mutex<Option<Core>>,
    lease_held: AtomicBool,
    lease_desc: Mutex<String>,
    jobs: Mutex<Value>,
    known_data_version: AtomicI64,
    started_at: Timestamp,
    started: Instant,
    pid: u32,
    socket: PathBuf,
    db: PathBuf,
    integrations: usize,
    shutdown: Arc<AtomicBool>,
    stop_reason: Mutex<Option<String>>,
}

impl Shared {
    fn broadcast(&self, hub: &Hub, events: Vec<SchedulerEvent>) {
        for e in events {
            hub.broadcast(e.kind, e.data);
        }
    }

    fn status(&self, hub: &Hub) -> Value {
        json!({
            "running": true,
            "pid": self.pid,
            "version": env!("CARGO_PKG_VERSION"),
            "started_at": self.started_at.to_string(),
            "uptime_secs": self.started.elapsed().as_secs(),
            "socket": self.socket.display().to_string(),
            "db": self.db.display().to_string(),
            "lease": {
                "held": self.lease_held.load(Ordering::SeqCst),
                "holder": self.lease_desc.lock().map(|d| d.clone()).unwrap_or_default(),
            },
            "subscribers": hub.subscriber_count(),
            "integrations": {
                "configured": self.integrations,
                "message": if self.integrations == 0 { NO_INTEGRATIONS.to_owned() } else { format!("{} configured", self.integrations) },
            },
            "jobs": self.jobs.lock().map(|j| j.clone()).unwrap_or(Value::Null),
        })
    }

    fn with_core<T>(&self, f: impl FnOnce(&mut Core) -> T) -> Option<T> {
        let mut guard = self.core.lock().ok()?;
        guard.as_mut().map(f)
    }
}

impl Handler for Shared {
    fn handle(&self, request: &Request, hub: &Hub) -> Reply {
        match request {
            Request::Ping => Reply::Ok(json!({
                "pong": true,
                "pid": self.pid,
                "version": env!("CARGO_PKG_VERSION"),
            })),
            Request::NotifyChanged { source } => {
                // Absorb the writer's commit into our data_version baseline (without blocking on
                // a long-running job) so the poll does not announce the same change again.
                if let Ok(mut guard) = self.core.try_lock()
                    && let Some(core) = guard.as_mut()
                    && let Ok(dv) = core.store.data_version()
                {
                    self.known_data_version.store(dv, Ordering::SeqCst);
                }
                let n = hub.broadcast(
                    EventKind::DbChanged,
                    json!({ "source": source.clone().unwrap_or_else(|| "client".to_owned()) }),
                );
                Reply::Ok(json!({ "delivered": n }))
            }
            Request::Sync { provider, full } => {
                let res = self.with_core(|c| {
                    c.scheduler
                        .sync_now(&mut c.store, provider.as_deref(), *full)
                });
                match res {
                    Some(Ok((outcome, events))) => {
                        self.broadcast(hub, events);
                        Reply::Ok(json!({
                            "integrations": outcome.integrations,
                            "message": outcome.message,
                            "ok": outcome.ok,
                            "report": outcome.report,
                        }))
                    }
                    Some(Err(e)) => Reply::err(e.code(), e.to_string()),
                    None => Reply::err("internal", "daemon is shutting down"),
                }
            }
            Request::Refresh { source, due } => {
                let res = self.with_core(|c| {
                    c.scheduler
                        .refresh_now(&mut c.store, source.as_deref(), *due)
                });
                match res {
                    Some(Ok((report, events))) => {
                        self.broadcast(hub, events);
                        Reply::Ok(report)
                    }
                    Some(Err(e)) => {
                        let mut msg = e.to_string();
                        if let crate::scheduler::JobError::UnknownSource {
                            suggestion: Some(s),
                            ..
                        } = &e
                        {
                            msg.push_str(&format!(" (did you mean `{s}`?)"));
                        }
                        Reply::err(e.code(), msg)
                    }
                    None => Reply::err("internal", "daemon is shutting down"),
                }
            }
            Request::Status => Reply::Ok(self.status(hub)),
            Request::Stop => {
                if let Ok(mut r) = self.stop_reason.lock() {
                    r.get_or_insert_with(|| "stop request".to_owned());
                }
                self.shutdown.store(true, Ordering::SeqCst);
                Reply::Ok(json!({ "stopping": true, "pid": self.pid }))
            }
            Request::Subscribe => Reply::err("internal", "subscribe is handled by the server"),
        }
    }
}

/// Spawn a thread that sets `shutdown` on `SIGTERM`/`SIGINT`. Returns once handlers are live.
fn install_signal_thread(
    shutdown: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<String>>>,
) -> Result<(), DaemonError> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
    std::thread::Builder::new()
        .name("muster-signals".to_owned())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            rt.block_on(async move {
                use tokio::signal::unix::{SignalKind, signal};
                let mut term = match signal(SignalKind::terminate()) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let mut int = match signal(SignalKind::interrupt()) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                loop {
                    let name = tokio::select! {
                        _ = term.recv() => "SIGTERM",
                        _ = int.recv() => "SIGINT",
                        () = tokio::time::sleep(Duration::from_millis(200)) => {
                            if shutdown.load(Ordering::SeqCst) {
                                return;
                            }
                            continue;
                        }
                    };
                    tracing::info!(signal = name, "shutdown signal received");
                    if let Ok(mut r) = reason.lock() {
                        r.get_or_insert_with(|| name.to_owned());
                    }
                    shutdown.store(true, Ordering::SeqCst);
                    return;
                }
            });
        })
        .map_err(DaemonError::Signals)?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(DaemonError::Signals(e)),
        Err(_) => Err(DaemonError::Signals(std::io::Error::other(
            "signal thread did not start",
        ))),
    }
}

/// Run the daemon until a signal, a `stop` request, or `opts.shutdown` is set.
pub fn run(opts: DaemonOptions) -> Result<DaemonExit, DaemonError> {
    let DaemonOptions {
        paths,
        config,
        clock,
        tz,
        notifier,
        sync,
        feeds,
        tick,
        lease_retry,
        data_version_poll,
        handle_signals,
        shutdown,
        on_ready,
        exit_with_parent,
    } = opts;
    let socket = paths.socket_file();
    check_socket_path(&socket).map_err(DaemonError::SocketPath)?;

    let pid = std::process::id();
    let holder = format!("daemon pid {pid}");
    let daemon_lock = match LockFile::try_acquire(&paths.daemon_lock_file(), &holder) {
        Ok(l) => l,
        Err(LeaseError::Held { holder, path }) => {
            return Err(DaemonError::AlreadyRunning { holder, lock: path });
        }
        Err(e) => return Err(DaemonError::Lock(e)),
    };

    let store = Store::open(paths.db_file())?;
    let integrations = sync.integrations();
    let scheduler = Scheduler::new(
        SchedulerSettings::from_config(Role::Daemon, &config),
        clock,
        tz,
        notifier,
        sync,
        feeds,
        holder.clone(),
    )
    .with_ai(
        crate::ai_jobs::AiTriggers::from_config(&config)
            .map(|t| t.with_config_file(paths.config_file())),
    );
    let known = store.data_version().unwrap_or(0);
    let stop_reason: Arc<Mutex<Option<String>>> = Arc::default();
    let shared = Arc::new(Shared {
        core: Mutex::new(Some(Core { scheduler, store })),
        lease_held: AtomicBool::new(false),
        lease_desc: Mutex::new("not yet acquired".to_owned()),
        jobs: Mutex::new(Value::Null),
        known_data_version: AtomicI64::new(known),
        started_at: Timestamp::now(),
        started: Instant::now(),
        pid,
        socket: socket.clone(),
        db: paths.db_file(),
        integrations,
        shutdown: Arc::clone(&shutdown),
        stop_reason: Mutex::new(None),
    });

    if handle_signals {
        install_signal_thread(Arc::clone(&shutdown), Arc::clone(&stop_reason))?;
    }

    let handler: Arc<dyn Handler> = Arc::clone(&shared) as Arc<dyn Handler>;
    let (server, stale) = match IpcServer::bind(&socket, handler, Arc::clone(&shutdown)) {
        Ok(s) => s,
        Err(e) => {
            daemon_lock.release_and_remove();
            return Err(DaemonError::Ipc(e));
        }
    };
    let hub = server.hub();
    tracing::info!(socket = %socket.display(), pid, "muster daemon listening");
    if let Some(cb) = on_ready {
        cb(&ReadyInfo {
            pid,
            socket: socket.clone(),
            stale_socket_replaced: stale == StaleSocket::Replaced,
        });
    }

    let mut lease = SchedulerLease::new(paths.scheduler_lock_file(), holder.clone());
    let step = Duration::from_millis(50);
    let mut next_lease_try = Instant::now();
    let mut next_tick = Instant::now();
    let mut next_dv = Instant::now() + data_version_poll;
    while !shutdown.load(Ordering::SeqCst) {
        if let Some(parent) = exit_with_parent
            && std::os::unix::process::parent_id() != parent
        {
            if let Ok(mut r) = stop_reason.lock() {
                r.get_or_insert_with(|| "parent process exited".to_owned());
            }
            break;
        }
        let now = Instant::now();
        if !lease.is_held() && now >= next_lease_try {
            next_lease_try = now + lease_retry;
            match lease.try_acquire() {
                Ok(true) => {
                    tracing::info!("scheduler lease acquired");
                    shared.lease_held.store(true, Ordering::SeqCst);
                    if let Ok(mut d) = shared.lease_desc.lock() {
                        d.clone_from(&holder);
                    }
                    next_tick = now;
                }
                Ok(false) => {
                    let who = probe(lease.path())
                        .map(|p| p.describe())
                        .unwrap_or_else(|e| e.to_string());
                    if let Ok(mut d) = shared.lease_desc.lock() {
                        *d = format!("waiting: {who}");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "scheduler lease error"),
            }
        }
        if lease.is_held() && now >= next_tick {
            next_tick = now + tick;
            let out = shared.with_core(|c| {
                let events = c.scheduler.tick(&mut c.store);
                let dv = c.store.data_version().ok();
                (events, c.scheduler.stats_json(Some(&c.store)), dv)
            });
            if let Some((events, stats, _)) = out {
                if let Ok(mut j) = shared.jobs.lock() {
                    *j = stats;
                }
                shared.broadcast(&hub, events);
            }
        }
        if now >= next_dv {
            next_dv = now + data_version_poll;
            let dv = shared.with_core(|c| c.store.data_version().ok()).flatten();
            if let Some(dv) = dv
                && shared.known_data_version.swap(dv, Ordering::SeqCst) != dv
            {
                hub.broadcast(EventKind::DbChanged, json!({ "source": "external" }));
            }
        }
        std::thread::sleep(step);
    }

    let reason = stop_reason
        .lock()
        .ok()
        .and_then(|r| r.clone())
        .or_else(|| shared.stop_reason.lock().ok().and_then(|r| r.clone()))
        .unwrap_or_else(|| "shutdown flag".to_owned());
    tracing::info!(%reason, "muster daemon shutting down");
    // Drain: join client threads (their in-flight requests finish first) and remove the socket.
    server.shutdown();
    // Close SQLite (checkpoints WAL) once no request can still use it. A background AI run
    // still in flight is closed as interrupted first, so the next lease holder retries it at
    // once (P-130).
    if let Ok(mut core) = shared.core.lock() {
        if let Some(c) = core.as_mut() {
            let _ = c.scheduler.abandon_ai(&c.store);
        }
        core.take();
    }
    lease.release();
    daemon_lock.release_and_remove();
    tracing::info!("muster daemon stopped");
    Ok(DaemonExit { reason })
}
