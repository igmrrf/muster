//! The shared background scheduler (SPEC §6.8, §13.2; ADR-0004).
//!
//! The same [`Scheduler`] runs inside `muster daemon` ([`Role::Daemon`]) or, without a daemon,
//! inside the TUI that holds `scheduler.lock` ([`Role::Tui`]). It owns four jobs:
//!
//! 1. **Integration sync & outbox flush** through a [`SyncHook`]: incremental pull on the
//!    `[daemon]` cadence (full reconcile every `[sync] full_reconcile_hours`), plus a debounced
//!    outbox drain checked on every tick ([`crate::sync_hook::EngineSyncHook`]; the
//!    [`NoIntegrations`] stub when nothing is configured).
//! 2. **Reminders**: coalesced desktop notifications via [`crate::due_notifications`].
//! 3. **Feed refresh**: per-source cadences from `feeds.toml`; the daemon polls each source at
//!    twice its TUI interval and never more often than `daemon_floor_minutes`.
//! 4. **Housekeeping**: midnight rollover, hourly urgency recompute, and a daily prune pass
//!    (30-day Trash, 90-day AuditLog, unsaved feed items, unsaved readability cache).
//!
//! Interval jobs are claimed in the `scheduler_runs` table before they run, so a job never runs
//! twice inside its window even across a lease handoff between processes.

use std::collections::BTreeMap;

/// How long a TUI feed refresh's `running` row holds the scheduler's feed job back.
const FEED_RUN_GUARD: Duration = Duration::from_secs(10 * 60);
/// How soon the feed job looks again while a TUI refresh is in flight.
const FEED_RUN_RECHECK: Duration = Duration::from_secs(15);
use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use muster_core::config::{DaemonConfig, NotificationsConfig};
use muster_core::{FeedsConfig, MusterConfig, UrgencyConfig};
use muster_feeds::{
    FeedError, RefreshMode, RefreshOptions, RefreshReport, SourceStatus, engine::interval_for,
    refresh_blocking, resolve_source_filter, sync_config,
};
use muster_store::{FeedSource, FeedsRepo, RunOutcome, SchedulerRunsRepo, Store, StoreError};
use rusqlite::Connection;
use serde_json::{Value, json};
use thiserror::Error;

use crate::ipc::EventKind;
use crate::notifier::{Notification, Notifier};
use crate::reminders::{Clock, due_notifications};

/// Scheduler run-log rows older than this are pruned by housekeeping.
const RUN_LOG_RETENTION_DAYS: u64 = 7;

/// Which process is running the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `muster daemon` (slower cadences).
    Daemon,
    /// The lease-holding TUI (in-process fallback).
    Tui,
}

impl Role {
    /// Stable label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Tui => "tui",
        }
    }
}

/// Scheduled job identifiers (also the `scheduler_runs.job` values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Job {
    Sync,
    Reminders,
    Feeds,
    Rollover,
    Urgency,
    Prune,
}

impl Job {
    /// Every job in run order.
    pub const ALL: [Self; 6] = [
        Self::Sync,
        Self::Reminders,
        Self::Feeds,
        Self::Rollover,
        Self::Urgency,
        Self::Prune,
    ];

    /// Stored / reported name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Reminders => "reminders",
            Self::Feeds => "feeds",
            Self::Rollover => "housekeeping.rollover",
            Self::Urgency => "housekeeping.urgency",
            Self::Prune => "housekeeping.prune",
        }
    }
}

/// Which job groups this scheduler instance runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSet {
    pub sync: bool,
    pub reminders: bool,
    pub feeds: bool,
    pub housekeeping: bool,
}

impl JobSet {
    /// All four jobs (the daemon).
    pub const ALL: Self = Self {
        sync: true,
        reminders: true,
        feeds: true,
        housekeeping: true,
    };

    /// The TUI fallback. Reminders stay on the TUI's focus-aware poller and scheduled feed
    /// refresh on the TUI feed worker; both are gated by the same lease.
    pub const TUI: Self = Self {
        sync: true,
        reminders: false,
        feeds: false,
        housekeeping: true,
    };

    const fn enabled(self, job: Job) -> bool {
        match job {
            Job::Sync => self.sync,
            Job::Reminders => self.reminders,
            Job::Feeds => self.feeds,
            Job::Rollover | Job::Urgency | Job::Prune => self.housekeeping,
        }
    }
}

/// Errors from a job.
#[derive(Debug, Error)]
pub enum JobError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Feed(#[from] FeedError),
    #[error(transparent)]
    Reminders(#[from] crate::reminders::SchedulerError),
    /// Unknown feed source in a manual refresh.
    #[error("feed source `{needle}` not found")]
    UnknownSource {
        needle: String,
        suggestion: Option<String>,
    },
}

impl JobError {
    /// IPC error code for this error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownSource { .. } => "not_found",
            Self::Feed(e) if e.is_network() => "network",
            Self::Feed(FeedError::Config(_) | FeedError::InvalidUrl(_)) => "user",
            _ => "internal",
        }
    }
}

/// Result of an integration sync pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    /// Configured integrations.
    pub integrations: usize,
    /// Human summary.
    pub message: String,
    /// `false` when an account ended in an error state (auth, rate limit, failed ops).
    pub ok: bool,
    /// Structured per-account report (`muster_sync::SyncReport` as JSON; never secrets).
    pub report: Value,
}

/// What a sync pass should do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRequest {
    /// Only this provider (`github`) or account (`github/work`).
    pub provider: Option<String>,
    /// Force a full reconcile.
    pub full: bool,
    /// Explicit user request (`muster sync`, `R`): skip the debounce and retry accounts whose
    /// auth previously expired.
    pub manual: bool,
}

/// Job 1 hook: integration sync & write-outbox flush.
pub trait SyncHook: Send {
    /// Number of configured integrations (`0` means the job is a no-op).
    fn integrations(&self) -> usize;
    /// Run one sync pass (pull, then drain the outbox).
    fn run(
        &mut self,
        store: &mut Store,
        req: &SyncRequest,
        now: Timestamp,
    ) -> Result<SyncOutcome, JobError>;
    /// Tell the hook which scheduler runs it (per-provider pull cadences).
    fn set_role(&mut self, _role: Role) {}

    /// Shortest per-account pull interval for the hook's role, when shorter than the
    /// `[daemon]` cadence (Google: 2 min in the TUI, 10 min in the daemon). The sync job then
    /// ticks at this interval and the hook pulls only the accounts that are due.
    fn pull_interval(&self) -> Option<Duration> {
        None
    }

    /// Debounced outbox drain, called on every scheduler tick. `None` when nothing happened.
    fn drain(
        &mut self,
        _store: &mut Store,
        _now: Timestamp,
    ) -> Result<Option<SyncOutcome>, JobError> {
        Ok(None)
    }
}

/// Stub [`SyncHook`] used until provider sync is wired in: reports "no integrations".
#[derive(Debug, Clone, Copy, Default)]
pub struct NoIntegrations;

/// Status text reported when no integration is configured.
pub const NO_INTEGRATIONS: &str = "no integrations configured";

impl SyncHook for NoIntegrations {
    fn integrations(&self) -> usize {
        0
    }

    fn run(
        &mut self,
        _store: &mut Store,
        _req: &SyncRequest,
        _now: Timestamp,
    ) -> Result<SyncOutcome, JobError> {
        Ok(SyncOutcome {
            integrations: 0,
            message: NO_INTEGRATIONS.to_owned(),
            ok: true,
            report: json!({ "accounts": [] }),
        })
    }
}

/// `sync_status` event payload for an outcome (`trigger` = `drain` / `scheduled` / `manual`).
fn sync_event(o: &SyncOutcome, trigger: &str) -> Value {
    json!({
        "state": if o.ok { "ok" } else { "error" },
        "trigger": trigger,
        "integrations": o.integrations,
        "message": o.message,
        "report": o.report,
    })
}

/// Job 3 backend: fetches feeds (network in production, a fake in tests).
pub trait FeedRefresher: Send {
    /// Refresh the selected sources.
    fn refresh(
        &mut self,
        conn: &mut Connection,
        cfg: &FeedsConfig,
        opts: &RefreshOptions,
    ) -> Result<RefreshReport, FeedError>;
}

/// Production [`FeedRefresher`] using [`refresh_blocking`] (owns a short-lived runtime).
#[derive(Debug, Clone, Copy, Default)]
pub struct NetworkFeedRefresher;

impl FeedRefresher for NetworkFeedRefresher {
    fn refresh(
        &mut self,
        conn: &mut Connection,
        cfg: &FeedsConfig,
        opts: &RefreshOptions,
    ) -> Result<RefreshReport, FeedError> {
        refresh_blocking(conn, cfg, opts)
    }
}

/// Polling interval for `source` under the daemon: twice the TUI interval, at least
/// `daemon_floor_minutes` (SPEC §7.3).
#[must_use]
pub fn daemon_feed_interval(source: &FeedSource, cfg: &FeedsConfig) -> Duration {
    let tui = interval_for(source, cfg);
    let floor = Duration::from_secs(cfg.refresh.daemon_floor_minutes.saturating_mul(60));
    tui.saturating_mul(2).max(floor)
}

/// Sources the daemon should poll at `now`.
#[must_use]
pub fn daemon_due_sources(
    sources: &[FeedSource],
    cfg: &FeedsConfig,
    now: Timestamp,
) -> Vec<String> {
    sources
        .iter()
        .filter(|s| s.enabled && s.in_config)
        .filter(|s| {
            s.last_fetched_at.is_none_or(|last| {
                let age = now.duration_since(last).as_secs().max(0);
                let age = u64::try_from(age).unwrap_or(0);
                age >= daemon_feed_interval(s, cfg).as_secs()
            })
        })
        .map(|s| s.id.clone())
        .collect()
}

/// Something observable that a tick or command produced, broadcast to IPC subscribers.
#[derive(Debug, Clone, PartialEq)]
pub struct SchedulerEvent {
    pub kind: EventKind,
    pub data: Value,
}

impl SchedulerEvent {
    fn db_changed(job: Job) -> Self {
        Self {
            kind: EventKind::DbChanged,
            data: json!({ "source": job.as_str() }),
        }
    }
}

/// Per-job counters for `status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobStats {
    pub runs: u64,
    pub last_run_at: Option<Timestamp>,
    pub last_outcome: Option<String>,
    pub last_detail: Option<String>,
}

/// Everything the scheduler needs from configuration.
#[derive(Debug, Clone)]
pub struct SchedulerSettings {
    pub role: Role,
    pub jobs: JobSet,
    pub daemon: DaemonConfig,
    pub feeds: FeedsConfig,
    pub notifications: NotificationsConfig,
    pub urgency: UrgencyConfig,
}

impl SchedulerSettings {
    /// Settings for `role` from loaded configuration.
    #[must_use]
    pub fn from_config(role: Role, config: &MusterConfig) -> Self {
        Self {
            role,
            jobs: match role {
                Role::Daemon => JobSet::ALL,
                Role::Tui => JobSet::TUI,
            },
            daemon: config.config.daemon.clone(),
            feeds: config.feeds.clone(),
            notifications: config.config.notifications.clone(),
            urgency: config.config.urgency.clone(),
        }
    }

    fn sync_interval(&self) -> Duration {
        let mins = match self.role {
            Role::Daemon => self.daemon.sync_minutes,
            Role::Tui => self.daemon.tui_sync_minutes,
        };
        Duration::from_secs(mins.max(1).saturating_mul(60))
    }
}

/// The background job scheduler.
pub struct Scheduler {
    settings: SchedulerSettings,
    clock: Arc<dyn Clock>,
    tz: TimeZone,
    notifier: Box<dyn Notifier>,
    sync: Box<dyn SyncHook>,
    feeds: Box<dyn FeedRefresher>,
    holder: String,
    pid: u32,
    next_reminders: Option<Timestamp>,
    next_feeds: Option<Timestamp>,
    next_sync_check: Option<Timestamp>,
    stats: BTreeMap<Job, JobStats>,
    /// Opt-in background AI triggers; `None` = off (the default).
    ai: Option<crate::ai_jobs::AiTriggers>,
    /// Background AI requests in flight on a worker thread (no store, no lock held).
    ai_in_flight: Option<std::thread::JoinHandle<Vec<crate::ai_jobs::AiJob>>>,
    /// Run-log rows of the requests in [`Self::ai_in_flight`] (closed by [`Self::abandon_ai`]).
    ai_in_flight_runs: Vec<i64>,
}

impl std::fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduler")
            .field("role", &self.settings.role)
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

fn add(ts: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|sd| ts.checked_add(sd).ok())
        .unwrap_or(ts)
}

fn sub(ts: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|sd| ts.checked_sub(sd).ok())
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

impl Scheduler {
    /// Build a scheduler. `holder` is recorded in the run log (e.g. `daemon pid 4242`).
    pub fn new(
        settings: SchedulerSettings,
        clock: Arc<dyn Clock>,
        tz: TimeZone,
        notifier: Box<dyn Notifier>,
        sync: Box<dyn SyncHook>,
        feeds: Box<dyn FeedRefresher>,
        holder: impl Into<String>,
    ) -> Self {
        let mut sync = sync;
        sync.set_role(settings.role);
        Self {
            settings,
            clock,
            tz,
            notifier,
            sync,
            feeds,
            holder: holder.into(),
            pid: std::process::id(),
            next_reminders: None,
            next_feeds: None,
            next_sync_check: None,
            stats: BTreeMap::new(),
            ai: None,
            ai_in_flight: None,
            ai_in_flight_runs: Vec::new(),
        }
    }

    /// Enable the opt-in background AI triggers (`ai.brief_on_launch`, `ai.digest_auto`). `None`
    /// keeps them off.
    #[must_use]
    pub fn with_ai(mut self, ai: Option<crate::ai_jobs::AiTriggers>) -> Self {
        self.ai = ai;
        self
    }

    /// Role this scheduler runs as.
    #[must_use]
    pub fn role(&self) -> Role {
        self.settings.role
    }

    /// Current time from the injected clock.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// Sync job interval: the `[daemon]` cadence, or a provider's shorter pull cadence.
    #[must_use]
    pub fn sync_interval(&self) -> Duration {
        let global = self.settings.sync_interval();
        self.sync.pull_interval().map_or(global, |p| p.min(global))
    }

    /// Configured integration count from the sync hook.
    #[must_use]
    pub fn integrations(&self) -> usize {
        self.sync.integrations()
    }

    fn note(&mut self, job: Job, now: Timestamp, outcome: RunOutcome, detail: Option<String>) {
        let s = self.stats.entry(job).or_default();
        s.runs += 1;
        s.last_run_at = Some(now);
        s.last_outcome = Some(outcome.as_str().to_owned());
        s.last_detail = detail;
    }

    /// Claim `job` in the run log unless it already started at or after `not_since`.
    fn claim(
        &self,
        store: &Store,
        job: Job,
        not_since: Timestamp,
        now: Timestamp,
    ) -> Result<Option<i64>, StoreError> {
        SchedulerRunsRepo::claim(
            store.connection(),
            job.as_str(),
            &self.holder,
            self.pid,
            not_since,
            now,
        )
    }

    fn finish(
        &mut self,
        store: &Store,
        job: Job,
        run: i64,
        result: Result<Option<String>, JobError>,
        now: Timestamp,
    ) -> bool {
        let (outcome, detail, ok) = match result {
            Ok(d) => (RunOutcome::Ok, d, true),
            Err(e) => {
                tracing::warn!(job = job.as_str(), error = %e, "scheduler job failed");
                (RunOutcome::Error, Some(e.to_string()), false)
            }
        };
        if let Err(e) =
            SchedulerRunsRepo::finish(store.connection(), run, outcome, detail.as_deref(), now)
        {
            tracing::warn!(job = job.as_str(), error = %e, "failed to record scheduler run");
        }
        self.note(job, now, outcome, detail);
        ok
    }

    /// Run every due job once. Returns events to broadcast.
    pub fn tick(&mut self, store: &mut Store) -> Vec<SchedulerEvent> {
        let mut events = Vec::new();
        let jobs = self.settings.jobs;
        for job in Job::ALL {
            if !jobs.enabled(job) {
                continue;
            }
            let now = self.clock.now();
            let result = match job {
                Job::Sync => self
                    .tick_sync(store, now, &mut events)
                    .map_err(JobError::from),
                Job::Reminders => self.tick_reminders(store, now, &mut events),
                Job::Feeds => self.tick_feeds(store, now, &mut events),
                Job::Rollover => self
                    .tick_rollover(store, now, &mut events)
                    .map_err(JobError::from),
                Job::Urgency => self
                    .tick_urgency(store, now, &mut events)
                    .map_err(JobError::from),
                Job::Prune => self
                    .tick_prune(store, now, &mut events)
                    .map_err(JobError::from),
            };
            if let Err(e) = result {
                tracing::warn!(job = job.as_str(), error = %e, "scheduler tick failed");
            }
        }
        if let Some(ai) = self.ai.as_mut()
            && self.ai_in_flight.is_none()
        {
            // Hand edits to `[workspaces.*]` privacy keys apply before a run is prepared.
            let _ = ai.refresh_workspace_config(store);
        }
        self.tick_ai(store, &mut events);
        events
    }

    /// Background Daily Brief / Feed digest, only when explicitly enabled.
    ///
    /// The provider call never runs inside `tick`: due triggers are claimed and prepared here
    /// (store access), the requests are sent on a worker thread that holds neither the store
    /// nor the daemon's core lock, and a later tick records the replies, caches them and posts
    /// "Daily Brief ready". Reminders and IPC keep running while a request is in flight.
    fn tick_ai(&mut self, store: &Store, events: &mut Vec<SchedulerEvent>) {
        if self.ai.is_none() {
            return;
        }
        if let Some(handle) = self.ai_in_flight.take() {
            if !handle.is_finished() {
                self.ai_in_flight = Some(handle);
                return;
            }
            self.ai_in_flight_runs.clear();
            self.join_ai(store, handle, events);
            return;
        }
        let now = self.clock.now();
        let Some(ai) = self.ai.as_ref() else {
            return;
        };
        if ai.config_blocked() {
            // A hand-edited config.toml that does not load: its privacy keys are unknown.
            return;
        }
        let jobs = match ai.begin(store, now, &self.tz, &self.holder, self.pid) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(error = %e, "background AI trigger failed");
                return;
            }
        };
        let (send, done): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|j| j.sends());
        for job in done {
            self.complete_ai(store, job, events);
        }
        if send.is_empty() {
            return;
        }
        let runs: Vec<i64> = send.iter().map(crate::ai_jobs::AiJob::run_id).collect();
        let spawned = std::thread::Builder::new()
            .name("muster-ai-bg".to_owned())
            .spawn(move || {
                send.into_iter()
                    .map(crate::ai_jobs::AiJob::call)
                    .collect::<Vec<_>>()
            });
        match spawned {
            Ok(h) => {
                self.ai_in_flight = Some(h);
                self.ai_in_flight_runs = runs;
            }
            Err(e) => tracing::warn!(error = %e, "cannot start background AI worker"),
        }
    }

    /// Lease hand-over: give up the background AI requests in flight. Replies that already
    /// arrived are recorded as a tick would; the runs still waiting are closed as interrupted
    /// at once, so the next lease holder claims them again on its next tick instead of after
    /// [`crate::ai_jobs::AI_RUN_STALE_AFTER`]. A reply that arrives later is not cached, but
    /// its token usage is recorded. Returns the events of any recorded replies.
    pub fn abandon_ai(&mut self, store: &Store) -> Vec<SchedulerEvent> {
        let mut events = Vec::new();
        let runs = std::mem::take(&mut self.ai_in_flight_runs);
        let Some(handle) = self.ai_in_flight.take() else {
            return events;
        };
        if handle.is_finished() {
            self.join_ai(store, handle, &mut events);
            return events;
        }
        // Detach the worker: its blocking call ends on its own and its reply is never cached;
        // only its token usage is recorded once it ends.
        self.detach_ai(store, handle);
        if let Some(ai) = self.ai.as_ref() {
            let now = self.clock.now();
            for run in runs {
                if let Err(e) = ai.abandon(store, run, now) {
                    tracing::warn!(error = %e, "cannot close an abandoned background AI run");
                }
            }
            tracing::info!("lease handed over: background AI request abandoned");
        }
        events
    }

    /// Hand an abandoned worker to a reaper thread that waits for it and records only the
    /// token usage of the requests that reached the provider, through its own connection to
    /// the database file, so it needs neither this scheduler nor the lease. An in-memory
    /// store (tests) has no file to reopen: the worker is then only detached. A process that
    /// exits first (daemon stop, TUI quit) ends the reaper with it; see docs/ai.md.
    fn detach_ai(
        &self,
        store: &Store,
        handle: std::thread::JoinHandle<Vec<crate::ai_jobs::AiJob>>,
    ) {
        let db = store
            .connection()
            .path()
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        let (Some(db), Some(ai)) = (db, self.ai.as_ref()) else {
            drop(handle);
            return;
        };
        let cfg = ai.ai.clone();
        let clock = Arc::clone(&self.clock);
        let spawned = std::thread::Builder::new()
            .name("muster-ai-usage".to_owned())
            .spawn(move || {
                let Ok(jobs) = handle.join() else {
                    tracing::warn!("abandoned background AI worker panicked");
                    return;
                };
                if !jobs.iter().any(crate::ai_jobs::AiJob::sends) {
                    return;
                }
                let written = Store::open_unmigrated(&db).and_then(|s| {
                    crate::ai_jobs::record_abandoned_usage(&cfg, s.connection(), &jobs, clock.now())
                });
                match written {
                    Ok(n) if n > 0 => {
                        tracing::info!(requests = n, "recorded usage of an abandoned AI request");
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "cannot record abandoned AI usage"),
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "cannot start the abandoned AI usage recorder");
        }
    }

    /// Whether a background AI request is in flight.
    #[must_use]
    pub fn ai_in_flight(&self) -> bool {
        self.ai_in_flight.is_some()
    }

    /// Block until the in-flight background AI requests finish, then record them (as the next
    /// tick would). Returns the events that tick would broadcast. For tests and orderly
    /// hand-over; the daemon loop never calls it.
    pub fn wait_ai(&mut self, store: &Store) -> Vec<SchedulerEvent> {
        let mut events = Vec::new();
        if let Some(handle) = self.ai_in_flight.take() {
            self.ai_in_flight_runs.clear();
            self.join_ai(store, handle, &mut events);
        }
        events
    }

    fn join_ai(
        &mut self,
        store: &Store,
        handle: std::thread::JoinHandle<Vec<crate::ai_jobs::AiJob>>,
        events: &mut Vec<SchedulerEvent>,
    ) {
        match handle.join() {
            Ok(jobs) => {
                for job in jobs {
                    self.complete_ai(store, job, events);
                }
            }
            Err(_) => tracing::warn!("background AI worker panicked"),
        }
    }

    fn complete_ai(
        &mut self,
        store: &Store,
        job: crate::ai_jobs::AiJob,
        events: &mut Vec<SchedulerEvent>,
    ) {
        let Some(ai) = self.ai.as_ref() else {
            return;
        };
        let now = self.clock.now();
        let run = match ai.complete(store, job, now) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "background AI trigger failed");
                return;
            }
        };
        if !matches!(run.outcome, muster_ai::features::run::Background::Cached(_)) {
            return;
        }
        events.push(SchedulerEvent {
            kind: EventKind::DbChanged,
            data: json!({ "source": format!("ai.{}", run.kind.key()) }),
        });
        if run.kind != muster_ai::features::summary::SummaryKind::Brief {
            return;
        }
        let date = now.to_zoned_datetime(self.tz.clone()).date();
        match crate::reminders::brief_ready_notification(
            store,
            date,
            now,
            &self.settings.notifications,
        ) {
            Ok(Some(n)) => {
                if let Err(err) = self.notifier.notify(&n) {
                    tracing::warn!(%err, "failed to post notification");
                }
                events.push(reminder_event(&n));
                let detail = "1 notification(s) (daily brief)".to_owned();
                if let Err(err) = SchedulerRunsRepo::record(
                    store.connection(),
                    Job::Reminders.as_str(),
                    &self.holder,
                    self.pid,
                    now,
                    RunOutcome::Ok,
                    Some(&detail),
                ) {
                    tracing::warn!(error = %err, "failed to record reminders run");
                }
                self.note(Job::Reminders, now, RunOutcome::Ok, Some(detail));
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "brief notification failed"),
        }
    }

    fn tick_sync(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), StoreError> {
        if self.sync.integrations() == 0 {
            // Job 1 stub: nothing to sync; keep the cadence in memory and report the state.
            if self.next_sync_check.is_none_or(|t| now >= t) {
                self.next_sync_check = Some(add(now, self.sync_interval()));
                let s = self.stats.entry(Job::Sync).or_default();
                s.last_outcome = Some("skipped".to_owned());
                s.last_detail = Some(NO_INTEGRATIONS.to_owned());
            }
            return Ok(());
        }
        // Debounced outbox drain on every tick (cheap when nothing is due).
        match self.sync.drain(store, now) {
            Ok(Some(o)) => {
                events.push(SchedulerEvent {
                    kind: EventKind::SyncStatus,
                    data: sync_event(&o, "drain"),
                });
                events.push(SchedulerEvent::db_changed(Job::Sync));
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "outbox drain failed"),
        }
        // Re-read the clock: the drain above may have spent minutes pushing, and the run's
        // drain lease, in-flight stamps and retry windows must start from the real time.
        let now = self.clock.now();
        let interval = self.sync_interval();
        let Some(run) = self.claim(store, Job::Sync, sub(now, interval), now)? else {
            return Ok(());
        };
        let result = self.sync.run(store, &SyncRequest::default(), now);
        let detail = result.as_ref().ok().map(|o| o.message.clone());
        let event = match &result {
            Ok(o) => sync_event(o, "scheduled"),
            Err(e) => json!({ "state": "error", "message": e.to_string() }),
        };
        let done = self.clock.now();
        self.finish(store, Job::Sync, run, result.map(|_| detail), done);
        events.push(SchedulerEvent {
            kind: EventKind::SyncStatus,
            data: event,
        });
        events.push(SchedulerEvent::db_changed(Job::Sync));
        Ok(())
    }

    fn tick_reminders(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), JobError> {
        if self.next_reminders.is_some_and(|t| now < t) {
            return Ok(());
        }
        let poll = Duration::from_secs(self.settings.daemon.reminder_poll_secs.max(1));
        self.next_reminders = Some(add(now, poll));
        let fired = due_notifications(store, now, &self.settings.notifications, &self.tz)?;
        if fired.is_empty() {
            return Ok(());
        }
        for n in &fired {
            if let Err(err) = self.notifier.notify(n) {
                tracing::warn!(%err, "failed to post notification");
            }
            events.push(reminder_event(n));
        }
        let detail = format!("{} notification(s)", fired.len());
        SchedulerRunsRepo::record(
            store.connection(),
            Job::Reminders.as_str(),
            &self.holder,
            self.pid,
            now,
            RunOutcome::Ok,
            Some(&detail),
        )?;
        self.note(Job::Reminders, now, RunOutcome::Ok, Some(detail));
        Ok(())
    }

    fn tick_feeds(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), JobError> {
        if self.next_feeds.is_some_and(|t| now < t) {
            return Ok(());
        }
        // A scheduled refresh a TUI feed worker started (it held the lease until this process
        // took it) is still fetching: wait for it instead of fetching the same sources again,
        // and look again shortly. A row older than the guard is a crashed run.
        if SchedulerRunsRepo::running_since(
            store.connection(),
            Job::Feeds.as_str(),
            sub(now, FEED_RUN_GUARD),
        )? {
            self.next_feeds = Some(add(now, FEED_RUN_RECHECK));
            return Ok(());
        }
        let check = Duration::from_secs(
            self.settings
                .daemon
                .feed_check_minutes
                .max(1)
                .saturating_mul(60),
        );
        self.next_feeds = Some(add(now, check));
        if FeedsRepo::list_sources(store.connection())?.is_empty() {
            sync_config(store.connection_mut(), &self.settings.feeds, now)?;
        }
        let source_ids = match self.settings.role {
            Role::Tui => None,
            Role::Daemon => {
                let sources = FeedsRepo::list_sources(store.connection())?;
                let due = daemon_due_sources(&sources, &self.settings.feeds, now);
                if due.is_empty() {
                    return Ok(());
                }
                Some(due)
            }
        };
        let opts = RefreshOptions {
            mode: RefreshMode::Due,
            source_ids,
            now: Some(now),
            ..RefreshOptions::default()
        };
        let report = self
            .feeds
            .refresh(store.connection_mut(), &self.settings.feeds, &opts)?;
        if report.attempted() == 0 {
            return Ok(());
        }
        let detail = format!("{} polled, {} failed", report.attempted(), report.failed());
        SchedulerRunsRepo::record(
            store.connection(),
            Job::Feeds.as_str(),
            &self.holder,
            self.pid,
            now,
            if report.failed() == report.attempted() {
                RunOutcome::Error
            } else {
                RunOutcome::Ok
            },
            Some(&detail),
        )?;
        self.note(Job::Feeds, now, RunOutcome::Ok, Some(detail));
        events.push(SchedulerEvent::db_changed(Job::Feeds));
        Ok(())
    }

    fn local_midnight(&self, now: Timestamp) -> Timestamp {
        let date = ZonedDateTime::new(now, self.tz.clone()).date();
        self.tz
            .to_ambiguous_zoned_datetime(date.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map(|m| m.timestamp())
            .unwrap_or(now)
    }

    fn tick_rollover(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), StoreError> {
        let midnight = self.local_midnight(now);
        let Some(run) = self.claim(store, Job::Rollover, midnight, now)? else {
            return Ok(());
        };
        let today = ZonedDateTime::new(now, self.tz.clone()).date();
        let result = store.run_daily_rollover(today, now).map_err(JobError::from);
        let rolled = result.as_ref().map(|r| r.rolled.len()).unwrap_or(0);
        self.finish(
            store,
            Job::Rollover,
            run,
            result.map(|r| Some(format!("{today}: {} task(s) rolled", r.rolled.len()))),
            now,
        );
        if rolled > 0 {
            events.push(SchedulerEvent::db_changed(Job::Rollover));
        }
        Ok(())
    }

    fn tick_urgency(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), StoreError> {
        let Some(run) = self.claim(
            store,
            Job::Urgency,
            sub(now, Duration::from_secs(3600)),
            now,
        )?
        else {
            return Ok(());
        };
        let today = ZonedDateTime::new(now, self.tz.clone()).date();
        let urgency = self.settings.urgency.clone();
        let result = store
            .recompute_urgency(now, today, &urgency)
            .map_err(JobError::from);
        let changed = result.as_ref().copied().unwrap_or(0);
        self.finish(
            store,
            Job::Urgency,
            run,
            result.map(|n| Some(format!("{n} score(s) changed"))),
            now,
        );
        if changed > 0 {
            events.push(SchedulerEvent::db_changed(Job::Urgency));
        }
        Ok(())
    }

    fn tick_prune(
        &mut self,
        store: &mut Store,
        now: Timestamp,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), StoreError> {
        let Some(run) = self.claim(
            store,
            Job::Prune,
            sub(now, Duration::from_secs(86_400)),
            now,
        )?
        else {
            return Ok(());
        };
        let result = prune_all(store, &self.settings.feeds, now);
        let total = result.as_ref().map(PruneReport::total).unwrap_or(0);
        self.finish(
            store,
            Job::Prune,
            run,
            result.map(|r| Some(r.describe())).map_err(JobError::from),
            now,
        );
        if total > 0 {
            events.push(SchedulerEvent::db_changed(Job::Prune));
        }
        Ok(())
    }

    /// Manual `sync` (IPC `sync` / `muster sync` delegation).
    pub fn sync_now(
        &mut self,
        store: &mut Store,
        provider: Option<&str>,
        full: bool,
    ) -> Result<(SyncOutcome, Vec<SchedulerEvent>), JobError> {
        let now = self.clock.now();
        let req = SyncRequest {
            provider: provider.map(str::to_owned),
            full,
            manual: true,
        };
        let outcome = self.sync.run(store, &req, now)?;
        let mut events = vec![SchedulerEvent {
            kind: EventKind::SyncStatus,
            data: if outcome.integrations == 0 {
                json!({ "state": "idle", "integrations": 0, "message": outcome.message })
            } else {
                sync_event(&outcome, "manual")
            },
        }];
        if outcome.integrations > 0 {
            let result = if outcome.ok {
                RunOutcome::Ok
            } else {
                RunOutcome::Error
            };
            SchedulerRunsRepo::record(
                store.connection(),
                Job::Sync.as_str(),
                &format!("{} (manual)", self.holder),
                self.pid,
                now,
                result,
                Some(&outcome.message),
            )?;
            self.note(Job::Sync, now, result, Some(outcome.message.clone()));
            events.push(SchedulerEvent::db_changed(Job::Sync));
        }
        Ok((outcome, events))
    }

    /// Manual feed refresh (IPC `refresh` / `muster feed refresh` / TUI `R`).
    pub fn refresh_now(
        &mut self,
        store: &mut Store,
        source: Option<&str>,
        due: bool,
    ) -> Result<(Value, Vec<SchedulerEvent>), JobError> {
        let now = self.clock.now();
        let mut sources = FeedsRepo::list_sources(store.connection())?;
        if sources.is_empty() {
            sync_config(store.connection_mut(), &self.settings.feeds, now)?;
            sources = FeedsRepo::list_sources(store.connection())?;
        }
        let source_ids = match source {
            None => None,
            Some(needle) => match resolve_source_filter(&sources, needle) {
                Ok(found) => Some(found.into_iter().map(|s| s.id.clone()).collect()),
                Err(suggestion) => {
                    return Err(JobError::UnknownSource {
                        needle: needle.to_owned(),
                        suggestion,
                    });
                }
            },
        };
        let opts = RefreshOptions {
            mode: if due {
                RefreshMode::Due
            } else {
                RefreshMode::Manual
            },
            source_ids,
            now: Some(now),
            ..RefreshOptions::default()
        };
        let report = self
            .feeds
            .refresh(store.connection_mut(), &self.settings.feeds, &opts)?;
        let detail = format!(
            "{} polled, {} failed (manual)",
            report.attempted(),
            report.failed()
        );
        if report.attempted() > 0 {
            SchedulerRunsRepo::record(
                store.connection(),
                Job::Feeds.as_str(),
                &format!("{} (manual)", self.holder),
                self.pid,
                now,
                RunOutcome::Ok,
                Some(&detail),
            )?;
            self.note(Job::Feeds, now, RunOutcome::Ok, Some(detail));
        }
        let events = if report.attempted() > 0 {
            vec![SchedulerEvent::db_changed(Job::Feeds)]
        } else {
            Vec::new()
        };
        Ok((refresh_report_json(&report), events))
    }

    /// Per-job counters for `status`.
    ///
    /// With a `store`, `runs` counts the job's persisted `scheduler_runs` rows from every lease
    /// holder (a TUI that fired reminders before this daemon started counts too), so it agrees
    /// with `last_logged`, the newest such row. `runs_here` / `last_*` count this process only.
    /// Without a store, `runs` falls back to this process's count.
    #[must_use]
    pub fn stats_json(&self, store: Option<&Store>) -> Value {
        let mut jobs = serde_json::Map::new();
        for job in Job::ALL {
            let enabled = self.settings.jobs.enabled(job);
            let s = self.stats.get(&job).cloned().unwrap_or_default();
            let runs = store
                .and_then(|st| SchedulerRunsRepo::count(st.connection(), job.as_str()).ok())
                .map_or(s.runs, |logged| logged.max(s.runs));
            let logged = store
                .and_then(|st| SchedulerRunsRepo::last(st.connection(), job.as_str()).ok())
                .flatten()
                .map(|r| {
                    json!({
                        "holder": r.holder,
                        "started_at": r.started_at.to_string(),
                        "outcome": r.outcome,
                        "detail": r.detail,
                    })
                });
            jobs.insert(
                job.as_str().to_owned(),
                json!({
                    "enabled": enabled,
                    "runs": runs,
                    "runs_here": s.runs,
                    "last_run_at": s.last_run_at.map(|t| t.to_string()),
                    "last_outcome": s.last_outcome,
                    "last_detail": s.last_detail,
                    "last_logged": logged,
                }),
            );
        }
        Value::Object(jobs)
    }

    /// Raw counters (tests and status).
    #[must_use]
    pub fn stats(&self) -> &BTreeMap<Job, JobStats> {
        &self.stats
    }
}

fn reminder_event(n: &Notification) -> SchedulerEvent {
    SchedulerEvent {
        kind: EventKind::ReminderFired,
        data: json!({ "kind": n.kind.as_str(), "title": n.title, "body": n.body }),
    }
}

/// Rows removed by one housekeeping prune pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub trash: usize,
    pub audit_log: usize,
    pub feed_items: usize,
    pub readability_cache: usize,
    pub run_log: usize,
}

impl PruneReport {
    /// Total rows removed.
    #[must_use]
    pub fn total(&self) -> usize {
        self.trash + self.audit_log + self.feed_items + self.readability_cache + self.run_log
    }

    fn describe(&self) -> String {
        format!(
            "trash {}, audit_log {}, feed_items {}, readability_cache {}, run_log {}",
            self.trash, self.audit_log, self.feed_items, self.readability_cache, self.run_log
        )
    }
}

fn days(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Housekeeping prune pass: 30-day Trash purge, 90-day AuditLog prune, unsaved feed items older
/// than `retention_days` (default 30), expired unsaved readability cache (written with a
/// `readability_cache_days` TTL, default 7), and the scheduler run log.
pub fn prune_all(
    store: &mut Store,
    feeds: &FeedsConfig,
    now: Timestamp,
) -> Result<PruneReport, StoreError> {
    // Readability rows go first: deleting feed items would cascade them away uncounted. Rows
    // expire `readability_cache_days` after they are written (the same prune the feed worker runs
    // after a refresh; both are idempotent).
    let readability_cache = FeedsRepo::prune_readability(store.connection(), now)?;
    let trash = store.purge_trash(now)?;
    let audit_log = store.prune_audit_log(now)?;
    let feed_items = store.prune_feed_items(now, days(feeds.refresh.retention_days))?;
    let run_log = SchedulerRunsRepo::prune(
        store.connection(),
        sub(now, Duration::from_secs(86_400 * RUN_LOG_RETENTION_DAYS)),
    )?;
    Ok(PruneReport {
        trash,
        audit_log,
        feed_items,
        readability_cache,
        run_log,
    })
}

/// JSON summary of a feed refresh (shared by IPC responses and the CLI).
#[must_use]
pub fn refresh_report_json(report: &RefreshReport) -> Value {
    let sources: Vec<Value> = report
        .sources
        .iter()
        .map(|s| {
            let (status, detail) = match &s.status {
                SourceStatus::Updated {
                    inserted,
                    merged,
                    updated,
                    ..
                } => (
                    "updated",
                    format!("{inserted} new, {merged} merged, {updated} updated"),
                ),
                SourceStatus::NotModified => ("not_modified", "not modified".to_owned()),
                SourceStatus::Failed { error, .. } => ("failed", error.clone()),
                SourceStatus::Skipped { reason } => ("skipped", reason.clone()),
            };
            json!({ "key": s.key, "name": s.name, "status": status, "detail": detail })
        })
        .collect();
    json!({
        "sources": sources,
        "polled": report.attempted(),
        "failed": report.failed(),
        "pruned": report.pruned,
    })
}
