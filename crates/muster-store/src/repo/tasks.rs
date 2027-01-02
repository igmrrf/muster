//! Task repository: CRUD, subtasks, dependencies, tags, FTS5 search, soft-delete/restore,
//! and transactional per-field AuditLog recording (§5.2, §5.4, §5.6).

use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::{
    CategoryId, DEFAULT_STEP, DisplayId, DomainError, Energy, ExternalRef, Priority, ProjectId,
    SeriesId, TagId, Task, TaskId, TaskStatus, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{
    BatchTx, date_to_sql, energy_from_sql, energy_to_sql, fts_match_count_sql, opt_date_from_sql,
    opt_ts_from_sql, priority_from_sql, task_status_from_sql, ts_from_sql, ts_to_sql,
    workspace_ids_json,
};

pub const ENTITY_TASK: &str = "task";

/// Input builder for creating a new [`Task`] with an auto-incremented per-DB [`DisplayId`].
#[derive(Debug, Clone)]
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub workspace_id: WorkspaceId,
    pub project_id: Option<ProjectId>,
    pub category_id: Option<CategoryId>,
    pub tags: Vec<TagId>,
    pub due_at: Option<Timestamp>,
    pub due_has_time: bool,
    pub scheduled_for: Option<Date>,
    pub start_at: Option<Timestamp>,
    pub end_at: Option<Timestamp>,
    pub defer_until: Option<Timestamp>,
    pub estimate_min: Option<u32>,
    pub energy: Option<Energy>,
    pub parent_id: Option<TaskId>,
    pub depends_on: Vec<TaskId>,
    pub series_id: Option<SeriesId>,
    pub rollover_count: u32,
    pub waiting_on: Option<String>,
    pub external_ref: Option<ExternalRef>,
    pub urgency: f64,
    pub position: f64,
}

impl NewTask {
    /// Construct a minimal task input in `workspace_id` with `Inbox` status and `Priority::None`.
    #[must_use]
    pub fn new(title: impl Into<String>, workspace_id: WorkspaceId) -> Self {
        Self {
            title: title.into(),
            description: String::new(),
            status: TaskStatus::Inbox,
            priority: Priority::None,
            workspace_id,
            project_id: None,
            category_id: None,
            tags: Vec::new(),
            due_at: None,
            due_has_time: false,
            scheduled_for: None,
            start_at: None,
            end_at: None,
            defer_until: None,
            estimate_min: None,
            energy: None,
            parent_id: None,
            depends_on: Vec::new(),
            series_id: None,
            rollover_count: 0,
            waiting_on: None,
            external_ref: None,
            urgency: 0.0,
            position: DEFAULT_STEP,
        }
    }
}

/// Optional query filter for listing tasks.
#[derive(Debug, Clone, Default)]
pub struct TaskFilter {
    pub workspace_id: Option<WorkspaceId>,
    pub project_id: Option<ProjectId>,
    pub status: Option<TaskStatus>,
    pub include_deleted: bool,
    pub only_deleted: bool,
}

pub(crate) const TASK_SELECT_COLS: &str = "
    t.id, t.short_id, t.title, t.description, t.status, t.priority,
    t.workspace_id, t.project_id, t.category_id,
    t.due_at, t.due_has_time, t.scheduled_for, t.start_at, t.end_at,
    t.defer_until, t.estimate_min, t.energy, t.parent_id, t.series_id,
    t.rollover_count, t.waiting_on, t.external_ref_json,
    t.urgency, t.position, t.created_at, t.updated_at, t.completed_at, t.deleted_at
";

// `prepare_cached`: `list` calls these once per task, so a snapshot of 10k tasks would otherwise
// compile 20k statements on every TUI snapshot load (cold-start budget).
fn load_task_tags(conn: &Connection, task_id: &str) -> Result<Vec<TagId>, StoreError> {
    let mut stmt = conn
        .prepare_cached("SELECT tag_id FROM task_tags WHERE task_id = ?1 ORDER BY tag_id ASC;")?;
    let rows = stmt.query_map(params![task_id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(TagId::parse(&row?)?);
    }
    Ok(out)
}

fn load_task_deps(conn: &Connection, task_id: &str) -> Result<Vec<TaskId>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT depends_on_id FROM task_deps WHERE task_id = ?1 ORDER BY depends_on_id ASC;",
    )?;
    let rows = stmt.query_map(params![task_id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(TaskId::parse(&row?)?);
    }
    Ok(out)
}

fn replace_task_tags(conn: &Connection, task_id: &str, tags: &[TagId]) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM task_tags WHERE task_id = ?1;",
        params![task_id],
    )?;
    let mut unique = tags.to_vec();
    unique.sort();
    unique.dedup();
    for tag_id in unique {
        conn.execute(
            "INSERT INTO task_tags (task_id, tag_id) VALUES (?1, ?2);",
            params![task_id, tag_id.to_string()],
        )?;
    }
    Ok(())
}

fn replace_task_deps(
    conn: &Connection,
    task_id: &str,
    depends_on: &[TaskId],
) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM task_deps WHERE task_id = ?1;",
        params![task_id],
    )?;
    let mut unique = depends_on.to_vec();
    unique.sort();
    unique.dedup();
    for dep_id in unique {
        conn.execute(
            "INSERT INTO task_deps (task_id, depends_on_id) VALUES (?1, ?2);",
            params![task_id, dep_id.to_string()],
        )?;
    }
    Ok(())
}

pub(crate) fn map_task_row(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<Task, StoreError> {
    let id_str: String = row.get(0)?;
    let short_id_raw: i64 = row.get(1)?;
    let short_id = u64::try_from(short_id_raw).map_err(|_| StoreError::InvalidData {
        context: "tasks.short_id",
        reason: format!("negative short_id: {short_id_raw}"),
    })?;
    let title: String = row.get(2)?;
    let description: String = row.get(3)?;
    let status_str: String = row.get(4)?;
    let priority_raw: i64 = row.get(5)?;
    let ws_str: String = row.get(6)?;
    let project_str: Option<String> = row.get(7)?;
    let category_str: Option<String> = row.get(8)?;
    let due_at_str: Option<String> = row.get(9)?;
    let due_has_time: i64 = row.get(10)?;
    let scheduled_for_str: Option<String> = row.get(11)?;
    let start_at_str: Option<String> = row.get(12)?;
    let end_at_str: Option<String> = row.get(13)?;
    let defer_until_str: Option<String> = row.get(14)?;
    let estimate_min: Option<u32> = row.get(15)?;
    let energy_str: Option<String> = row.get(16)?;
    let parent_str: Option<String> = row.get(17)?;
    let series_str: Option<String> = row.get(18)?;
    let rollover_count: u32 = row.get(19)?;
    let waiting_on: Option<String> = row.get(20)?;
    let external_ref_json: Option<String> = row.get(21)?;
    let urgency: f64 = row.get(22)?;
    let position: f64 = row.get(23)?;
    let created_str: String = row.get(24)?;
    let updated_str: String = row.get(25)?;
    let completed_str: Option<String> = row.get(26)?;
    let deleted_str: Option<String> = row.get(27)?;

    let tags = load_task_tags(conn, &id_str)?;
    let depends_on = load_task_deps(conn, &id_str)?;

    let external_ref: Option<ExternalRef> = external_ref_json
        .map(|j| serde_json::from_str(&j))
        .transpose()?;

    Ok(Task {
        id: TaskId::parse(&id_str)?,
        display_id: DisplayId::new(short_id)?,
        title,
        description,
        status: task_status_from_sql(&status_str)?,
        priority: priority_from_sql(priority_raw)?,
        workspace_id: WorkspaceId::parse(&ws_str)?,
        project_id: project_str.map(|s| ProjectId::parse(&s)).transpose()?,
        category_id: category_str.map(|s| CategoryId::parse(&s)).transpose()?,
        tags,
        due_at: opt_ts_from_sql(due_at_str, "tasks.due_at")?,
        due_has_time: due_has_time != 0,
        scheduled_for: opt_date_from_sql(scheduled_for_str, "tasks.scheduled_for")?,
        start_at: opt_ts_from_sql(start_at_str, "tasks.start_at")?,
        end_at: opt_ts_from_sql(end_at_str, "tasks.end_at")?,
        defer_until: opt_ts_from_sql(defer_until_str, "tasks.defer_until")?,
        estimate_min,
        energy: energy_str.as_deref().map(energy_from_sql).transpose()?,
        parent_id: parent_str.map(|s| TaskId::parse(&s)).transpose()?,
        depends_on,
        series_id: series_str.map(|s| SeriesId::parse(&s)).transpose()?,
        rollover_count,
        waiting_on,
        external_ref,
        urgency,
        position,
        created_at: ts_from_sql(&created_str, "tasks.created_at")?,
        updated_at: ts_from_sql(&updated_str, "tasks.updated_at")?,
        completed_at: opt_ts_from_sql(completed_str, "tasks.completed_at")?,
        deleted_at: opt_ts_from_sql(deleted_str, "tasks.deleted_at")?,
    })
}

pub(crate) fn insert_task_raw(conn: &Connection, task: &Task) -> Result<(), StoreError> {
    let id_str = task.id.to_string();
    let external_ref_json = task
        .external_ref
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    conn.execute(
        "INSERT INTO tasks (
            id, short_id, title, description, status, priority,
            workspace_id, project_id, category_id,
            due_at, due_has_time, scheduled_for, start_at, end_at,
            defer_until, estimate_min, energy, parent_id, series_id,
            rollover_count, waiting_on, external_ref_json,
            urgency, position, created_at, updated_at, completed_at, deleted_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9,
            ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19,
            ?20, ?21, ?22,
            ?23, ?24, ?25, ?26, ?27, ?28
        );",
        params![
            &id_str,
            task.display_id.get() as i64,
            task.title,
            task.description,
            task.status.as_str(),
            i64::from(task.priority.level()),
            task.workspace_id.to_string(),
            task.project_id.map(|p| p.to_string()),
            task.category_id.map(|c| c.to_string()),
            task.due_at.map(ts_to_sql),
            i64::from(task.due_has_time),
            task.scheduled_for.map(date_to_sql),
            task.start_at.map(ts_to_sql),
            task.end_at.map(ts_to_sql),
            task.defer_until.map(ts_to_sql),
            task.estimate_min,
            task.energy.map(energy_to_sql),
            task.parent_id.map(|p| p.to_string()),
            task.series_id.map(|s| s.to_string()),
            task.rollover_count,
            task.waiting_on,
            external_ref_json,
            task.urgency,
            task.position,
            ts_to_sql(task.created_at),
            ts_to_sql(task.updated_at),
            task.completed_at.map(ts_to_sql),
            task.deleted_at.map(ts_to_sql),
        ],
    )?;

    replace_task_tags(conn, &id_str, &task.tags)?;
    replace_task_deps(conn, &id_str, &task.depends_on)?;
    Ok(())
}

pub(crate) fn delete_task_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    crate::housekeeping::delete_one_task(conn, id)
}

pub(crate) fn apply_task_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now_str = ts_to_sql(now);
    match field {
        "title" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET title = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "description" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET description = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "status" => {
            let v: TaskStatus = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET status = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.as_str(), now_str, id],
            )?;
        }
        "priority" => {
            let v: Priority = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET priority = ?1, updated_at = ?2 WHERE id = ?3;",
                params![i64::from(v.level()), now_str, id],
            )?;
        }
        "workspace_id" => {
            let v: WorkspaceId = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.to_string(), now_str, id],
            )?;
        }
        "project_id" => {
            let v: Option<ProjectId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET project_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|p| p.to_string()), now_str, id],
            )?;
        }
        "category_id" => {
            let v: Option<CategoryId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET category_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|c| c.to_string()), now_str, id],
            )?;
        }
        "tags" => {
            let v: Vec<TagId> = serde_json::from_str(value_json)?;
            replace_task_tags(conn, id, &v)?;
            conn.execute(
                "UPDATE tasks SET updated_at = ?1 WHERE id = ?2;",
                params![now_str, id],
            )?;
        }
        "depends_on" => {
            let v: Vec<TaskId> = serde_json::from_str(value_json)?;
            replace_task_deps(conn, id, &v)?;
            conn.execute(
                "UPDATE tasks SET updated_at = ?1 WHERE id = ?2;",
                params![now_str, id],
            )?;
        }
        "due_at" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET due_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        "due_has_time" => {
            let v: bool = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET due_has_time = ?1, updated_at = ?2 WHERE id = ?3;",
                params![i64::from(v), now_str, id],
            )?;
        }
        "scheduled_for" => {
            let v: Option<Date> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET scheduled_for = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(date_to_sql), now_str, id],
            )?;
        }
        "start_at" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET start_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        "end_at" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET end_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        "defer_until" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET defer_until = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        "estimate_min" => {
            let v: Option<u32> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET estimate_min = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "energy" => {
            let v: Option<Energy> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET energy = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(energy_to_sql), now_str, id],
            )?;
        }
        "parent_id" => {
            let v: Option<TaskId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET parent_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|p| p.to_string()), now_str, id],
            )?;
        }
        "series_id" => {
            let v: Option<SeriesId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET series_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|s| s.to_string()), now_str, id],
            )?;
        }
        "rollover_count" => {
            let v: u32 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET rollover_count = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "waiting_on" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET waiting_on = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "external_ref" => {
            let v: Option<ExternalRef> = serde_json::from_str(value_json)?;
            let j = v.as_ref().map(serde_json::to_string).transpose()?;
            conn.execute(
                "UPDATE tasks SET external_ref_json = ?1, updated_at = ?2 WHERE id = ?3;",
                params![j, now_str, id],
            )?;
        }
        "urgency" => {
            let v: f64 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET urgency = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "position" => {
            let v: f64 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET position = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "completed_at" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET completed_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        "deleted_at" => {
            let v: Option<Timestamp> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE tasks SET deleted_at = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(ts_to_sql), now_str, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "tasks",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`Task`] entities, including tags, dependencies, subtasks, FTS5 search,
/// soft-delete/restore, and Trash purge.
pub struct TasksRepo;

impl TasksRepo {
    /// Allocate the next monotonic per-DB short [`DisplayId`] (`#1`, `#2`, ...).
    pub fn next_display_id(conn: &Connection) -> Result<DisplayId, StoreError> {
        conn.execute("INSERT INTO task_short_id_seq DEFAULT VALUES;", [])?;
        let seq = conn.last_insert_rowid();
        let positive = u64::try_from(seq).map_err(|_| StoreError::InvalidData {
            context: "task_short_id_seq",
            reason: format!("invalid sequence id {seq}"),
        })?;
        Ok(DisplayId::new(positive)?)
    }

    /// Fetch a task by ULID (including its `tags` and `depends_on`).
    pub fn get(conn: &Connection, id: TaskId) -> Result<Option<Task>, StoreError> {
        let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks t WHERE t.id = ?1;");
        conn.query_row(&sql, params![id.to_string()], |row| {
            Ok(map_task_row(conn, row))
        })
        .optional()?
        .transpose()
    }

    /// Fetch a task by short [`DisplayId`] (`#123`).
    pub fn get_by_display_id(
        conn: &Connection,
        display_id: DisplayId,
    ) -> Result<Option<Task>, StoreError> {
        let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks t WHERE t.short_id = ?1;");
        conn.query_row(&sql, params![display_id.get() as i64], |row| {
            Ok(map_task_row(conn, row))
        })
        .optional()?
        .transpose()
    }

    /// List tasks matching `filter`, ordered by `position ASC, created_at ASC`.
    pub fn list(conn: &Connection, filter: &TaskFilter) -> Result<Vec<Task>, StoreError> {
        let mut clauses: Vec<String> = Vec::new();
        let mut bind_values: Vec<String> = Vec::new();

        if filter.only_deleted {
            clauses.push("t.deleted_at IS NOT NULL".to_owned());
        } else if !filter.include_deleted {
            clauses.push("t.deleted_at IS NULL".to_owned());
        }

        if let Some(ws_id) = filter.workspace_id {
            bind_values.push(ws_id.to_string());
            clauses.push(format!("t.workspace_id = ?{}", bind_values.len()));
        }
        if let Some(proj_id) = filter.project_id {
            bind_values.push(proj_id.to_string());
            clauses.push(format!("t.project_id = ?{}", bind_values.len()));
        }
        if let Some(status) = filter.status {
            bind_values.push(status.as_str().to_owned());
            clauses.push(format!("t.status = ?{}", bind_values.len()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let sql = format!(
            "SELECT {TASK_SELECT_COLS} FROM tasks t {where_sql} ORDER BY t.position ASC, t.created_at ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            Ok(map_task_row(conn, row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List direct subtasks of `parent_id`.
    pub fn list_subtasks(
        conn: &Connection,
        parent_id: TaskId,
        include_deleted: bool,
    ) -> Result<Vec<Task>, StoreError> {
        let deleted_clause = if include_deleted {
            ""
        } else {
            "AND t.deleted_at IS NULL"
        };
        let sql = format!(
            "SELECT {TASK_SELECT_COLS} FROM tasks t
             WHERE t.parent_id = ?1 {deleted_clause}
             ORDER BY t.position ASC, t.created_at ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![parent_id.to_string()], |row| {
            Ok(map_task_row(conn, row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List soft-deleted tasks in Trash, newest deletion first.
    pub fn list_trash(conn: &Connection) -> Result<Vec<Task>, StoreError> {
        let sql = format!(
            "SELECT {TASK_SELECT_COLS} FROM tasks t
             WHERE t.deleted_at IS NOT NULL
             ORDER BY t.deleted_at DESC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| Ok(map_task_row(conn, row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Full-text search across task `title` and `description` via `tasks_fts` (FTS5).
    pub fn search_fts(
        conn: &Connection,
        query: &str,
        include_deleted: bool,
    ) -> Result<Vec<Task>, StoreError> {
        let deleted_clause = if include_deleted {
            ""
        } else {
            "AND t.deleted_at IS NULL"
        };
        let sql = format!(
            "SELECT {TASK_SELECT_COLS}
             FROM tasks_fts
             JOIN tasks t ON t.rowid = tasks_fts.rowid
             WHERE tasks_fts MATCH ?1 {deleted_clause}
             ORDER BY bm25(tasks_fts) ASC, t.created_at DESC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![query], |row| Ok(map_task_row(conn, row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Live tasks of `workspaces` matching `query`, as if those were the only ones. Ordered by the
    /// number of matches in the title, then in the description, then newest first: the `bm25`
    /// order of [`Self::search_fts`] weighs words by how often every indexed task uses them,
    /// which would let other workspaces move the hits.
    pub fn search_fts_within(
        conn: &Connection,
        workspaces: &[WorkspaceId],
        query: &str,
    ) -> Result<Vec<Task>, StoreError> {
        let sql = format!(
            "SELECT {TASK_SELECT_COLS}
             FROM tasks_fts
             JOIN tasks t ON t.rowid = tasks_fts.rowid
             WHERE tasks_fts MATCH ?2 AND t.deleted_at IS NULL
               AND t.workspace_id IN (SELECT value FROM json_each(?1))
             ORDER BY {} DESC, {} DESC, t.created_at DESC, t.short_id DESC;",
            fts_match_count_sql("tasks_fts", 0, "t.title"),
            fts_match_count_sql("tasks_fts", 1, "t.description"),
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![workspace_ids_json(workspaces)?, query], |row| {
            Ok(map_task_row(conn, row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a new task inside `batch`, allocating a monotonic `DisplayId` and writing an
    /// `AuditLog` entry in the same transaction.
    pub fn create(batch: &mut BatchTx<'_>, input: NewTask) -> Result<Task, StoreError> {
        if input.title.trim().is_empty() {
            return Err(StoreError::Domain(DomainError::EmptyField {
                entity: "Task",
                field: "title",
            }));
        }

        let display_id = Self::next_display_id(batch.tx())?;
        let now = batch.now();
        let completed_at = if input.status == TaskStatus::Done {
            Some(now)
        } else {
            None
        };

        let mut tags = input.tags;
        tags.sort();
        tags.dedup();
        let mut depends_on = input.depends_on;
        depends_on.sort();
        depends_on.dedup();

        let task = Task {
            id: TaskId::new(),
            display_id,
            title: input.title,
            description: input.description,
            status: input.status,
            priority: input.priority,
            workspace_id: input.workspace_id,
            project_id: input.project_id,
            category_id: input.category_id,
            tags,
            due_at: input.due_at,
            due_has_time: input.due_has_time,
            scheduled_for: input.scheduled_for,
            start_at: input.start_at,
            end_at: input.end_at,
            defer_until: input.defer_until,
            estimate_min: input.estimate_min,
            energy: input.energy,
            parent_id: input.parent_id,
            depends_on,
            series_id: input.series_id,
            rollover_count: input.rollover_count,
            waiting_on: input.waiting_on,
            external_ref: input.external_ref,
            urgency: input.urgency,
            position: input.position,
            created_at: now,
            updated_at: now,
            completed_at,
            deleted_at: None,
        };

        insert_task_raw(batch.tx(), &task)?;
        let snapshot = serde_json::to_string(&task)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TASK,
            &task.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            now,
        )?;
        crate::repo::calendar_sync::on_task_written(batch, None, &task)?;
        Ok(task)
    }

    /// Update an existing task inside `batch`, recording per-field `AuditLog` diffs (including
    /// `tags` and `depends_on`) in the same transaction.
    ///
    /// A `parent_id` that names no task is not an error: the task keeps the parent that it has. A
    /// copy from before the Trash clean-up can name a parent that is gone, and its other changes
    /// must not be lost.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Task) -> Result<Task, StoreError> {
        if updated.title.trim().is_empty() {
            return Err(StoreError::Domain(DomainError::EmptyField {
                entity: "Task",
                field: "title",
            }));
        }

        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: updated.id.to_string(),
        })?;

        if existing.status != updated.status {
            existing.status.validate_transition(updated.status)?;
        }

        let mut next = updated.clone();
        next.display_id = existing.display_id;
        next.created_at = existing.created_at;
        next.updated_at = batch.now();
        next.tags.sort();
        next.tags.dedup();
        next.depends_on.sort();
        next.depends_on.dedup();
        if next.parent_id.is_some() && next.parent_id != existing.parent_id {
            next.parent_id = crate::housekeeping::existing_parent(batch.tx(), next.parent_id)?
                .or(existing.parent_id);
        }

        let id_str = next.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        let external_ref_json = next
            .external_ref
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        tx.execute(
            "UPDATE tasks SET
                title = ?1, description = ?2, status = ?3, priority = ?4,
                workspace_id = ?5, project_id = ?6, category_id = ?7,
                due_at = ?8, due_has_time = ?9, scheduled_for = ?10, start_at = ?11, end_at = ?12,
                defer_until = ?13, estimate_min = ?14, energy = ?15, parent_id = ?16, series_id = ?17,
                rollover_count = ?18, waiting_on = ?19, external_ref_json = ?20,
                urgency = ?21, position = ?22, updated_at = ?23, completed_at = ?24, deleted_at = ?25
             WHERE id = ?26;",
            params![
                next.title,
                next.description,
                next.status.as_str(),
                i64::from(next.priority.level()),
                next.workspace_id.to_string(),
                next.project_id.map(|p| p.to_string()),
                next.category_id.map(|c| c.to_string()),
                next.due_at.map(ts_to_sql),
                i64::from(next.due_has_time),
                next.scheduled_for.map(date_to_sql),
                next.start_at.map(ts_to_sql),
                next.end_at.map(ts_to_sql),
                next.defer_until.map(ts_to_sql),
                next.estimate_min,
                next.energy.map(energy_to_sql),
                next.parent_id.map(|p| p.to_string()),
                next.series_id.map(|s| s.to_string()),
                next.rollover_count,
                next.waiting_on,
                external_ref_json,
                next.urgency,
                next.position,
                ts_to_sql(now),
                next.completed_at.map(ts_to_sql),
                next.deleted_at.map(ts_to_sql),
                &id_str,
            ],
        )?;

        if existing.tags != next.tags {
            replace_task_tags(tx, &id_str, &next.tags)?;
        }
        if existing.depends_on != next.depends_on {
            replace_task_deps(tx, &id_str, &next.depends_on)?;
        }

        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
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
            ENTITY_TASK,
            &id_str,
            "description",
            &existing.description,
            &next.description,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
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
            ENTITY_TASK,
            &id_str,
            "priority",
            &existing.priority,
            &next.priority,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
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
            ENTITY_TASK,
            &id_str,
            "project_id",
            &existing.project_id,
            &next.project_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "category_id",
            &existing.category_id,
            &next.category_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "tags",
            &existing.tags,
            &next.tags,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "depends_on",
            &existing.depends_on,
            &next.depends_on,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "due_at",
            &existing.due_at,
            &next.due_at,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "due_has_time",
            &existing.due_has_time,
            &next.due_has_time,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "scheduled_for",
            &existing.scheduled_for,
            &next.scheduled_for,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "start_at",
            &existing.start_at,
            &next.start_at,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "end_at",
            &existing.end_at,
            &next.end_at,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "defer_until",
            &existing.defer_until,
            &next.defer_until,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "estimate_min",
            &existing.estimate_min,
            &next.estimate_min,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "energy",
            &existing.energy,
            &next.energy,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "parent_id",
            &existing.parent_id,
            &next.parent_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "series_id",
            &existing.series_id,
            &next.series_id,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "rollover_count",
            &existing.rollover_count,
            &next.rollover_count,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "waiting_on",
            &existing.waiting_on,
            &next.waiting_on,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "external_ref",
            &existing.external_ref,
            &next.external_ref,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "urgency",
            &existing.urgency,
            &next.urgency,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "position",
            &existing.position,
            &next.position,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "completed_at",
            &existing.completed_at,
            &next.completed_at,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_TASK,
            &id_str,
            "deleted_at",
            &existing.deleted_at,
            &next.deleted_at,
            &actor,
            now,
        )?;

        // Linked External task whose account pushes status: queue the push.
        crate::repo::sync::SyncRepo::on_task_updated(batch, &existing, &next)?;
        // Task time block in a workspace bound to a calendar account: queue its push.
        crate::repo::calendar_sync::on_task_written(batch, Some(&existing), &next)?;

        Ok(next)
    }

    /// Transition a task's status using §5.4 workflow validation, updating `completed_at` and
    /// writing matching `AuditLog` entries in the same transaction.
    pub fn transition_status(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        target: TaskStatus,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.transition_status(target, batch.now())?;
        Self::update(batch, &task)
    }

    /// Replace all tags on a task inside `batch`.
    pub fn set_tags(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        tags: Vec<TagId>,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.tags = tags;
        Self::update(batch, &task)
    }

    /// Add a single tag to a task inside `batch` (idempotent if already present).
    pub fn add_tag(batch: &mut BatchTx<'_>, id: TaskId, tag_id: TagId) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        if !task.tags.contains(&tag_id) {
            task.tags.push(tag_id);
        }
        Self::update(batch, &task)
    }

    /// Remove a single tag from a task inside `batch`.
    pub fn remove_tag(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        tag_id: TagId,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.tags.retain(|t| *t != tag_id);
        Self::update(batch, &task)
    }

    /// Replace all dependencies (`depends_on`) on a task inside `batch`.
    pub fn set_dependencies(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        depends_on: Vec<TaskId>,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.depends_on = depends_on;
        Self::update(batch, &task)
    }

    /// Add a prerequisite dependency to a task inside `batch`.
    pub fn add_dependency(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        depends_on_id: TaskId,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        if !task.depends_on.contains(&depends_on_id) {
            task.depends_on.push(depends_on_id);
        }
        Self::update(batch, &task)
    }

    /// Remove a prerequisite dependency from a task inside `batch`.
    pub fn remove_dependency(
        batch: &mut BatchTx<'_>,
        id: TaskId,
        depends_on_id: TaskId,
    ) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.depends_on.retain(|d| *d != depends_on_id);
        Self::update(batch, &task)
    }

    /// Soft-delete a task (move to Trash by setting `deleted_at = Some(now)`).
    pub fn soft_delete(batch: &mut BatchTx<'_>, id: TaskId) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.deleted_at = Some(batch.now());
        Self::update(batch, &task)
    }

    /// Restore a soft-deleted task from Trash (`deleted_at = None`).
    pub fn restore(batch: &mut BatchTx<'_>, id: TaskId) -> Result<Task, StoreError> {
        let mut task = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        task.deleted_at = None;
        Self::update(batch, &task)
    }

    /// Permanently delete a task and cascade dependent rows inside `batch`, recording an audit
    /// snapshot. Its subtasks stay, as top-level tasks.
    pub fn hard_delete(batch: &mut BatchTx<'_>, id: TaskId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TASK,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_task_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TASK,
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
