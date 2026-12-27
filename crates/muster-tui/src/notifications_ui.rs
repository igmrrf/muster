//! Notifications modal actions (B1 / B4): `R` refresh.
//!
//! `R` pulls GitHub notifications through the scheduler owner only when a GitHub account is
//! configured; otherwise it reloads the local snapshot (fired reminders) and says so, instead of
//! surfacing a sync error for an integration the user never set up.

use std::time::Instant;

use crate::daemon_link::LinkCmd;
use crate::db::DbRequest;
use crate::model::{EffectCmd, Model, ToastLevel};

impl Model {
    /// Whether an enabled GitHub account is configured (from the last persisted sync health).
    #[must_use]
    pub fn github_configured(&self) -> bool {
        self.sync
            .health
            .accounts
            .iter()
            .any(|a| a.provider == "github" && a.enabled)
    }

    /// `R` in the Notifications modal.
    pub(crate) fn refresh_notifications(&mut self, now: Instant) -> Vec<EffectCmd> {
        if self.github_configured() {
            self.push_toast(ToastLevel::Info, "Syncing GitHub notifications...", now);
            vec![
                EffectCmd::Daemon(LinkCmd::Sync {
                    provider: Some("github".to_owned()),
                    full: false,
                }),
                EffectCmd::Db(DbRequest::LoadSnapshot),
            ]
        } else {
            self.push_toast(
                ToastLevel::Info,
                "Reloaded reminders (no GitHub integration configured)",
                now,
            );
            vec![EffectCmd::Db(DbRequest::LoadSnapshot)]
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use muster_store::{AuthState, NotificationLogEntry, SyncAccount, SyncHealth};

    use crate::daemon_link::LinkCmd;
    use crate::db::DbRequest;
    use crate::model::{EffectCmd, Message, Model, NotificationsState, Overlay, ToastLevel};
    use crate::theme::ColorCapability;

    fn model() -> Model {
        let mut m = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        m.overlay = Overlay::Notifications(NotificationsState::default());
        m
    }

    fn key(m: &mut Model, c: char) -> Vec<EffectCmd> {
        m.update(
            Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
            Instant::now(),
        )
    }

    fn scroll(m: &Model) -> usize {
        match &m.overlay {
            Overlay::Notifications(s) => s.scroll,
            _ => panic!("modal closed"),
        }
    }

    #[test]
    fn j_scroll_is_bounded_and_k_responds_right_after_overshoot() {
        let mut m = model();
        m.viewport = (100, 30);
        m.fired_reminders = (0..40)
            .map(|i| NotificationLogEntry {
                key: format!("brief:{i}"),
                kind: "daily_brief".to_owned(),
                fired_at: Timestamp::from_second(1_797_408_000 + i).unwrap(),
                title: None,
            })
            .collect();
        let max = crate::view::notifications::max_scroll(&m);
        assert!(max > 0);
        for _ in 0..(max + 50) {
            key(&mut m, 'j');
        }
        assert_eq!(scroll(&m), max, "j stops at the last page");
        key(&mut m, 'k');
        assert_eq!(scroll(&m), max - 1, "k moves on the first press");
    }

    #[test]
    fn j_does_not_scroll_when_everything_fits() {
        let mut m = model();
        for _ in 0..5 {
            key(&mut m, 'j');
        }
        assert_eq!(scroll(&m), 0);
    }

    #[test]
    fn refresh_without_github_reloads_reminders_only_without_error() {
        let mut m = model();
        let fx = key(&mut m, 'R');
        assert!(
            matches!(fx.as_slice(), [EffectCmd::Db(DbRequest::LoadSnapshot)]),
            "{fx:?}"
        );
        assert!(
            m.toasts
                .iter()
                .all(|t| !matches!(t.level, ToastLevel::Error | ToastLevel::Warn)),
            "no error toast"
        );
    }

    #[test]
    fn refresh_with_github_syncs_github_then_reloads() {
        let mut m = model();
        let acct = SyncAccount {
            provider: "github".to_owned(),
            account_id: "gh".to_owned(),
            label: None,
            enabled: true,
            push_status: false,
            push_worklogs: false,
            auth_state: AuthState::Unknown,
            last_pull_at: None,
            last_full_at: None,
            last_push_at: None,
            last_success_at: None,
            rate_limited_until: None,
            last_error: None,
            updated_at: Timestamp::now(),
        };
        m.apply_sync_health(SyncHealth {
            accounts: vec![acct],
            ..SyncHealth::default()
        });
        let fx = key(&mut m, 'R');
        assert!(
            matches!(
                fx.as_slice(),
                [
                    EffectCmd::Daemon(LinkCmd::Sync { provider: Some(p), full: false }),
                    EffectCmd::Db(DbRequest::LoadSnapshot)
                ] if p == "github"
            ),
            "{fx:?}"
        );
    }
}
