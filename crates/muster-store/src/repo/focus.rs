//! Persistent Focus / Pomodoro session state (SPEC §11 #1, §13.2 timer-aware quit).
//!
//! A [`FocusSession`] holds the countdown state (planned length, pause accounting) so a session
//! survives TUI exit, crashes and restarts. Worked time is logged in `time_entries` with
//! `source = 'focus'`: one entry per un-paused segment of a work session, so paused time is
//! never counted. At most one focus session is active (`ended_at IS NULL`) at a time, enforced
//! by a unique partial index.

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use muster_core::{TaskId, TimeEntrySource};
use rusqlite::{Connection, OptionalExtension, params};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::time_entries::TimeEntriesRepo;
use crate::repo::{BatchTx, opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Kind of Pomodoro session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusKind {
    /// Focused work on a task (logs `TimeEntry` rows with `source = focus`).
    Work,
    /// Short break between work sessions (no time logged).
    ShortBreak,
    /// Long break after every N work sessions (no time logged).
    LongBreak,
}

impl FocusKind {
    /// Stable SQL / display identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::ShortBreak => "short_break",
            Self::LongBreak => "long_break",
        }
    }

    /// Human label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Work => "Focus",
            Self::ShortBreak => "Short break",
            Self::LongBreak => "Long break",
        }
    }

    /// Whether this is a break session.
    #[must_use]
    pub const fn is_break(self) -> bool {
        !matches!(self, Self::Work)
    }
}

impl fmt::Display for FocusKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FocusKind {
    type Err = StoreError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "work" => Ok(Self::Work),
            "short_break" => Ok(Self::ShortBreak),
            "long_break" => Ok(Self::LongBreak),
            other => Err(StoreError::InvalidData {
                context: "focus_sessions.kind",
                reason: format!("unknown focus kind `{other}`"),
            }),
        }
    }
}

/// Persisted Focus / Pomodoro session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusSession {
    /// ULID string identifier.
    pub id: String,
    pub task_id: TaskId,
    pub kind: FocusKind,
    /// Planned length in seconds (grows when extended).
    pub planned_secs: i64,
    /// Completed work sessions in the current cycle before this one started.
    pub cycle_index: u32,
    pub started_at: Timestamp,
    /// Start of the current un-paused segment; `None` while paused.
    pub segment_start: Option<Timestamp>,
    /// Seconds accumulated by closed segments (paused time excluded).
    pub accumulated_secs: i64,
    pub ended_at: Option<Timestamp>,
    /// Whether the session was completed (vs. stopped early).
    pub completed: bool,
}

impl FocusSession {
    /// Whether the countdown is currently paused.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.segment_start.is_none()
    }

    /// Active (un-paused) seconds elapsed as of `now`.
    #[must_use]
    pub fn elapsed_secs(&self, now: Timestamp) -> i64 {
        let live = self
            .segment_start
            .map_or(0, |s| now.as_second().saturating_sub(s.as_second()).max(0));
        self.accumulated_secs.saturating_add(live)
    }

    /// Remaining seconds as of `now` (negative once the planned length is exceeded).
    #[must_use]
    pub fn remaining_secs(&self, now: Timestamp) -> i64 {
        self.planned_secs - self.elapsed_secs(now)
    }

    /// Wall-clock instant the planned length is reached, if the session is running.
    #[must_use]
    pub fn planned_end(&self) -> Option<Timestamp> {
        let seg = self.segment_start?;
        let left = (self.planned_secs - self.accumulated_secs).max(0);
        Timestamp::from_second(seg.as_second().saturating_add(left)).ok()
    }
}

const SELECT_COLUMNS: &str = "SELECT id, task_id, kind, planned_secs, cycle_index, started_at, \
     segment_start, accumulated_secs, ended_at, completed FROM focus_sessions";

fn map_row(row: &rusqlite::Row<'_>) -> Result<FocusSession, StoreError> {
    let task_str: String = row.get(1)?;
    let kind_str: String = row.get(2)?;
    let started: String = row.get(5)?;
    let segment: Option<String> = row.get(6)?;
    let ended: Option<String> = row.get(8)?;
    let cycle: i64 = row.get(4)?;
    Ok(FocusSession {
        id: row.get(0)?,
        task_id: TaskId::parse(&task_str)?,
        kind: FocusKind::from_str(&kind_str)?,
        planned_secs: row.get(3)?,
        cycle_index: u32::try_from(cycle).unwrap_or(0),
        started_at: ts_from_sql(&started, "focus_sessions.started_at")?,
        segment_start: opt_ts_from_sql(segment, "focus_sessions.segment_start")?,
        accumulated_secs: row.get(7)?,
        ended_at: opt_ts_from_sql(ended, "focus_sessions.ended_at")?,
        completed: row.get::<_, i64>(9)? != 0,
    })
}

fn write_state(conn: &Connection, s: &FocusSession) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE focus_sessions
         SET planned_secs = ?1, segment_start = ?2, accumulated_secs = ?3, ended_at = ?4,
             completed = ?5
         WHERE id = ?6;",
        params![
            s.planned_secs,
            s.segment_start.map(ts_to_sql),
            s.accumulated_secs,
            s.ended_at.map(ts_to_sql),
            i64::from(s.completed),
            s.id,
        ],
    )?;
    Ok(())
}

/// Close the open segment of `s` at `now`, folding its length into `accumulated_secs`.
fn close_segment(s: &mut FocusSession, now: Timestamp) {
    if let Some(seg) = s.segment_start.take() {
        let live = now.as_second().saturating_sub(seg.as_second()).max(0);
        s.accumulated_secs = s.accumulated_secs.saturating_add(live);
    }
}

/// End the active focus session (if any) at `batch.now()`, stopping its running work entry.
pub(crate) fn end_active_session(
    batch: &mut BatchTx<'_>,
    completed: bool,
) -> Result<Option<FocusSession>, StoreError> {
    let Some(mut session) = FocusRepo::active(batch.tx())? else {
        return Ok(None);
    };
    let now = batch.now();
    close_segment(&mut session, now);
    session.ended_at = Some(now);
    session.completed = completed;
    write_state(batch.tx(), &session)?;
    if session.kind == FocusKind::Work {
        stop_focus_entry(batch, session.task_id)?;
    }
    Ok(Some(session))
}

/// Stop the running entry if it is this session's focus entry.
/// Sub-minute (< 60s) focus segments are dropped so short sessions do not log `0m` rows.
fn stop_focus_entry(batch: &mut BatchTx<'_>, task_id: TaskId) -> Result<(), StoreError> {
    if let Some(running) = TimeEntriesRepo::get_running(batch.tx())?
        && running.task_id == task_id
        && running.source == TimeEntrySource::Focus
    {
        let secs = batch
            .now()
            .as_second()
            .saturating_sub(running.start.as_second())
            .max(0);
        if secs < 60 {
            TimeEntriesRepo::delete(batch, running.id)?;
        } else {
            TimeEntriesRepo::stop_running_entry(batch)?;
        }
    }
    Ok(())
}

/// Re-align focus-session state with `time_entries` after an undo / redo.
///
/// Session countdown state is not part of the `AuditLog`, so replaying a batch that stopped or
/// started a focus entry can leave the two out of step. Runs inside the undo / redo
/// transaction:
/// - a running `source = focus` entry with no active session re-opens the most recently ended,
///   uncompleted work session for that task (its live segment restarts at the entry's start);
///   with no such session the entry is kept as a plain `timer`, so no orphan focus timer remains;
/// - an active, un-paused work session whose focus entry is no longer running is ended where
///   that entry ended (or at `now`).
pub(crate) fn reconcile_after_history(conn: &Connection, now: Timestamp) -> Result<(), StoreError> {
    let running = TimeEntriesRepo::get_running(conn)?;
    let active = FocusRepo::active(conn)?;

    if let Some(mut session) = active {
        if session.kind != FocusKind::Work || session.is_paused() {
            return Ok(());
        }
        let has_entry = running
            .as_ref()
            .is_some_and(|r| r.task_id == session.task_id && r.source == TimeEntrySource::Focus);
        if has_entry {
            return Ok(());
        }
        let seg = session.segment_start;
        let end = segment_end(conn, session.task_id, seg)?.unwrap_or(now);
        close_segment(&mut session, end.max(seg.unwrap_or(end)));
        session.ended_at = Some(end.max(session.started_at));
        write_state(conn, &session)?;
        return Ok(());
    }

    let Some(entry) = running.filter(|r| r.source == TimeEntrySource::Focus) else {
        return Ok(());
    };
    let last: Option<FocusSession> = conn
        .query_row(
            &format!(
                "{SELECT_COLUMNS} WHERE task_id = ?1 AND kind = 'work' AND ended_at IS NOT NULL \
                 AND completed = 0 ORDER BY ended_at DESC, id DESC LIMIT 1;"
            ),
            params![entry.task_id.to_string()],
            |row| Ok(map_row(row)),
        )
        .optional()?
        .transpose()?;
    match last {
        Some(mut session) if session.ended_at.is_some_and(|e| e >= entry.start) => {
            // `close_segment` folded `[entry.start, ended_at)` into the total: take it back out.
            let ended = session.ended_at.unwrap_or(entry.start);
            let folded = ended
                .as_second()
                .saturating_sub(entry.start.as_second())
                .max(0);
            session.accumulated_secs = session.accumulated_secs.saturating_sub(folded).max(0);
            session.segment_start = Some(entry.start);
            session.ended_at = None;
            write_state(conn, &session)?;
        }
        _ => {
            conn.execute(
                "UPDATE time_entries SET source = 'timer' WHERE id = ?1;",
                params![entry.id.to_string()],
            )?;
        }
    }
    Ok(())
}

/// End of the focus entry that backs a session segment starting at `seg`, if it is closed.
fn segment_end(
    conn: &Connection,
    task_id: TaskId,
    seg: Option<Timestamp>,
) -> Result<Option<Timestamp>, StoreError> {
    let Some(seg) = seg else {
        return Ok(None);
    };
    let end: Option<Option<String>> = conn
        .query_row(
            "SELECT end_at FROM time_entries
             WHERE task_id = ?1 AND source = 'focus' AND start_at = ?2
             ORDER BY end_at DESC LIMIT 1;",
            params![task_id.to_string(), ts_to_sql(seg)],
            |row| row.get(0),
        )
        .optional()?;
    opt_ts_from_sql(end.flatten(), "time_entries.end_at")
}

/// Repository for persistent [`FocusSession`] state.
pub struct FocusRepo;

impl FocusRepo {
    /// Return the active focus session (`ended_at IS NULL`), if any.
    pub fn active(conn: &Connection) -> Result<Option<FocusSession>, StoreError> {
        conn.query_row(
            &format!("{SELECT_COLUMNS} WHERE ended_at IS NULL LIMIT 1;"),
            [],
            |row| Ok(map_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a session by ID.
    pub fn get(conn: &Connection, id: &str) -> Result<Option<FocusSession>, StoreError> {
        conn.query_row(
            &format!("{SELECT_COLUMNS} WHERE id = ?1;"),
            params![id],
            |row| Ok(map_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Start a new session at `batch.now()`.
    ///
    /// Ends any active session first. A work session starts a `source = focus` timer, which
    /// auto-stops any other running timer (single active timer invariant). A break stops any
    /// running timer.
    pub fn start(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        kind: FocusKind,
        planned_secs: i64,
        cycle_index: u32,
    ) -> Result<FocusSession, StoreError> {
        if planned_secs <= 0 {
            return Err(StoreError::InvalidData {
                context: "focus_sessions.planned_secs",
                reason: format!("planned length must be positive, got {planned_secs}"),
            });
        }
        end_active_session(batch, false)?;
        let now = batch.now();
        if kind == FocusKind::Work {
            TimeEntriesRepo::start(batch, task_id, TimeEntrySource::Focus, None)?;
        } else {
            TimeEntriesRepo::stop_running_entry(batch)?;
        }
        let session = FocusSession {
            id: Ulid::generate().to_string(),
            task_id,
            kind,
            planned_secs,
            cycle_index,
            started_at: now,
            segment_start: Some(now),
            accumulated_secs: 0,
            ended_at: None,
            completed: false,
        };
        batch.tx().execute(
            "INSERT INTO focus_sessions
                 (id, task_id, kind, planned_secs, cycle_index, started_at, segment_start,
                  accumulated_secs, ended_at, completed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL, 0);",
            params![
                session.id,
                task_id.to_string(),
                kind.as_str(),
                planned_secs,
                i64::from(cycle_index),
                ts_to_sql(now),
                ts_to_sql(now),
            ],
        )?;
        Ok(session)
    }

    /// Pause the active session (closing its logged work segment). No-op when already paused.
    pub fn pause(batch: &mut BatchTx<'_>) -> Result<Option<FocusSession>, StoreError> {
        let Some(mut session) = Self::active(batch.tx())? else {
            return Ok(None);
        };
        if session.is_paused() {
            return Ok(Some(session));
        }
        close_segment(&mut session, batch.now());
        write_state(batch.tx(), &session)?;
        if session.kind == FocusKind::Work {
            stop_focus_entry(batch, session.task_id)?;
        }
        Ok(Some(session))
    }

    /// Resume a paused session (opening a new logged work segment). No-op when running.
    pub fn resume(batch: &mut BatchTx<'_>) -> Result<Option<FocusSession>, StoreError> {
        let Some(mut session) = Self::active(batch.tx())? else {
            return Ok(None);
        };
        if !session.is_paused() {
            return Ok(Some(session));
        }
        session.segment_start = Some(batch.now());
        write_state(batch.tx(), &session)?;
        if session.kind == FocusKind::Work {
            TimeEntriesRepo::start(batch, session.task_id, TimeEntrySource::Focus, None)?;
        }
        Ok(Some(session))
    }

    /// Extend the active session's planned length by `secs`.
    pub fn extend(batch: &mut BatchTx<'_>, secs: i64) -> Result<Option<FocusSession>, StoreError> {
        let Some(mut session) = Self::active(batch.tx())? else {
            return Ok(None);
        };
        session.planned_secs = session.planned_secs.saturating_add(secs.max(0));
        write_state(batch.tx(), &session)?;
        Ok(Some(session))
    }

    /// End the active session at `batch.now()` (`completed = true` for a finished Pomodoro,
    /// `false` for an early stop). Work time is logged by the stopped focus entry.
    pub fn finish(
        batch: &mut BatchTx<'_>,
        completed: bool,
    ) -> Result<Option<FocusSession>, StoreError> {
        end_active_session(batch, completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DEFAULT_WORKSPACE_SLUG, NewTask, Store, TasksRepo, WorkspacesRepo};
    use muster_core::AuditActor;

    #[test]
    fn b25_sub_minute_focus_segment_is_dropped() {
        let mut store = Store::open_in_memory().unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
            .unwrap()
            .unwrap()
            .id;
        let t0 = Timestamp::from_second(1_797_206_400).unwrap();
        let task_id = store
            .batch(AuditActor::User, t0, |b| {
                TasksRepo::create(b, NewTask::new("Focus task", ws))
            })
            .unwrap()
            .0
            .id;

        // 20-second segment: should be dropped on finish (no 0m row).
        store
            .batch(AuditActor::User, t0, |b| {
                FocusRepo::start(b, task_id, FocusKind::Work, 25 * 60, 0)
            })
            .unwrap();
        let t20 = Timestamp::from_second(t0.as_second() + 20).unwrap();
        store
            .batch(AuditActor::User, t20, |b| FocusRepo::finish(b, false))
            .unwrap();
        let entries = TimeEntriesRepo::list_by_task(store.connection(), task_id).unwrap();
        assert!(
            entries.is_empty(),
            "sub-minute focus segment should be dropped, got {entries:?}"
        );

        // 90-second segment: should be kept.
        let t100 = Timestamp::from_second(t0.as_second() + 100).unwrap();
        store
            .batch(AuditActor::User, t100, |b| {
                FocusRepo::start(b, task_id, FocusKind::Work, 25 * 60, 0)
            })
            .unwrap();
        let t190 = Timestamp::from_second(t100.as_second() + 90).unwrap();
        store
            .batch(AuditActor::User, t190, |b| FocusRepo::finish(b, true))
            .unwrap();
        let entries = TimeEntriesRepo::list_by_task(store.connection(), task_id).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].end.unwrap().as_second() - entries[0].start.as_second(),
            90
        );
    }
}
