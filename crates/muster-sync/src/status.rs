//! Sync status pill & toast state machine (SPEC §9.4 "Sync & error UI surfaces"), pure so the
//! TUI can render it and tests can drive it.
//!
//! The pill is hidden while healthy. Precedence when several conditions hold: auth expired
//! (needs the user) > errors > rate-limited > syncing. Exactly one toast fires per
//! healthy → error transition; background retries that stay in the error state, or move between
//! error kinds, do not toast again until the state is healthy (or merely syncing) once more.

use jiff::Timestamp;
use muster_store::{AuthState, SyncHealth};

/// What the status bar shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PillState {
    /// Healthy: no pill.
    Hidden,
    /// A pull or push is in flight.
    Syncing,
    /// `N` failed outbox ops / account errors / open conflicts.
    Errors(usize),
    /// Rate-limited; `secs` until the earliest window closes.
    RateLimited { secs: i64 },
    /// An account's credential is expired or missing.
    AuthExpired { provider: String },
}

impl PillState {
    /// Error states count as "unhealthy" for the toast rule.
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(
            self,
            Self::Errors(_) | Self::RateLimited { .. } | Self::AuthExpired { .. }
        )
    }

    /// Compact pill text without glyph (`Syncing`, `2 sync errors`, `Rate-limited (4m)`,
    /// `fixture auth expired`).
    #[must_use]
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Hidden => None,
            Self::Syncing => Some("Syncing".to_owned()),
            Self::Errors(1) => Some("1 sync error".to_owned()),
            Self::Errors(n) => Some(format!("{n} sync errors")),
            Self::RateLimited { secs } => Some(format!("Rate-limited ({})", countdown(*secs))),
            Self::AuthExpired { provider } => Some(format!("{provider} auth expired")),
        }
    }
}

/// `45s`, `4m`, `2h` (rounded up).
#[must_use]
pub fn countdown(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", (secs + 59) / 60)
    } else {
        format!("{}h", (secs + 3599) / 3600)
    }
}

/// Derive the pill from persisted health; `running` = a sync this process started is in flight.
#[must_use]
pub fn pill_state(health: &SyncHealth, now: Timestamp, running: bool) -> PillState {
    if let Some(a) = health
        .accounts
        .iter()
        .find(|a| a.enabled && matches!(a.auth_state, AuthState::Expired | AuthState::Missing))
    {
        return PillState::AuthExpired {
            provider: a.provider.clone(),
        };
    }
    let account_errors = health
        .accounts
        .iter()
        .filter(|a| a.enabled && a.last_error.is_some() && a.rate_limited_until.is_none())
        .count();
    let errors = health.failed + health.conflicts.len() + account_errors;
    if errors > 0 {
        return PillState::Errors(errors);
    }
    if let Some(until) = health
        .accounts
        .iter()
        .filter_map(|a| a.rate_limited_at(now))
        .min()
    {
        // Round up: a window with less than a second left reads `(1s)`, never `(0s)` (P-57).
        let ms = until.as_millisecond() - now.as_millisecond();
        return PillState::RateLimited {
            secs: ((ms + 999) / 1000).max(1),
        };
    }
    if running || health.in_flight > 0 {
        return PillState::Syncing;
    }
    PillState::Hidden
}

/// Emits one toast per healthy → error transition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToastTracker {
    in_error: bool,
    initialized: bool,
}

impl ToastTracker {
    /// Observe the current pill; returns the toast text on a healthy → error transition.
    ///
    /// The first observation only records the state (an error that already existed when the
    /// TUI started is shown by the pill, not toasted).
    pub fn observe(&mut self, state: &PillState) -> Option<String> {
        let now_error = state.is_error();
        let fire = self.initialized && now_error && !self.in_error;
        self.in_error = now_error;
        self.initialized = true;
        fire.then(|| match state {
            PillState::AuthExpired { provider } => {
                format!("Sync: {provider} auth expired - run `muster auth` (, then Sync tab)")
            }
            PillState::RateLimited { secs } => {
                format!("Sync rate-limited; retrying in {}", countdown(*secs))
            }
            other => format!(
                "Sync: {} - see Settings > Sync (,)",
                other.label().unwrap_or_default()
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_store::SyncAccount;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap()
    }

    fn account(auth: AuthState) -> SyncAccount {
        SyncAccount {
            provider: "fixture".into(),
            account_id: "a".into(),
            label: None,
            enabled: true,
            push_status: true,
            push_worklogs: false,
            auth_state: auth,
            last_pull_at: None,
            last_full_at: None,
            last_push_at: None,
            last_success_at: None,
            rate_limited_until: None,
            last_error: None,
            updated_at: t(0),
        }
    }

    #[test]
    fn states_and_precedence() {
        let mut h = SyncHealth::default();
        assert_eq!(pill_state(&h, t(0), false), PillState::Hidden);
        assert_eq!(pill_state(&h, t(0), true), PillState::Syncing);
        h.in_flight = 1;
        assert_eq!(pill_state(&h, t(0), false), PillState::Syncing);
        let mut a = account(AuthState::Ok);
        a.rate_limited_until = Some(t(240));
        a.last_error = Some("HTTP 429".into());
        h.accounts = vec![a];
        assert_eq!(
            pill_state(&h, t(0), false),
            PillState::RateLimited { secs: 240 }
        );
        assert_eq!(
            pill_state(&h, t(0), false).label().unwrap(),
            "Rate-limited (4m)"
        );
        // Window closed: the 429 is not an error (the in-flight op still shows Syncing).
        assert_eq!(pill_state(&h, t(300), false), PillState::Syncing);
        h.failed = 2;
        assert_eq!(pill_state(&h, t(0), false), PillState::Errors(2));
        assert_eq!(PillState::Errors(2).label().unwrap(), "2 sync errors");
        h.accounts.push(account(AuthState::Expired));
        assert_eq!(
            pill_state(&h, t(0), false),
            PillState::AuthExpired {
                provider: "fixture".into()
            }
        );
    }

    #[test]
    fn exactly_one_toast_per_healthy_to_error_transition() {
        let mut tr = ToastTracker::default();
        let seq = [
            PillState::Hidden,
            PillState::Syncing,
            PillState::Errors(1),
            PillState::Errors(2),
            PillState::RateLimited { secs: 30 },
            PillState::Errors(2),
            PillState::Syncing,
            PillState::Hidden,
            PillState::AuthExpired {
                provider: "fixture".into(),
            },
            PillState::AuthExpired {
                provider: "fixture".into(),
            },
        ];
        let toasts: Vec<_> = seq.iter().map(|s| tr.observe(s)).collect();
        let fired: Vec<usize> = toasts
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.as_ref().map(|_| i))
            .collect();
        assert_eq!(fired, vec![2, 8]);
        assert!(toasts[8].as_ref().unwrap().contains("auth expired"));
    }

    #[test]
    fn pre_existing_error_is_not_toasted() {
        let mut tr = ToastTracker::default();
        assert_eq!(tr.observe(&PillState::Errors(3)), None);
        assert_eq!(tr.observe(&PillState::Errors(3)), None);
        assert_eq!(tr.observe(&PillState::Hidden), None);
        assert!(tr.observe(&PillState::Errors(1)).is_some());
    }

    /// Ticket 28 P-57: a window with less than a second left reads `(1s)`, never `(0s)`, and
    /// a closed window is not rate-limited.
    #[test]
    fn p57_sub_second_rate_limit_rounds_up_and_a_closed_window_hides() {
        let mut h = SyncHealth::default();
        let mut a = account(AuthState::Ok);
        let ms = |s: i64, m: i64| {
            t(s).checked_add(jiff::SignedDuration::from_millis(m))
                .unwrap()
        };
        a.rate_limited_until = Some(ms(15, 500));
        a.last_error = Some("HTTP 429".into());
        h.accounts = vec![a];
        let pill = pill_state(&h, ms(15, 200), false);
        assert_eq!(pill, PillState::RateLimited { secs: 1 });
        assert_eq!(pill.label().unwrap(), "Rate-limited (1s)");
        assert_eq!(pill_state(&h, ms(15, 500), false), PillState::Hidden);
        assert_eq!(pill_state(&h, ms(17, 0), false), PillState::Hidden);
    }

    #[test]
    fn countdown_rounding() {
        assert_eq!(countdown(45), "45s");
        assert_eq!(countdown(61), "2m");
        assert_eq!(countdown(240), "4m");
        assert_eq!(countdown(3601), "2h");
        assert_eq!(countdown(-5), "0s");
    }
}
