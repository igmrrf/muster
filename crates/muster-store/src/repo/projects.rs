//! Project repository with transactional audit logging.

use jiff::Timestamp;
use muster_core::{Project, ProjectId, WorkspaceId, validate_slug};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{BatchTx, ts_from_sql, ts_to_sql};

pub const ENTITY_PROJECT: &str = "project";

fn map_project_row(row: &rusqlite::Row<'_>) -> Result<Project, StoreError> {
    let id_str: String = row.get(0)?;
    let ws_str: String = row.get(1)?;
    let name: String = row.get(2)?;
    let slug: String = row.get(3)?;
    let description: String = row.get(4)?;
    let color: Option<String> = row.get(5)?;
    let icon: Option<String> = row.get(6)?;
    let archived: i64 = row.get(7)?;
    let position: f64 = row.get(8)?;
    let created_str: String = row.get(9)?;
    let updated_str: String = row.get(10)?;

    Ok(Project {
        id: ProjectId::parse(&id_str)?,
        workspace_id: WorkspaceId::parse(&ws_str)?,
        name,
        slug,
        description,
        color,
        icon,
        archived: archived != 0,
        position,
        created_at: ts_from_sql(&created_str, "projects.created_at")?,
        updated_at: ts_from_sql(&updated_str, "projects.updated_at")?,
    })
}

pub(crate) fn insert_project_raw(conn: &Connection, project: &Project) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO projects (
            id, workspace_id, name, slug, description, color, icon,
            archived, position, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
        params![
            project.id.to_string(),
            project.workspace_id.to_string(),
            project.name,
            project.slug,
            project.description,
            project.color,
            project.icon,
            i64::from(project.archived),
            project.position,
            ts_to_sql(project.created_at),
            ts_to_sql(project.updated_at),
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_project_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM projects WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_project_field(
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
                "UPDATE projects SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.to_string(), now_str, id],
            )?;
        }
        "name" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET name = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "slug" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET slug = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "description" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET description = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "color" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET color = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "icon" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET icon = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "archived" => {
            let v: bool = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET archived = ?1, updated_at = ?2 WHERE id = ?3;",
                params![i64::from(v), now_str, id],
            )?;
        }
        "position" => {
            let v: f64 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE projects SET position = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "projects",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`Project`] entities.
pub struct ProjectsRepo;

impl ProjectsRepo {
    /// Fetch a project by ID.
    pub fn get(conn: &Connection, id: ProjectId) -> Result<Option<Project>, StoreError> {
        conn.query_row(
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_project_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a project by workspace and case-insensitive slug.
    pub fn get_by_slug(
        conn: &Connection,
        workspace_id: WorkspaceId,
        slug: &str,
    ) -> Result<Option<Project>, StoreError> {
        let normalized = validate_slug(slug)?;
        conn.query_row(
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects
             WHERE workspace_id = ?1 AND slug = ?2 COLLATE NOCASE;",
            params![workspace_id.to_string(), normalized],
            |row| Ok(map_project_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all projects in `workspace_id`, ordered by position then name.
    pub fn list_by_workspace(
        conn: &Connection,
        workspace_id: WorkspaceId,
        include_archived: bool,
    ) -> Result<Vec<Project>, StoreError> {
        let sql = if include_archived {
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects
             WHERE workspace_id = ?1
             ORDER BY position ASC, name COLLATE NOCASE ASC;"
        } else {
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects
             WHERE workspace_id = ?1 AND archived = 0
             ORDER BY position ASC, name COLLATE NOCASE ASC;"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![workspace_id.to_string()], |row| {
            Ok(map_project_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List all projects across all workspaces.
    pub fn list_all(conn: &Connection, include_archived: bool) -> Result<Vec<Project>, StoreError> {
        let sql = if include_archived {
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects
             ORDER BY position ASC, name COLLATE NOCASE ASC;"
        } else {
            "SELECT id, workspace_id, name, slug, description, color, icon,
                    archived, position, created_at, updated_at
             FROM projects
             WHERE archived = 0
             ORDER BY position ASC, name COLLATE NOCASE ASC;"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| Ok(map_project_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a project inside `batch` with audit logging.
    pub fn create(batch: &mut BatchTx<'_>, project: &Project) -> Result<Project, StoreError> {
        let mut next = project.clone();
        next.slug = validate_slug(&project.slug)?;
        next.created_at = batch.now();
        next.updated_at = batch.now();

        insert_project_raw(batch.tx(), &next)?;
        let snapshot = serde_json::to_string(&next)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_PROJECT,
            &next.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(next)
    }

    /// Update an existing project inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Project) -> Result<Project, StoreError> {
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_PROJECT,
            id: updated.id.to_string(),
        })?;
        let mut next = updated.clone();
        next.slug = validate_slug(&updated.slug)?;
        next.created_at = existing.created_at;
        next.updated_at = batch.now();

        let id_str = next.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        tx.execute(
            "UPDATE projects SET
                workspace_id = ?1, name = ?2, slug = ?3, description = ?4, color = ?5,
                icon = ?6, archived = ?7, position = ?8, updated_at = ?9
             WHERE id = ?10;",
            params![
                next.workspace_id.to_string(),
                next.name,
                next.slug,
                next.description,
                next.color,
                next.icon,
                i64::from(next.archived),
                next.position,
                ts_to_sql(now),
                &id_str,
            ],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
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
            ENTITY_PROJECT,
            &id_str,
            "name",
            &existing.name,
            &next.name,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
            &id_str,
            "slug",
            &existing.slug,
            &next.slug,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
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
            ENTITY_PROJECT,
            &id_str,
            "color",
            &existing.color,
            &next.color,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
            &id_str,
            "icon",
            &existing.icon,
            &next.icon,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
            &id_str,
            "archived",
            &existing.archived,
            &next.archived,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_PROJECT,
            &id_str,
            "position",
            &existing.position,
            &next.position,
            &actor,
            now,
        )?;

        Ok(next)
    }

    /// Delete a project by ID inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: ProjectId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_PROJECT,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_project_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_PROJECT,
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
