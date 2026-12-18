//! DB-worker side of Settings → Workspaces CRUD (SPEC §5.3). Runs on the SQLite worker thread;
//! every change is one undoable AuditLog batch.

use anyhow::Result;
use jiff::Timestamp;
use muster_core::{AuditActor, Workspace, WorkspaceId};
use muster_store::{Store, WorkspacesRepo};

use crate::db::{DbResponse, load_snapshot};

/// Workspace mutations requested from the Settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceOp {
    Create(Box<Workspace>),
    Update(Box<Workspace>),
    Delete { id: WorkspaceId, name: String },
}

/// Apply one [`WorkspaceOp`] and return a `MutationApplied` response with a fresh snapshot.
pub(crate) fn handle_workspace_op(store: &mut Store, op: WorkspaceOp) -> Result<DbResponse> {
    let summary = match &op {
        WorkspaceOp::Create(ws) => format!("Created workspace {} - u undo", ws.name),
        WorkspaceOp::Update(ws) => format!("Updated workspace {} - u undo", ws.name),
        WorkspaceOp::Delete { name, .. } => format!("Deleted workspace {name} - u undo"),
    };
    let ((), undo_token) = store.batch(AuditActor::User, Timestamp::now(), |b| match op {
        WorkspaceOp::Create(ws) => WorkspacesRepo::create(b, &ws).map(|_| ()),
        WorkspaceOp::Update(ws) => WorkspacesRepo::update(b, &ws).map(|_| ()),
        WorkspaceOp::Delete { id, .. } => WorkspacesRepo::delete(b, id),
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
