//! TimeEntry repository with transactional audit logging (§5.6).

use jiff::Timestamp;
use muster_core::{TaskId, TimeEntry, TimeEntryId, TimeEntrySource};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{
    BatchTx, opt_ts_from_sql, time_entry_source_from_sql, time_entry_source_to_sql, ts_from_sql,
    ts_to_sql,
};

pub const ENTITY_TIME_ENTRY: &str = "time_entry";

const SELECT_COLUMNS: &str = "SELECT id, task_id, start_at, end_at, source, note FROM time_entries";

/// Reject entries whose `end` precedes `start`.
fn validate_entry(entry: &TimeEntry) -> Result<(), StoreError> {
    if let Some(end) = entry.end
        && end < entry.start
    {
        return Err(StoreError::InvalidData {
            context: "time_entries",
            reason: format!(
                "time entry `{}` ends ({end}) before it starts ({})",
                entry.id, entry.start
            ),
        });
    }
    Ok(())
}

pub(crate) fn map_time_entry_row(row: &rusqlite::Row<'_>) -> Result<TimeEntry, StoreError> {
    let id_str: String = row.get(0)?;
    let task_str: String = row.get(1)?;
    let start_str: String = row.get(2)?;
    let end_str: Option<String> = row.get(3)?;
    let source_str: String = row.get(4)?;
    let note: Option<String> = row.get(5)?;

    Ok(TimeEntry {
        id: TimeEntryId::parse(&id_str)?,
        task_id: TaskId::parse(&task_str)?,
        start: ts_from_sql(&start_str, "time_entries.start_at")?,
        end: opt_ts_from_sql(end_str, "time_entries.end_at")?,
        source: time_entry_source_from_sql(&source_str)?,
        note,
    })
}

pub(crate) fn insert_time_entry_raw(
    conn: &Connection,
    entry: &TimeEntry,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO time_entries (id, task_id, start_at, end_at, source, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
        params![
            entry.id.to_string(),
            entry.task_id.to_string(),
            ts_to_sql(entry.start),
            entry.end.map(ts_to_sql),
            time_entry_source_to_sql(entry.source),
            entry.note,
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_time_entry_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM time_entries WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_time_entry_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
) -> Result<(), StoreError> {
    match field {
        "task_id" => {
            let v: TaskId = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE time_entries SET task_id = ?1 WHERE id = ?2;",
                params![v.to_string(), id],
            )?;
        }
        "start" => {
            let v: Timestamp = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE time_entries SET start_at = ?1 WHERE id = ?2;",
                params![ts_to_sql(v), id],
            )?;
        }
        "end" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE time_entries SET end_at = ?1 WHERE id = ?2;",
                params![v.map(ts_to_sql), id],
            )?;
        }
        "source" => {
            let v: TimeEntrySource = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE time_entries SET source = ?1 WHERE id = ?2;",
                params![time_entry_source_to_sql(v), id],
            )?;
        }
        "note" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE time_entries SET note = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "time_entries",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Duration of `entry` in whole seconds; a running entry counts up to `now`.
#[must_use]
pub fn entry_secs(entry: &TimeEntry, now: Timestamp) -> i64 {
    let end = entry.end.unwrap_or(now);
    end.as_second()
        .saturating_sub(entry.start.as_second())
        .max(0)
}

/// Repository for [`TimeEntry`] entities.
pub struct TimeEntriesRepo;

impl TimeEntriesRepo {
    /// Fetch a time entry by ID.
    pub fn get(conn: &Connection, id: TimeEntryId) -> Result<Option<TimeEntry>, StoreError> {
        conn.query_row(
            "SELECT id, task_id, start_at, end_at, source, note FROM time_entries WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_time_entry_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all time entries for `task_id` ordered by `start_at ASC`.
    pub fn list_by_task(conn: &Connection, task_id: TaskId) -> Result<Vec<TimeEntry>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, task_id, start_at, end_at, source, note
             FROM time_entries
             WHERE task_id = ?1
             ORDER BY start_at ASC;",
        )?;
        let rows = stmt.query_map(params![task_id.to_string()], |row| {
            Ok(map_time_entry_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Return the currently running time entry (`end_at IS NULL`), if any.
    pub fn get_running(conn: &Connection) -> Result<Option<TimeEntry>, StoreError> {
        conn.query_row(
            "SELECT id, task_id, start_at, end_at, source, note
             FROM time_entries
             WHERE end_at IS NULL
             ORDER BY start_at DESC
             LIMIT 1;",
            [],
            |row| Ok(map_time_entry_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Create a time entry inside `batch` with audit logging.
    ///
    /// Enforces the single-active-timer invariant: creating a running entry (`end == None`)
    /// first stops any other running entry at `entry.start` (or `batch.now()` if later).
    pub fn create(batch: &mut BatchTx<'_>, entry: &TimeEntry) -> Result<TimeEntry, StoreError> {
        validate_entry(entry)?;
        if entry.end.is_none()
            && let Some(mut running) = Self::get_running(batch.tx())?
            && running.id != entry.id
        {
            let stop_at = entry.start.max(running.start);
            running.end = Some(stop_at);
            let stopped = Self::update(batch, &running)?;
            crate::repo::worklogs::WorklogsRepo::on_entry_stopped(batch, &stopped)?;
        }
        insert_time_entry_raw(batch.tx(), entry)?;
        let snapshot = serde_json::to_string(entry)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TIME_ENTRY,
            &entry.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(entry.clone())
    }

    /// Update a time entry inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &TimeEntry) -> Result<TimeEntry, StoreError> {
        validate_entry(updated)?;
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TIME_ENTRY,
            id: updated.id.to_string(),
        })?;
        let id_str = updated.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        tx.execute(
            "UPDATE time_entries SET task_id = ?1, start_at = ?2, end_at = ?3, source = ?4, note = ?5
             WHERE id = ?6;",
            params![
                updated.task_id.to_string(),
                ts_to_sql(updated.start),
                updated.end.map(ts_to_sql),
                time_entry_source_to_sql(updated.source),
                updated.note,
                &id_str,
            ],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_TIME_ENTRY,
            &id_str,
            "task_id",
            &existing.task_id,
            &updated.task_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TIME_ENTRY,
            &id_str,
            "start",
            &existing.start,
            &updated.start,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TIME_ENTRY,
            &id_str,
            "end",
            &existing.end,
            &updated.end,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TIME_ENTRY,
            &id_str,
            "source",
            &existing.source,
            &updated.source,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TIME_ENTRY,
            &id_str,
            "note",
            &existing.note,
            &updated.note,
            &actor,
            now,
        )?;

        Ok(updated.clone())
    }

    /// Stop the currently running time entry (if any) at `batch.now()`, and end any active
    /// focus session (its elapsed time is already logged by the stopped entry).
    pub fn stop_running(batch: &mut BatchTx<'_>) -> Result<Option<TimeEntry>, StoreError> {
        let before = Self::get_running(batch.tx())?;
        crate::repo::focus::end_active_session(batch, false)?;
        if let Some(stopped) = Self::stop_running_entry(batch)? {
            return Ok(Some(stopped));
        }
        // The focus session may already have stopped its own entry.
        match before {
            Some(entry) => Self::get(batch.tx(), entry.id),
            None => Ok(None),
        }
    }

    /// Stop only the running time entry (no focus-session bookkeeping).
    pub(crate) fn stop_running_entry(
        batch: &mut BatchTx<'_>,
    ) -> Result<Option<TimeEntry>, StoreError> {
        let Some(mut running) = Self::get_running(batch.tx())? else {
            return Ok(None);
        };
        running.end = Some(batch.now().max(running.start));
        let stopped = Self::update(batch, &running)?;
        // Ticket 20: queue a worklog push for linked tasks (`push_worklogs = true`).
        crate::repo::worklogs::WorklogsRepo::on_entry_stopped(batch, &stopped)?;
        Ok(Some(stopped))
    }

    /// Start a running timer for `task_id` at `batch.now()`.
    ///
    /// Auto-stops any previously running entry so at most one timer runs at a time. Starting a
    /// non-focus timer also ends any active focus session.
    pub fn start(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        source: TimeEntrySource,
        note: Option<String>,
    ) -> Result<TimeEntry, StoreError> {
        if source != TimeEntrySource::Focus {
            crate::repo::focus::end_active_session(batch, false)?;
        }
        Self::stop_running_entry(batch)?;
        let entry = TimeEntry {
            id: TimeEntryId::new(),
            task_id,
            start: batch.now(),
            end: None,
            source,
            note,
        };
        Self::create(batch, &entry)
    }

    /// List entries overlapping the half-open window `[from, to)`, ordered by start.
    /// Running entries are included when they started before `to`.
    pub fn list_overlapping(
        conn: &Connection,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<TimeEntry>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "{SELECT_COLUMNS}
             WHERE start_at < ?2 AND (end_at IS NULL OR end_at > ?1)
             ORDER BY start_at ASC, id ASC;"
        ))?;
        let rows = stmt.query_map(params![ts_to_sql(from), ts_to_sql(to)], |row| {
            Ok(map_time_entry_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Total tracked seconds per task across all entries; running entries count up to `now`.
    pub fn tracked_secs_by_task(
        conn: &Connection,
        now: Timestamp,
    ) -> Result<std::collections::HashMap<TaskId, i64>, StoreError> {
        let mut stmt = conn.prepare(&format!("{SELECT_COLUMNS};"))?;
        let rows = stmt.query_map([], |row| Ok(map_time_entry_row(row)))?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let entry = row??;
            *out.entry(entry.task_id).or_insert(0) += entry_secs(&entry, now);
        }
        Ok(out)
    }

    /// Delete a time entry inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: TimeEntryId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TIME_ENTRY,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_time_entry_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TIME_ENTRY,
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
