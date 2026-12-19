//! `muster auth atlassian [account]` (alias `muster auth jira`) and `muster worklog <id>`
//! (SPEC §9.3, §14; ticket 20).
//!
//! Sign-in per auth mode:
//!
//! - `scoped_api_token` (default) / `classic_api_token`: the API token is read from stdin
//!   (hidden on a terminal; pipe it in for scripts), verified against Jira (`tenant_info`
//!   discovery for scoped tokens, then `/rest/api/3/myself`) and only then stored under
//!   `atlassian_<account>_token`.
//! - `oauth_3lo`: bring your own Developer Console app. `--client-id` plus the client secret on
//!   stdin are stored under `atlassian_<account>_oauth`; the browser flow then listens on the
//!   app's fixed loopback callback and the rotating refresh token is stored under
//!   `atlassian_<account>_token`. Sites come from `accessible-resources`.
//!
//! Secrets are never echoed, printed, or written to config.toml or SQLite.

use std::io::{BufRead as _, IsTerminal as _};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use muster_core::atlassian_config::{AtlassianSettings, AuthMode, PROVIDER};
use muster_core::{AccountConfig, AuditActor, MusterConfig, MusterPaths, SecretString};
use muster_store::{AuthState, Store, SyncRepo, WorklogsRepo};
use muster_sync::ProviderError;
use muster_sync::atlassian::JiraProvider;
use muster_sync::atlassian::client::Site;
use muster_sync::atlassian::oauth::{self, OAuthClient};
use muster_sync::google::oauth::{AuthError, default_opener};
use muster_sync::secrets::{SecretStore, token_key};
use serde_json::json;

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;
use crate::tasks::resolve_task;

/// `jira` / `jira/<account>` are aliases of the `atlassian` provider in `muster sync`.
#[must_use]
pub fn provider_alias(filter: &str) -> String {
    match filter.split_once('/') {
        Some(("jira", account)) => format!("{PROVIDER}/{account}"),
        None if filter == "jira" => PROVIDER.to_owned(),
        _ => filter.to_owned(),
    }
}

/// How long the loopback listener waits for the browser redirect.
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);

/// Command-line overrides of the account's config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthOptions {
    pub mode: Option<String>,
    pub site: Option<String>,
    pub email: Option<String>,
    pub client_id: Option<String>,
}

/// Read one line from stdin; on a terminal the prompt goes to stderr with echo turned off.
fn read_secret(prompt: &str) -> Result<SecretString, CliError> {
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    let stty = |arg: &str| {
        let _ = std::process::Command::new("stty")
            .arg(arg)
            .stdin(std::process::Stdio::inherit())
            .status();
    };
    if tty {
        eprint!("{prompt}");
        stty("-echo");
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if tty {
        stty("echo");
        eprintln!();
    }
    read.map_err(|e| CliError::user(format!("cannot read from stdin: {e}")))?;
    let value = line.trim().to_owned();
    if value.is_empty() {
        return Err(CliError::user("nothing was entered on stdin")
            .with_hint("pipe the secret in, e.g. `pbpaste | muster auth atlassian work`"));
    }
    Ok(SecretString::new(value))
}

/// Account id: the argument, the only configured Atlassian account, or `default`.
fn account_id(config: &MusterConfig, account: Option<String>) -> Result<String, CliError> {
    let id = match account {
        Some(a) => a,
        None => {
            let ids: Vec<&String> = config
                .config
                .integrations
                .get(PROVIDER)
                .map(|g| g.accounts.keys().collect())
                .unwrap_or_default();
            match ids.as_slice() {
                [one] => (*one).clone(),
                [] => "default".to_owned(),
                many => {
                    return Err(CliError::user("several Atlassian accounts are configured")
                        .with_hint(format!(
                            "name one: {}",
                            many.iter()
                                .map(|s| format!("`muster auth atlassian {s}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )));
                }
            }
        }
    };
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(CliError::user(format!(
            "invalid account id `{id}` (use lowercase letters, digits, `_` or `-`)"
        )));
    }
    Ok(id)
}

fn verify_error(e: &ProviderError, id: &str) -> CliError {
    match e {
        ProviderError::Http {
            status: 401 | 403,
            message,
            ..
        } => CliError::user(format!("Atlassian rejected the credential: {message}")).with_hint(
            format!(
                "check the email and token (scoped tokens need read:jira-work, write:jira-work and read:jira-user), then run `muster auth atlassian {id}` again"
            ),
        ),
        ProviderError::Network(_) | ProviderError::Http { .. } => {
            CliError::sync(format!("could not verify the credential: {e}"))
        }
        other => CliError::user(format!("could not verify the credential: {other}")),
    }
}

fn store_secret(
    secrets: &Arc<dyn SecretStore>,
    key: &str,
    value: &SecretString,
) -> Result<(), CliError> {
    secrets
        .set(key, value)
        .map_err(|e| CliError::internal(format!("cannot store `{key}`: {e}")))
}

/// Run the sign-in.
#[allow(clippy::too_many_lines)]
pub fn auth(
    paths: &MusterPaths,
    account: Option<String>,
    opts: &AuthOptions,
    secrets: &Arc<dyn SecretStore>,
) -> Result<Output, CliError> {
    let config = bootstrap::load_config(paths)?;
    let id = account_id(&config, account)?;
    let configured = config
        .config
        .integrations
        .get(PROVIDER)
        .and_then(|g| g.accounts.get(&id))
        .cloned();
    let mut cfg = configured.clone().unwrap_or_else(AccountConfig::default);
    for (key, value) in [
        ("auth_mode", &opts.mode),
        ("site", &opts.site),
        ("email", &opts.email),
    ] {
        if let Some(v) = value {
            cfg.extra
                .insert(key.to_owned(), toml::Value::String(v.clone()));
        }
    }
    let settings = AtlassianSettings::from_account(&cfg, &id, "config.toml").map_err(|e| {
        CliError::user(e.to_string())
            .with_hint("pass --site <name> (and --email for API tokens), or configure [integrations.atlassian.accounts.<id>]")
    })?;
    let lock = paths.state_dir.join(format!("{PROVIDER}-{id}.lock"));
    let key = token_key(PROVIDER, &id);
    let mode = settings.auth_mode;

    let sites: Vec<Site> = if mode.is_basic() {
        let email = settings.email.clone().ok_or_else(|| {
            CliError::user(format!("`{}` needs the account email", mode.as_str()))
                .with_hint("pass --email you@example.com or set `email` in the account table")
        })?;
        let token = read_secret(&format!("Atlassian API token for {email}: "))?;
        let provider = JiraProvider::new(&id, &cfg, Some(token.clone()), Arc::clone(secrets), lock)
            .map_err(CliError::user)?;
        let sites = provider
            .verify_blocking()
            .map_err(|e| verify_error(&e, &id))?;
        store_secret(secrets, &key, &token)?;
        register(paths, &provider, &sites)?;
        sites
    } else {
        let ckey = oauth::client_key(&id);
        let client = match &opts.client_id {
            Some(client_id) => OAuthClient {
                client_id: client_id.clone(),
                client_secret: read_secret("OAuth client secret: ")?
                    .expose()
                    .to_owned(),
            },
            None => secrets
                .get(&ckey)
                .ok()
                .flatten()
                .and_then(|s| OAuthClient::from_secret(&s).ok())
                .ok_or_else(|| {
                    CliError::user("no OAuth app stored for this Atlassian account").with_hint(
                        "pass --client-id <id> from your Developer Console app (the client secret is read from stdin); see docs/integrations.md",
                    )
                })?,
        };
        let unauth = JiraProvider::new(&id, &cfg, None, Arc::clone(secrets), lock.clone())
            .map_err(CliError::user)?;
        let opener = default_opener();
        eprintln!(
            "Opening your browser to authorize Muster for Atlassian ({id}); callback {}",
            settings.callback_url
        );
        let done = oauth::authorize_blocking(
            &unauth.auth_endpoints(),
            &client,
            &settings.callback_url,
            opener.as_ref(),
            AUTH_TIMEOUT,
        )
        .map_err(|e| match e {
            AuthError::Network(_) | AuthError::Timeout => CliError::sync(e.to_string()),
            other => CliError::user(other.to_string()),
        })?;
        store_secret(secrets, &ckey, &client.to_secret())?;
        let token = done.token.to_secret();
        store_secret(secrets, &key, &token)?;
        let provider = JiraProvider::new(&id, &cfg, Some(token), Arc::clone(secrets), lock)
            .map_err(CliError::user)?;
        let sites = provider
            .verify_blocking()
            .map_err(|e| verify_error(&e, &id))?;
        register(paths, &provider, &sites)?;
        sites
    };

    let site_list: Vec<String> = sites
        .iter()
        .map(|s| format!("{} ({})", s.url, s.cloud_id))
        .collect();
    let mut lines = vec![
        format!(
            "Signed in to Atlassian as account `{id}` ({}); credential stored in the {} store (key `{key}`{}).",
            mode.as_str(),
            secrets.kind(),
            if mode == AuthMode::Oauth3lo {
                format!(", app under `{}`", oauth::client_key(&id))
            } else {
                String::new()
            }
        ),
        format!("Jira sites: {}", site_list.join(", ")),
    ];
    if configured.is_some() {
        lines.push(format!(
            "Run `muster sync {PROVIDER}/{id}` to pull your issues."
        ));
    } else {
        let mut snippet = format!(
            "Add the account to config.toml to start syncing:\n\n[integrations.{PROVIDER}.accounts.{id}]\nauth_mode = \"{}\"",
            mode.as_str()
        );
        if let Some(site) = &settings.site {
            snippet.push_str(&format!("\nsite = \"{site}\""));
        }
        if let Some(email) = &settings.email {
            snippet.push_str(&format!("\nemail = \"{email}\""));
        }
        lines.push(snippet);
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "provider": PROVIDER,
            "account_id": id,
            "auth_mode": mode.as_str(),
            "key": key,
            "store": secrets.kind(),
            "stored": true,
            "configured": configured.is_some(),
            "sites": sites.iter().map(|s| json!({
                "name": s.name,
                "url": s.url,
                "cloud_id": s.cloud_id,
            })).collect::<Vec<_>>(),
        }),
    ))
}

fn register(paths: &MusterPaths, provider: &JiraProvider, sites: &[Site]) -> Result<(), CliError> {
    let (store, _) = bootstrap::bootstrap(paths)?;
    let now = Timestamp::now();
    provider.register(&store, sites, now)?;
    if SyncRepo::get_account(store.connection(), PROVIDER, provider_id(provider))?.is_some() {
        SyncRepo::set_auth_state(
            store.connection(),
            PROVIDER,
            provider_id(provider),
            AuthState::Ok,
            None,
            now,
        )?;
    }
    Ok(())
}

fn provider_id(p: &JiraProvider) -> &str {
    muster_sync::Provider::account_id(p)
}

/// `muster worklog <id>`: queue a worklog for every finished time entry (>= 1 minute) of a
/// Jira-linked task that has none yet. They are sent by the next sync.
pub fn worklog(store: &mut Store, raw: &str) -> Result<Output, CliError> {
    let task = resolve_task(store, raw)?;
    let n = task.display_id.get();
    let Some((provider, account, push)) = WorklogsRepo::task_account(store.connection(), task.id)?
    else {
        return Err(CliError::user(format!(
            "#{n} is not linked to a synced Jira issue"
        )));
    };
    if provider != PROVIDER {
        return Err(CliError::user(format!(
            "#{n} mirrors a {provider} item; worklogs are only pushed to Jira"
        )));
    }
    if !push {
        return Err(
            CliError::user(format!("worklog push is off for {PROVIDER}/{account}")).with_hint(
                format!("set push_worklogs = true in [integrations.{PROVIDER}.accounts.{account}]"),
            ),
        );
    }
    let (queued, _) = store.batch(AuditActor::User, Timestamp::now(), |b| {
        WorklogsRepo::enqueue_task(b, task.id)
    })?;
    let human = if queued == 0 {
        format!("No new worklogs for #{n} (entries under a minute or already pushed)")
    } else {
        format!("Queued {queued} worklog(s) for #{n}; `muster sync` (or the daemon) sends them")
    };
    Ok(Output::new(
        human,
        json!({"task": n, "provider": PROVIDER, "account_id": account, "queued": queued}),
    ))
}
