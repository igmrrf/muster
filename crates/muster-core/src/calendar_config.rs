//! Typed settings of calendar sync accounts (SPEC §8.2; ticket 17), read from the provider
//! extras of `[integrations.google.accounts.<id>]` and `[integrations.ics.accounts.<id>]`.
//!
//! ```toml
//! [integrations.google]
//! tui_sync_minutes = 2          # pull cadence overrides (defaults 2 / 10 min, reconcile 24 h)
//!
//! [integrations.google.accounts.work]
//! default_workspace = "acme"    # the bound workspace (children inherit it)
//! client_json = "~/Downloads/client_secret_example.json"   # BYO Desktop OAuth client
//! target_calendar = "muster"    # muster (default) | primary | <calendar id>
//! transparency = "opaque"       # opaque (busy, default) | transparent
//! visibility = "default"        # default | private
//! done_prefix = true            # prefix completed blocks with "✓ "
//!
//! [integrations.google.accounts.work.workspace_calendars]
//! client-a = "primary"          # per-workspace target override
//!
//! [integrations.google.accounts.work.calendars."team@group.calendar.google.com"]
//! enabled = true                # opt-in (only primary and Muster are on by default)
//! visible = true
//! blocks_planner = false
//!
//! [integrations.ics.accounts.holidays]
//! url = "https://example.com/holidays.ics"
//! poll_minutes = 60
//! visible = true
//! blocks_planner = false
//! ```

use std::collections::BTreeMap;

use crate::config::ConfigError;
use crate::sync_config::AccountConfig;

/// Default pull cadences per provider: `(daemon minutes, TUI minutes, full reconcile hours)`.
#[must_use]
pub fn provider_cadence_defaults(provider: &str) -> Option<(u64, u64, u64)> {
    match provider {
        "google" => Some((10, 2, 24)),
        "ics" => Some((60, 60, 24)),
        _ => None,
    }
}

/// Per-calendar flags (`calendars."<id>"`); unset fields use the defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CalendarFlags {
    pub enabled: Option<bool>,
    pub visible: Option<bool>,
    pub blocks_planner: Option<bool>,
}

/// Settings of one Google account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleAccountSettings {
    pub client_json: Option<String>,
    /// `muster`, `primary` or a calendar id.
    pub target_calendar: String,
    /// Workspace slug -> target calendar override.
    pub workspace_calendars: BTreeMap<String, String>,
    pub transparency: String,
    pub visibility: String,
    pub done_prefix: bool,
    pub include_description: bool,
    pub calendars: BTreeMap<String, CalendarFlags>,
    /// Development-only endpoint overrides (honoured with the `dev-fixtures` feature only).
    pub auth_url: Option<String>,
    pub token_url: Option<String>,
}

impl Default for GoogleAccountSettings {
    fn default() -> Self {
        Self {
            client_json: None,
            target_calendar: "muster".to_owned(),
            workspace_calendars: BTreeMap::new(),
            transparency: "opaque".to_owned(),
            visibility: "default".to_owned(),
            done_prefix: true,
            include_description: false,
            calendars: BTreeMap::new(),
            auth_url: None,
            token_url: None,
        }
    }
}

/// Settings of one ICS subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsSettings {
    pub url: String,
    pub poll_minutes: Option<u64>,
    pub visible: bool,
    pub blocks_planner: bool,
}

fn err(path: &str, field: String, message: impl Into<String>) -> ConfigError {
    ConfigError::Validation {
        path: path.to_owned(),
        field,
        message: message.into(),
    }
}

fn str_of(v: &toml::Value, path: &str, field: &str) -> Result<String, ConfigError> {
    v.as_str()
        .map(str::to_owned)
        .ok_or_else(|| err(path, field.to_owned(), "must be a string"))
}

fn bool_of(v: &toml::Value, path: &str, field: &str) -> Result<bool, ConfigError> {
    v.as_bool()
        .ok_or_else(|| err(path, field.to_owned(), "must be true or false"))
}

impl GoogleAccountSettings {
    /// Parse and validate the extras of `[integrations.google.accounts.<id>]`.
    pub fn from_account(acct: &AccountConfig, id: &str, path: &str) -> Result<Self, ConfigError> {
        let base = format!("integrations.google.accounts.{id}");
        let mut s = Self::default();
        for (key, v) in &acct.extra {
            let field = format!("{base}.{key}");
            match key.as_str() {
                "client_json" => s.client_json = Some(str_of(v, path, &field)?),
                "target_calendar" => {
                    let t = str_of(v, path, &field)?;
                    if t.trim().is_empty() {
                        return Err(err(path, field, "must not be empty"));
                    }
                    s.target_calendar = t;
                }
                "transparency" => {
                    let t = str_of(v, path, &field)?;
                    if !matches!(t.as_str(), "opaque" | "transparent") {
                        return Err(err(path, field, "use \"opaque\" or \"transparent\""));
                    }
                    s.transparency = t;
                }
                "visibility" => {
                    let t = str_of(v, path, &field)?;
                    if !matches!(t.as_str(), "default" | "private") {
                        return Err(err(path, field, "use \"default\" or \"private\""));
                    }
                    s.visibility = t;
                }
                "done_prefix" => s.done_prefix = bool_of(v, path, &field)?,
                "include_description" => s.include_description = bool_of(v, path, &field)?,
                "auth_url" => s.auth_url = Some(str_of(v, path, &field)?),
                "token_url" => s.token_url = Some(str_of(v, path, &field)?),
                "workspace_calendars" => {
                    let t = v
                        .as_table()
                        .ok_or_else(|| err(path, field.clone(), "must be a table"))?;
                    for (ws, cal) in t {
                        let f = format!("{field}.{ws}");
                        s.workspace_calendars
                            .insert(ws.clone(), str_of(cal, path, &f)?);
                    }
                }
                "calendars" => {
                    let t = v
                        .as_table()
                        .ok_or_else(|| err(path, field.clone(), "must be a table"))?;
                    for (cal, flags) in t {
                        let f = format!("{field}.\"{cal}\"");
                        let ft = flags
                            .as_table()
                            .ok_or_else(|| err(path, f.clone(), "must be a table"))?;
                        let mut cf = CalendarFlags::default();
                        for (k, fv) in ft {
                            let kf = format!("{f}.{k}");
                            let b = bool_of(fv, path, &kf)?;
                            match k.as_str() {
                                "enabled" => cf.enabled = Some(b),
                                "visible" => cf.visible = Some(b),
                                "blocks_planner" => cf.blocks_planner = Some(b),
                                _ => {
                                    return Err(err(
                                        path,
                                        kf,
                                        "unknown key (use enabled, visible, blocks_planner)",
                                    ));
                                }
                            }
                        }
                        s.calendars.insert(cal.clone(), cf);
                    }
                }
                other => {
                    return Err(err(
                        path,
                        field,
                        format!("unknown Google Calendar setting `{other}`"),
                    ));
                }
            }
        }
        Ok(s)
    }

    /// Flags configured for a remote calendar id (also matched by `primary` / `muster`).
    #[must_use]
    pub fn flags_for(&self, calendar_id: &str, aliases: &[&str]) -> CalendarFlags {
        if let Some(f) = self.calendars.get(calendar_id) {
            return *f;
        }
        aliases
            .iter()
            .find_map(|a| self.calendars.get(*a).copied())
            .unwrap_or_default()
    }
}

impl IcsSettings {
    /// Parse and validate the extras of `[integrations.ics.accounts.<id>]`.
    pub fn from_account(acct: &AccountConfig, id: &str, path: &str) -> Result<Self, ConfigError> {
        let base = format!("integrations.ics.accounts.{id}");
        let mut url = None;
        let mut s = Self {
            url: String::new(),
            poll_minutes: None,
            visible: true,
            blocks_planner: true,
        };
        for (key, v) in &acct.extra {
            let field = format!("{base}.{key}");
            match key.as_str() {
                "url" => url = Some(str_of(v, path, &field)?),
                "poll_minutes" => {
                    let n = v
                        .as_integer()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| err(path, field.clone(), "must be a positive integer"))?;
                    s.poll_minutes = Some(u64::try_from(n).unwrap_or(60));
                }
                "visible" => s.visible = bool_of(v, path, &field)?,
                "blocks_planner" => s.blocks_planner = bool_of(v, path, &field)?,
                other => {
                    return Err(err(
                        path,
                        field,
                        format!("unknown ICS subscription setting `{other}`"),
                    ));
                }
            }
        }
        let url = url.or_else(|| acct.base_url.clone()).ok_or_else(|| {
            err(
                path,
                format!("{base}.url"),
                "an ICS subscription needs `url`",
            )
        })?;
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("webcal://"))
        {
            return Err(err(
                path,
                format!("{base}.url"),
                "use an http(s):// or webcal:// URL",
            ));
        }
        s.url = url;
        Ok(s)
    }
}

/// Validate calendar providers' accounts (called from `validate_integrations`).
pub fn validate_calendar_account(
    provider: &str,
    id: &str,
    acct: &AccountConfig,
    path: &str,
) -> Result<(), ConfigError> {
    match provider {
        "google" => GoogleAccountSettings::from_account(acct, id, path).map(|_| ()),
        "ics" => IcsSettings::from_account(acct, id, path).map(|_| ()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;

    use super::*;

    #[test]
    fn google_settings_parse_with_defaults_and_overrides() {
        let cfg = Config::parse_toml(
            r#"
[integrations.google]
tui_sync_minutes = 3

[integrations.google.accounts.work]
default_workspace = "acme"
visibility = "private"

[integrations.google.accounts.work.workspace_calendars]
client-a = "primary"

[integrations.google.accounts.work.calendars."team@example.com"]
enabled = true
blocks_planner = false
"#,
            "config.toml",
        )
        .unwrap();
        let g = &cfg.integrations["google"];
        assert_eq!(g.tui_sync_minutes, Some(3));
        let s = GoogleAccountSettings::from_account(&g.accounts["work"], "work", "c").unwrap();
        assert_eq!(s.target_calendar, "muster");
        assert_eq!(s.transparency, "opaque");
        assert_eq!(s.visibility, "private");
        assert!(s.done_prefix);
        assert_eq!(s.workspace_calendars["client-a"], "primary");
        let f = s.flags_for("team@example.com", &[]);
        assert_eq!(f.enabled, Some(true));
        assert_eq!(f.blocks_planner, Some(false));
        assert_eq!(f.visible, None);
    }

    #[test]
    fn invalid_calendar_settings_are_rejected() {
        for bad in [
            "transparency = \"busy\"",
            "visibility = \"public\"",
            "done_prefix = \"yes\"",
            "colour = \"red\"",
            "target_calendar = \"\"",
        ] {
            let toml = format!("[integrations.google.accounts.work]\n{bad}\n");
            assert!(Config::parse_toml(&toml, "c").is_err(), "{bad}");
        }
        assert!(
            Config::parse_toml(
                "[integrations.google.accounts.w.calendars.\"x\"]\nhidden = true\n",
                "c"
            )
            .is_err()
        );
        assert!(
            Config::parse_toml("[integrations.ics.accounts.h]\npoll_minutes = 5\n", "c").is_err()
        );
        assert!(
            Config::parse_toml(
                "[integrations.ics.accounts.h]\nurl = \"ftp://x/y.ics\"\n",
                "c"
            )
            .is_err()
        );
        assert!(
            Config::parse_toml(
                "[integrations.ics.accounts.h]\nurl = \"https://example.com/h.ics\"\npoll_minutes = 0\n",
                "c"
            )
            .is_err()
        );
        assert!(Config::parse_toml("[integrations.google]\nsync_minutes = 0\n", "c").is_err());
        let ok = Config::parse_toml(
            "[integrations.ics.accounts.h]\nurl = \"https://example.com/h.ics\"\npoll_minutes = 30\nblocks_planner = false\n",
            "c",
        )
        .unwrap();
        let s = IcsSettings::from_account(&ok.integrations["ics"].accounts["h"], "h", "c").unwrap();
        assert_eq!(s.poll_minutes, Some(30));
        assert!(s.visible && !s.blocks_planner);
    }

    #[test]
    fn cadence_defaults() {
        assert_eq!(provider_cadence_defaults("google"), Some((10, 2, 24)));
        assert_eq!(provider_cadence_defaults("ics"), Some((60, 60, 24)));
        assert_eq!(provider_cadence_defaults("github"), None);
    }
}
