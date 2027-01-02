//! Recurrence series lifecycle (§6.7, ADR-0003): hidden series template + at most one
//! materialised open instance, `EXDATE` exceptions, `fixed` vs `after_completion` generation,
//! and "this and following" splits that never rewrite completed history.
//!
//! Every mutation runs inside a [`BatchTx`] and is recorded in the `AuditLog` (series rows
//! as whole-row JSON snapshots under the `recurrence_series` entity) so undo/redo restores
//! series state together with the affected task instances.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use muster_core::{
    DomainError, RRuleRecurrence, RecurrenceMode, RecurrenceSeries, SeriesId, Task, TaskId,
    TaskStatus, instance_date, local_timestamp, project_instance,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::repo::audit_log::{AUDIT_FIELD_CREATE, record_field_diff, record_raw};
use crate::repo::tasks::{NewTask, TasksRepo};
use crate::repo::{BatchTx, date_to_sql, opt_date_from_sql, ts_from_sql, ts_to_sql};

/// `AuditLog` entity type for recurrence series rows.
pub const ENTITY_SERIES: &str = "recurrence_series";

/// `AuditLog` field recording a whole-row series snapshot diff.
pub const AUDIT_FIELD_SERIES_ROW: &str = "row";

/// Hidden template cloned into each newly materialised instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesTemplate {
    /// Occurrence date the template task's own dates correspond to.
    pub occurrence: Date,
    /// Task snapshot whose content fields (title, tags, estimate, …) seed new instances.
    pub task: Task,
}

/// A persisted recurrence series: domain fields plus its hidden template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredSeries {
    pub series: RecurrenceSeries,
    pub template: Option<SeriesTemplate>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Result of completing, skipping, or deleting a recurring instance.
#[derive(Debug, Clone, PartialEq)]
pub struct InstanceOutcome {
    /// The affected instance after the operation.
    pub instance: Task,
    /// The newly materialised next open instance, if the series continues.
    pub next: Option<Task>,
}

/// Which instances an edit of a recurring task applies to (§6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesEditScope {
    /// Override only this instance; the series template is unchanged.
    ThisInstance,
    /// Split the series at this occurrence; the edit becomes the new template.
    ThisAndFollowing,
}

fn mode_from_sql(raw: &str) -> Result<RecurrenceMode, StoreError> {
    match raw {
        "fixed" => Ok(RecurrenceMode::Fixed),
        "after_completion" => Ok(RecurrenceMode::AfterCompletion),
        other => Err(StoreError::InvalidData {
            context: "recurrence_series.mode",
            reason: format!("unknown mode `{other}`"),
        }),
    }
}

/// Parse an anchor stored either as `YYYY-MM-DD` or (legacy rows) an RFC 3339 timestamp.
fn anchor_from_sql(raw: &str) -> Result<Date, StoreError> {
    if raw.len() > 10 {
        let ts = ts_from_sql(raw, "recurrence_series.anchor")?;
        return Ok(ts.to_zoned_datetime(TimeZone::UTC).date());
    }
    crate::repo::date_from_sql(raw, "recurrence_series.anchor")
}

fn load_exdates(conn: &Connection, id: &str) -> Result<Vec<Date>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT exdate FROM recurrence_exdates WHERE series_id = ?1 ORDER BY exdate ASC;",
    )?;
    let rows = stmt.query_map(params![id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(crate::repo::date_from_sql(
            &row?,
            "recurrence_exdates.exdate",
        )?);
    }
    Ok(out)
}

const SERIES_COLS: &str = "id, rrule, mode, anchor, active, current_occurrence, template_json, \
                           split_from, created_at, updated_at";

fn map_series_row(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<StoredSeries, StoreError> {
    let id_str: String = row.get(0)?;
    let template_json: Option<String> = row.get(6)?;
    let split_from: Option<String> = row.get(7)?;
    let series = RecurrenceSeries {
        id: SeriesId::parse(&id_str)?,
        rrule: row.get(1)?,
        mode: mode_from_sql(&row.get::<_, String>(2)?)?,
        anchor: anchor_from_sql(&row.get::<_, String>(3)?)?,
        exdates: load_exdates(conn, &id_str)?,
        active: row.get::<_, i64>(4)? != 0,
        current_occurrence: opt_date_from_sql(row.get(5)?, "recurrence_series.current_occurrence")?,
        split_from: split_from.map(|s| SeriesId::parse(&s)).transpose()?,
    };
    let template = template_json
        .map(|j| serde_json::from_str::<SeriesTemplate>(&j))
        .transpose()?;
    Ok(StoredSeries {
        series,
        template,
        created_at: ts_from_sql(&row.get::<_, String>(8)?, "recurrence_series.created_at")?,
        updated_at: ts_from_sql(&row.get::<_, String>(9)?, "recurrence_series.updated_at")?,
    })
}

fn replace_exdates(conn: &Connection, id: &str, exdates: &[Date]) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM recurrence_exdates WHERE series_id = ?1;",
        params![id],
    )?;
    for d in exdates {
        conn.execute(
            "INSERT OR IGNORE INTO recurrence_exdates (series_id, exdate) VALUES (?1, ?2);",
            params![id, date_to_sql(*d)],
        )?;
    }
    Ok(())
}

/// Insert a series row (and its `EXDATE`s) without auditing (used by create and undo/redo).
pub(crate) fn insert_series_raw(conn: &Connection, s: &StoredSeries) -> Result<(), StoreError> {
    let id = s.series.id.to_string();
    let template_json = s.template.as_ref().map(serde_json::to_string).transpose()?;
    conn.execute(
        "INSERT INTO recurrence_series (id, rrule, mode, anchor, active, current_occurrence,
             template_json, split_from, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
        params![
            id,
            s.series.rrule,
            s.series.mode.as_str(),
            date_to_sql(s.series.anchor),
            i64::from(s.series.active),
            s.series.current_occurrence.map(date_to_sql),
            template_json,
            s.series.split_from.map(|x| x.to_string()),
            ts_to_sql(s.created_at),
            ts_to_sql(s.updated_at),
        ],
    )?;
    replace_exdates(conn, &id, &s.series.exdates)
}

/// Overwrite an existing series row from a snapshot without auditing.
fn write_series_raw(conn: &Connection, s: &StoredSeries) -> Result<(), StoreError> {
    let id = s.series.id.to_string();
    let template_json = s.template.as_ref().map(serde_json::to_string).transpose()?;
    conn.execute(
        "UPDATE recurrence_series SET rrule = ?2, mode = ?3, anchor = ?4, active = ?5,
             current_occurrence = ?6, template_json = ?7, split_from = ?8, updated_at = ?9
         WHERE id = ?1;",
        params![
            id,
            s.series.rrule,
            s.series.mode.as_str(),
            date_to_sql(s.series.anchor),
            i64::from(s.series.active),
            s.series.current_occurrence.map(date_to_sql),
            template_json,
            s.series.split_from.map(|x| x.to_string()),
            ts_to_sql(s.updated_at),
        ],
    )?;
    replace_exdates(conn, &id, &s.series.exdates)
}

/// Delete a series row without auditing (undo of a series creation).
pub(crate) fn delete_series_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM recurrence_series WHERE id = ?1;", params![id])?;
    Ok(())
}

/// Apply an audited series field during undo/redo (only whole-row snapshots are recorded).
pub(crate) fn apply_series_field(
    conn: &Connection,
    _id: &str,
    field: &str,
    value_json: &str,
) -> Result<(), StoreError> {
    if field != AUDIT_FIELD_SERIES_ROW {
        return Err(StoreError::InvalidData {
            context: ENTITY_SERIES,
            reason: format!("unknown auditable field `{field}`"),
        });
    }
    let snapshot: StoredSeries = serde_json::from_str(value_json)?;
    write_series_raw(conn, &snapshot)
}

/// Re-insert a series from an audit snapshot (undo of a deletion / redo of a creation).
pub(crate) fn reinsert_series(conn: &Connection, snapshot_json: &str) -> Result<(), StoreError> {
    let snapshot: StoredSeries = serde_json::from_str(snapshot_json)?;
    insert_series_raw(conn, &snapshot)
}

fn not_found_task(id: TaskId) -> StoreError {
    StoreError::NotFound {
        entity: "task",
        id: id.to_string(),
    }
}

fn not_found_series(id: SeriesId) -> StoreError {
    StoreError::NotFound {
        entity: ENTITY_SERIES,
        id: id.to_string(),
    }
}

/// Repository for recurrence series and their instance lifecycle.
pub struct SeriesRepo;

impl SeriesRepo {
    /// Fetch a series by id.
    pub fn get(conn: &Connection, id: SeriesId) -> Result<Option<StoredSeries>, StoreError> {
        let sql = format!("SELECT {SERIES_COLS} FROM recurrence_series WHERE id = ?1;");
        conn.query_row(&sql, params![id.to_string()], |row| {
            Ok(map_series_row(conn, row))
        })
        .optional()?
        .transpose()
    }

    /// List all series (active and ended).
    pub fn list(conn: &Connection) -> Result<Vec<StoredSeries>, StoreError> {
        let sql = format!("SELECT {SERIES_COLS} FROM recurrence_series ORDER BY created_at ASC;");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| Ok(map_series_row(conn, row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// All open (non-terminal, non-deleted) instances linked to `id` (at most one by invariant).
    pub fn open_instances(conn: &Connection, id: SeriesId) -> Result<Vec<Task>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id FROM tasks WHERE series_id = ?1 AND deleted_at IS NULL
                 AND status NOT IN ('done', 'cancelled') ORDER BY created_at ASC;",
        )?;
        let ids = stmt
            .query_map(params![id.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for raw in ids {
            if let Some(t) = TasksRepo::get(conn, TaskId::parse(&raw)?)? {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Persist a new series inside `batch`, recording an `AuditLog` create snapshot.
    pub fn create(batch: &mut BatchTx<'_>, stored: &StoredSeries) -> Result<(), StoreError> {
        RRuleRecurrence::new(
            &stored.series.rrule,
            stored.series.mode,
            stored.series.anchor,
            Vec::new(),
        )?;
        insert_series_raw(batch.tx(), stored)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_SERIES,
            &stored.series.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(serde_json::to_string(stored)?),
            batch.actor(),
            batch.now(),
        )?;
        Ok(())
    }

    /// Overwrite a series row inside `batch`, recording a whole-row `AuditLog` diff.
    pub fn save(
        batch: &mut BatchTx<'_>,
        stored: &StoredSeries,
    ) -> Result<StoredSeries, StoreError> {
        let existing = Self::get(batch.tx(), stored.series.id)?
            .ok_or_else(|| not_found_series(stored.series.id))?;
        let mut next = stored.clone();
        next.created_at = existing.created_at;
        next.updated_at = batch.now();
        if next == existing {
            return Ok(next);
        }
        write_series_raw(batch.tx(), &next)?;
        record_field_diff(
            batch.tx(),
            batch.batch_id(),
            ENTITY_SERIES,
            &next.series.id.to_string(),
            AUDIT_FIELD_SERIES_ROW,
            &existing,
            &next,
            batch.actor(),
            batch.now(),
        )?;
        Ok(next)
    }

    /// Create a recurring task: a new series anchored at the task's date plus its first
    /// materialised instance (the task itself), which becomes the series template.
    ///
    /// If the input has neither `scheduled_for` nor `due_at`, the first occurrence on or after
    /// `today` becomes a date-only due date.
    pub fn create_recurring_task(
        batch: &mut BatchTx<'_>,
        mut input: NewTask,
        rrule: &str,
        mode: RecurrenceMode,
        today: Date,
        tz: &TimeZone,
    ) -> Result<Task, StoreError> {
        let probe = RRuleRecurrence::new(rrule, mode, today, Vec::new())?;
        let occurrence = match (input.scheduled_for, input.due_at) {
            (Some(d), _) => d,
            (None, Some(due)) => due.to_zoned_datetime(tz.clone()).date(),
            (None, None) => {
                let first = probe.first_on_or_after(today)?.unwrap_or(today);
                input.due_at = Some(local_timestamp(first, Time::midnight(), tz)?);
                input.due_has_time = false;
                first
            }
        };
        let mut series = RecurrenceSeries::new(probe.rule(), mode, occurrence)?;
        series.current_occurrence = Some(occurrence);
        let mut stored = StoredSeries {
            series,
            template: None,
            created_at: batch.now(),
            updated_at: batch.now(),
        };
        Self::create(batch, &stored)?;
        input.series_id = Some(stored.series.id);
        let task = TasksRepo::create(batch, input)?;
        stored.template = Some(SeriesTemplate {
            occurrence,
            task: task.clone(),
        });
        Self::save(batch, &stored)?;
        Ok(task)
    }

    /// Mark a recurring instance done and materialise exactly one next open instance.
    ///
    /// `fixed` series jump to the first occurrence after both the instance's occurrence and
    /// `completed_on` (no pile-up when overdue); `after_completion` series anchor on
    /// `completed_on`. Non-recurring tasks are simply transitioned to `done`.
    pub fn complete_instance(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        completed_on: Date,
        tz: &TimeZone,
    ) -> Result<InstanceOutcome, StoreError> {
        let before = TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        let instance = TasksRepo::transition_status(batch, task_id, TaskStatus::Done)?;
        if before.status.is_terminal() {
            // Already closed: never generate a second successor.
            return Ok(InstanceOutcome {
                instance,
                next: None,
            });
        }
        let next = Self::advance(batch, &instance, tz, |eval, current| {
            eval.next_after_completion(current, completed_on)
        })?;
        Ok(InstanceOutcome { instance, next })
    }

    /// Skip a recurring instance: record its occurrence as an `EXDATE`, mark it cancelled,
    /// and materialise the next open instance (the series stays active).
    pub fn skip_instance(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        today: Date,
        tz: &TimeZone,
    ) -> Result<InstanceOutcome, StoreError> {
        let task = TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        if task.series_id.is_none() || task.status.is_terminal() || task.is_deleted() {
            return Err(StoreError::Domain(
                muster_core::DomainError::InvalidRecurrence {
                    reason: format!(
                        "task #{} is not an open recurring instance",
                        task.display_id.get()
                    ),
                },
            ));
        }
        Self::record_exdate(batch, &task, tz)?;
        let instance = TasksRepo::transition_status(batch, task_id, TaskStatus::Cancelled)?;
        let next = Self::advance(batch, &instance, tz, |eval, current| {
            eval.next_after_skip(current, today)
        })?;
        Ok(InstanceOutcome { instance, next })
    }

    /// Delete (soft) a task; for an open recurring instance also record an `EXDATE` and
    /// materialise the next open instance so the series never ends by deletion.
    pub fn delete_instance(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        today: Date,
        tz: &TimeZone,
    ) -> Result<InstanceOutcome, StoreError> {
        let task = TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        let was_open_instance =
            task.series_id.is_some() && task.status.is_open() && !task.is_deleted();
        if was_open_instance {
            Self::record_exdate(batch, &task, tz)?;
        }
        let instance = TasksRepo::soft_delete(batch, task_id)?;
        let next = if was_open_instance {
            Self::advance(batch, &instance, tz, |eval, current| {
                eval.next_after_skip(current, today)
            })?
        } else {
            None
        };
        Ok(InstanceOutcome { instance, next })
    }

    /// Before restoring or reopening `task_id`: if its series already has a different open
    /// instance, detach this task (it becomes a standalone task) so the single-open-instance
    /// invariant holds. Returns `true` when the task was detached.
    pub fn detach_if_conflicting(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
    ) -> Result<bool, StoreError> {
        let mut task =
            TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        let Some(sid) = task.series_id else {
            return Ok(false);
        };
        let others = Self::open_instances(batch.tx(), sid)?;
        if others.iter().any(|t| t.id != task_id) {
            task.series_id = None;
            TasksRepo::update(batch, &task)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Restore `task_id` from Trash. Only a task that will be open after the restore can clash
    /// with the series' single open instance, so only an open task is detached; a restored
    /// completed or cancelled instance keeps its series lineage.
    pub fn restore_instance(batch: &mut BatchTx<'_>, task_id: TaskId) -> Result<Task, StoreError> {
        let task = TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        if task.status.is_open() {
            Self::detach_if_conflicting(batch, task_id)?;
        }
        TasksRepo::restore(batch, task_id)
    }

    /// Stop a series: no further instances are generated (history is untouched).
    pub fn end_series(batch: &mut BatchTx<'_>, id: SeriesId) -> Result<(), StoreError> {
        let mut stored = Self::get(batch.tx(), id)?.ok_or_else(|| not_found_series(id))?;
        stored.series.active = false;
        stored.series.current_occurrence = None;
        Self::save(batch, &stored)?;
        Ok(())
    }

    /// Apply an edit of a recurring instance with the chosen [`SeriesEditScope`].
    ///
    /// - `ThisInstance`: override only this instance (template untouched).
    /// - `ThisAndFollowing`: split the series at this occurrence: the original series is
    ///   deactivated (completed instances keep pointing at it, unchanged) and a new series
    ///   with the edited task as its template continues from here.
    pub fn edit_instance(
        batch: &mut BatchTx<'_>,
        updated: &Task,
        scope: SeriesEditScope,
        tz: &TimeZone,
    ) -> Result<Task, StoreError> {
        let existing =
            TasksRepo::get(batch.tx(), updated.id)?.ok_or_else(|| not_found_task(updated.id))?;
        let Some(old_sid) = existing.series_id else {
            return TasksRepo::update(batch, updated);
        };
        // Only an open instance can start "this and following": splitting from a historical
        // (completed/cancelled/trashed) instance would deactivate the live series and orphan
        // its open instance, so such edits apply to that instance alone.
        let is_open_instance = existing.status.is_open() && !existing.is_deleted();
        if scope == SeriesEditScope::ThisInstance || !is_open_instance {
            return TasksRepo::update(batch, updated);
        }
        let old = Self::get(batch.tx(), old_sid)?.ok_or_else(|| not_found_series(old_sid))?;
        Self::split(batch, old, updated.clone(), None, tz)
    }

    /// Set, change, or clear the recurrence rule of `task_id` (Detail "Repeat" field).
    ///
    /// - Only open, non-deleted tasks can be changed; completed, cancelled, or trashed tasks
    ///   are rejected with [`DomainError::InvalidRecurrence`] so history and the live series
    ///   are never touched (clearing an already non-recurring terminal task is a no-op).
    /// - Re-submitting the series' current rule and mode is a no-op (no split).
    /// - `None` ends the task's series and detaches the task.
    /// - A new rule on a recurring instance splits the series ("this and following").
    /// - A rule on a standalone task creates a series with the task as first instance.
    pub fn set_rule(
        batch: &mut BatchTx<'_>,
        task_id: TaskId,
        rule: Option<(&str, RecurrenceMode)>,
        today: Date,
        tz: &TimeZone,
    ) -> Result<Task, StoreError> {
        let mut task =
            TasksRepo::get(batch.tx(), task_id)?.ok_or_else(|| not_found_task(task_id))?;
        // History is immutable (ADR-0003): a completed, cancelled, or trashed task must never
        // be re-pointed at a new series, and changing the rule "from" a historical instance
        // would deactivate the live series and orphan its open instance.
        if !task.status.is_open() || task.is_deleted() {
            if rule.is_none() && task.series_id.is_none() {
                return Ok(task);
            }
            return Err(StoreError::Domain(DomainError::InvalidRecurrence {
                reason: format!(
                    "repeat can only be changed on an open task (this one is {})",
                    if task.is_deleted() {
                        "deleted"
                    } else {
                        task.status.as_str()
                    }
                ),
            }));
        }
        let Some((rrule, mode)) = rule else {
            if let Some(sid) = task.series_id {
                Self::end_series(batch, sid)?;
                task.series_id = None;
                return TasksRepo::update(batch, &task);
            }
            return Ok(task);
        };
        let probe = RRuleRecurrence::new(rrule, mode, today, Vec::new())?;
        if let Some(sid) = task.series_id {
            let old = Self::get(batch.tx(), sid)?.ok_or_else(|| not_found_series(sid))?;
            if old.series.active && old.series.rrule == probe.rule() && old.series.mode == mode {
                // Unchanged rule: nothing to split.
                return Ok(task);
            }
            return Self::split(batch, old, task, Some((probe.rule().to_owned(), mode)), tz);
        }
        let occurrence = match instance_date(&task, tz) {
            Some(d) => d,
            None => {
                let first = probe.first_on_or_after(today)?.unwrap_or(today);
                task.due_at = Some(local_timestamp(first, Time::midnight(), tz)?);
                task.due_has_time = false;
                first
            }
        };
        let mut series = RecurrenceSeries::new(probe.rule(), mode, occurrence)?;
        series.current_occurrence = Some(occurrence);
        let sid = series.id;
        task.series_id = Some(sid);
        let stored = StoredSeries {
            series,
            template: Some(SeriesTemplate {
                occurrence,
                task: task.clone(),
            }),
            created_at: batch.now(),
            updated_at: batch.now(),
        };
        Self::create(batch, &stored)?;
        TasksRepo::update(batch, &task)
    }

    fn split(
        batch: &mut BatchTx<'_>,
        mut old: StoredSeries,
        mut updated: Task,
        new_rule: Option<(String, RecurrenceMode)>,
        tz: &TimeZone,
    ) -> Result<Task, StoreError> {
        let occurrence = instance_date(&updated, tz)
            .or(old.series.current_occurrence)
            .unwrap_or(old.series.anchor);
        let (rrule, mode) = new_rule.unwrap_or_else(|| (old.series.rrule.clone(), old.series.mode));
        let mut series = RecurrenceSeries::new(rrule, mode, occurrence)?;
        series.exdates = old
            .series
            .exdates
            .iter()
            .copied()
            .filter(|d| *d > occurrence)
            .collect();
        series.current_occurrence = Some(occurrence);
        series.split_from = Some(old.series.id);
        updated.series_id = Some(series.id);
        let stored = StoredSeries {
            series,
            template: Some(SeriesTemplate {
                occurrence,
                task: updated.clone(),
            }),
            created_at: batch.now(),
            updated_at: batch.now(),
        };
        Self::create(batch, &stored)?;
        old.series.active = false;
        old.series.current_occurrence = None;
        Self::save(batch, &old)?;
        TasksRepo::update(batch, &updated)
    }

    fn current_occurrence(stored: &StoredSeries, task: &Task, tz: &TimeZone) -> Date {
        stored
            .series
            .current_occurrence
            .or_else(|| instance_date(task, tz))
            .unwrap_or(stored.series.anchor)
    }

    fn record_exdate(
        batch: &mut BatchTx<'_>,
        task: &Task,
        tz: &TimeZone,
    ) -> Result<(), StoreError> {
        let Some(sid) = task.series_id else {
            return Ok(());
        };
        let mut stored = Self::get(batch.tx(), sid)?.ok_or_else(|| not_found_series(sid))?;
        let occurrence = Self::current_occurrence(&stored, task, tz);
        stored.series.add_exception(occurrence);
        Self::save(batch, &stored)?;
        Ok(())
    }

    /// Materialise the next instance of `instance`'s series (if active and no other open
    /// instance exists) at the date chosen by `pick`, updating the series' current occurrence.
    fn advance<F>(
        batch: &mut BatchTx<'_>,
        instance: &Task,
        tz: &TimeZone,
        pick: F,
    ) -> Result<Option<Task>, StoreError>
    where
        F: FnOnce(&RRuleRecurrence, Date) -> Result<Option<Date>, muster_core::DomainError>,
    {
        let Some(sid) = instance.series_id else {
            return Ok(None);
        };
        let Some(mut stored) = Self::get(batch.tx(), sid)? else {
            return Ok(None);
        };
        if !stored.series.active || !Self::open_instances(batch.tx(), sid)?.is_empty() {
            return Ok(None);
        }
        let current = Self::current_occurrence(&stored, instance, tz);
        let eval = stored.series.evaluator()?;
        let Some(next_date) = pick(&eval, current)? else {
            stored.series.active = false;
            stored.series.current_occurrence = None;
            Self::save(batch, &stored)?;
            return Ok(None);
        };
        let (template, template_occurrence) = match &stored.template {
            Some(t) => (t.task.clone(), t.occurrence),
            None => (instance.clone(), current),
        };
        let dates = project_instance(&template, template_occurrence, next_date, tz)?;
        let mut input = NewTask::new(template.title.clone(), template.workspace_id);
        input.description = template.description.clone();
        input.status = TaskStatus::Todo;
        input.priority = template.priority;
        input.project_id = template.project_id;
        input.category_id = template.category_id;
        input.tags = template.tags.clone();
        input.estimate_min = template.estimate_min;
        input.energy = template.energy;
        input.parent_id = crate::housekeeping::existing_parent(batch.tx(), template.parent_id)?;
        input.position = template.position;
        input.series_id = Some(sid);
        input.due_has_time = template.due_has_time;
        input.due_at = dates.due_at;
        input.scheduled_for = dates.scheduled_for;
        input.start_at = dates.start_at;
        input.end_at = dates.end_at;
        if input.due_at.is_none() && input.scheduled_for.is_none() {
            input.due_at = Some(local_timestamp(next_date, Time::midnight(), tz)?);
            input.due_has_time = false;
        }
        let next = TasksRepo::create(batch, input)?;
        stored.series.current_occurrence = Some(next_date);
        Self::save(batch, &stored)?;
        Ok(Some(next))
    }
}
