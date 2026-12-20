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
///
/// When the row is still there (it was already sent, so undo kept it and queued a reverse
/// push), the change is queued again as a new row (ticket 28 P-56).
pub(crate) fn reinsert_outbox(conn: &Connection, snapshot_json: &str) -> Result<(), StoreError> {
    let mut row: OutboxRow = serde_json::from_str(snapshot_json)?;
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sync_outbox WHERE id = ?1;",
        params![row.id],
        |r| r.get(0),
    )?;
    if exists {
        row.id = Ulid::generate().to_string();
        row.created_at = fresh_stamp(conn)?;
    }
    if row.operation == crate::repo::sync::OP_STATUS
        && let Some(remote) = last_outgoing_status(conn, &row)?
    {
        // Push from what the remote has (or will have once its queue drains) after earlier
        // undos and redos, not the `from` recorded when the change was first made (P-56, R2-2).
        let mut payload: serde_json::Value = serde_json::from_str(&row.payload_json)?;
        if remote == payload["to"] {
            return Ok(()); // The remote already has the redone status.
        }
        payload["from"] = remote;
        row.payload_json = payload.to_string();
    }
    insert_outbox_raw(conn, &row)
}

/// The status the remote has, or will have once the queue drains, for the task of status row
/// `row`: the `to` of the newest status row for the same task and account that was sent, is
/// being sent or is still queued. `None` when no status row for it ever went out or is queued.
///
/// When that newest row was already sent and a pull recorded the remote's status after it
/// (`external_ref.synced_at` later than the row's completion, with a mapped status), the remote
/// moved on since the push, so the pulled status wins (ticket 28 P-129).
///
/// Compensating pushes (undo) and redone pushes use it as their `from`, so a second undo or a
/// redo never claims a status the remote no longer has. That matters to providers that act on
/// the `from` (GitHub reopens an issue only when `from` is closed; ticket 28 P-56, review R2-2).
fn last_outgoing_status(
    conn: &Connection,
    row: &OutboxRow,
) -> Result<Option<serde_json::Value>, StoreError> {
    let newest: Option<(String, String, String)> = conn
        .query_row(
            "SELECT payload_json, status, updated_at FROM sync_outbox
             WHERE provider = ?1 AND account_id IS ?2 AND entity_type = ?3 AND entity_id = ?4
               AND operation = ?5
               AND (status IN ('pending', 'in_flight')
                    OR (status = 'completed' AND last_error IS NULL))
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1;",
            params![
                row.provider,
                row.account_id,
                row.entity_type,
                row.entity_id,
                crate::repo::sync::OP_STATUS
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((payload, status, updated_at)) = newest else {
        return Ok(None);
    };
    if status == "completed"
        && let Some(pulled) = pulled_status_since(conn, &row.entity_id, &updated_at)?
    {
        return Ok(Some(pulled));
    }
    let payload: serde_json::Value = serde_json::from_str(&payload)?;
    Ok(Some(payload["to"].clone()))
}

/// The mapped remote status a pull recorded on task `task_id` after `since` (an outbox
/// `updated_at`), or `None` when the last pull is not newer or recorded no mapped status.
fn pulled_status_since(
    conn: &Connection,
    task_id: &str,
    since: &str,
) -> Result<Option<serde_json::Value>, StoreError> {
    let recorded: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT json_extract(external_ref_json, '$.synced_at'),
                    json_extract(external_ref_json, '$.remote_mapped')
             FROM tasks WHERE id = ?1 AND external_ref_json IS NOT NULL;",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(synced_at), Some(mapped))) = recorded else {
        return Ok(None);
    };
    let (Ok(synced_at), Ok(since)) = (
        synced_at.parse::<jiff::Timestamp>(),
        since.parse::<jiff::Timestamp>(),
    ) else {
        return Ok(None);
    };
    Ok((synced_at > since).then_some(serde_json::Value::String(mapped)))
}

/// A creation stamp at the wall clock, never before the newest outbox row (FIFO order).
fn fresh_stamp(conn: &Connection) -> Result<String, StoreError> {
    let newest: Option<String> =
        conn.query_row("SELECT MAX(created_at) FROM sync_outbox;", [], |r| r.get(0))?;
    let now = jiff::Timestamp::now();
    let newest = newest
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .unwrap_or(now);
    Ok(ts_to_sql(now.max(newest)))
}

/// Undo of an enqueue: delete the outbox row while it is still queued.
///
/// A status change that already reached the remote, or the push that carries it, cannot be
/// taken back by deleting its row. That covers a row that was sent (`completed` without a note,
/// or `in_flight`), a row folded into another push by coalescing (`coalesced into <keep>`), and a
/// row of a coalesced run that was dropped as a net no-op. Undo then keeps the row and, when the
/// remote's status differs from the one the undo restores, queues a status push from the
/// former to the latter, so the remote follows the undo instead of silently diverging (ticket 28
/// P-56). Other operations, and status rows never sent (pending, failed, or skipped by
/// configuration), are deleted as before.
pub(crate) fn delete_outbox_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    use crate::repo::sync::OP_STATUS;
    if requeue_sent_calendar_push(conn, id)? {
        return Ok(());
    }
    let status_row = conn
        .query_row(
            "SELECT provider, entity_type, entity_id, account_id, payload_json, status, last_error
             FROM sync_outbox WHERE id = ?1 AND operation = ?2;",
            params![id, OP_STATUS],
            |r| {
                Ok((
                    OutboxRow {
                        id: String::new(),
                        provider: r.get(0)?,
                        account_id: r.get(3)?,
                        entity_type: r.get(1)?,
                        entity_id: r.get(2)?,
                        operation: OP_STATUS.to_owned(),
                        payload_json: r.get(4)?,
                        created_at: String::new(),
                    },
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()?;
    if let Some((mut row, status, last_error)) = status_row {
        let payload: serde_json::Value = serde_json::from_str(&row.payload_json)?;
        if let Some(after) = remote_status_after(conn, &payload, &status, last_error.as_deref())? {
            // What the remote has now: the newest status row sent or queued for this task
            // (earlier undos and redos included, R2-2), else what this row left it at.
            let remote = last_outgoing_status(conn, &row)?.unwrap_or(after);
            // The row's own `from` is the status the undo restores (a coalesced keep row keeps
            // its first op's `from`, which is its own).
            let restored = payload["from"].clone();
            if remote != restored {
                row.payload_json = serde_json::json!({
                    "remote_id": payload["remote_id"],
                    "from": remote,
                    "to": restored,
                })
                .to_string();
                row.id = Ulid::generate().to_string();
                row.created_at = fresh_stamp(conn)?;
                insert_outbox_raw(conn, &row)?;
            }
            return Ok(());
        }
    }
    conn.execute("DELETE FROM sync_outbox WHERE id = ?1;", params![id])?;
    Ok(())
}

/// Undo of a calendar push that was already sent (`in_flight`, or `completed` without a note):
/// keep the row and queue the push again, so the remote event follows the undo at once
/// instead of at the next pull's drift scan (ticket 28 P-74, with P-56). A time-block or plain
/// event push reads the current task or event when it runs, so the new row pushes the restored
/// state. A sent cross-account block delete queues a time-block push for the same account,
/// which re-creates the block if the restored task is scheduled there. Returns `false` for
/// other rows, which the caller handles as before.
fn requeue_sent_calendar_push(conn: &Connection, id: &str) -> Result<bool, StoreError> {
    use crate::repo::calendar_sync::{OP_DELETE_TIME_BLOCK, OP_UPSERT_EVENT};
    let row = conn
        .query_row(
            "SELECT provider, entity_type, entity_id, account_id, operation, payload_json
             FROM sync_outbox
             WHERE id = ?1 AND operation IN (?2, ?3, ?4)
               AND (status = 'in_flight' OR (status = 'completed' AND last_error IS NULL));",
            params![
                id,
                OUTBOX_OP_TIME_BLOCK,
                OP_UPSERT_EVENT,
                OP_DELETE_TIME_BLOCK
            ],
            |r| {
                Ok(OutboxRow {
                    id: String::new(),
                    provider: r.get(0)?,
                    entity_type: r.get(1)?,
                    entity_id: r.get(2)?,
                    account_id: r.get(3)?,
                    operation: r.get(4)?,
                    payload_json: r.get(5)?,
                    created_at: String::new(),
                })
            },
        )
        .optional()?;
    let Some(mut row) = row else {
        return Ok(false);
    };
    if row.operation == OP_DELETE_TIME_BLOCK {
        row.operation = OUTBOX_OP_TIME_BLOCK.to_owned();
        row.payload_json = serde_json::json!({ "task_id": row.entity_id }).to_string();
    }
    let queued: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sync_outbox
         WHERE provider = ?1 AND account_id IS ?2 AND entity_id = ?3 AND operation = ?4
           AND status = 'pending';",
        params![row.provider, row.account_id, row.entity_id, row.operation],
        |r| r.get(0),
    )?;
    if !queued {
        row.id = Ulid::generate().to_string();
        row.created_at = fresh_stamp(conn)?;
        insert_outbox_raw(conn, &row)?;
    }
    Ok(true)
}

/// The remote status once status row `payload` (`status`, `last_error`) has gone out: what was
/// pushed, or what its queue pushes when it drains. `None` when the row never got that far
/// (pending, failed, skipped by configuration), so deleting it undoes it fully.
fn remote_status_after(
    conn: &Connection,
    payload: &serde_json::Value,
    status: &str,
    last_error: Option<&str>,
) -> Result<Option<serde_json::Value>, StoreError> {
    use crate::repo::sync::{COALESCED_INTO_PREFIX, SKIP_NET_NOOP};
    Ok(match (status, last_error) {
        ("in_flight", _) | ("completed", None) => Some(payload["to"].clone()),
        // A net no-op run left the remote where the run started, which is where its last op
        // (the one an undo takes back first) ended.
        ("completed", Some(SKIP_NET_NOOP)) => Some(payload["to"].clone()),
        ("completed", Some(e)) => match e.strip_prefix(COALESCED_INTO_PREFIX) {
            // The change rides on `keep`: the remote gets `keep`'s target. A compensating push
            // queued while `keep` is still pending coalesces with it into the net change.
            Some(keep) => conn
                .query_row(
                    "SELECT payload_json FROM sync_outbox
                     WHERE id = ?1 AND (status IN ('pending', 'in_flight')
                         OR (status = 'completed' AND last_error IS NULL));",
                    params![keep],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(|p| serde_json::from_str::<serde_json::Value>(&p))
                .transpose()?
                .map(|p| p["to"].clone()),
            None => None,
        },
        _ => None,
    })
}
