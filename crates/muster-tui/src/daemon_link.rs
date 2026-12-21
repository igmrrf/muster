//! TUI side of the optional daemon (SPEC §13.2; ADR-0004, ADR-0007).
//!
//! A background [`DaemonLink`] thread:
//!
//! - subscribes to `muster.sock` when a daemon runs and turns its `db_changed` /
//!   `reminder_fired` / `sync_status` events into [`LinkEvent`]s for the Elm loop;
//! - otherwise competes for `scheduler.lock` and, while holding it, runs the shared
//!   [`muster_daemon::scheduler::Scheduler`] in-process with TUI cadences (sync stub and
//!   housekeeping). Reminders stay on the model's focus-aware poller and scheduled feed refresh on
//!   the feed worker (`feeds_tick`); both are gated by the same lease;
//! - yields the lease as soon as a daemon is reachable and reclaims it when the daemon goes away;
//! - forwards `notify_changed` after local writes and manual `R` / `r` refreshes to the daemon;
//! - runs `R` / Settings → Sync retries as an immediate integration sync: over IPC when a daemon
//!   runs, else in-process (also in a TUI that does not hold the lease).
//!
//! Without a daemon, other TUIs keep polling `PRAGMA data_version` every ~2 s (the model's
//! existing tick), so multiple TUIs stay in sync either way.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use muster_core::{MusterConfig, MusterPaths};
use muster_daemon::ipc::{self, Client, EventKind, Request};
use muster_daemon::lease::SchedulerLease;
use muster_daemon::scheduler::{NetworkFeedRefresher, Role, Scheduler, SchedulerSettings};
use muster_store::Store;

use crate::db::DbResponse;
use crate::model::{EffectCmd, Model, ToastLevel};

/// How often a disconnected link retries the socket.
const CONNECT_RETRY: Duration = Duration::from_secs(1);
/// How often a TUI without the lease retries `scheduler.lock`.
const LEASE_RETRY: Duration = Duration::from_secs(2);
/// In-process scheduler tick while holding the lease.
const TICK: Duration = Duration::from_secs(1);
/// Event wait per loop iteration (also the command latency).
const POLL: Duration = Duration::from_millis(200);
/// Timeout for a delegated refresh.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(180);

/// Commands from the Elm loop to the link thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkCmd {
    /// A local write happened; tell the daemon (when connected) so other TUIs refresh now.
    NotifyChanged,
    /// Manual `R` / `r`: ask the daemon to refresh feeds now.
    Refresh,
    /// `R` / Sync panel retry: sync integrations now (immediate outbox flush).
    Sync {
        provider: Option<String>,
        full: bool,
    },
}

/// Events from the link thread to the Elm loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// Connection / lease state changed.
    Status { connected: bool, lease_held: bool },
    /// SQLite changed elsewhere (daemon event or in-process job): re-check `data_version`.
    DbChanged,
    /// The daemon posted a reminder notification.
    ReminderFired { title: String },
    /// Integration sync state from the daemon.
    SyncStatus(String),
    /// A delegated refresh finished (`Ok(summary)` or `Err(message)`).
    RefreshDone(Result<String, String>),
    /// A requested integration sync finished (`Ok(summary)` or `Err(message)`).
    SyncDone(Result<String, String>),
}

/// Daemon / lease state shown by the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonUiState {
    /// Subscribed to a running daemon.
    pub connected: bool,
    /// This TUI holds the scheduler lease (gates the model's reminder poller). Defaults to
    /// `true` so a model without a link (tests, headless) behaves standalone.
    pub lease_held: bool,
}

impl Default for DaemonUiState {
    fn default() -> Self {
        Self {
            connected: false,
            lease_held: true,
        }
    }
}

/// Whether a DB worker response reflects a local write worth announcing to other processes.
#[must_use]
pub fn is_local_write(resp: &DbResponse) -> bool {
    matches!(
        resp,
        DbResponse::MutationApplied { .. }
            | DbResponse::SyncPanel { .. }
            | DbResponse::UndoApplied { .. }
            | DbResponse::RedoApplied { .. }
            | DbResponse::TimerStopped { .. }
            | DbResponse::Time(crate::time_db::TimeResponse::FocusUpdated { .. })
    ) || matches!(resp, DbResponse::WorkspaceConfigApplied { updated, .. } if !updated.is_empty())
}

/// Whether a feed worker response reflects a local SQLite write (saved flag, mute, refresh that
/// polled something) worth announcing to other processes.
#[must_use]
pub fn is_feed_write(resp: &crate::feeds::worker::FeedResponse) -> bool {
    use crate::feeds::worker::FeedResponse;
    match resp {
        FeedResponse::Refreshed(Ok(summary)) => summary.attempted > 0,
        FeedResponse::Saved { result, .. } => result.is_ok(),
        FeedResponse::MuteAdded { result, .. } => matches!(result, Ok(true)),
        _ => false,
    }
}

/// Handle to the background link thread.
#[derive(Debug)]
pub struct DaemonLink {
    tx: Sender<Msg>,
    rx: Receiver<LinkEvent>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Debug)]
enum Msg {
    Cmd(LinkCmd),
    Shutdown,
}

impl DaemonLink {
    /// Start the link thread for `paths` with the loaded configuration.
    #[must_use]
    pub fn spawn(paths: MusterPaths, config: MusterConfig) -> Self {
        let (tx, cmd_rx) = mpsc::channel();
        let (ev_tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("muster-daemon-link".to_owned())
            .spawn(move || run_link(&paths, &config, &cmd_rx, &ev_tx))
            .ok();
        Self { tx, rx, handle }
    }

    /// Queue a command.
    pub fn send(&self, cmd: LinkCmd) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    /// Non-blocking drain of pending events.
    #[must_use]
    pub fn drain(&self) -> Vec<LinkEvent> {
        self.rx.try_iter().collect()
    }

    /// Release the lease and stop the thread (waits for an in-flight job to finish).
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct InProcess {
    scheduler: Scheduler,
    store: Store,
}

fn open_in_process(paths: &MusterPaths, config: &MusterConfig, holder: &str) -> Option<InProcess> {
    let store = match Store::open(paths.db_file()) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "in-process scheduler: cannot open the database");
            return None;
        }
    };
    let scheduler = Scheduler::new(
        SchedulerSettings::from_config(Role::Tui, config),
        Arc::new(muster_daemon::SystemClock),
        TimeZone::system(),
        Box::new(muster_daemon::LogNotifier),
        muster_daemon::sync_hook::hook_from_config(config),
        Box::new(NetworkFeedRefresher),
        holder,
    )
    // `ai.brief_on_launch` / `ai.digest_auto` (None unless enabled).
    .with_ai(
        muster_daemon::ai_jobs::AiTriggers::from_config(config)
            .map(|t| t.with_config_file(paths.config_file())),
    );
    Some(InProcess { scheduler, store })
}

/// Before the lease leaves this TUI: close an in-flight background AI run as interrupted, so
/// the next holder (usually the daemon) generates the brief at once instead of after the
/// 15-minute stale rule.
fn abandon_background_ai(in_process: Option<&mut InProcess>) {
    if let Some(ip) = in_process {
        let _ = ip.scheduler.abandon_ai(&ip.store);
    }
}

fn event_from_ipc(ev: &ipc::Event) -> Option<LinkEvent> {
    match ev.event {
        EventKind::DbChanged => Some(LinkEvent::DbChanged),
        EventKind::ReminderFired => Some(LinkEvent::ReminderFired {
            title: ev.data["title"].as_str().unwrap_or("Reminder").to_owned(),
        }),
        EventKind::SyncStatus => Some(LinkEvent::SyncStatus(
            ev.data["message"].as_str().unwrap_or("").to_owned(),
        )),
    }
}

fn refresh_via_daemon(sock: PathBuf, tx: Sender<LinkEvent>) {
    let _ = std::thread::Builder::new()
        .name("muster-daemon-refresh".to_owned())
        .spawn(move || {
            let res = ipc::request_once(
                &sock,
                Request::Refresh {
                    source: None,
                    due: false,
                },
                REFRESH_TIMEOUT,
            )
            .map(|v| {
                format!(
                    "Daemon refreshed feeds: {} polled, {} failed",
                    v["polled"], v["failed"]
                )
            })
            .map_err(|e| e.to_string());
            let _ = tx.send(LinkEvent::RefreshDone(res));
        });
}

fn sync_via_daemon(sock: PathBuf, provider: Option<String>, full: bool, tx: Sender<LinkEvent>) {
    let _ = std::thread::Builder::new()
        .name("muster-daemon-sync".to_owned())
        .spawn(move || {
            let res = ipc::request_once(&sock, Request::Sync { provider, full }, REFRESH_TIMEOUT)
                .map_err(|e| e.to_string())
                .and_then(|v| {
                    let msg = v["message"].as_str().unwrap_or("").to_owned();
                    if v["ok"].as_bool().unwrap_or(true) {
                        Ok(msg)
                    } else {
                        Err(msg)
                    }
                });
            let _ = tx.send(LinkEvent::SyncDone(res));
        });
}

fn run_link(
    paths: &MusterPaths,
    config: &MusterConfig,
    rx: &Receiver<Msg>,
    tx: &Sender<LinkEvent>,
) {
    let sock = paths.socket_file();
    // Push flags edited in config.toml since the last sync apply to this session's status
    // changes at once.
    if let Ok(store) = Store::open(paths.db_file())
        && let Err(e) = muster_sync::engine::mirror_account_settings(
            &config.config,
            &store,
            jiff::Timestamp::now(),
        )
    {
        tracing::warn!(error = %e, "could not refresh sync account settings");
    }
    let holder = format!("tui pid {}", std::process::id());
    let mut lease = SchedulerLease::new(paths.scheduler_lock_file(), holder.clone());
    let mut sub: Option<Client> = None;
    let mut in_process: Option<InProcess> = None;
    let mut next_connect = Instant::now();
    let mut next_lease = Instant::now();
    let mut next_tick = Instant::now();
    let mut last_status: Option<(bool, bool)> = None;

    loop {
        loop {
            match rx.try_recv() {
                Ok(Msg::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                    abandon_background_ai(in_process.as_mut());
                    lease.release();
                    return;
                }
                Ok(Msg::Cmd(LinkCmd::NotifyChanged)) => {
                    if sub.is_some() {
                        let _ = ipc::notify_changed_best_effort(&sock, "tui");
                    }
                }
                Ok(Msg::Cmd(LinkCmd::Refresh)) => {
                    if sub.is_some() {
                        refresh_via_daemon(sock.clone(), tx.clone());
                    }
                }
                Ok(Msg::Cmd(LinkCmd::Sync { provider, full })) => {
                    if sub.is_some() {
                        sync_via_daemon(sock.clone(), provider, full, tx.clone());
                    } else {
                        // No daemon: sync here, like `muster sync`, whether or not this TUI
                        // holds the scheduler lease. A non-holder used to report success
                        // without syncing anywhere; the per-account drain lease keeps a
                        // concurrent holder from sending an op twice.
                        if in_process.is_none() {
                            in_process = open_in_process(paths, config, &holder);
                        }
                        let res = match in_process.as_mut() {
                            Some(ip) => match ip.scheduler.sync_now(
                                &mut ip.store,
                                provider.as_deref(),
                                full,
                            ) {
                                Ok((o, _events)) if o.ok => Ok(o.message),
                                Ok((o, _events)) => Err(o.message),
                                Err(e) => Err(e.to_string()),
                            },
                            None => Err("cannot open the database".to_owned()),
                        };
                        let _ = tx.send(LinkEvent::SyncDone(res));
                        let _ = tx.send(LinkEvent::DbChanged);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }

        let now = Instant::now();
        if sub.is_none() && now >= next_connect {
            next_connect = now + CONNECT_RETRY;
            if sock.exists()
                && let Ok(mut c) = Client::connect(&sock)
                && c.subscribe(Duration::from_millis(500)).is_ok()
            {
                tracing::info!("connected to muster daemon; yielding the scheduler lease");
                sub = Some(c);
            }
        }

        if sub.is_some() {
            // A daemon runs: it has priority, so yield on this tick.
            if lease.is_held() {
                abandon_background_ai(in_process.as_mut());
                lease.release();
            }
        } else if !lease.is_held() && now >= next_lease {
            next_lease = now + LEASE_RETRY;
            match lease.try_acquire() {
                Ok(true) => {
                    tracing::info!("scheduler lease acquired by this TUI");
                    next_tick = now;
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "scheduler lease error"),
            }
        }

        let status = (sub.is_some(), lease.is_held());
        if last_status != Some(status) {
            last_status = Some(status);
            let _ = tx.send(LinkEvent::Status {
                connected: status.0,
                lease_held: status.1,
            });
        }

        if lease.is_held() && sub.is_none() && now >= next_tick {
            next_tick = now + TICK;
            if in_process.is_none() {
                in_process = open_in_process(paths, config, &holder);
            }
            if let Some(ip) = in_process.as_mut() {
                let events = ip.scheduler.tick(&mut ip.store);
                if events.iter().any(|e| e.kind == EventKind::DbChanged) {
                    let _ = tx.send(LinkEvent::DbChanged);
                }
            }
        }

        if let Some(c) = sub.as_mut() {
            match c.next_event(POLL) {
                Ok(Some(ev)) => {
                    if let Some(e) = event_from_ipc(&ev) {
                        let _ = tx.send(e);
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    tracing::info!("muster daemon went away; reclaiming the scheduler lease");
                    sub = None;
                    next_lease = Instant::now();
                    next_connect = Instant::now() + CONNECT_RETRY;
                    // Writes made while we were disconnected are caught by data_version polling.
                    let _ = tx.send(LinkEvent::DbChanged);
                }
            }
        } else {
            std::thread::sleep(POLL);
        }
    }
}

impl Model {
    /// Apply one [`LinkEvent`].
    pub fn handle_daemon_event(&mut self, ev: LinkEvent, now: Instant) -> Vec<EffectCmd> {
        match ev {
            LinkEvent::Status {
                connected,
                lease_held,
            } => {
                self.daemon = DaemonUiState {
                    connected,
                    lease_held,
                };
                self.sync_status = if connected { "daemon" } else { "local" }.to_owned();
                self.dirty = true;
                Vec::new()
            }
            LinkEvent::DbChanged => vec![EffectCmd::Db(crate::db::DbRequest::CheckDataVersion(
                self.data_version,
            ))],
            LinkEvent::ReminderFired { title } => {
                self.push_toast(ToastLevel::Info, format!("Reminder: {title}"), now);
                Vec::new()
            }
            LinkEvent::SyncStatus(_) => Vec::new(),
            LinkEvent::SyncDone(res) => self.sync_done(res, now),
            LinkEvent::RefreshDone(Ok(msg)) => {
                self.push_toast(ToastLevel::Success, msg, now);
                let mut cmds = vec![EffectCmd::Db(crate::db::DbRequest::CheckDataVersion(
                    self.data_version,
                ))];
                cmds.extend(self.feed_cache_reload());
                cmds
            }
            LinkEvent::RefreshDone(Err(err)) => {
                self.push_toast(
                    ToastLevel::Error,
                    format!("Daemon refresh failed: {err}"),
                    now,
                );
                Vec::new()
            }
        }
    }

    /// Re-read the feed cache (no network) after SQLite changed elsewhere, so TUIs that do not
    /// run the scheduled refresh still show new items.
    #[must_use]
    pub fn feed_cache_reload(&self) -> Option<EffectCmd> {
        self.feeds.worker_attached.then_some(EffectCmd::Feed(
            crate::feeds::worker::FeedRequest::LoadCache,
        ))
    }

    /// Effects for a manual refresh when a daemon is connected (`R` / `r`).
    #[must_use]
    pub fn daemon_refresh_effects(&mut self, now: Instant) -> Option<EffectCmd> {
        if !self.daemon.connected {
            return None;
        }
        self.push_toast(ToastLevel::Info, "Refresh requested from daemon...", now);
        Some(EffectCmd::Daemon(LinkCmd::Refresh))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorCapability;

    fn model() -> Model {
        Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        )
    }

    #[test]
    fn status_events_drive_sync_label_and_lease_gate() {
        let mut m = model();
        assert_eq!(m.daemon, DaemonUiState::default());
        assert!(m.daemon.lease_held, "standalone by default");
        let now = Instant::now();
        m.handle_daemon_event(
            LinkEvent::Status {
                connected: true,
                lease_held: false,
            },
            now,
        );
        assert_eq!(m.sync_status, "daemon");
        assert!(!m.daemon.lease_held);
        m.handle_daemon_event(
            LinkEvent::Status {
                connected: false,
                lease_held: true,
            },
            now,
        );
        assert_eq!(m.sync_status, "local");
    }

    #[test]
    fn db_changed_rechecks_data_version() {
        let mut m = model();
        m.data_version = 42;
        let cmds = m.handle_daemon_event(LinkEvent::DbChanged, Instant::now());
        assert!(matches!(
            cmds.as_slice(),
            [EffectCmd::Db(crate::db::DbRequest::CheckDataVersion(42))]
        ));
    }

    #[test]
    fn refresh_is_forwarded_only_when_connected() {
        let mut m = model();
        let now = Instant::now();
        assert!(m.daemon_refresh_effects(now).is_none());
        m.daemon.connected = true;
        assert!(matches!(
            m.daemon_refresh_effects(now),
            Some(EffectCmd::Daemon(LinkCmd::Refresh))
        ));
    }

    fn feed_model() -> Model {
        let mut m = model();
        m.init_feeds(None);
        m.screen = crate::model::Screen::Feeds;
        m
    }

    fn has_feed_refresh(cmds: &[EffectCmd]) -> bool {
        cmds.iter().any(|c| {
            matches!(
                c,
                EffectCmd::Feed(crate::feeds::worker::FeedRequest::Refresh { .. })
            )
        })
    }

    #[test]
    fn scheduled_feed_refresh_runs_only_in_the_lease_holder_without_daemon() {
        let now = Instant::now();
        let mut holder = feed_model();
        assert!(
            has_feed_refresh(&holder.feeds_tick(now)),
            "holder refreshes"
        );

        let mut other = feed_model();
        other.daemon = DaemonUiState {
            connected: false,
            lease_held: false,
        };
        assert!(other.feeds_tick(now).is_empty(), "non-holder never polls");

        let mut with_daemon = feed_model();
        with_daemon.daemon = DaemonUiState {
            connected: true,
            lease_held: false,
        };
        assert!(
            with_daemon.feeds_tick(now).is_empty(),
            "daemon polls instead"
        );
    }

    #[test]
    fn manual_feed_refresh_goes_to_the_daemon_when_connected() {
        let now = Instant::now();
        let mut m = feed_model();
        m.daemon.connected = true;
        let cmds = m
            .feeds_action(crate::keymap::Action::RefreshWidget, now)
            .unwrap();
        assert!(!has_feed_refresh(&cmds), "no local fetch");
        assert!(matches!(
            cmds.as_slice(),
            [EffectCmd::Daemon(LinkCmd::Refresh)]
        ));
        assert!(!m.feeds.refreshing);

        // Without a daemon, `r` fetches locally (even in a non-holder TUI: it is on demand).
        let mut local = feed_model();
        local.daemon.lease_held = false;
        let cmds = local
            .feeds_action(crate::keymap::Action::RefreshWidget, now)
            .unwrap();
        assert!(has_feed_refresh(&cmds));
    }

    #[test]
    fn external_changes_reload_the_feed_cache() {
        let mut m = feed_model();
        assert!(matches!(
            m.feed_cache_reload(),
            Some(EffectCmd::Feed(
                crate::feeds::worker::FeedRequest::LoadCache
            ))
        ));
        let cmds = m.handle_daemon_event(LinkEvent::RefreshDone(Ok("ok".into())), Instant::now());
        assert!(cmds.iter().any(|c| matches!(
            c,
            EffectCmd::Feed(crate::feeds::worker::FeedRequest::LoadCache)
        )));
        assert!(
            model().feed_cache_reload().is_none(),
            "no worker, no reload"
        );
    }

    #[test]
    fn reminder_events_toast() {
        let mut m = model();
        m.handle_daemon_event(
            LinkEvent::ReminderFired {
                title: "Due at 10:00: Ship it".into(),
            },
            Instant::now(),
        );
        assert!(m.toasts.iter().any(|t| t.message.contains("Ship it")));
    }

    #[test]
    fn link_takes_the_lease_without_a_daemon_and_releases_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MusterPaths::from_roots(
            dir.path().join("c"),
            dir.path().join("d"),
            dir.path().join("s"),
        );
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let mut cfg = MusterConfig::default();
        // No remote feed sources: the in-process feed job must not touch the network.
        cfg.feeds.aggregators.clear();
        cfg.feeds.oss_news.clear();
        cfg.feeds.github_trending.enabled = false;
        let link = DaemonLink::spawn(paths.clone(), cfg);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut held = false;
        while Instant::now() < deadline && !held {
            for ev in link.drain() {
                if let LinkEvent::Status {
                    lease_held: true, ..
                } = ev
                {
                    held = true;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(held, "lease acquired with no daemon running");
        assert!(
            muster_daemon::lease::probe(&paths.scheduler_lock_file())
                .unwrap()
                .is_held()
        );
        link.shutdown();
        let mut free = false;
        for _ in 0..100 {
            if !muster_daemon::lease::probe(&paths.scheduler_lock_file())
                .unwrap()
                .is_held()
            {
                free = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(free, "lease released on shutdown");
    }

    fn wait_for_event(link: &DaemonLink, mut f: impl FnMut(&LinkEvent) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if link.drain().iter().any(&mut f) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// `R` in a TUI that does not hold the lease (another TUI does, no daemon) runs the sync
    /// itself, like `muster sync`, instead of reporting a sync that never ran.
    #[test]
    fn p59_sync_in_a_non_holder_tui_runs_instead_of_reporting_success() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MusterPaths::from_roots(
            dir.path().join("c"),
            dir.path().join("d"),
            dir.path().join("s"),
        );
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let mut cfg = MusterConfig::default();
        cfg.feeds.aggregators.clear();
        cfg.feeds.oss_news.clear();
        cfg.feeds.github_trending.enabled = false;
        cfg.config.notifications.enabled = false;
        let holder = DaemonLink::spawn(paths.clone(), cfg.clone());
        assert!(wait_for_event(&holder, |e| matches!(
            e,
            LinkEvent::Status {
                lease_held: true,
                ..
            }
        )));
        let other = DaemonLink::spawn(paths.clone(), cfg);
        assert!(wait_for_event(&other, |e| matches!(
            e,
            LinkEvent::Status {
                lease_held: false,
                connected: false
            }
        )));
        other.send(LinkCmd::Sync {
            provider: None,
            full: false,
        });
        let mut done = None;
        assert!(wait_for_event(&other, |e| {
            if let LinkEvent::SyncDone(r) = e {
                done = Some(r.clone());
                true
            } else {
                false
            }
        }));
        let done = done.unwrap();
        assert_ne!(
            done,
            Ok("another Muster window runs background sync".to_owned()),
            "the sync must run somewhere"
        );
        assert!(
            done.as_ref()
                .is_ok_and(|m| m.contains("no integrations configured")),
            "{done:?}"
        );
        other.shutdown();
        holder.shutdown();
    }
}
