//! `muster auth github [account]` and `muster comment <id> <text>` (SPEC §9.1, §14; ticket 18).
//!
//! Sign-in reuses `gh auth token` for the default account when the GitHub CLI is signed in,
//! otherwise reads a personal access token from stdin (hidden on a terminal). The token is
//! verified with `GET /user` and stored only in the secret store (`github_<account>_token`,
//! the macOS Keychain in release builds); it is never echoed, printed or written to config,
//! SQLite or `--json` output.

use std::io::{BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use jiff::Timestamp;
use muster_core::MusterPaths;
use muster_store::{AuthState, NewOutboxOp, OP_COMMENT, SyncRepo};
use muster_sync::github::token::{DEFAULT_ACCOUNT, GhCli, SignInError, TokenSource, sign_in};
use muster_sync::secrets::SecretStore;
use serde_json::json;

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;

/// Read one line from stdin; on a terminal the prompt goes to stderr and echo is turned off
/// with `stty` for the duration of the read.
fn read_token_line() -> std::io::Result<Option<String>> {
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
        eprint!(
            "GitHub personal access token (scopes: repo, notifications, read:user; input hidden): "
        );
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
    Ok(Some(line).filter(|l| !l.trim().is_empty()))
}

/// Account to sign in when none is named: the only configured GitHub account, else `default`.
fn pick_account(config: &muster_core::Config, account: Option<String>) -> String {
    if let Some(a) = account {
        return a;
    }
    let ids: Vec<&String> = config
        .integrations
        .get("github")
        .map(|i| i.accounts.keys().collect())
        .unwrap_or_default();
    match ids.as_slice() {
        [only] => (*only).clone(),
        _ => DEFAULT_ACCOUNT.to_owned(),
    }
}

/// `muster auth github [account]`.
pub fn auth(
    paths: &MusterPaths,
    account: Option<String>,
    secrets: &Arc<dyn SecretStore>,
    source: Option<&dyn TokenSource>,
) -> Result<Output, CliError> {
    let (store, _) = bootstrap::bootstrap(paths)?;
    let config = bootstrap::load_config(paths)?;
    let account = pick_account(&config.config, account);
    let valid = !account.is_empty()
        && account
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        return Err(CliError::user(format!("invalid account id `{account}`"))
            .with_hint("account ids use lowercase letters, digits, `_` or `-`"));
    }
    let acct_cfg = config
        .config
        .integrations
        .get("github")
        .and_then(|i| i.accounts.get(&account));
    let base = acct_cfg.and_then(|a| a.base_url.clone());
    let gh = GhCli::default();
    let source = source.or(Some(&gh as &dyn TokenSource));
    let done = sign_in(
        &account,
        base.as_deref(),
        source,
        &mut read_token_line,
        secrets.as_ref(),
    )
    .map_err(|e| match e {
        SignInError::NoToken => CliError::user("no token entered").with_hint(
            "create a token at GitHub Settings > Developer settings > Personal access tokens, or sign in with `gh auth login` and use the default account",
        ),
        SignInError::Rejected(m) => CliError::user(format!("GitHub rejected the token: {m}")),
        other => CliError::sync(other.to_string()),
    })?;
    let now = Timestamp::now();
    if SyncRepo::get_account(store.connection(), "github", &account)?.is_some() {
        SyncRepo::set_auth_state(
            store.connection(),
            "github",
            &account,
            AuthState::Ok,
            None,
            now,
        )?;
    }
    let mut lines = vec![format!(
        "Signed in to GitHub as {} (account `{account}`, {}). Token stored in {} under `{}`.",
        done.login,
        match done.origin {
            muster_sync::github::token::Origin::GhCli => "reused from `gh`",
            muster_sync::github::token::Origin::Pat => "personal access token",
        },
        secrets.health().kind,
        done.key
    )];
    if acct_cfg.is_none() {
        lines.push(format!(
            "Add [integrations.github.accounts.{account}] to config.toml to start syncing (see docs/integrations.md)."
        ));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "provider": "github",
            "account_id": account,
            "login": done.login,
            "source": done.origin.as_str(),
            "key": done.key,
            "configured": acct_cfg.is_some(),
            "api_base": done.api_base,
        }),
    ))
}

/// `muster comment <id> <text>`: queue an explicit comment on the task's linked remote item.
pub fn comment(paths: &MusterPaths, id: &str, text: &str) -> Result<Output, CliError> {
    let body = text.trim();
    if body.is_empty() {
        return Err(CliError::user("comment text is empty"));
    }
    let (store, _) = bootstrap::bootstrap(paths)?;
    let task = crate::tasks::resolve_task(&store, id)?;
    let Some(ext) = task.external_ref.as_ref() else {
        return Err(CliError::user(format!(
            "task #{} is not linked to a remote item",
            task.display_id.get()
        ))
        .with_hint("comments go to the GitHub / Linear / Jira item a synced task mirrors"));
    };
    let op = NewOutboxOp {
        provider: ext.provider.clone(),
        account_id: ext.account_id.clone(),
        entity_type: "task".to_owned(),
        entity_id: task.id.to_string(),
        operation: OP_COMMENT.to_owned(),
        payload: json!({ "remote_id": ext.id, "body": body }),
    };
    let op_id = SyncRepo::enqueue(store.connection(), &op, Timestamp::now())?;
    crate::daemon::notify_changed(paths);
    Ok(Output::new(
        format!(
            "Queued comment on #{} for {}; it is sent on the next sync (`muster sync` sends it now).",
            task.display_id.get(),
            ext.provider
        ),
        json!({ "queued": true, "outbox_id": op_id, "task": task.display_id.get(), "provider": ext.provider }),
    ))
}
