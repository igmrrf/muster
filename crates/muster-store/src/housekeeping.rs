//! Background housekeeping queries: 30-day Trash purge, 90-day AuditLog pruning,
//! and cached urgency recomputation (§5.2, §5.5, §5.6).

use std::collections::HashMap;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    TagId, TaskId, UrgencyConfig, UrgencyContext, blocking_task_ids, compute_urgency, open_task_ids,
};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::error::StoreError;
use crate::repo::tags::TagsRepo;
use crate::repo::tasks::{TaskFilter, TasksRepo};
use crate::repo::ts_to_sql;

/// Retention window for soft-deleted tasks in Trash before permanent purge (§5.2).
pub const TRASH_RETENTION_DAYS: i64 = 30;

/// Retention window for `audit_log` rows before background pruning (§5.6).
pub const AUDIT_LOG_RETENTION_DAYS: i64 = 90;

/// Hard-purge soft-deleted tasks with `deleted_at < now - 30 days`.
///
/// Only such a task goes, with the rows that belong to it (`task_tags`, `task_deps`,
/// `time_entries`, `task_notes`, `task_attachments`, via `ON DELETE CASCADE`);
/// `events.linked_task_id` is cleared via `ON DELETE SET NULL`. A subtask is a task of its own: it
/// goes when it has itself been in Trash that long, and until then it stays as a top-level task.
/// Tasks with `status = 'cancelled'` and `deleted_at IS NULL` are left untouched.
///
/// Like the removal itself, the cleared `parent_id` leaves `updated_at` and the audit log alone.
/// Nobody edited the subtask, so nothing may push it to a remote or show it as changed, and an
/// undo could not put it back under a parent that no longer exists.
pub fn purge_trash(conn: &mut Connection, now: Timestamp) -> Result<usize, StoreError> {
    let cutoff = now
        .checked_sub(SignedDuration::from_hours(TRASH_RETENTION_DAYS * 24))
        .map_err(|err| StoreError::InvalidData {
            context: "housekeeping.purge_trash",
            reason: err.to_string(),
        })?;
    let cutoff = ts_to_sql(cutoff);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // First, for `tasks.parent_id` is `ON DELETE CASCADE`. A subtask that goes as well is released
    // too: the count leaves out what a cascade removes. The trigger `tasks_keep_subtasks` does the
    // same for older programs, but is not enough here: SQLite does not define what becomes of a row
    // that a BEFORE DELETE trigger changes while the same statement is about to delete it.
    tx.execute(
        "UPDATE tasks SET parent_id = NULL WHERE parent_id IN
             (SELECT id FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?1);",
        params![cutoff],
    )?;
    let deleted = tx.execute(
        "DELETE FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?1;",
        params![cutoff],
    )?;
    tx.commit()?;
    Ok(deleted)
}

/// Delete one task and the rows that belong to it. Its subtasks stay, as top-level tasks; see
/// [`purge_trash`].
pub(crate) fn delete_one_task(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE tasks SET parent_id = NULL WHERE parent_id = ?1;",
        params![id],
    )?;
    conn.execute("DELETE FROM tasks WHERE id = ?1;", params![id])?;
    Ok(())
}

/// `parent`, unless that task has been removed for good. A copy of a task that was read before the
/// clean-up, the template of a recurring subtask, or the undo history can still name it.
pub(crate) fn existing_parent(
    conn: &Connection,
    parent: Option<TaskId>,
) -> Result<Option<TaskId>, StoreError> {
    let Some(id) = parent else { return Ok(None) };
    let exists = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?1);",
        params![id.to_string()],
        |r| r.get(0),
    )?;
    Ok(if exists { parent } else { None })
}

/// Delete `audit_log` entries older than 90 days (`timestamp < now - 90 days`).
pub fn prune_audit_log(conn: &mut Connection, now: Timestamp) -> Result<usize, StoreError> {
    let cutoff = now
        .checked_sub(SignedDuration::from_hours(AUDIT_LOG_RETENTION_DAYS * 24))
        .map_err(|err| StoreError::InvalidData {
            context: "housekeeping.prune_audit_log",
            reason: err.to_string(),
        })?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let deleted = tx.execute(
        "DELETE FROM audit_log WHERE timestamp < ?1;",
        params![ts_to_sql(cutoff)],
    )?;
    tx.commit()?;
    Ok(deleted)
}

/// Recompute and persist the cached §5.5 `urgency` score for every non-deleted task.
///
/// Returns the number of task rows whose cached `urgency` changed.
pub fn recompute_urgency(
    conn: &mut Connection,
    now: Timestamp,
    today: Date,
    config: &UrgencyConfig,
) -> Result<usize, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tasks = TasksRepo::list(&tx, &TaskFilter::default())?;
    let tags = TagsRepo::list(&tx)?;
    let tag_names_by_id: HashMap<TagId, String> =
        tags.into_iter().map(|t| (t.id, t.name)).collect();

    let open_ids = open_task_ids(&tasks);
    let blocking_ids = blocking_task_ids(&tasks);

    let mut updated = 0usize;
    for task in &tasks {
        let resolved_tags: Vec<String> = task
            .tags
            .iter()
            .filter_map(|id| tag_names_by_id.get(id).cloned())
            .collect();
        let ctx = UrgencyContext {
            now,
            today,
            open_task_ids: &open_ids,
            is_blocking: blocking_ids.contains(&task.id),
            tag_names: &resolved_tags,
        };
        let breakdown = compute_urgency(task, &ctx, config);
        if (task.urgency - breakdown.total).abs() > 1e-12 {
            tx.execute(
                "UPDATE tasks SET urgency = ?1 WHERE id = ?2;",
                params![breakdown.total, task.id.to_string()],
            )?;
            updated += 1;
        }
    }

    tx.commit()?;
    Ok(updated)
}
