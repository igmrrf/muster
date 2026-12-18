//! `muster auth google [account] [--client-json PATH]` (SPEC §8.2, §14; ticket 17).
//!
//! Bring-your-own Desktop OAuth client (no client id ships with Muster): the client JSON comes
//! from `--client-json`, the account's `client_json` setting, or the credential stored by an
//! earlier sign-in. The browser flow uses PKCE and a loopback redirect on `127.0.0.1:{random}`;
//! the resulting refresh token, with the client id and secret, is stored in the secret store
//! (macOS Keychain) under `google_<account>_token` and never printed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use muster_core::{MusterConfig, MusterPaths};
use muster_store::{AuthState, SyncRepo};
use muster_sync::google::oauth::{self, AuthError, ClientSecrets, GoogleCredential};
use muster_sync::secrets::{SecretStore, token_key};
use serde_json::json;

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;

/// How long the loopback listener waits for the browser redirect.
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map_or_else(|| PathBuf::from(path), |h| PathBuf::from(h).join(rest)),
        None => PathBuf::from(path),
    }
}

fn read_client(path: &Path) -> Result<ClientSecrets, CliError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| CliError::user(format!("cannot read client JSON {}: {e}", path.display())))?;
    oauth::parse_client_json(&raw).map_err(|e| {
        CliError::user(e.to_string()).with_hint(
            "download the JSON of a Desktop app OAuth client (Personal mode); see docs/calendar-sync.md",
        )
    })
}

/// Account id: the argument, the only configured Google account, or `default`.
fn account_id(config: &MusterConfig, account: Option<String>) -> Result<String, CliError> {
    let id = match account {
        Some(a) => a,
        None => {
            let ids: Vec<&String> = config
                .config
                .integrations
                .get("google")
                .map(|g| g.accounts.keys().collect())
                .unwrap_or_default();
            match ids.as_slice() {
                [one] => (*one).clone(),
                [] => "default".to_owned(),
                many => {
                    return Err(CliError::user("several Google accounts are configured")
                        .with_hint(format!(
                            "name one: {}",
                            many.iter()
                                .map(|s| format!("`muster auth google {s}`"))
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

/// Run the sign-in.
pub fn run(
    paths: &MusterPaths,
    account: Option<String>,
    client_json: Option<PathBuf>,
    secrets: &Arc<dyn SecretStore>,
) -> Result<Output, CliError> {
    let config = bootstrap::load_config(paths)?;
    let id = account_id(&config, account)?;
    let acct_cfg = config
        .config
        .integrations
        .get("google")
        .and_then(|g| g.accounts.get(&id))
        .cloned();
    let key = token_key("google", &id);
    let client = if let Some(p) = client_json {
        read_client(&p)?
    } else if let Some(p) = acct_cfg
        .as_ref()
        .and_then(|a| a.extra.get("client_json"))
        .and_then(toml::Value::as_str)
    {
        read_client(&expand(p))?
    } else if let Some(existing) = secrets
        .get(&key)
        .ok()
        .flatten()
        .and_then(|s| GoogleCredential::from_secret(&s).ok())
    {
        existing.client()
    } else {
        return Err(CliError::user("no OAuth client for this Google account").with_hint(
            "pass --client-json <client_secret_*.json> from a Desktop app OAuth client (Personal mode); see docs/calendar-sync.md",
        ));
    };
    let endpoints = muster_sync::google::auth_endpoints(acct_cfg.as_ref(), &id);
    let opener = oauth::default_opener();
    eprintln!("Opening your browser to authorize Muster for Google Calendar ({id})...");
    let done = oauth::authorize_blocking(&endpoints, &client, opener.as_ref(), AUTH_TIMEOUT, None)
        .map_err(|e| match e {
            AuthError::Network(_) | AuthError::Timeout => CliError::sync(e.to_string()),
            other => CliError::user(other.to_string()),
        })?;
    secrets
        .set(&key, &done.credential.to_secret())
        .map_err(|e| CliError::internal(e.to_string()))?;
    let (store, _) = bootstrap::bootstrap(paths)?;
    if SyncRepo::get_account(store.connection(), "google", &id)?.is_some() {
        SyncRepo::set_auth_state(
            store.connection(),
            "google",
            &id,
            AuthState::Ok,
            None,
            Timestamp::now(),
        )?;
    }
    let configured = acct_cfg.is_some();
    let mut lines = vec![format!(
        "Signed in to Google Calendar as account `{id}`; credential stored in the {} store (key `{key}`).",
        secrets.kind()
    )];
    if configured {
        lines.push(format!(
            "Run `muster sync google/{id}` to pull calendars (only primary and Muster are enabled by default)."
        ));
    } else {
        lines.push(format!(
            "Add the account to config.toml to start syncing:\n\n[integrations.google.accounts.{id}]\ndefault_workspace = \"personal\""
        ));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "provider": "google",
            "account_id": id,
            "key": key,
            "store": secrets.kind(),
            "stored": true,
            "configured": configured,
        }),
    ))
}
