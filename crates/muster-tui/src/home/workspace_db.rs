//! DB-worker side of Settings → Workspaces CRUD (SPEC §5.3). Runs on the SQLite worker thread;
//! every change is one undoable AuditLog batch.

use std::collections::BTreeMap;

use anyhow::Result;
use jiff::Timestamp;
use muster_core::config::WorkspaceConfig;
use muster_core::{AuditActor, Workspace, WorkspaceId};
use muster_store::{Store, WorkspacesRepo};

use crate::db::{DbResponse, load_snapshot};
use crate::key_labels::UNDO_HINT;

/// Workspace mutations requested from the Settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceOp {
    Create(Box<Workspace>),
    Update(Box<Workspace>),
    Delete {
        id: WorkspaceId,
        name: String,
    },
    /// Apply the privacy keys (`kind`, `ai`, `ai_provider`) of the `[workspaces.<slug>]` tables
    /// of a `config.toml` that was edited by hand while the TUI is open
    /// ([`muster_store::apply_workspace_config`]; its own audited batches, not undoable here).
    ApplyConfig(Box<BTreeMap<String, WorkspaceConfig>>),
}

/// Apply one [`WorkspaceOp`] and return a `MutationApplied` response with a fresh snapshot
/// (`WorkspaceConfigApplied` for [`WorkspaceOp::ApplyConfig`]).
pub(crate) fn handle_workspace_op(store: &mut Store, op: WorkspaceOp) -> Result<DbResponse> {
    let op = match op {
        WorkspaceOp::ApplyConfig(tables) => {
            let report = muster_store::apply_workspace_config(store, &tables, Timestamp::now())?;
            return Ok(DbResponse::WorkspaceConfigApplied {
                snapshot: load_snapshot(store)?,
                updated: report.updated,
                warnings: report.warnings,
            });
        }
        op => op,
    };
    let summary = match &op {
        WorkspaceOp::Create(ws) => format!("Created workspace {}{UNDO_HINT}", ws.name),
        WorkspaceOp::Update(ws) => format!("Updated workspace {}{UNDO_HINT}", ws.name),
        WorkspaceOp::Delete { name, .. } => format!("Deleted workspace {name}{UNDO_HINT}"),
        // Answered above with its own response.
        WorkspaceOp::ApplyConfig(_) => String::new(),
    };
    let ((), undo_token) = store.batch(AuditActor::User, Timestamp::now(), |b| match op {
        WorkspaceOp::Create(ws) => WorkspacesRepo::create(b, &ws).map(|_| ()),
        WorkspaceOp::Update(ws) => WorkspacesRepo::update(b, &ws).map(|_| ()),
        WorkspaceOp::Delete { id, .. } => WorkspacesRepo::delete(b, id),
        WorkspaceOp::ApplyConfig(_) => Ok(()),
    })?;
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}
