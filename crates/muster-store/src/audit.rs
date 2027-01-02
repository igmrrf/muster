//! Transactional Undo / Redo engine backed by `audit_log` batch IDs.

use jiff::Timestamp;
use muster_core::{
    AuditActor, Category, Event, Project, SavedView, Tag, Task, TimeEntry, Workspace,
};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::audit_log::{AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, AuditLogRepo, record_raw};
use crate::repo::categories::{
    ENTITY_CATEGORY, apply_category_field, delete_category_raw, insert_category_raw,
};
use crate::repo::events::{ENTITY_EVENT, apply_event_field, delete_event_raw, insert_event_raw};
use crate::repo::plan_blocks::{ENTITY_SYNC_OUTBOX, delete_outbox_raw, reinsert_outbox};
use crate::repo::projects::{
    ENTITY_PROJECT, apply_project_field, delete_project_raw, insert_project_raw,
};
use crate::repo::saved_views::{
    ENTITY_SAVED_VIEW, apply_saved_view_field, delete_saved_view_raw, insert_saved_view_raw,
};
use crate::repo::series::{ENTITY_SERIES, apply_series_field, delete_series_raw, reinsert_series};
use crate::repo::tags::{ENTITY_TAG, apply_tag_field, delete_tag_raw, insert_tag_raw};
use crate::repo::tasks::{ENTITY_TASK, apply_task_field, delete_task_raw, insert_task_raw};
use crate::repo::time_entries::{
    ENTITY_TIME_ENTRY, apply_time_entry_field, delete_time_entry_raw, insert_time_entry_raw,
};
use crate::repo::workspaces::{
    ENTITY_WORKSPACE, apply_workspace_field, delete_workspace_raw, insert_workspace_raw,
};

/// Opaque token returned by every mutating repository or batch operation.
///
/// Pass to [`crate::Store::undo`] or [`crate::Store::redo`] to reverse or re-apply all changes
/// recorded in that transaction atomically.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UndoToken {
    /// Shared `audit_log.batch_id` identifying the transaction's mutations.
    pub batch_id: String,
}

impl UndoToken {
    /// Create a token referencing an existing `audit_log.batch_id`.
    #[must_use]
    pub fn new(batch_id: impl Into<String>) -> Self {
        Self {
            batch_id: batch_id.into(),
        }
    }

    /// Return the underlying `batch_id`.
    #[must_use]
    pub fn batch_id(&self) -> &str {
        &self.batch_id
    }
}

fn reinsert_entity(
    conn: &Connection,
    entity_type: &str,
    snapshot_json: &str,
) -> Result<(), StoreError> {
    match entity_type {
        ENTITY_TASK => {
            let mut task: Task = serde_json::from_str(snapshot_json)?;
            // The parent can have been removed since.
            task.parent_id = crate::housekeeping::existing_parent(conn, task.parent_id)?;
            insert_task_raw(conn, &task)
        }
        ENTITY_WORKSPACE => {
            let ws: Workspace = serde_json::from_str(snapshot_json)?;
            insert_workspace_raw(conn, &ws)
        }
        ENTITY_PROJECT => {
            let project: Project = serde_json::from_str(snapshot_json)?;
            insert_project_raw(conn, &project)
        }
        ENTITY_CATEGORY => {
            let cat: Category = serde_json::from_str(snapshot_json)?;
            insert_category_raw(conn, &cat)
        }
        ENTITY_TAG => {
            let tag: Tag = serde_json::from_str(snapshot_json)?;
            insert_tag_raw(conn, &tag)
        }
        ENTITY_TIME_ENTRY => {
            let entry: TimeEntry = serde_json::from_str(snapshot_json)?;
            insert_time_entry_raw(conn, &entry)
        }
        ENTITY_EVENT => {
            let event: Event = serde_json::from_str(snapshot_json)?;
            insert_event_raw(conn, &event)
        }
        ENTITY_SAVED_VIEW => {
            let view: SavedView = serde_json::from_str(snapshot_json)?;
            insert_saved_view_raw(conn, &view)
        }
        ENTITY_SERIES => reinsert_series(conn, snapshot_json),
        ENTITY_SYNC_OUTBOX => reinsert_outbox(conn, snapshot_json),
        other => Err(StoreError::InvalidData {
            context: "audit_log.entity_type",
            reason: format!("unsupported entity type `{other}`"),
        }),
    }
}

fn delete_entity(conn: &Connection, entity_type: &str, entity_id: &str) -> Result<(), StoreError> {
    match entity_type {
        ENTITY_TASK => delete_task_raw(conn, entity_id),
        ENTITY_WORKSPACE => delete_workspace_raw(conn, entity_id),
        ENTITY_PROJECT => delete_project_raw(conn, entity_id),
        ENTITY_CATEGORY => delete_category_raw(conn, entity_id),
        ENTITY_TAG => delete_tag_raw(conn, entity_id),
        ENTITY_TIME_ENTRY => delete_time_entry_raw(conn, entity_id),
        ENTITY_EVENT => delete_event_raw(conn, entity_id),
        ENTITY_SAVED_VIEW => delete_saved_view_raw(conn, entity_id),
        ENTITY_SERIES => delete_series_raw(conn, entity_id),
        ENTITY_SYNC_OUTBOX => delete_outbox_raw(conn, entity_id),
        other => Err(StoreError::InvalidData {
            context: "audit_log.entity_type",
            reason: format!("unsupported entity type `{other}`"),
        }),
    }
}

fn apply_field(
    conn: &Connection,
    entity_type: &str,
    entity_id: &str,
    field: &str,
    value_json: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    match entity_type {
        ENTITY_TASK => apply_task_field(conn, entity_id, field, value_json, now),
        ENTITY_WORKSPACE => apply_workspace_field(conn, entity_id, field, value_json, now),
        ENTITY_PROJECT => apply_project_field(conn, entity_id, field, value_json, now),
        ENTITY_CATEGORY => apply_category_field(conn, entity_id, field, value_json),
        ENTITY_TAG => apply_tag_field(conn, entity_id, field, value_json),
        ENTITY_TIME_ENTRY => apply_time_entry_field(conn, entity_id, field, value_json),
        ENTITY_EVENT => apply_event_field(conn, entity_id, field, value_json, now),
        ENTITY_SAVED_VIEW => apply_saved_view_field(conn, entity_id, field, value_json),
        ENTITY_SERIES => apply_series_field(conn, entity_id, field, value_json),
        other => Err(StoreError::InvalidData {
            context: "audit_log.entity_type",
            reason: format!("unsupported entity type `{other}`"),
        }),
    }
}

/// Prefix of the `batch_id` of audit rows written by [`undo`].
pub const UNDO_BATCH_PREFIX: &str = "undo-";

/// Revert every mutation recorded under `token.batch_id` in reverse chronological order inside
/// a single SQLite transaction.
///
/// The original `batch_id` rows remain immutable in `audit_log`; inverse audit rows are appended
/// under a fresh batch ID so [`redo`] can re-apply `token` cleanly.
pub fn undo(
    conn: &mut Connection,
    token: &UndoToken,
    actor: &AuditActor,
    now: Timestamp,
) -> Result<usize, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut records = AuditLogRepo::list_by_batch(&tx, token.batch_id())?;
    if records.is_empty() {
        return Err(StoreError::Undo {
            batch_id: token.batch_id.clone(),
            reason: "no audit log entries found for batch".to_owned(),
        });
    }

    records.reverse();
    // The prefix marks inverse rows as an undo, so readers can tell an undo from a user
    // change (review ages).
    let undo_batch_id = format!("{UNDO_BATCH_PREFIX}{}", Ulid::generate());

    for rec in &records {
        let entry = &rec.entry;
        match entry.field.as_str() {
            AUDIT_FIELD_CREATE => {
                delete_entity(&tx, &entry.entity_type, &entry.entity_id)?;
                record_raw(
                    &tx,
                    &undo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    AUDIT_FIELD_DELETE,
                    entry.new_value.clone(),
                    None,
                    actor,
                    now,
                )?;
            }
            AUDIT_FIELD_DELETE => {
                let snapshot = entry.old_value.as_deref().ok_or_else(|| StoreError::Undo {
                    batch_id: token.batch_id.clone(),
                    reason: format!(
                        "missing old_value snapshot for delete of {}",
                        entry.entity_id
                    ),
                })?;
                reinsert_entity(&tx, &entry.entity_type, snapshot)?;
                record_raw(
                    &tx,
                    &undo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    AUDIT_FIELD_CREATE,
                    None,
                    Some(snapshot.to_owned()),
                    actor,
                    now,
                )?;
            }
            field => {
                let prior = entry.old_value.as_deref().ok_or_else(|| StoreError::Undo {
                    batch_id: token.batch_id.clone(),
                    reason: format!(
                        "missing old_value for {}.{}",
                        entry.entity_type, entry.field
                    ),
                })?;
                apply_field(&tx, &entry.entity_type, &entry.entity_id, field, prior, now)?;
                record_raw(
                    &tx,
                    &undo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    field,
                    entry.new_value.clone(),
                    entry.old_value.clone(),
                    actor,
                    now,
                )?;
            }
        }
    }

    let count = records.len();
    crate::repo::focus::reconcile_after_history(&tx, now)?;
    tx.commit()?;
    Ok(count)
}

/// Re-apply every mutation recorded under `token.batch_id` in original chronological order inside
/// a single SQLite transaction.
pub fn redo(
    conn: &mut Connection,
    token: &UndoToken,
    actor: &AuditActor,
    now: Timestamp,
) -> Result<usize, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let records = AuditLogRepo::list_by_batch(&tx, token.batch_id())?;
    if records.is_empty() {
        return Err(StoreError::Undo {
            batch_id: token.batch_id.clone(),
            reason: "no audit log entries found for batch".to_owned(),
        });
    }

    let redo_batch_id = Ulid::generate().to_string();

    for rec in &records {
        let entry = &rec.entry;
        match entry.field.as_str() {
            AUDIT_FIELD_CREATE => {
                let snapshot = entry.new_value.as_deref().ok_or_else(|| StoreError::Undo {
                    batch_id: token.batch_id.clone(),
                    reason: format!(
                        "missing new_value snapshot for create of {}",
                        entry.entity_id
                    ),
                })?;
                reinsert_entity(&tx, &entry.entity_type, snapshot)?;
                record_raw(
                    &tx,
                    &redo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    AUDIT_FIELD_CREATE,
                    None,
                    Some(snapshot.to_owned()),
                    actor,
                    now,
                )?;
            }
            AUDIT_FIELD_DELETE => {
                delete_entity(&tx, &entry.entity_type, &entry.entity_id)?;
                record_raw(
                    &tx,
                    &redo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    AUDIT_FIELD_DELETE,
                    entry.old_value.clone(),
                    None,
                    actor,
                    now,
                )?;
            }
            field => {
                let next_val = entry.new_value.as_deref().ok_or_else(|| StoreError::Undo {
                    batch_id: token.batch_id.clone(),
                    reason: format!(
                        "missing new_value for {}.{}",
                        entry.entity_type, entry.field
                    ),
                })?;
                apply_field(
                    &tx,
                    &entry.entity_type,
                    &entry.entity_id,
                    field,
                    next_val,
                    now,
                )?;
                record_raw(
                    &tx,
                    &redo_batch_id,
                    &entry.entity_type,
                    &entry.entity_id,
                    field,
                    entry.old_value.clone(),
                    entry.new_value.clone(),
                    actor,
                    now,
                )?;
            }
        }
    }

    let count = records.len();
    crate::repo::focus::reconcile_after_history(&tx, now)?;
    tx.commit()?;
    Ok(count)
}
