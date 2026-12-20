//! Shared runtime services for Muster: configuration loading & hot-reload,
//! secret-redacting rotating file logging, desktop notifications with a reminder scheduler,
//! the background job [`scheduler`], NDJSON Unix socket [`ipc`] (client) and [`server`],
//! `flock(2)` [`lease`]s, `launchd` agent management ([`launchd`]), and the `muster daemon`
//! process loop ([`daemon`]).

pub mod ai_jobs;
pub mod config;
pub mod daemon;
pub mod ipc;
pub mod launchd;
pub mod lease;
pub mod logging;
pub mod notifier;
pub mod reminders;
pub mod scheduler;
pub mod server;
pub mod sync_hook;

pub use config::{
    ConfigLoadError, ConfigWatcher, load_all, reconcile_workspace_config,
    reconcile_workspace_tables, resolve_paths,
};
pub use logging::{
    LogGuard, LoggingError, RedactingWriter, append_log_line_sync, init_file_logging,
};
pub use notifier::{
    DesktopNotifier, LogNotifier, Notification, NotificationKind, Notifier, NotifyError,
    RecordingNotifier, notifier_from_config,
};
pub use reminders::{
    Clock, FakeClock, NotificationScheduler, ReminderCandidate, SchedulerError, SystemClock,
    brief_ready_notification, collect_candidates, due_notifications, plan_notifications,
};
