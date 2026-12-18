//! Per-provider pull cadences (SPEC §8.2, §9.4; ticket 17).
//!
//! The scheduler job runs at the shortest configured interval; the engine then pulls only the
//! accounts whose own interval elapsed. Resolution order for an account's interval:
//!
//! 1. the account's `poll_minutes` (ICS subscriptions);
//! 2. `[integrations.<provider>] sync_minutes` / `tui_sync_minutes`;
//! 3. the provider default (Google 10 min daemon / 2 min TUI, ICS 60 min);
//! 4. `[daemon] sync_minutes` / `tui_sync_minutes`.
//!
//! Full reconciles use `[integrations.<provider>] full_reconcile_hours`, then the provider
//! default (Google 24 h safety reconcile), then `[sync] full_reconcile_hours`.

use std::collections::BTreeMap;
use std::time::Duration;

use muster_core::Config;
use muster_core::calendar_config::provider_cadence_defaults;

/// Which scheduler runs the pulls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    /// `muster daemon`.
    Daemon,
    /// The lease-holding TUI.
    Tui,
}

#[derive(Debug, Clone, Default)]
struct ProviderCadence {
    daemon: Option<u64>,
    tui: Option<u64>,
    full_hours: Option<u64>,
}

/// Resolved cadence settings of every configured provider.
#[derive(Debug, Clone, Default)]
pub struct Cadences {
    global_daemon: u64,
    global_tui: u64,
    providers: BTreeMap<String, ProviderCadence>,
    /// `(provider, account)` -> `poll_minutes`.
    poll: BTreeMap<(String, String), u64>,
}

fn mins(m: u64) -> Duration {
    Duration::from_secs(m.max(1).saturating_mul(60))
}

impl Cadences {
    /// Cadences from `config.toml`.
    #[must_use]
    pub fn from_config(config: &Config) -> Self {
        let mut out = Self {
            global_daemon: config.daemon.sync_minutes,
            global_tui: config.daemon.tui_sync_minutes,
            ..Self::default()
        };
        for (provider, integration) in &config.integrations {
            out.providers.insert(
                provider.clone(),
                ProviderCadence {
                    daemon: integration.sync_minutes,
                    tui: integration.tui_sync_minutes,
                    full_hours: integration.full_reconcile_hours,
                },
            );
            for (id, acct) in &integration.accounts {
                if let Some(m) = acct
                    .extra
                    .get("poll_minutes")
                    .and_then(toml::Value::as_integer)
                    .and_then(|m| u64::try_from(m).ok())
                {
                    out.poll.insert((provider.clone(), id.clone()), m);
                }
            }
        }
        out
    }

    /// Pull interval of one account under `cadence`.
    #[must_use]
    pub fn pull_every(&self, provider: &str, account_id: &str, cadence: Cadence) -> Duration {
        if let Some(m) = self.poll.get(&(provider.to_owned(), account_id.to_owned())) {
            return mins(*m);
        }
        let p = self.providers.get(provider).cloned().unwrap_or_default();
        let defaults = provider_cadence_defaults(provider);
        let m = match cadence {
            Cadence::Daemon => p
                .daemon
                .or(defaults.map(|d| d.0))
                .unwrap_or(self.global_daemon),
            Cadence::Tui => p.tui.or(defaults.map(|d| d.1)).unwrap_or(self.global_tui),
        };
        mins(m)
    }

    /// Full reconcile interval of `provider` (`fallback` = `[sync] full_reconcile_hours`).
    #[must_use]
    pub fn full_every(&self, provider: &str, fallback: Duration) -> Duration {
        self.providers
            .get(provider)
            .and_then(|p| p.full_hours)
            .or(provider_cadence_defaults(provider).map(|d| d.2))
            .map_or(fallback, |h| {
                Duration::from_secs(h.max(1).saturating_mul(3600))
            })
    }

    /// The global `[daemon]` interval for `cadence`.
    #[must_use]
    pub fn global(&self, cadence: Cadence) -> Duration {
        mins(match cadence {
            Cadence::Daemon => self.global_daemon,
            Cadence::Tui => self.global_tui,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(toml: &str) -> Cadences {
        Cadences::from_config(&Config::parse_toml(toml, "c").unwrap())
    }

    #[test]
    fn provider_defaults_and_overrides() {
        let c = cfg(r#"
[daemon]
sync_minutes = 15
tui_sync_minutes = 5

[integrations.google.accounts.work]

[integrations.github]
sync_minutes = 30

[integrations.github.accounts.home]

[integrations.ics.accounts.holidays]
url = "https://example.com/h.ics"

[integrations.ics.accounts.team]
url = "https://example.com/t.ics"
poll_minutes = 15
"#);
        assert_eq!(c.pull_every("google", "work", Cadence::Daemon), mins(10));
        assert_eq!(c.pull_every("google", "work", Cadence::Tui), mins(2));
        assert_eq!(c.pull_every("github", "home", Cadence::Daemon), mins(30));
        assert_eq!(c.pull_every("github", "home", Cadence::Tui), mins(5));
        assert_eq!(c.pull_every("ics", "holidays", Cadence::Tui), mins(60));
        assert_eq!(c.pull_every("ics", "team", Cadence::Daemon), mins(15));
        let six = Duration::from_secs(6 * 3600);
        assert_eq!(c.full_every("google", six), Duration::from_secs(24 * 3600));
        assert_eq!(c.full_every("github", six), six);
        assert_eq!(c.global(Cadence::Tui), mins(5));
    }

    #[test]
    fn explicit_google_override_wins() {
        let c = cfg(
            "[integrations.google]\nsync_minutes = 20\ntui_sync_minutes = 1\nfull_reconcile_hours = 12\n",
        );
        assert_eq!(c.pull_every("google", "x", Cadence::Daemon), mins(20));
        assert_eq!(c.pull_every("google", "x", Cadence::Tui), mins(1));
        assert_eq!(
            c.full_every("google", Duration::from_secs(1)),
            Duration::from_secs(12 * 3600)
        );
    }
}
