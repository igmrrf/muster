//! Daily rollover job for non-recurring `scheduled_for` tasks (§6.7).
//!
//! Candidate selection and mutation rules live in `muster_core::rollover`; this module
//! applies them transactionally with per-field `AuditLog` entries. Running it more than once
//! for the same `today` is a no-op.

use jiff::civil::Date;
use muster_core::{Task, TaskId, apply_rollover, needs_rollover_review};
use rusqlite::{Connection, params};

use crate::error::StoreError;
use crate::repo::tasks::TasksRepo;
use crate::repo::{BatchTx, date_to_sql};

/// Result of one rollover run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolloverReport {
    /// Date tasks were rolled forward to.
    pub today: Option<Date>,
    /// Tasks whose `scheduled_for` moved to `today` (and `rollover_count` incremented).
    pub rolled: Vec<TaskId>,
}

fn candidate_ids(conn: &Connection, today: Date) -> Result<Vec<TaskId>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id FROM tasks
         WHERE series_id IS NULL AND deleted_at IS NULL
           AND status NOT IN ('done', 'cancelled')
           AND scheduled_for IS NOT NULL AND scheduled_for < ?1
         ORDER BY position ASC, created_at ASC;",
    )?;
    let rows = stmt.query_map(params![date_to_sql(today)], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for raw in rows {
        out.push(TaskId::parse(&raw?)?);
    }
    Ok(out)
}

/// Roll every eligible task forward to `today` inside `batch`.
///
/// Only unfinished, non-deleted, **non-recurring** tasks with `scheduled_for < today` move;
/// `rollover_count` increments by one and `due_at` is never touched.
pub fn run_daily_rollover(
    batch: &mut BatchTx<'_>,
    today: Date,
) -> Result<RolloverReport, StoreError> {
    let mut rolled = Vec::new();
    for id in candidate_ids(batch.tx(), today)? {
        let Some(mut task) = TasksRepo::get(batch.tx(), id)? else {
            continue;
        };
        if apply_rollover(&mut task, today) {
            TasksRepo::update(batch, &task)?;
            rolled.push(id);
        }
    }
    Ok(RolloverReport {
        today: Some(today),
        rolled,
    })
}

/// Open tasks that have rolled over at least `ROLLOVER_REVIEW_THRESHOLD` (3) times and are
/// flagged for the Shutdown review, most-rolled first.
pub fn list_rollover_review(conn: &Connection) -> Result<Vec<Task>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id FROM tasks
         WHERE deleted_at IS NULL AND status NOT IN ('done', 'cancelled') AND rollover_count >= ?1
         ORDER BY rollover_count DESC, position ASC;",
    )?;
    let rows = stmt.query_map(params![muster_core::ROLLOVER_REVIEW_THRESHOLD], |row| {
        row.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for raw in rows {
        if let Some(t) = TasksRepo::get(conn, TaskId::parse(&raw?)?)?
            && needs_rollover_review(&t)
        {
            out.push(t);
        }
    }
    Ok(out)
}
