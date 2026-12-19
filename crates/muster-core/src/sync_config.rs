//! `[sync]` and `[integrations.<provider>.accounts.<id>]` sections of `config.toml` (SPEC §9,
//! §9.4, ticket 16).
//!
//! Credentials never live here: tokens are stored in the macOS Keychain under service `"muster"`
//! keyed `<provider>_<account>_token`. Validation rejects secret-looking keys (`token`,
//! `api_key`, `password`, `secret`, `client_secret`) inside account tables so a pasted token
//! fails loudly instead of being persisted in plain text.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::ConfigError;

/// `[sync]`: sync engine timing shared by every provider (§9.4).
///
/// Incremental pull cadences live in `[daemon]` (`sync_minutes` / `tui_sync_minutes`) because
/// the same scheduler job runs them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    /// Full reconcile cadence in hours (default 6); `muster sync --full` forces one.
    pub full_reconcile_hours: u64,
    /// Write debounce after a local mutation before the outbox flushes, in seconds (default 2).
    pub debounce_secs: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            full_reconcile_hours: 6,
            debounce_secs: 2,
        }
    }
}

impl SyncConfig {
    /// Reject a zero reconcile cadence (the debounce may be `0`: flush on the next tick).
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        if self.full_reconcile_hours == 0 {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "sync.full_reconcile_hours".to_owned(),
                message: "must be greater than 0".to_owned(),
            });
        }
        Ok(())
    }
}

/// `[integrations.<provider>]`: one provider's configured accounts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderIntegration {
    /// Accounts keyed by account id (`[integrations.github.accounts.work]`).
    pub accounts: BTreeMap<String, AccountConfig>,
    /// Incremental pull cadence override under `muster daemon` (minutes; default: the
    /// provider's own default, e.g. Google 10, ICS 60, else `[daemon] sync_minutes`).
    pub sync_minutes: Option<u64>,
    /// Pull cadence override in the lease-holding TUI (minutes; Google defaults to 2).
    pub tui_sync_minutes: Option<u64>,
    /// Full reconcile cadence override (hours; Google defaults to the 24 h safety reconcile).
    pub full_reconcile_hours: Option<u64>,
}

/// One routing rule: ordered, first match wins (§9 "Workspace mapping & Inbox auto-accept").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteRuleConfig {
    /// Scope pattern: a repo glob (`acme/*`), team key (`ENG`) or `site/PROJECT` (Jira).
    /// `*` matches any run of characters; matching is case-insensitive.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Target workspace slug (falls back to the account's `default_workspace`).
    pub workspace: Option<String>,
    /// Optional project slug inside the workspace.
    pub project: Option<String>,
    /// Optional category name (e.g. `Reviews` for PR review requests).
    pub category: Option<String>,
    /// Enter at the mapped status instead of Inbox (default `false`).
    pub auto_accept: bool,
}

/// `[integrations.<provider>.accounts.<id>]`: one account of one provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountConfig {
    /// Disable without deleting the table (default `true`).
    pub enabled: bool,
    /// Human label shown in Settings → Sync (defaults to the account id).
    pub label: Option<String>,
    /// API base URL override (enterprise hosts, local fixture servers).
    pub base_url: Option<String>,
    /// Workspace slug for items no rule matches (default `personal`).
    pub default_workspace: Option<String>,
    /// Push local status changes back to the provider (read-safe default `false`).
    pub push_status: bool,
    /// Push time-entry worklogs (read-safe default `false`).
    pub push_worklogs: bool,
    /// Mark remote notifications read (read-safe default `false`).
    pub mark_notifications_read: bool,
    /// Ordered first-match routing rules.
    pub rules: Vec<RouteRuleConfig>,
    /// Provider-specific settings (site, email, auth mode, ...). Never credentials.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for AccountConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            label: None,
            base_url: None,
            default_workspace: None,
            push_status: false,
            push_worklogs: false,
            mark_notifications_read: false,
            rules: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Keys that must never appear in an account table: credentials belong in the Keychain.
pub const SECRET_KEYS: [&str; 7] = [
    "token",
    "api_key",
    "apikey",
    "password",
    "secret",
    "client_secret",
    "access_token",
];

/// Validate every configured account: ids are `[a-z0-9_-]+` (they become Keychain keys) and no
/// credential is pasted into `config.toml`.
pub fn validate_integrations(
    integrations: &BTreeMap<String, ProviderIntegration>,
    path: &str,
) -> Result<(), ConfigError> {
    let valid_id = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    };
    for (provider, integration) in integrations {
        if !valid_id(provider) {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: format!("integrations.{provider}"),
                message: "provider names use lowercase letters, digits, `_` or `-`".to_owned(),
            });
        }
        for (field, v) in [
            ("sync_minutes", integration.sync_minutes),
            ("tui_sync_minutes", integration.tui_sync_minutes),
            ("full_reconcile_hours", integration.full_reconcile_hours),
        ] {
            if v == Some(0) {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: format!("integrations.{provider}.{field}"),
                    message: "must be greater than 0".to_owned(),
                });
            }
        }
        for (id, account) in &integration.accounts {
            let field = format!("integrations.{provider}.accounts.{id}");
            if !valid_id(id) {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field,
                    message: "account ids use lowercase letters, digits, `_` or `-`".to_owned(),
                });
            }
            for key in account.extra.keys() {
                let lower = key.to_ascii_lowercase();
                if SECRET_KEYS.contains(&lower.as_str()) || lower.ends_with("_token") {
                    return Err(ConfigError::Validation {
                        path: path.to_owned(),
                        field: format!("{field}.{key}"),
                        message: format!(
                            "credentials are never stored in config.toml; remove `{key}` and store it in the macOS Keychain (service \"muster\", key `{provider}_{id}_token`)"
                        ),
                    });
                }
            }
            crate::atlassian_config::validate_account(provider, id, account, path)?;
            crate::calendar_config::validate_calendar_account(provider, id, account, path)?;
            crate::linear_config::validate_linear_account(provider, id, account, path)?;
            for (i, rule) in account.rules.iter().enumerate() {
                if rule.pattern.trim().is_empty() {
                    return Err(ConfigError::Validation {
                        path: path.to_owned(),
                        field: format!("{field}.rules[{i}].match"),
                        message: "must not be empty (use `*` to match everything)".to_owned(),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::config::Config;

    #[test]
    fn defaults_and_accounts_parse() {
        let cfg = Config::parse_toml(
            r#"
[sync]
debounce_secs = 5

[integrations.github.accounts.work]
label = "Work"
push_status = true
default_workspace = "acme"
host = "example.invalid"

[[integrations.github.accounts.work.rules]]
match = "acme/*"
workspace = "acme"
category = "Reviews"
auto_accept = true
"#,
            "config.toml",
        )
        .unwrap();
        assert_eq!(cfg.sync.debounce_secs, 5);
        assert_eq!(cfg.sync.full_reconcile_hours, 6);
        let acct = &cfg.integrations["github"].accounts["work"];
        assert!(acct.enabled);
        assert!(acct.push_status);
        assert!(!acct.push_worklogs);
        assert_eq!(acct.rules[0].pattern, "acme/*");
        assert!(acct.rules[0].auto_accept);
        assert_eq!(acct.extra["host"].as_str(), Some("example.invalid"));
    }

    #[test]
    fn pasted_token_is_rejected() {
        for key in ["token", "api_key", "github_token", "Password"] {
            let toml = format!("[integrations.github.accounts.work]\n{key} = \"abc\"\n");
            let err = Config::parse_toml(&toml, "config.toml").unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("never stored in config.toml"), "{key}: {msg}");
            assert!(!msg.contains("abc"), "error must not echo the value");
        }
    }

    #[test]
    fn bad_ids_and_cadence_rejected() {
        assert!(Config::parse_toml("[integrations.github.accounts.Work]\n", "c").is_err());
        assert!(Config::parse_toml("[sync]\nfull_reconcile_hours = 0\n", "c").is_err());
        assert!(
            Config::parse_toml(
                "[[integrations.github.accounts.w.rules]]\nmatch = \"\"\n",
                "c"
            )
            .is_err()
        );
    }
}
