//! `muster comment <id> <text>`: queue an explicit comment on the remote item a synced task
//! mirrors (GitHub issue or PR, Linear issue, Jira issue; ticket 18, moved out of the GitHub
//! sign-in module by ticket 28 P-83). Provider-neutral: the task's own provider posts it.

use jiff::Timestamp;
use muster_core::MusterPaths;
use muster_store::{NewOutboxOp, OP_COMMENT, SyncRepo};
use serde_json::json;

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;

/// `muster comment <id> <text>`: queue the comment, after checking that the task's account is
/// configured and its provider can post comments (ticket 28 P-83). A comment the provider
/// cannot post is refused now, with exit `1`, instead of failing at push time.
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
    let config = bootstrap::load_config(paths)?;
    let account_id = ext.account_id.clone().unwrap_or_default();
    let account = format!("{}/{account_id}", ext.provider);
    let Some(acct) = config
        .config
        .integrations
        .get(&ext.provider)
        .and_then(|i| i.accounts.get(&account_id))
        .filter(|a| a.enabled)
    else {
        return Err(CliError::user(format!(
            "task #{} is linked through {account}, which is not configured",
            task.display_id.get()
        ))
        .with_hint("add or enable the account in config.toml (see docs/sync.md)"));
    };
    match muster_sync::engine::account_capabilities(&ext.provider, &account_id, acct) {
        Ok(caps) if caps.comments => {}
        Ok(_) => {
            return Err(CliError::user(format!(
                "{} cannot post comments (task #{} is linked through {account})",
                ext.provider,
                task.display_id.get()
            ))
            .with_hint("comments go to GitHub, Linear and Jira items"));
        }
        Err(why) => {
            return Err(CliError::user(format!("{account} cannot sync: {why}")));
        }
    }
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
