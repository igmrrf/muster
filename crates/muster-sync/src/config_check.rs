//! Integration config checks that parse fine but do not do what the user expects (ticket 28
//! P-71, P-76, P-84). `muster doctor` and `muster sync` print them as warnings; nothing here
//! touches the network or the secret store.

use std::collections::{BTreeMap, BTreeSet};

use muster_core::calendar_config::GoogleAccountSettings;
use muster_core::{AccountConfig, Config};
use muster_store::DEFAULT_WORKSPACE_SLUG;

/// One warning about an integration account in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    /// `provider/account`.
    pub account: String,
    pub message: String,
}

/// Warnings for every enabled account in `config`. `workspaces` holds the workspace slugs in
/// the database; `None` (no database yet) skips the missing-workspace check.
#[must_use]
pub fn integration_warnings(
    config: &Config,
    workspaces: Option<&BTreeSet<String>>,
) -> Vec<ConfigWarning> {
    warnings_with(config, workspaces, DEV_OVERRIDES_HONOURED)
}

/// Whether this build honours the Google endpoint overrides (`dev-fixtures` builds only).
pub const DEV_OVERRIDES_HONOURED: bool = cfg!(any(test, feature = "dev-fixtures"));

/// [`integration_warnings`] with the build's override support made explicit (tests).
fn warnings_with(
    config: &Config,
    workspaces: Option<&BTreeSet<String>>,
    dev_overrides: bool,
) -> Vec<ConfigWarning> {
    let mut out = Vec::new();
    // Workspace slug -> Google accounts that bind it (P-76).
    let mut binders: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (provider, integration) in &config.integrations {
        for (id, acct) in integration.accounts.iter().filter(|(_, a)| a.enabled) {
            let account = format!("{provider}/{id}");
            let mut warn = |message: String| {
                out.push(ConfigWarning {
                    account: account.clone(),
                    message,
                });
            };
            if provider == crate::google::PROVIDER {
                if !dev_overrides {
                    for key in ignored_google_overrides(acct) {
                        warn(format!(
                            "`{key}` is a development override and this build ignores it; \
                             the account uses Google's own endpoints (remove the key)"
                        ));
                    }
                }
                for slug in google_bound_workspaces(acct, id) {
                    binders.entry(slug).or_default().push(account.clone());
                }
            }
            if let Some(known) = workspaces {
                for (field, slug) in workspace_refs(provider, id, acct) {
                    // Slugs match case-insensitively, as the store looks them up.
                    if !known.iter().any(|k| k.eq_ignore_ascii_case(&slug)) {
                        warn(format!(
                            "{field} names workspace `{slug}`, which does not exist; its items \
                             go to `@{DEFAULT_WORKSPACE_SLUG}` (create the workspace in \
                             Settings or with `muster init`)"
                        ));
                    }
                }
            }
        }
    }
    for (slug, accounts) in binders.into_iter().filter(|(_, a)| a.len() > 1) {
        for account in &accounts {
            let others: Vec<&str> = accounts
                .iter()
                .filter(|a| *a != account)
                .map(String::as_str)
                .collect();
            out.push(ConfigWarning {
                account: account.clone(),
                message: format!(
                    "also binds workspace `{slug}` ({}): only the account that synced first \
                     receives its time blocks and new events; give each account its own \
                     `default_workspace`",
                    others.join(", ")
                ),
            });
        }
    }
    out
}

/// Endpoint keys a Google account sets that only `dev-fixtures` builds honour (P-71).
fn ignored_google_overrides(acct: &AccountConfig) -> Vec<&'static str> {
    let mut keys = Vec::new();
    if acct.base_url.is_some() {
        keys.push("base_url");
    }
    for key in ["auth_url", "token_url"] {
        if acct.extra.contains_key(key) {
            keys.push(key);
        }
    }
    keys
}

/// Workspaces a Google account binds to a calendar: its `default_workspace` (else `personal`)
/// and every `workspace_calendars` key.
fn google_bound_workspaces(acct: &AccountConfig, id: &str) -> Vec<String> {
    let mut out = vec![
        acct.default_workspace
            .clone()
            .unwrap_or_else(|| DEFAULT_WORKSPACE_SLUG.to_owned()),
    ];
    if let Ok(settings) = GoogleAccountSettings::from_account(acct, id, "config.toml") {
        out.extend(settings.workspace_calendars.into_keys());
    }
    out.sort();
    out.dedup();
    out
}

/// `(field, slug)` for every workspace an account routes items to (P-84).
fn workspace_refs(provider: &str, id: &str, acct: &AccountConfig) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(slug) = &acct.default_workspace {
        out.push(("`default_workspace`".to_owned(), slug.clone()));
    }
    for (i, rule) in acct.rules.iter().enumerate() {
        if let Some(slug) = &rule.workspace {
            out.push((format!("rule {} (`{}`)", i + 1, rule.pattern), slug.clone()));
        }
    }
    if provider == crate::google::PROVIDER
        && let Ok(settings) = GoogleAccountSettings::from_account(acct, id, "config.toml")
    {
        for slug in settings.workspace_calendars.into_keys() {
            out.push(("`workspace_calendars`".to_owned(), slug));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use muster_core::{AccountConfig, Config, ProviderIntegration, RouteRuleConfig};

    use super::warnings_with;

    fn config(accounts: &[(&str, &str, AccountConfig)]) -> Config {
        let mut cfg = Config::default();
        for (provider, id, acct) in accounts {
            cfg.integrations
                .entry((*provider).to_owned())
                .or_insert_with(ProviderIntegration::default)
                .accounts
                .insert((*id).to_owned(), acct.clone());
        }
        cfg
    }

    fn google(workspace: Option<&str>) -> AccountConfig {
        AccountConfig {
            default_workspace: workspace.map(str::to_owned),
            ..AccountConfig::default()
        }
    }

    /// P-71: a release build names the Google endpoint overrides it ignores; a dev-fixtures
    /// build (which honours them) says nothing.
    #[test]
    fn p71_release_build_warns_about_ignored_google_overrides() {
        let mut acct = google(Some("acme"));
        acct.base_url = Some("http://127.0.0.1:9/api".to_owned());
        acct.extra
            .insert("token_url".into(), toml::Value::String("http://x/t".into()));
        let cfg = config(&[("google", "work", acct)]);
        let w = warnings_with(&cfg, None, false);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w.iter().all(|w| w.account == "google/work"));
        assert!(w[0].message.contains("`base_url`") && w[0].message.contains("ignores"));
        assert!(w[1].message.contains("`token_url`"));
        assert!(warnings_with(&cfg, None, true).is_empty());
    }

    /// P-76: two Google accounts binding one workspace are both named, whatever their order.
    #[test]
    fn p76_two_google_accounts_claiming_one_workspace_warn() {
        let cfg = config(&[
            ("google", "alpha", google(Some("acme"))),
            ("google", "beta", google(Some("acme"))),
            ("google", "gamma", google(Some("home"))),
        ]);
        let w = warnings_with(&cfg, None, true);
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(w[0].account, "google/alpha");
        assert!(w[0].message.contains("`acme`") && w[0].message.contains("google/beta"));
        assert_eq!(w[1].account, "google/beta");
        assert!(w[1].message.contains("google/alpha"));
        // Two accounts without `default_workspace` both bind `personal`.
        let cfg = config(&[("google", "a", google(None)), ("google", "b", google(None))]);
        assert_eq!(warnings_with(&cfg, None, true).len(), 2);
    }

    /// P-84: a `default_workspace` or rule naming a workspace missing from the database is
    /// reported (items fall back to `personal`); known workspaces are fine.
    #[test]
    fn p84_routing_to_a_config_only_workspace_warns() {
        let mut acct = AccountConfig {
            default_workspace: Some("acme".to_owned()),
            ..AccountConfig::default()
        };
        acct.rules.push(RouteRuleConfig {
            pattern: "acme/*".to_owned(),
            workspace: Some("acme-eng".to_owned()),
            ..RouteRuleConfig::default()
        });
        acct.rules.push(RouteRuleConfig {
            pattern: "*".to_owned(),
            workspace: Some("personal".to_owned()),
            ..RouteRuleConfig::default()
        });
        let cfg = config(&[("github", "work", acct)]);
        let known: BTreeSet<String> = ["personal".to_owned()].into();
        let w = warnings_with(&cfg, Some(&known), true);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(
            w[0].message
                .contains("`default_workspace` names workspace `acme`")
        );
        assert!(w[1].message.contains("rule 1 (`acme/*`)") && w[1].message.contains("`acme-eng`"));
        assert!(w.iter().all(|w| w.message.contains("`@personal`")));
        let all: BTreeSet<String> = ["personal", "ACME", "acme-eng"].map(str::to_owned).into();
        assert!(warnings_with(&cfg, Some(&all), true).is_empty());
        assert!(
            warnings_with(&cfg, None, true).is_empty(),
            "no database: no check"
        );
    }
}
