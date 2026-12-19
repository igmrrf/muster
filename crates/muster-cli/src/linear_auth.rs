//! `muster auth linear [account]` (SPEC §9.2, §14; ticket 19).
//!
//! Reads a Linear personal API key from stdin (hidden on a terminal; pipe it in for scripts),
//! verifies it with `viewer { id name }` (header `Authorization: <KEY>`, no `Bearer`) and stores
//! it only in the secret store (`linear_<account>_token`, the macOS Keychain in release builds).
//! The key is never echoed, printed or written to config, SQLite or `--json` output.

use std::io::{BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use jiff::Timestamp;
use muster_core::{MusterConfig, MusterPaths, SecretString};
use muster_store::{AuthState, SyncRepo};
use muster_sync::ProviderError;
use muster_sync::linear::{self, PROVIDER};
use muster_sync::secrets::{SecretStore, token_key};
use serde_json::json;

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;

/// Read one line from stdin; on a terminal the prompt goes to stderr and echo is off (`stty`)
/// for the duration of the read.
fn read_key() -> std::io::Result<Option<String>> {
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    let stty = |arg: &str| {
        let _ = Command::new("stty")
            .arg(arg)
            .stdin(Stdio::inherit())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    if tty {
        eprint!("Linear personal API key (Settings > Account > Security & Access; input hidden): ");
        let _ = std::io::stderr().flush();
        stty("-echo");
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if tty {
        stty("echo");
        eprintln!();
    }
    read?;
    let key = line.trim().to_owned();
    Ok(Some(key).filter(|k| !k.is_empty()))
}

/// Account id: the argument, the only configured Linear account, or `default`.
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
                    return Err(CliError::user("several Linear accounts are configured")
                        .with_hint(format!(
                            "name one: {}",
                            many.iter()
                                .map(|s| format!("`muster auth linear {s}`"))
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

/// `muster auth linear [account]`.
pub fn run(
    paths: &MusterPaths,
    account: Option<String>,
    secrets: &Arc<dyn SecretStore>,
) -> Result<Output, CliError> {
    let config = bootstrap::load_config(paths)?;
    let id = account_id(&config, account)?;
    let acct_cfg = config
        .config
        .integrations
        .get(PROVIDER)
        .and_then(|g| g.accounts.get(&id))
        .cloned();
    let raw = read_key()
        .map_err(|e| CliError::user(format!("cannot read the API key from stdin: {e}")))?
        .ok_or_else(|| {
            CliError::user("no API key entered").with_hint(
                "create a personal API key in Linear (Settings > Account > Security & Access) and paste or pipe it in",
            )
        })?;
    let key = SecretString::new(raw);
    let url = linear::api_url(acct_cfg.as_ref());
    let viewer = linear::verify_key_blocking(&url, &key).map_err(|e| match e {
        ProviderError::Http {
            status: 400 | 401 | 403,
            message,
            ..
        } => CliError::user(format!("Linear rejected the API key: {message}"))
            .with_hint("check the key (it needs Read, plus Write or `Create issues` / `Create comments` to push)"),
        ProviderError::Http { status: 429, .. } => {
            CliError::sync(e.to_string()).with_hint("Linear rate limit: try again in a minute")
        }
        other => CliError::sync(other.to_string()),
    })?;
    let store_key = token_key(PROVIDER, &id);
    secrets
        .set(&store_key, &key)
        .map_err(|e| CliError::internal(e.to_string()))?;
    let (store, _) = bootstrap::bootstrap(paths)?;
    if SyncRepo::get_account(store.connection(), PROVIDER, &id)?.is_some() {
        SyncRepo::set_auth_state(
            store.connection(),
            PROVIDER,
            &id,
            AuthState::Ok,
            None,
            Timestamp::now(),
        )?;
    }
    let configured = acct_cfg.is_some();
    let mut lines = vec![format!(
        "Signed in to Linear as {} (account `{id}`); API key stored in the {} store (key `{store_key}`).",
        if viewer.name.is_empty() {
            &viewer.id
        } else {
            &viewer.name
        },
        secrets.kind()
    )];
    if configured {
        lines.push(format!(
            "Run `muster sync linear/{id}` to pull your assigned issues."
        ));
    } else {
        lines.push(format!(
            "Add the account to config.toml to start syncing:\n\n[integrations.linear.accounts.{id}]\ndefault_workspace = \"personal\""
        ));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "provider": PROVIDER,
            "account_id": id,
            "viewer": { "id": viewer.id, "name": viewer.name },
            "key": store_key,
            "store": secrets.kind(),
            "stored": true,
            "configured": configured,
        }),
    ))
}
