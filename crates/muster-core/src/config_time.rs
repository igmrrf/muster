//! `[focus]` and `[notifications]` sections of `config.toml` (SPEC §6.8, §11 #1).
//!
//! Kept in a dedicated module so focus/notification settings stay isolated from the
//! rest of the configuration schema.

use serde::{Deserialize, Serialize};

use crate::config::ConfigError;

/// `[focus]` section: Pomodoro durations and the optional macOS Focus/DND toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FocusConfig {
    /// Work session length in minutes (default `25`).
    pub work_min: u32,
    /// Short break length in minutes (default `5`).
    pub short_break_min: u32,
    /// Long break length in minutes (default `15`).
    pub long_break_min: u32,
    /// Take a long break after this many completed work sessions (default `4`).
    pub long_break_every: u32,
    /// Minutes added by the Focus-mode `+` (extend) key (default `5`).
    pub extend_min: u32,
    /// Name of a macOS Shortcut run via `shortcuts run <name>` when a work session starts
    /// (e.g. one that enables a Focus / Do Not Disturb mode). Off (`None`) by default.
    pub dnd_on_shortcut: Option<String>,
    /// Name of a macOS Shortcut run when a work session ends. Off (`None`) by default.
    pub dnd_off_shortcut: Option<String>,
    /// Program invoked as `<program> run <name>` for the DND shortcuts (default `shortcuts`,
    /// the macOS Shortcuts CLI). Set an absolute path if `shortcuts` is not on `PATH`.
    pub shortcuts_command: String,
}

impl Default for FocusConfig {
    fn default() -> Self {
        Self {
            work_min: 25,
            short_break_min: 5,
            long_break_min: 15,
            long_break_every: 4,
            extend_min: 5,
            dnd_on_shortcut: None,
            dnd_off_shortcut: None,
            shortcuts_command: "shortcuts".to_owned(),
        }
    }
}

impl FocusConfig {
    /// Validate that all durations are positive.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        let checks = [
            ("focus.work_min", self.work_min),
            ("focus.short_break_min", self.short_break_min),
            ("focus.long_break_min", self.long_break_min),
            ("focus.long_break_every", self.long_break_every),
            ("focus.extend_min", self.extend_min),
        ];
        for (field, value) in checks {
            if value == 0 || value > 24 * 60 {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: field.to_owned(),
                    message: "must be between 1 and 1440".to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// Desktop notification delivery backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifierBackend {
    /// Native desktop notifications via `notify-rust` (macOS Notification Center / libnotify).
    #[default]
    Desktop,
    /// Write notifications to the Muster log file only (useful for headless verification).
    Log,
}

/// `[notifications]` section: reminder leads and delivery settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Master switch for reminders and desktop notifications (default `true`).
    pub enabled: bool,
    /// Delivery backend (`desktop` or `log`).
    pub backend: NotifierBackend,
    /// Default reminder lead in minutes before a timed due date or time block (default `10`).
    pub default_lead_min: u32,
    /// Local hour (0-23) used for reminders on date-only due dates (default `9`).
    pub date_only_hour: u8,
    /// Lead in minutes before a calendar event starts (default `5`).
    pub event_lead_min: u32,
    /// Notify when a focus session reaches its planned end (default `true`).
    pub focus_end: bool,
    /// Notify when the Daily Brief is ready (default `true`).
    pub daily_brief: bool,
    /// Reminders older than this many minutes when first seen are treated as "missed"
    /// (e.g. after sleep/wake) and coalesce into one summary when two or more are pending
    /// (default `2`).
    pub missed_grace_min: u32,
    /// Ignore reminders whose fire time is older than this many hours (default `24`).
    pub max_lookback_hours: u32,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: NotifierBackend::Desktop,
            default_lead_min: 10,
            date_only_hour: 9,
            event_lead_min: 5,
            focus_end: true,
            daily_brief: true,
            missed_grace_min: 2,
            max_lookback_hours: 24,
        }
    }
}

impl NotificationsConfig {
    /// Validate value ranges.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        if self.date_only_hour > 23 {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "notifications.date_only_hour".to_owned(),
                message: "must be between 0 and 23".to_owned(),
            });
        }
        if self.max_lookback_hours == 0 {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "notifications.max_lookback_hours".to_owned(),
                message: "must be at least 1".to_owned(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn focus_and_notification_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.focus.work_min, 25);
        assert_eq!(cfg.focus.short_break_min, 5);
        assert_eq!(cfg.focus.long_break_min, 15);
        assert_eq!(cfg.focus.long_break_every, 4);
        assert!(
            cfg.focus.dnd_on_shortcut.is_none(),
            "DND toggle off by default"
        );
        assert_eq!(cfg.focus.shortcuts_command, "shortcuts");
        assert!(cfg.notifications.enabled);
        assert_eq!(cfg.notifications.backend, NotifierBackend::Desktop);
        assert_eq!(cfg.notifications.default_lead_min, 10);
    }

    #[test]
    fn parses_focus_and_notification_sections() {
        let cfg = Config::parse_toml(
            r#"
[focus]
work_min = 50
dnd_on_shortcut = "Focus On"

[notifications]
backend = "log"
default_lead_min = 15
"#,
            "config.toml",
        )
        .unwrap();
        assert_eq!(cfg.focus.work_min, 50);
        assert_eq!(cfg.focus.short_break_min, 5);
        assert_eq!(cfg.focus.dnd_on_shortcut.as_deref(), Some("Focus On"));
        assert_eq!(cfg.notifications.backend, NotifierBackend::Log);
        assert_eq!(cfg.notifications.default_lead_min, 15);
    }

    #[test]
    fn rejects_zero_work_duration() {
        let err = Config::parse_toml("[focus]\nwork_min = 0\n", "config.toml").unwrap_err();
        assert!(err.to_string().contains("focus.work_min"), "{err}");
    }

    #[test]
    fn rejects_out_of_range_date_only_hour() {
        let err = Config::parse_toml("[notifications]\ndate_only_hour = 24\n", "config.toml")
            .unwrap_err();
        assert!(err.to_string().contains("date_only_hour"), "{err}");
    }
}
