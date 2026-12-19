//! Typed settings of Linear accounts (SPEC §9.2; ticket 19), read from the provider extras of
//! `[integrations.linear.accounts.<id>]`.
//!
//! Linear workflow states map to Muster statuses by their state `type` (`triage` / `backlog` /
//! `unstarted` → `todo`, `started` → `in_progress`, `completed` → `done`, `canceled` /
//! `duplicate` → `cancelled`). `status_map` overrides that per team key, by state name
//! (case-insensitive); the `"*"` table applies to every team without its own entry:
//!
//! ```toml
//! [integrations.linear.accounts.work]
//! default_workspace = "acme"
//! push_status = true
//!
//! [integrations.linear.accounts.work.status_map.ENG]
//! "In Review" = "waiting"
//!
//! [integrations.linear.accounts.work.status_map."*"]
//! "Blocked" = "waiting"
//! ```

use std::collections::BTreeMap;

use crate::config::ConfigError;
use crate::status::TaskStatus;
use crate::sync_config::AccountConfig;

/// Provider id of the Linear integration.
pub const LINEAR: &str = "linear";

/// Team key of the `status_map` table that applies to every team.
pub const ANY_TEAM: &str = "*";

/// Parsed extras of one Linear account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinearAccountSettings {
    /// Team key (upper-cased, or `*`) → lower-cased state name → local status.
    pub status_map: BTreeMap<String, BTreeMap<String, TaskStatus>>,
}

fn err(path: &str, field: String, message: impl Into<String>) -> ConfigError {
    ConfigError::Validation {
        path: path.to_owned(),
        field,
        message: message.into(),
    }
}

impl LinearAccountSettings {
    /// Parse and validate the extras of `[integrations.linear.accounts.<id>]`.
    pub fn from_account(acct: &AccountConfig, id: &str, path: &str) -> Result<Self, ConfigError> {
        let base = format!("integrations.linear.accounts.{id}");
        let mut s = Self::default();
        for (key, v) in &acct.extra {
            let field = format!("{base}.{key}");
            match key.as_str() {
                "status_map" => {
                    let teams = v
                        .as_table()
                        .ok_or_else(|| err(path, field.clone(), "must be a table of team keys"))?;
                    for (team, states) in teams {
                        let tf = format!("{field}.{team}");
                        if team.trim().is_empty() {
                            return Err(err(path, tf, "team key must not be empty"));
                        }
                        let states = states.as_table().ok_or_else(|| {
                            err(
                                path,
                                tf.clone(),
                                "must be a table of \"State name\" = \"status\"",
                            )
                        })?;
                        let mut out = BTreeMap::new();
                        for (state, status) in states {
                            let sf = format!("{tf}.\"{state}\"");
                            let raw = status
                                .as_str()
                                .ok_or_else(|| err(path, sf.clone(), "must be a string"))?;
                            let parsed = raw
                                .parse::<TaskStatus>()
                                .ok()
                                .filter(|st| *st != TaskStatus::Inbox);
                            let Some(parsed) = parsed else {
                                return Err(err(
                                    path,
                                    sf,
                                    "use todo, next, in_progress, waiting, someday, done or cancelled",
                                ));
                            };
                            out.insert(state.trim().to_lowercase(), parsed);
                        }
                        s.status_map.insert(team.trim().to_uppercase(), out);
                    }
                }
                other => {
                    return Err(err(
                        path,
                        field,
                        format!("unknown Linear account setting `{other}` (only `status_map`)"),
                    ));
                }
            }
        }
        Ok(s)
    }

    /// Status override for `state_name` in team `team_key` (the team's own table first, then
    /// `*`).
    #[must_use]
    pub fn override_for(&self, team_key: &str, state_name: &str) -> Option<TaskStatus> {
        let name = state_name.trim().to_lowercase();
        self.status_map
            .get(&team_key.to_uppercase())
            .and_then(|m| m.get(&name))
            .or_else(|| self.status_map.get(ANY_TEAM).and_then(|m| m.get(&name)))
            .copied()
    }

    /// Local status for a Linear state: the `status_map` override, else the state `type`
    /// default. Unknown types map to `todo`.
    #[must_use]
    pub fn map_state(&self, team_key: &str, state_name: &str, state_type: &str) -> TaskStatus {
        self.override_for(team_key, state_name)
            .unwrap_or_else(|| default_status_for_type(state_type))
    }
}

/// Default mapping of a Linear workflow state `type` (SPEC §9.2).
#[must_use]
pub fn default_status_for_type(state_type: &str) -> TaskStatus {
    match state_type {
        "started" => TaskStatus::InProgress,
        "completed" => TaskStatus::Done,
        "canceled" | "cancelled" | "duplicate" => TaskStatus::Cancelled,
        // triage / backlog / unstarted (and anything new Linear adds).
        _ => TaskStatus::Todo,
    }
}

/// Validate the Linear extras of one account (no-op for other providers).
pub fn validate_linear_account(
    provider: &str,
    id: &str,
    acct: &AccountConfig,
    path: &str,
) -> Result<(), ConfigError> {
    if provider == LINEAR {
        LinearAccountSettings::from_account(acct, id, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn defaults_by_state_type() {
        let s = LinearAccountSettings::default();
        for (ty, want) in [
            ("triage", TaskStatus::Todo),
            ("backlog", TaskStatus::Todo),
            ("unstarted", TaskStatus::Todo),
            ("started", TaskStatus::InProgress),
            ("completed", TaskStatus::Done),
            ("canceled", TaskStatus::Cancelled),
            ("duplicate", TaskStatus::Cancelled),
            ("something_new", TaskStatus::Todo),
        ] {
            assert_eq!(s.map_state("ENG", "Whatever", ty), want, "{ty}");
        }
    }

    #[test]
    fn status_map_overrides_per_team_then_wildcard() {
        let cfg = Config::parse_toml(
            r#"
[integrations.linear.accounts.work]
push_status = true

[integrations.linear.accounts.work.status_map.eng]
"In Review" = "waiting"

[integrations.linear.accounts.work.status_map."*"]
"Blocked" = "waiting"
"In Review" = "next"
"#,
            "config.toml",
        )
        .unwrap();
        let acct = &cfg.integrations["linear"].accounts["work"];
        let s = LinearAccountSettings::from_account(acct, "work", "config.toml").unwrap();
        assert_eq!(
            s.map_state("ENG", "in review", "started"),
            TaskStatus::Waiting
        );
        assert_eq!(s.map_state("OPS", "In Review", "started"), TaskStatus::Next);
        assert_eq!(
            s.map_state("OPS", "Blocked", "started"),
            TaskStatus::Waiting
        );
        assert_eq!(
            s.map_state("OPS", "In Progress", "started"),
            TaskStatus::InProgress
        );
    }

    #[test]
    fn bad_status_map_is_rejected() {
        for body in [
            "status_map = \"x\"",
            "[integrations.linear.accounts.work.status_map]\nENG = 3",
            "[integrations.linear.accounts.work.status_map.ENG]\n\"Review\" = \"inbox\"",
            "[integrations.linear.accounts.work.status_map.ENG]\n\"Review\" = \"later\"",
            "colour = \"blue\"",
        ] {
            let toml = format!("[integrations.linear.accounts.work]\n{body}\n");
            assert!(Config::parse_toml(&toml, "c").is_err(), "{body}");
        }
        // Other providers are not affected.
        assert!(
            Config::parse_toml("[integrations.github.accounts.w]\ncolour = \"x\"\n", "c").is_ok()
        );
    }
}
