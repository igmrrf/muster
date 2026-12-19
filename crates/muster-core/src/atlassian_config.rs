//! Typed settings of Atlassian / Jira Cloud accounts (SPEC §9.3; ticket 20), read from the
//! provider extras of `[integrations.atlassian.accounts.<id>]`.
//!
//! ```toml
//! [integrations.atlassian.accounts.work]
//! auth_mode = "scoped_api_token"   # default | "oauth_3lo" | "classic_api_token"
//! site = "acme"                    # acme.atlassian.net (basic auth modes need it)
//! email = "me@example.com"         # API-token modes: the Atlassian account email
//! # cloud_id = "..."               # skip `_edge/tenant_info` discovery
//! jql = "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC"
//! widget_jql = "assignee = currentUser() AND statusCategory != Done ORDER BY priority DESC"
//! push_status = true
//! push_worklogs = true
//!
//! [integrations.atlassian.accounts.work.status_map]   # remote status name -> local status
//! "In Review" = "waiting"          # any project
//! "ENG:Blocked" = "waiting"        # project ENG only
//! "acme/OPS:Parked" = "someday"    # site acme, project OPS
//!
//! [integrations.atlassian.accounts.cloud]
//! auth_mode = "oauth_3lo"          # BYO Developer Console app (client in the Keychain)
//! callback_url = "http://127.0.0.1:8742/callback"
//! sites = ["acme", "beta"]         # optional filter of the discovered sites
//! ```

use std::collections::BTreeMap;

use crate::config::ConfigError;
use crate::status::TaskStatus;
use crate::sync_config::AccountConfig;

/// Provider id of Atlassian accounts (`[integrations.atlassian.accounts.<id>]`).
pub const PROVIDER: &str = "atlassian";

/// Default bounded JQL (SPEC §9.3).
pub const DEFAULT_JQL: &str =
    "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC";

/// Default fixed loopback callback of an OAuth 3LO app.
pub const DEFAULT_CALLBACK_URL: &str = "http://127.0.0.1:8742/callback";

/// Per-account authentication mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AuthMode {
    /// HTTP Basic (`email:token`) through `api.atlassian.com/ex/jira/{cloudId}` (default).
    #[default]
    ScopedApiToken,
    /// OAuth 2.0 (3LO) with a bring-your-own Developer Console app and rotating refresh tokens.
    Oauth3lo,
    /// HTTP Basic (`email:token`) directly against `https://<site>.atlassian.net`.
    ClassicApiToken,
}

impl AuthMode {
    /// Config / storage spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScopedApiToken => "scoped_api_token",
            Self::Oauth3lo => "oauth_3lo",
            Self::ClassicApiToken => "classic_api_token",
        }
    }

    /// Parse a config spelling (`-` and `_` both accepted).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "scoped_api_token" | "scoped" => Some(Self::ScopedApiToken),
            "oauth_3lo" | "oauth" | "3lo" => Some(Self::Oauth3lo),
            "classic_api_token" | "classic" => Some(Self::ClassicApiToken),
            _ => None,
        }
    }

    /// Whether the mode authenticates with `email:token` HTTP Basic auth.
    #[must_use]
    pub const fn is_basic(self) -> bool {
        !matches!(self, Self::Oauth3lo)
    }
}

/// Settings of one Atlassian account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlassianSettings {
    pub auth_mode: AuthMode,
    /// Site host (`acme.atlassian.net`); required by the API-token modes.
    pub site: Option<String>,
    /// OAuth 3LO: only sync these discovered site hosts (empty = every Jira site).
    pub sites: Vec<String>,
    /// Atlassian account email (API-token modes).
    pub email: Option<String>,
    /// Explicit cloud id (skips `_edge/tenant_info` discovery).
    pub cloud_id: Option<String>,
    /// Bounded JQL of the pull (default [`DEFAULT_JQL`]).
    pub jql: String,
    /// JQL of the Home `jira` widget (default: [`Self::jql`]).
    pub widget_jql: Option<String>,
    /// Remote status name overrides (`"Status"`, `"PROJ:Status"`, `"site/PROJ:Status"`).
    pub status_map: BTreeMap<String, TaskStatus>,
    /// OAuth 3LO loopback callback URL registered in the Developer Console.
    pub callback_url: String,
    /// Fetch sprint progress for the widget (default `true`).
    pub sprint: bool,
    /// Development-only endpoint overrides (honoured with the `dev-fixtures` feature only).
    pub site_base_url: Option<String>,
    pub auth_url: Option<String>,
    pub token_url: Option<String>,
}

impl Default for AtlassianSettings {
    fn default() -> Self {
        Self {
            auth_mode: AuthMode::default(),
            site: None,
            sites: Vec::new(),
            email: None,
            cloud_id: None,
            jql: DEFAULT_JQL.to_owned(),
            widget_jql: None,
            status_map: BTreeMap::new(),
            callback_url: DEFAULT_CALLBACK_URL.to_owned(),
            sprint: true,
            site_base_url: None,
            auth_url: None,
            token_url: None,
        }
    }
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
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(path, field.to_owned(), "must be a non-empty string"))
}

/// Normalise a site setting to its host: `acme` → `acme.atlassian.net`,
/// `https://acme.atlassian.net/` → `acme.atlassian.net`; other hosts are kept.
#[must_use]
pub fn normalize_site(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    for scheme in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest.to_owned();
        }
    }
    let host = s.split('/').next().unwrap_or_default().to_owned();
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == ':')
    {
        return None;
    }
    if host.contains('.') || host.contains(':') {
        Some(host)
    } else {
        Some(format!("{host}.atlassian.net"))
    }
}

/// Short site name used in routing scopes (`acme` for `acme.atlassian.net`).
#[must_use]
pub fn site_name(host_or_url: &str) -> String {
    let host = normalize_site(host_or_url).unwrap_or_else(|| host_or_url.to_owned());
    host.strip_suffix(".atlassian.net")
        .map_or_else(|| host.clone(), str::to_owned)
}

fn loopback_callback(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or_default();
    let (host, port) = host_port.rsplit_once(':').unwrap_or((host_port, ""));
    matches!(host, "127.0.0.1" | "localhost") && port.parse::<u16>().is_ok_and(|p| p > 0)
}

impl AtlassianSettings {
    /// Parse and validate the extras of `[integrations.atlassian.accounts.<id>]`.
    #[allow(clippy::too_many_lines)]
    pub fn from_account(acct: &AccountConfig, id: &str, path: &str) -> Result<Self, ConfigError> {
        let base = format!("integrations.{PROVIDER}.accounts.{id}");
        let mut s = Self::default();
        for (key, v) in &acct.extra {
            let field = format!("{base}.{key}");
            match key.as_str() {
                "auth_mode" => {
                    let raw = str_of(v, path, &field)?;
                    s.auth_mode = AuthMode::parse(&raw).ok_or_else(|| {
                        err(
                            path,
                            field.clone(),
                            "use \"scoped_api_token\", \"oauth_3lo\" or \"classic_api_token\"",
                        )
                    })?;
                }
                "site" | "site_url" => {
                    let raw = str_of(v, path, &field)?;
                    s.site = Some(normalize_site(&raw).ok_or_else(|| {
                        err(path, field.clone(), "use a site name (`acme`) or host")
                    })?);
                }
                "sites" => {
                    let arr = v
                        .as_array()
                        .ok_or_else(|| err(path, field.clone(), "must be a list of sites"))?;
                    for (i, item) in arr.iter().enumerate() {
                        let f = format!("{field}[{i}]");
                        let raw = str_of(item, path, &f)?;
                        s.sites.push(
                            normalize_site(&raw)
                                .ok_or_else(|| err(path, f, "use a site name (`acme`) or host"))?,
                        );
                    }
                }
                "email" => {
                    let e = str_of(v, path, &field)?;
                    if !e.contains('@') {
                        return Err(err(path, field, "must be an email address"));
                    }
                    s.email = Some(e);
                }
                "cloud_id" => s.cloud_id = Some(str_of(v, path, &field)?),
                "jql" => s.jql = str_of(v, path, &field)?,
                "widget_jql" => s.widget_jql = Some(str_of(v, path, &field)?),
                "callback_url" => {
                    let url = str_of(v, path, &field)?;
                    if !loopback_callback(&url) {
                        return Err(err(
                            path,
                            field,
                            "use a loopback URL with a fixed port, e.g. http://127.0.0.1:8742/callback",
                        ));
                    }
                    s.callback_url = url;
                }
                "sprint" => {
                    s.sprint = v
                        .as_bool()
                        .ok_or_else(|| err(path, field.clone(), "must be true or false"))?;
                }
                "status_map" => {
                    let t = v
                        .as_table()
                        .ok_or_else(|| err(path, field.clone(), "must be a table"))?;
                    for (name, status) in t {
                        let f = format!("{field}.\"{name}\"");
                        let raw = str_of(status, path, &f)?;
                        let parsed: TaskStatus = raw.parse().map_err(|_| {
                            err(
                                path,
                                f.clone(),
                                "use a Muster status (todo, next, in_progress, waiting, someday, done, cancelled)",
                            )
                        })?;
                        if parsed == TaskStatus::Inbox {
                            return Err(err(path, f, "remote statuses never map to inbox"));
                        }
                        s.status_map.insert(name.trim().to_owned(), parsed);
                    }
                }
                "site_base_url" => s.site_base_url = Some(str_of(v, path, &field)?),
                "auth_url" => s.auth_url = Some(str_of(v, path, &field)?),
                "token_url" => s.token_url = Some(str_of(v, path, &field)?),
                other => {
                    return Err(err(
                        path,
                        field,
                        format!("unknown Atlassian setting `{other}`"),
                    ));
                }
            }
        }
        if s.auth_mode.is_basic() && s.site.is_none() {
            return Err(err(
                path,
                format!("{base}.site"),
                format!(
                    "`{}` needs `site` (e.g. site = \"acme\" for acme.atlassian.net)",
                    s.auth_mode.as_str()
                ),
            ));
        }
        Ok(s)
    }

    /// Override for a remote status name in `site` / `project`, most specific first.
    #[must_use]
    pub fn status_override(&self, site: &str, project: &str, status: &str) -> Option<TaskStatus> {
        let site = site_name(site);
        let candidates = [
            format!("{site}/{project}:{status}"),
            format!("{project}:{status}"),
            status.to_owned(),
        ];
        candidates.iter().find_map(|c| {
            self.status_map
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(c))
                .map(|(_, v)| *v)
        })
    }

    /// Remote status names configured to map to `target` for `site` / `project`, most
    /// specific first (status push prefers transitions into these).
    #[must_use]
    pub fn statuses_for(&self, site: &str, project: &str, target: TaskStatus) -> Vec<String> {
        let site = site_name(site);
        let mut scoped = Vec::new();
        let mut project_only = Vec::new();
        let mut any = Vec::new();
        for (k, v) in &self.status_map {
            if *v != target {
                continue;
            }
            match k.split_once(':') {
                Some((scope, name)) => match scope.split_once('/') {
                    Some((s, p))
                        if s.eq_ignore_ascii_case(&site) && p.eq_ignore_ascii_case(project) =>
                    {
                        scoped.push(name.to_owned());
                    }
                    None if scope.eq_ignore_ascii_case(project) => {
                        project_only.push(name.to_owned())
                    }
                    _ => {}
                },
                None => any.push(k.clone()),
            }
        }
        scoped.extend(project_only);
        scoped.extend(any);
        scoped
    }
}

/// Validate `[integrations.atlassian.accounts.<id>]` tables (other providers are ignored).
pub fn validate_account(
    provider: &str,
    id: &str,
    acct: &AccountConfig,
    path: &str,
) -> Result<(), ConfigError> {
    if provider == PROVIDER {
        AtlassianSettings::from_account(acct, id, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(toml_src: &str) -> AccountConfig {
        toml::from_str(toml_src).unwrap()
    }

    #[test]
    fn parses_modes_sites_and_overrides() {
        let a = acct(
            r#"
            site = "https://ACME.atlassian.net/"
            email = "me@example.com"
            [status_map]
            "In Review" = "waiting"
            "ENG:Blocked" = "waiting"
            "acme/OPS:Parked" = "someday"
            "#,
        );
        let s = AtlassianSettings::from_account(&a, "work", "c").unwrap();
        assert_eq!(s.auth_mode, AuthMode::ScopedApiToken);
        assert_eq!(s.site.as_deref(), Some("acme.atlassian.net"));
        assert_eq!(s.jql, DEFAULT_JQL);
        assert_eq!(
            s.status_override("acme.atlassian.net", "OPS", "parked"),
            Some(TaskStatus::Someday)
        );
        assert_eq!(s.status_override("beta", "OPS", "Parked"), None);
        assert_eq!(
            s.status_override("acme", "ENG", "Blocked"),
            Some(TaskStatus::Waiting)
        );
        assert_eq!(
            s.status_override("acme", "XYZ", "in review"),
            Some(TaskStatus::Waiting)
        );
        assert_eq!(
            s.statuses_for("acme", "ENG", TaskStatus::Waiting),
            vec!["Blocked".to_owned(), "In Review".to_owned()]
        );
        assert_eq!(site_name("acme.atlassian.net"), "acme");
        assert_eq!(
            normalize_site("jira.example.com").as_deref(),
            Some("jira.example.com")
        );
    }

    #[test]
    fn rejects_bad_settings() {
        for bad in [
            "auth_mode = \"magic\"\nsite = \"acme\"",
            "email = \"me@example.com\"",
            "site = \"acme\"\nemail = \"nope\"",
            "auth_mode = \"oauth_3lo\"\ncallback_url = \"https://example.com/cb\"",
            "auth_mode = \"oauth_3lo\"\n[status_map]\nOpen = \"inbox\"",
            "site = \"acme\"\nfrobnicate = 1",
        ] {
            assert!(
                AtlassianSettings::from_account(&acct(bad), "x", "c").is_err(),
                "{bad}"
            );
        }
        let ok = acct("auth_mode = \"oauth-3lo\"\nsites = [\"acme\"]");
        let s = AtlassianSettings::from_account(&ok, "x", "c").unwrap();
        assert_eq!(s.auth_mode, AuthMode::Oauth3lo);
        assert_eq!(s.callback_url, DEFAULT_CALLBACK_URL);
        assert_eq!(s.sites, vec!["acme.atlassian.net".to_owned()]);
    }
}
