//! Atomic multi-block writes for accepted planner proposals (§6.6 Proposal mode `enter`,
//! `muster plan --apply`).
//!
//! Every block of a proposal is written inside one [`BatchTx`], so the whole proposal shares a
//! single `AuditLog` batch and one `u` (undo) removes all of it. When a task's workspace has an
//! enabled, writable Google calendar, a `sync_outbox` row is enqueued for the block (flushed by
//! the sync engine); the outbox insert is audited too, so undo also removes the queued push.

use jiff::civil::Date;
use muster_core::{DomainError, Interval, TaskId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::audit_log::{AUDIT_FIELD_CREATE, record_raw};
use crate::repo::tasks::{ENTITY_TASK, TasksRepo};
use crate::repo::{BatchTx, ts_to_sql};

/// Audit entity type for `sync_outbox` rows enqueued by planner writes.
pub const ENTITY_SYNC_OUTBOX: &str = "sync_outbox";

/// Outbox operation name for a planner-created time block push.
pub const OUTBOX_OP_TIME_BLOCK: &str = "upsert_time_block";

/// One accepted block to persist (`start_at` / `end_at` / `scheduled_for` on the task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBlock {
    pub task_id: TaskId,
    pub block: Interval,
    pub scheduled_for: Date,
}

/// Result of [`PlanBlocksRepo::apply`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// Task blocks written.
    pub written: usize,
    /// `sync_outbox` rows enqueued (Google calendar linked workspaces only).
    pub outbox_enqueued: usize,
}

/// Audited snapshot of a `sync_outbox` row (used to undo / redo the enqueue).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRow {
    pub id: String,
    pub provider: String,
    /// Account within the provider (`None` = the provider's default account; ticket 16).
    #[serde(default)]
    pub account_id: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub payload_json: String,
    pub created_at: String,
}

/// Repository for atomic planner block writes.
pub struct PlanBlocksRepo;

impl PlanBlocksRepo {
    /// Write every block in `blocks` inside `batch` (all-or-nothing).
    ///
    /// Fails (rolling back the whole batch) if a task is missing, deleted, closed, or already
    /// time-blocked — i.e. the proposal is stale — or if a block is invalid.
    pub fn apply(
        batch: &mut BatchTx<'_>,
        blocks: &[PlannedBlock],
    ) -> Result<ApplyReport, StoreError> {
        let mut report = ApplyReport::default();
        for planned in blocks {
            let block = Interval::new(planned.block.start, planned.block.end)?;
            let mut task = TasksRepo::get(batch.tx(), planned.task_id)?
                .filter(|t| !t.is_deleted())
                .ok_or_else(|| StoreError::NotFound {
                    entity: ENTITY_TASK,
                    id: planned.task_id.to_string(),
                })?;
            if !task.status.is_open() || task.start_at.is_some() {
                return Err(DomainError::InvalidTimeBlock {
                    reason: format!(
                        "task #{} changed since the proposal was made (already scheduled or closed)",
                        task.display_id.get()
                    ),
                }
                .into());
            }
            task.start_at = Some(block.start);
            task.end_at = Some(block.end);
            task.scheduled_for = Some(planned.scheduled_for);
            let task = TasksRepo::update(batch, &task)?;
            report.written += 1;
            // The task update above already queued (or touched) the push through the bound
            // account's time-block hook (ticket 17); do not queue a second, account-less row.
            if crate::repo::calendar_sync::CalendarSyncRepo::open_op_for(
                batch.tx(),
                "google",
                &task.id.to_string(),
                OUTBOX_OP_TIME_BLOCK,
            )?
            .is_some()
            {
                report.outbox_enqueued += 1;
                continue;
            }
            if let Some((calendar_id, external_id)) =
                google_calendar_for(batch.tx(), task.workspace_id)?
            {
                let payload = serde_json::json!({
                    "calendar_id": calendar_id,
                    "external_calendar_id": external_id,
                    "task_id": task.id.to_string(),
                    "title": task.title,
                    "start": ts_to_sql(block.start),
                    "end": ts_to_sql(block.end),
                });
                let row = OutboxRow {
                    id: Ulid::generate().to_string(),
                    provider: "google".to_owned(),
                    account_id: None,
                    entity_type: "task".to_owned(),
                    entity_id: task.id.to_string(),
                    operation: OUTBOX_OP_TIME_BLOCK.to_owned(),
                    payload_json: payload.to_string(),
                    created_at: ts_to_sql(batch.now()),
                };
                insert_outbox_raw(batch.tx(), &row)?;
                record_raw(
                    batch.tx(),
                    batch.batch_id(),
                    ENTITY_SYNC_OUTBOX,
                    &row.id,
                    AUDIT_FIELD_CREATE,
                    None,
                    Some(serde_json::to_string(&row)?),
                    batch.actor(),
                    batch.now(),
                )?;
                report.outbox_enqueued += 1;
            }
        }
        Ok(report)
    }

    /// Pending outbox rows for `entity_id` (diagnostics and tests).
    pub fn pending_outbox_for(conn: &Connection, entity_id: &str) -> Result<usize, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_outbox WHERE entity_id = ?1 AND status = 'pending';",
            params![entity_id],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

/// The enabled, writable Google calendar of `workspace_id` (or its parent), primary first.
fn google_calendar_for(
    conn: &Connection,
    workspace_id: WorkspaceId,
) -> Result<Option<(String, String)>, StoreError> {
    let sql = "SELECT c.id, c.external_id FROM calendars c
               WHERE c.provider = 'google' AND c.enabled = 1 AND c.read_only = 0
                 AND (c.workspace_id = ?1
                      OR c.workspace_id = (SELECT parent_id FROM workspaces WHERE id = ?1))
               ORDER BY (c.workspace_id = ?1) DESC, c.is_primary DESC, c.name ASC
               LIMIT 1;";
    Ok(conn
        .query_row(sql, params![workspace_id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?)
}

/// Insert an outbox row (also used by redo).
pub(crate) fn insert_outbox_raw(conn: &Connection, row: &OutboxRow) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO sync_outbox (id, provider, entity_type, entity_id, operation, payload_json,
                                  status, attempts, created_at, updated_at, account_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 0, ?7, ?7, ?8);",
        params![
            row.id,
            row.provider,
            row.entity_type,
            row.entity_id,
            row.operation,
            row.payload_json,
            row.created_at,
            row.account_id
        ],
    )?;
    Ok(())
}

/// Re-insert an outbox row from its audit snapshot (redo).
pub(crate) fn reinsert_outbox(conn: &Connection, snapshot_json: &str) -> Result<(), StoreError> {
    let row: OutboxRow = serde_json::from_str(snapshot_json)?;
    insert_outbox_raw(conn, &row)
}

/// Delete an outbox row (undo of an enqueue).
pub(crate) fn delete_outbox_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM sync_outbox WHERE id = ?1;", params![id])?;
    Ok(())
}
