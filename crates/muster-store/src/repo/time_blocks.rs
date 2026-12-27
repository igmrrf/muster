//! Time-block queries and audited mutations for the Today timeline and local Calendar
//! (create at cursor slot, move, resize; §6.3, §8.1). Every mutation runs inside a
//! [`BatchTx`] so it is recorded in the `AuditLog` and undoable with `u`.

use jiff::Timestamp;
use muster_core::{
    DomainError, Event, EventId, EventStatus, EventTransparency, Interval, Task, TaskId, TimeEntry,
    WorkspaceId,
};
use rusqlite::{Connection, params};

use crate::error::StoreError;
use crate::repo::events::{EVENT_SELECT_COLS, EventsRepo, map_event_row};
use crate::repo::tasks::{NewTask, TasksRepo};
use crate::repo::time_entries::map_time_entry_row;
use crate::repo::{BatchTx, ts_to_sql, workspace_ids_json};

/// `calendar_id` used for events created locally in Muster (not mirrored from a provider).
pub const LOCAL_CALENDAR_ID: &str = "local";

/// Input for a locally created calendar event block.
#[derive(Debug, Clone)]
pub struct NewLocalEvent {
    pub workspace_id: WorkspaceId,
    pub title: String,
    pub block: Interval,
    pub meet_url: Option<String>,
}

/// Repository for time-block reads and audited start/end mutations.
pub struct TimeBlocksRepo;

impl TimeBlocksRepo {
    /// All events ordered by `start_at ASC` (local stores are small; views filter in memory).
    /// A calendar shared by two accounts contributes each event once.
    pub fn list_events(conn: &Connection) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS} FROM events e WHERE {} ORDER BY e.start_at ASC;",
            crate::repo::events::NOT_SHADOWED_MIRROR_SQL
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| Ok(map_event_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// [`Self::list_events`] as if `workspaces` were the only ones: their events, with copies of
    /// a shared calendar counted among them alone.
    pub fn list_events_within(
        conn: &Connection,
        workspaces: &[WorkspaceId],
    ) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS} FROM events e WHERE {} ORDER BY e.start_at ASC;",
            crate::repo::events::WITHIN_WORKSPACES_SQL
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![workspace_ids_json(workspaces)?], |row| {
            Ok(map_event_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Events overlapping the half-open window `[from, to)`, ordered by `start_at ASC`
    /// (the TUI snapshot loads a bounded window instead of every event row). A calendar
    /// shared by two accounts contributes each event once, as in [`Self::list_events`].
    pub fn list_events_between(
        conn: &Connection,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS} FROM events e
             WHERE e.end_at > ?1 AND e.start_at < ?2 AND {}
             ORDER BY e.start_at ASC;",
            crate::repo::events::NOT_SHADOWED_MIRROR_SQL
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![ts_to_sql(from), ts_to_sql(to)], |row| {
            Ok(map_event_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Time entries that started at or after `since`, ordered by `start_at ASC`
    /// (logged focus totals and the Year heatmap).
    pub fn list_time_entries_since(
        conn: &Connection,
        since: Timestamp,
    ) -> Result<Vec<TimeEntry>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, task_id, start_at, end_at, source, note
             FROM time_entries
             WHERE start_at >= ?1
             ORDER BY start_at ASC;",
        )?;
        let rows = stmt.query_map(params![ts_to_sql(since)], |row| Ok(map_time_entry_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a local event block (`a` at the cursor slot).
    pub fn create_local_event(
        batch: &mut BatchTx<'_>,
        input: &NewLocalEvent,
    ) -> Result<Event, StoreError> {
        let title = input.title.trim();
        if title.is_empty() {
            return Err(DomainError::EmptyField {
                entity: "Event",
                field: "title",
            }
            .into());
        }
        let block = Interval::new(input.block.start, input.block.end)?;
        let id = EventId::new();
        // A workspace bound to a Google account creates the event on its writable target
        // calendar; the outbox pushes it (§8.2 "Plain events"). Otherwise it stays local.
        let target =
            crate::repo::calendar_sync::plain_event_target(batch.tx(), input.workspace_id)?;
        let event = Event {
            id,
            workspace_id: input.workspace_id,
            calendar_id: target.map_or_else(|| LOCAL_CALENDAR_ID.to_owned(), |c| c.id),
            provider_id: id.to_string(),
            etag: None,
            title: title.to_owned(),
            start: block.start,
            end: block.end,
            all_day: false,
            location: None,
            meet_url: input.meet_url.clone(),
            attendees: Vec::new(),
            status: EventStatus::Confirmed,
            transparency: EventTransparency::Opaque,
            blocks_planner: true,
            linked_task_id: None,
            updated_at: batch.now(),
            visible: true,
        };
        EventsRepo::create(batch, &event)
    }

    /// Create a time-blocked task (`a` with a `t:` prefix) scheduled on `block`.
    pub fn create_task_block(
        batch: &mut BatchTx<'_>,
        workspace_id: WorkspaceId,
        title: &str,
        block: Interval,
        scheduled_for: jiff::civil::Date,
    ) -> Result<Task, StoreError> {
        let block = Interval::new(block.start, block.end)?;
        let mut input = NewTask::new(title.trim(), workspace_id);
        input.status = muster_core::TaskStatus::Todo;
        input.start_at = Some(block.start);
        input.end_at = Some(block.end);
        input.scheduled_for = Some(scheduled_for);
        input.estimate_min = u32::try_from(block.duration_min()).ok();
        TasksRepo::create(batch, input)
    }

    /// Move / resize an event block; rejects `end <= start` (all-day events are not movable).
    pub fn set_event_block(
        batch: &mut BatchTx<'_>,
        id: EventId,
        block: Interval,
    ) -> Result<Event, StoreError> {
        let block = Interval::new(block.start, block.end)?;
        let mut event = EventsRepo::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: crate::repo::events::ENTITY_EVENT,
            id: id.to_string(),
        })?;
        if event.all_day {
            return Err(DomainError::InvalidTimeBlock {
                reason: "all-day events cannot be moved or resized as time blocks".to_owned(),
            }
            .into());
        }
        event.start = block.start;
        event.end = block.end;
        EventsRepo::update(batch, &event)
    }

    /// Move / resize a task time block (`start_at` / `end_at`), optionally re-scheduling its day.
    pub fn set_task_block(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        block: Interval,
        scheduled_for: Option<jiff::civil::Date>,
    ) -> Result<Task, StoreError> {
        let block = Interval::new(block.start, block.end)?;
        let mut task = TasksRepo::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: crate::repo::tasks::ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.start_at = Some(block.start);
        task.end_at = Some(block.end);
        if scheduled_for.is_some() {
            task.scheduled_for = scheduled_for;
        }
        TasksRepo::update(batch, &task)
    }
}
