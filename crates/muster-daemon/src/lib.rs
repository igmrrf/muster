//! Shared runtime services for Muster: configuration loading & hot-reload,
//! secret-redacting rotating file logging, desktop notifications with a reminder scheduler,
//! and (in later phases) background scheduling & IPC.

pub mod config;
pub mod logging;
pub mod notifier;
pub mod reminders;

pub use config::{ConfigLoadError, ConfigWatcher, load_all, resolve_paths};
pub use logging::{LogGuard, LoggingError, RedactingWriter, init_file_logging};
pub use notifier::{
    DesktopNotifier, LogNotifier, Notification, NotificationKind, Notifier, NotifyError,
    RecordingNotifier, notifier_from_config,
};
pub use reminders::{
    Clock, FakeClock, NotificationScheduler, ReminderCandidate, SchedulerError, SystemClock,
    brief_ready_notification, collect_candidates, due_notifications, plan_notifications,
};
