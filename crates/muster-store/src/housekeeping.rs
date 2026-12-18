//! Background housekeeping queries: 30-day Trash purge, 90-day AuditLog pruning,
//! and cached urgency recomputation (§5.2, §5.5, §5.6, AC4).

use std::collections::HashMap;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    TagId, UrgencyConfig, UrgencyContext, blocking_task_ids, compute_urgency, open_task_ids,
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
/// Dependent rows (`task_tags`, `task_deps`, `time_entries`, `task_notes`, `task_attachments`,
/// subtasks) are removed automatically via `ON DELETE CASCADE`, and `events.linked_task_id` is
/// cleared via `ON DELETE SET NULL`. Tasks with `status = 'cancelled'` and `deleted_at IS NULL`
/// are left untouched.
pub fn purge_trash(conn: &mut Connection, now: Timestamp) -> Result<usize, StoreError> {
    let cutoff = now
        .checked_sub(SignedDuration::from_hours(TRASH_RETENTION_DAYS * 24))
        .map_err(|err| StoreError::InvalidData {
            context: "housekeeping.purge_trash",
            reason: err.to_string(),
        })?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let deleted = tx.execute(
        "DELETE FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?1;",
        params![ts_to_sql(cutoff)],
    )?;
    tx.commit()?;
    Ok(deleted)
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
