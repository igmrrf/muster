//! Desktop notification dispatch behind a mockable [`Notifier`] trait (SPEC §6.8).
//!
//! [`DesktopNotifier`] posts real notifications via `notify-rust` (macOS Notification Center,
//! libnotify on Linux). Tests must use [`RecordingNotifier`] (or [`LogNotifier`]) and never
//! construct a [`DesktopNotifier`].

use std::sync::{Arc, Mutex};

use muster_core::config::{NotificationsConfig, NotifierBackend};
use thiserror::Error;
use tracing::{info, warn};

/// Category of a Muster notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotificationKind {
    /// Reminder before a task's due date (`notifications.default_lead_min`).
    TaskDue,
    /// Reminder before a task's time block starts.
    TimeBlock,
    /// Upcoming calendar event.
    EventStart,
    /// A focus or break session reached its planned end.
    FocusEnd,
    /// The Daily Brief is ready.
    DailyBrief,
    /// Coalesced summary of several reminders missed while asleep / closed.
    MissedSummary,
}

impl NotificationKind {
    /// Stable identifier stored in `notification_log.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaskDue => "task_due",
            Self::TimeBlock => "time_block",
            Self::EventStart => "event_start",
            Self::FocusEnd => "focus_end",
            Self::DailyBrief => "daily_brief",
            Self::MissedSummary => "missed_summary",
        }
    }

    /// Whether missed instances of this kind may be coalesced into one summary.
    #[must_use]
    pub const fn coalescible(self) -> bool {
        matches!(self, Self::TaskDue | Self::TimeBlock | Self::EventStart)
    }
}

/// A notification ready to be posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
}

/// Errors returned by a [`Notifier`].
#[derive(Debug, Error)]
pub enum NotifyError {
    /// The platform notification backend rejected the request.
    #[error("desktop notification failed: {0}")]
    Backend(String),
}

/// Delivery backend for notifications.
pub trait Notifier: Send + Sync {
    /// Post `notification`.
    fn notify(&self, notification: &Notification) -> Result<(), NotifyError>;
}

/// Real desktop notifications via `notify-rust`. Never used in tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct DesktopNotifier;

impl Notifier for DesktopNotifier {
    fn notify(&self, notification: &Notification) -> Result<(), NotifyError> {
        notify_rust::Notification::new()
            .appname("Muster")
            .summary(&notification.title)
            .body(&notification.body)
            .show()
            .map(|_| ())
            .map_err(|e| NotifyError::Backend(e.to_string()))
    }
}

/// Writes notifications to the tracing log instead of the desktop.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogNotifier;

impl Notifier for LogNotifier {
    fn notify(&self, notification: &Notification) -> Result<(), NotifyError> {
        info!(
            kind = notification.kind.as_str(),
            title = %notification.title,
            body = %notification.body,
            "notification"
        );
        Ok(())
    }
}

/// In-memory notifier for tests: records every notification it receives.
#[derive(Debug, Clone, Default)]
pub struct RecordingNotifier {
    sent: Arc<Mutex<Vec<Notification>>>,
}

impl RecordingNotifier {
    /// Create an empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all notifications received so far.
    #[must_use]
    pub fn sent(&self) -> Vec<Notification> {
        self.sent.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

impl Notifier for RecordingNotifier {
    fn notify(&self, notification: &Notification) -> Result<(), NotifyError> {
        if let Ok(mut v) = self.sent.lock() {
            v.push(notification.clone());
        }
        Ok(())
    }
}

/// Environment override for [`notifier_from_config`]:
/// `MUSTER_NOTIFIER=none` disables notifications, `stderr` swaps in [`StderrNotifier`], and `log`
/// swaps in [`LogNotifier`]. Works in both dev and release builds.
pub const NOTIFIER_ENV: &str = "MUSTER_NOTIFIER";

/// Posts nothing and writes nothing (selected by `MUSTER_NOTIFIER=none`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn notify(&self, _notification: &Notification) -> Result<(), NotifyError> {
        Ok(())
    }
}

/// Posts nothing and writes one NSLog-style line per notification straight to fd 2, the way AppKit
/// logs `ApplePersistence=NO` when a real desktop notification is posted. Sandboxes use it to
/// check that the TUI keeps such writes off the screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct StderrNotifier;

impl Notifier for StderrNotifier {
    fn notify(&self, notification: &Notification) -> Result<(), NotifyError> {
        use std::io::Write as _;
        let line = format!(
            "muster[{}] ApplePersistence=NO (fake notifier: {})\n",
            std::process::id(),
            notification.title
        );
        std::io::stderr()
            .write_all(line.as_bytes())
            .map_err(|e| NotifyError::Backend(e.to_string()))
    }
}

/// Build the notifier selected by `MUSTER_NOTIFIER` (if set) or `[notifications].backend`.
#[must_use]
pub fn notifier_from_config(cfg: &NotificationsConfig) -> Box<dyn Notifier> {
    let env_val = std::env::var(NOTIFIER_ENV).ok();
    notifier_from_env(env_val.as_deref(), cfg)
}

fn notifier_from_env(env_val: Option<&str>, cfg: &NotificationsConfig) -> Box<dyn Notifier> {
    match notifier_choice(env_val, cfg) {
        NotifierChoice::Noop => Box::new(NoopNotifier),
        NotifierChoice::Stderr => Box::new(StderrNotifier),
        NotifierChoice::Log => Box::new(LogNotifier),
        NotifierChoice::Desktop => Box::new(DesktopNotifier),
    }
}

/// Which backend [`notifier_from_env`] builds; split out so tests can check the selection
/// without posting a notification or writing to standard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotifierChoice {
    Noop,
    Stderr,
    Log,
    Desktop,
}

fn notifier_choice(env_val: Option<&str>, cfg: &NotificationsConfig) -> NotifierChoice {
    if let Some(val) = env_val {
        match val.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => return NotifierChoice::Noop,
            "stderr" => return NotifierChoice::Stderr,
            "log" => return NotifierChoice::Log,
            "" => {}
            other => warn!(
                value = other,
                "unknown {NOTIFIER_ENV} value (expected none, off, stderr or log); using [notifications].backend"
            ),
        }
    }
    match cfg.backend {
        NotifierBackend::Desktop => NotifierChoice::Desktop,
        NotifierBackend::Log => NotifierChoice::Log,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_notifier_captures_without_posting() {
        let rec = RecordingNotifier::new();
        let n = Notification {
            kind: NotificationKind::FocusEnd,
            title: "Focus session complete".to_owned(),
            body: "#1 Write tests".to_owned(),
        };
        rec.notify(&n).unwrap();
        assert_eq!(rec.sent(), vec![n]);
    }

    #[test]
    fn log_backend_is_selectable() {
        let cfg = NotificationsConfig {
            backend: NotifierBackend::Log,
            ..NotificationsConfig::default()
        };
        // Only exercises the log backend; the desktop backend is never invoked in tests.
        let notifier = notifier_from_config(&cfg);
        notifier
            .notify(&Notification {
                kind: NotificationKind::DailyBrief,
                title: "t".to_owned(),
                body: "b".to_owned(),
            })
            .unwrap();
    }

    #[test]
    fn only_reminder_kinds_coalesce() {
        assert!(NotificationKind::TaskDue.coalescible());
        assert!(NotificationKind::EventStart.coalescible());
        assert!(!NotificationKind::FocusEnd.coalescible());
        assert!(!NotificationKind::DailyBrief.coalescible());
    }

    #[test]
    fn env_override_disables_desktop_notifications() {
        let cfg = NotificationsConfig {
            backend: NotifierBackend::Desktop,
            ..NotificationsConfig::default()
        };
        // Checks the selection only: nothing is posted and nothing is written to stderr.
        for (mode, want) in [
            ("none", NotifierChoice::Noop),
            ("NONE", NotifierChoice::Noop),
            (" off ", NotifierChoice::Noop),
            ("stderr", NotifierChoice::Stderr),
            ("log", NotifierChoice::Log),
        ] {
            assert_eq!(notifier_choice(Some(mode), &cfg), want, "{mode:?}");
        }
        // Unset, empty or unknown values fall back to the configured backend.
        assert_eq!(notifier_choice(None, &cfg), NotifierChoice::Desktop);
        assert_eq!(notifier_choice(Some(""), &cfg), NotifierChoice::Desktop);
        assert_eq!(
            notifier_choice(Some("bogus"), &cfg),
            NotifierChoice::Desktop
        );
        let log_cfg = NotificationsConfig {
            backend: NotifierBackend::Log,
            ..NotificationsConfig::default()
        };
        assert_eq!(
            notifier_choice(Some("bogus"), &log_cfg),
            NotifierChoice::Log
        );
    }
}
