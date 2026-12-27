//! Calendar Event repository with FTS5 search and transactional audit logging (§5.6, §8).

use jiff::Timestamp;
use muster_core::{
    Event, EventAttendee, EventId, EventStatus, EventTransparency, TaskId, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{
    BatchTx, event_status_from_sql, event_status_to_sql, event_transparency_from_sql,
    event_transparency_to_sql, fts_match_count_sql, ts_from_sql, ts_to_sql, workspace_ids_json,
};

pub const ENTITY_EVENT: &str = "event";

/// `NOT EXISTS` condition behind the two rules below; `$scope` narrows which copies count.
macro_rules! not_shadowed_sql {
    ($scope:literal) => {
        concat!(
            "NOT EXISTS (
    SELECT 1 FROM events d
    JOIN calendars dc ON dc.id = d.calendar_id
    JOIN calendars ec ON ec.id = e.calendar_id
    WHERE d.provider_id = e.provider_id AND d.id <> e.id
      AND dc.provider = ec.provider AND dc.external_id = ec.external_id
      AND dc.id <> ec.id",
            $scope,
            "
      AND (d.visible > e.visible OR (d.visible = e.visible AND d.calendar_id < e.calendar_id)))"
        )
    };
}

/// SQL condition on events alias `e`: false for a mirror row shadowed by another account's
/// copy of the same event (same provider, same remote calendar id, same remote event id), so a
/// calendar shared by two signed-in accounts shows each event once. A visible copy wins over a
/// hidden one; otherwise the copy with the smaller local calendar id.
pub(crate) const NOT_SHADOWED_MIRROR_SQL: &str = not_shadowed_sql!("");

/// SQL condition on events alias `e`: the event belongs to one of the workspaces in the JSON id
/// array bound to `?1` ([`workspace_ids_json`]) and is not shadowed by a copy in one of them. A
/// copy in any other workspace is ignored, as if it did not exist.
pub(crate) const WITHIN_WORKSPACES_SQL: &str = concat!(
    "e.workspace_id IN (SELECT value FROM json_each(?1)) AND ",
    not_shadowed_sql!("\n      AND d.workspace_id IN (SELECT value FROM json_each(?1))")
);

pub(crate) const EVENT_SELECT_COLS: &str = "
    e.id, e.workspace_id, e.calendar_id, e.provider_id, e.etag, e.title,
    e.start_at, e.end_at, e.all_day, e.location, e.meet_url, e.attendees_json,
    e.status, e.transparency, e.blocks_planner, e.linked_task_id, e.updated_at, e.visible
";

pub(crate) fn map_event_row(row: &rusqlite::Row<'_>) -> Result<Event, StoreError> {
    let id_str: String = row.get(0)?;
    let ws_str: String = row.get(1)?;
    let calendar_id: String = row.get(2)?;
    let provider_id: String = row.get(3)?;
    let etag: Option<String> = row.get(4)?;
    let title: String = row.get(5)?;
    let start_str: String = row.get(6)?;
    let end_str: String = row.get(7)?;
    let all_day: i64 = row.get(8)?;
    let location: Option<String> = row.get(9)?;
    let meet_url: Option<String> = row.get(10)?;
    let attendees_json: String = row.get(11)?;
    let status_str: String = row.get(12)?;
    let transparency_str: String = row.get(13)?;
    let blocks_planner: i64 = row.get(14)?;
    let linked_task_str: Option<String> = row.get(15)?;
    let updated_str: String = row.get(16)?;
    let visible: i64 = row.get(17)?;

    let attendees: Vec<EventAttendee> = serde_json::from_str(&attendees_json)?;

    Ok(Event {
        id: EventId::parse(&id_str)?,
        workspace_id: WorkspaceId::parse(&ws_str)?,
        calendar_id,
        provider_id,
        etag,
        title,
        start: ts_from_sql(&start_str, "events.start_at")?,
        end: ts_from_sql(&end_str, "events.end_at")?,
        all_day: all_day != 0,
        location,
        meet_url,
        attendees,
        status: event_status_from_sql(&status_str)?,
        transparency: event_transparency_from_sql(&transparency_str)?,
        blocks_planner: blocks_planner != 0,
        linked_task_id: linked_task_str.map(|s| TaskId::parse(&s)).transpose()?,
        updated_at: ts_from_sql(&updated_str, "events.updated_at")?,
        visible: visible != 0,
    })
}

pub(crate) fn insert_event_raw(conn: &Connection, event: &Event) -> Result<(), StoreError> {
    let attendees_json = serde_json::to_string(&event.attendees)?;
    conn.execute(
        "INSERT INTO events (
            id, workspace_id, calendar_id, provider_id, etag, title,
            start_at, end_at, all_day, location, meet_url, attendees_json,
            status, transparency, blocks_planner, linked_task_id, updated_at, visible
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17, ?18
        );",
        params![
            event.id.to_string(),
            event.workspace_id.to_string(),
            event.calendar_id,
            event.provider_id,
            event.etag,
            event.title,
            ts_to_sql(event.start),
            ts_to_sql(event.end),
            i64::from(event.all_day),
            event.location,
            event.meet_url,
            attendees_json,
            event_status_to_sql(event.status),
            event_transparency_to_sql(event.transparency),
            i64::from(event.blocks_planner),
            event.linked_task_id.map(|t| t.to_string()),
            ts_to_sql(event.updated_at),
            i64::from(event.visible),
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_event_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM events WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_event_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now_str = ts_to_sql(now);
    match field {
        "workspace_id" => {
            let v: WorkspaceId = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.to_string(), now_str, id],
            )?;
        }
        "calendar_id" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET calendar_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "provider_id" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET provider_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "etag" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET etag = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "title" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET title = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "start" => {
            let v: Timestamp = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET start_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![ts_to_sql(v), now_str, id],
            )?;
        }
        "end" => {
            let v: Timestamp = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET end_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![ts_to_sql(v), now_str, id],
            )?;
        }
        "all_day" => {
            let v: bool = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET all_day = ?1, updated_at = ?2 WHERE id = ?3;",
                params![i64::from(v), now_str, id],
            )?;
        }
        "location" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET location = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "meet_url" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET meet_url = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "attendees" => {
            let v: Vec<EventAttendee> = serde_json::from_str(value_json)?;
            let j = serde_json::to_string(&v)?;
            conn.execute(
                "UPDATE events SET attendees_json = ?1, updated_at = ?2 WHERE id = ?3;",
                params![j, now_str, id],
            )?;
        }
        "status" => {
            let v: EventStatus = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET status = ?1, updated_at = ?2 WHERE id = ?3;",
                params![event_status_to_sql(v), now_str, id],
            )?;
        }
        "transparency" => {
            let v: EventTransparency = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET transparency = ?1, updated_at = ?2 WHERE id = ?3;",
                params![event_transparency_to_sql(v), now_str, id],
            )?;
        }
        "blocks_planner" => {
            let v: bool = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET blocks_planner = ?1, updated_at = ?2 WHERE id = ?3;",
                params![i64::from(v), now_str, id],
            )?;
        }
        "linked_task_id" => {
            let v: Option<TaskId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE events SET linked_task_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|t| t.to_string()), now_str, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "events",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for mirrored calendar [`Event`] entities.
pub struct EventsRepo;

impl EventsRepo {
    /// Fetch an event by ID.
    pub fn get(conn: &Connection, id: EventId) -> Result<Option<Event>, StoreError> {
        let sql = format!("SELECT {EVENT_SELECT_COLS} FROM events e WHERE e.id = ?1;");
        conn.query_row(&sql, params![id.to_string()], |row| Ok(map_event_row(row)))
            .optional()?
            .transpose()
    }

    /// List visible events overlapping `[range_start, range_end]` ordered by `start_at ASC`
    /// (events of calendars with `visible = false` are hidden from display read paths).
    pub fn list_range(
        conn: &Connection,
        range_start: Timestamp,
        range_end: Timestamp,
    ) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS}
             FROM events e
             WHERE e.end_at >= ?1 AND e.start_at <= ?2 AND e.visible = 1
               AND {NOT_SHADOWED_MIRROR_SQL}
             ORDER BY e.start_at ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![ts_to_sql(range_start), ts_to_sql(range_end)],
            |row| Ok(map_event_row(row)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Full-text search across event `title` and `location` via `events_fts` (FTS5).
    pub fn search_fts(conn: &Connection, query: &str) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS}
             FROM events_fts
             JOIN events e ON e.rowid = events_fts.rowid
             WHERE events_fts MATCH ?1 AND {NOT_SHADOWED_MIRROR_SQL}
             ORDER BY bm25(events_fts) ASC, e.start_at ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![query], |row| Ok(map_event_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// [`Self::list_range`] as if `workspaces` were the only ones: their events, with copies of
    /// a shared calendar counted among them alone.
    pub fn list_range_within(
        conn: &Connection,
        workspaces: &[WorkspaceId],
        range_start: Timestamp,
        range_end: Timestamp,
    ) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS}
             FROM events e
             WHERE {WITHIN_WORKSPACES_SQL}
               AND e.end_at >= ?2 AND e.start_at <= ?3 AND e.visible = 1
             ORDER BY e.start_at ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![
                workspace_ids_json(workspaces)?,
                ts_to_sql(range_start),
                ts_to_sql(range_end)
            ],
            |row| Ok(map_event_row(row)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// [`Self::search_fts`] as if `workspaces` were the only ones. Ordered by the number of
    /// matches in the title, then in the location, then by start: `bm25` weighs words by how
    /// often every indexed event uses them, which would let other workspaces move the hits.
    pub fn search_fts_within(
        conn: &Connection,
        workspaces: &[WorkspaceId],
        query: &str,
    ) -> Result<Vec<Event>, StoreError> {
        let sql = format!(
            "SELECT {EVENT_SELECT_COLS}
             FROM events_fts
             JOIN events e ON e.rowid = events_fts.rowid
             WHERE events_fts MATCH ?2 AND {WITHIN_WORKSPACES_SQL}
             ORDER BY {} DESC, {} DESC, e.start_at ASC, e.id ASC;",
            fts_match_count_sql("events_fts", 0, "e.title"),
            fts_match_count_sql("events_fts", 1, "e.location"),
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![workspace_ids_json(workspaces)?, query], |row| {
            Ok(map_event_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create an event inside `batch` with audit logging.
    pub fn create(batch: &mut BatchTx<'_>, event: &Event) -> Result<Event, StoreError> {
        let mut next = event.clone();
        next.updated_at = batch.now();
        insert_event_raw(batch.tx(), &next)?;
        crate::repo::calendar_sync::on_event_written(batch, &next, false)?;
        let snapshot = serde_json::to_string(&next)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_EVENT,
            &next.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(next)
    }

    /// Update an event inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Event) -> Result<Event, StoreError> {
        crate::repo::calendar_sync::guard_event_edit(batch, updated.id)?;
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_EVENT,
            id: updated.id.to_string(),
        })?;
        let mut next = updated.clone();
        next.updated_at = batch.now();

        let id_str = next.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        let attendees_json = serde_json::to_string(&next.attendees)?;
        tx.execute(
            "UPDATE events SET
                workspace_id = ?1, calendar_id = ?2, provider_id = ?3, etag = ?4, title = ?5,
                start_at = ?6, end_at = ?7, all_day = ?8, location = ?9, meet_url = ?10,
                attendees_json = ?11, status = ?12, transparency = ?13, blocks_planner = ?14,
                linked_task_id = ?15, updated_at = ?16, visible = ?18
             WHERE id = ?17;",
            params![
                next.workspace_id.to_string(),
                next.calendar_id,
                next.provider_id,
                next.etag,
                next.title,
                ts_to_sql(next.start),
                ts_to_sql(next.end),
                i64::from(next.all_day),
                next.location,
                next.meet_url,
                attendees_json,
                event_status_to_sql(next.status),
                event_transparency_to_sql(next.transparency),
                i64::from(next.blocks_planner),
                next.linked_task_id.map(|t| t.to_string()),
                ts_to_sql(now),
                &id_str,
                i64::from(next.visible),
            ],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "workspace_id",
            &existing.workspace_id,
            &next.workspace_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "calendar_id",
            &existing.calendar_id,
            &next.calendar_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "provider_id",
            &existing.provider_id,
            &next.provider_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "etag",
            &existing.etag,
            &next.etag,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "title",
            &existing.title,
            &next.title,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "start",
            &existing.start,
            &next.start,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "end",
            &existing.end,
            &next.end,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "all_day",
            &existing.all_day,
            &next.all_day,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "location",
            &existing.location,
            &next.location,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "meet_url",
            &existing.meet_url,
            &next.meet_url,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "attendees",
            &existing.attendees,
            &next.attendees,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "status",
            &existing.status,
            &next.status,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "transparency",
            &existing.transparency,
            &next.transparency,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "blocks_planner",
            &existing.blocks_planner,
            &next.blocks_planner,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_EVENT,
            &id_str,
            "linked_task_id",
            &existing.linked_task_id,
            &next.linked_task_id,
            &actor,
            now,
        )?;

        crate::repo::calendar_sync::on_event_written(batch, &next, false)?;
        Ok(next)
    }

    /// Delete an event inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: EventId) -> Result<(), StoreError> {
        crate::repo::calendar_sync::guard_event_edit(batch, id)?;
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_EVENT,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_event_raw(batch.tx(), &id_str)?;
        crate::repo::calendar_sync::on_event_written(batch, &existing, true)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_EVENT,
            &id_str,
            AUDIT_FIELD_DELETE,
            Some(snapshot),
            None,
            batch.actor(),
            batch.now(),
        )?;
        Ok(())
    }
}
