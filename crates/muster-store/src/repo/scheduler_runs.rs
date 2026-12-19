//! Background scheduler job-run log (`scheduler_runs`, migration 0008; ticket 15).
//!
//! The lease holder claims a run before starting a job. [`SchedulerRunsRepo::claim`] is a
//! single conditional `INSERT`, so a job claimed by one process inside a cadence window cannot
//! be claimed again by any process sharing the database until the window passes.

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::{opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Outcome recorded when a run finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Ok,
    Error,
    Skipped,
}

impl RunOutcome {
    /// Stored identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

/// One row of the job-run log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerRun {
    pub id: i64,
    pub job: String,
    pub holder: String,
    pub pid: i64,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// `running`, `ok`, `error` or `skipped`.
    pub outcome: String,
    pub detail: Option<String>,
}

/// Detail of a run closed because its process stopped before recording a finish.
pub const INTERRUPTED_DETAIL: &str = "interrupted: the process stopped before the run finished";

/// Repository for `scheduler_runs`.
pub struct SchedulerRunsRepo;

impl SchedulerRunsRepo {
    /// Claim a run of `job` unless one already started at or after `not_since`.
    ///
    /// Returns the new run id, or `None` when the job already ran inside the window.
    pub fn claim(
        conn: &Connection,
        job: &str,
        holder: &str,
        pid: u32,
        not_since: Timestamp,
        now: Timestamp,
    ) -> Result<Option<i64>, StoreError> {
        let changed = conn.execute(
            "INSERT INTO scheduler_runs (job, holder, pid, started_at)
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM scheduler_runs WHERE job = ?1 AND started_at >= ?5
             );",
            params![
                job,
                holder,
                i64::from(pid),
                ts_to_sql(now),
                ts_to_sql(not_since)
            ],
        )?;
        Ok((changed == 1).then(|| conn.last_insert_rowid()))
    }

    /// Like [`Self::claim`], but first closes runs of `job` still `running` that started before
    /// `stale_before` (their process stopped mid-call and never recorded a finish): they are
    /// marked `error` with detail [`INTERRUPTED_DETAIL`] and no longer count against the
    /// window, so the job is claimed again (P-106).
    pub fn claim_reclaiming_stale(
        conn: &Connection,
        job: &str,
        holder: &str,
        pid: u32,
        not_since: Timestamp,
        stale_before: Timestamp,
        now: Timestamp,
    ) -> Result<Option<i64>, StoreError> {
        conn.execute(
            "UPDATE scheduler_runs SET outcome = 'error', finished_at = ?3, detail = ?4
             WHERE job = ?1 AND outcome = 'running' AND started_at < ?2;",
            params![
                job,
                ts_to_sql(stale_before),
                ts_to_sql(now),
                INTERRUPTED_DETAIL
            ],
        )?;
        let changed = conn.execute(
            "INSERT INTO scheduler_runs (job, holder, pid, started_at)
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM scheduler_runs
                 WHERE job = ?1 AND started_at >= ?5
                   AND NOT (outcome = 'error' AND detail IS ?6)
             );",
            params![
                job,
                holder,
                i64::from(pid),
                ts_to_sql(now),
                ts_to_sql(not_since),
                INTERRUPTED_DETAIL
            ],
        )?;
        Ok((changed == 1).then(|| conn.last_insert_rowid()))
    }

    /// Start an unconditional `running` row for work done outside the scheduler (a TUI feed
    /// worker's scheduled refresh), finished later with [`Self::finish`] (ticket 28 P-53).
    pub fn start(
        conn: &Connection,
        job: &str,
        holder: &str,
        pid: u32,
        now: Timestamp,
    ) -> Result<i64, StoreError> {
        conn.execute(
            "INSERT INTO scheduler_runs (job, holder, pid, started_at) VALUES (?1, ?2, ?3, ?4);",
            params![job, holder, i64::from(pid), ts_to_sql(now)],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Whether a run of `job` started at or after `since` is still running (not finished).
    pub fn running_since(
        conn: &Connection,
        job: &str,
        since: Timestamp,
    ) -> Result<bool, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM scheduler_runs
             WHERE job = ?1 AND finished_at IS NULL AND started_at >= ?2;",
            params![job, ts_to_sql(since)],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Record an unconditional run (used for event-driven work such as fired reminders).
    pub fn record(
        conn: &Connection,
        job: &str,
        holder: &str,
        pid: u32,
        now: Timestamp,
        outcome: RunOutcome,
        detail: Option<&str>,
    ) -> Result<i64, StoreError> {
        conn.execute(
            "INSERT INTO scheduler_runs (job, holder, pid, started_at, finished_at, outcome, detail)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6);",
            params![
                job,
                holder,
                i64::from(pid),
                ts_to_sql(now),
                outcome.as_str(),
                detail
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Mark run `id` finished.
    pub fn finish(
        conn: &Connection,
        id: i64,
        outcome: RunOutcome,
        detail: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE scheduler_runs SET finished_at = ?2, outcome = ?3, detail = ?4 WHERE id = ?1;",
            params![id, ts_to_sql(now), outcome.as_str(), detail],
        )?;
        Ok(())
    }

    /// Most recent run of `job`, if any.
    pub fn last(conn: &Connection, job: &str) -> Result<Option<SchedulerRun>, StoreError> {
        conn.query_row(
            "SELECT id, job, holder, pid, started_at, finished_at, outcome, detail
             FROM scheduler_runs WHERE job = ?1 ORDER BY started_at DESC, id DESC LIMIT 1;",
            params![job],
            raw_row,
        )
        .optional()?
        .map(from_raw)
        .transpose()
    }

    /// Number of runs of `job` recorded in the log.
    pub fn count(conn: &Connection, job: &str) -> Result<u64, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM scheduler_runs WHERE job = ?1;",
            params![job],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// Most recent `limit` runs across all jobs, newest first.
    pub fn recent(conn: &Connection, limit: usize) -> Result<Vec<SchedulerRun>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, job, holder, pid, started_at, finished_at, outcome, detail
             FROM scheduler_runs ORDER BY started_at DESC, id DESC LIMIT ?1;",
        )?;
        let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], raw_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(from_raw(row?)?);
        }
        Ok(out)
    }

    /// Delete runs started before `before`. Returns rows removed.
    pub fn prune(conn: &Connection, before: Timestamp) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "DELETE FROM scheduler_runs WHERE started_at < ?1;",
            params![ts_to_sql(before)],
        )?)
    }
}

type RawRun = (
    i64,
    String,
    String,
    i64,
    String,
    Option<String>,
    String,
    Option<String>,
);

fn raw_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRun> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn from_raw(raw: RawRun) -> Result<SchedulerRun, StoreError> {
    let (id, job, holder, pid, started, finished, outcome, detail) = raw;
    Ok(SchedulerRun {
        id,
        job,
        holder,
        pid,
        started_at: ts_from_sql(&started, "scheduler_runs.started_at")?,
        finished_at: opt_ts_from_sql(finished, "scheduler_runs.finished_at")?,
        outcome,
        detail,
    })
}
