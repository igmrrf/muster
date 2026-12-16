//! SavedView repository with transactional audit logging (§5.6).

use muster_core::{SavedView, SavedViewId, ViewLayout};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{BatchTx, view_layout_from_sql, view_layout_to_sql};

pub const ENTITY_SAVED_VIEW: &str = "saved_view";

fn map_saved_view_row(row: &rusqlite::Row<'_>) -> Result<SavedView, StoreError> {
    let id_str: String = row.get(0)?;
    let name: String = row.get(1)?;
    let query: String = row.get(2)?;
    let layout_str: String = row.get(3)?;
    let group_by: Option<String> = row.get(4)?;
    let sort_by: Option<String> = row.get(5)?;
    let pinned: i64 = row.get(6)?;
    let position: f64 = row.get(7)?;

    Ok(SavedView {
        id: SavedViewId::parse(&id_str)?,
        name,
        query,
        layout: view_layout_from_sql(&layout_str)?,
        group_by,
        sort_by,
        pinned_to_home: pinned != 0,
        position,
    })
}

pub(crate) fn insert_saved_view_raw(conn: &Connection, view: &SavedView) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO saved_views (
            id, name, query, layout, group_by, sort_by, pinned_to_home, position
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            view.id.to_string(),
            view.name,
            view.query,
            view_layout_to_sql(view.layout),
            view.group_by,
            view.sort_by,
            i64::from(view.pinned_to_home),
            view.position,
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_saved_view_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM saved_views WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_saved_view_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
) -> Result<(), StoreError> {
    match field {
        "name" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET name = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "query" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET query = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "layout" => {
            let v: ViewLayout = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET layout = ?1 WHERE id = ?2;",
                params![view_layout_to_sql(v), id],
            )?;
        }
        "group_by" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET group_by = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "sort_by" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET sort_by = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "pinned_to_home" => {
            let v: bool = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET pinned_to_home = ?1 WHERE id = ?2;",
                params![i64::from(v), id],
            )?;
        }
        "position" => {
            let v: f64 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE saved_views SET position = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "saved_views",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`SavedView`] entities.
pub struct SavedViewsRepo;

impl SavedViewsRepo {
    /// Fetch a saved view by ID.
    pub fn get(conn: &Connection, id: SavedViewId) -> Result<Option<SavedView>, StoreError> {
        conn.query_row(
            "SELECT id, name, query, layout, group_by, sort_by, pinned_to_home, position
             FROM saved_views WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_saved_view_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a saved view by case-insensitive name.
    pub fn get_by_name(conn: &Connection, name: &str) -> Result<Option<SavedView>, StoreError> {
        conn.query_row(
            "SELECT id, name, query, layout, group_by, sort_by, pinned_to_home, position
             FROM saved_views WHERE name = ?1 COLLATE NOCASE;",
            params![name.trim()],
            |row| Ok(map_saved_view_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all saved views ordered by position then name.
    pub fn list(conn: &Connection) -> Result<Vec<SavedView>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, name, query, layout, group_by, sort_by, pinned_to_home, position
             FROM saved_views
             ORDER BY position ASC, name COLLATE NOCASE ASC;",
        )?;
        let rows = stmt.query_map([], |row| Ok(map_saved_view_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a saved view inside `batch` with audit logging.
    pub fn create(batch: &mut BatchTx<'_>, view: &SavedView) -> Result<SavedView, StoreError> {
        insert_saved_view_raw(batch.tx(), view)?;
        let snapshot = serde_json::to_string(view)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_SAVED_VIEW,
            &view.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(view.clone())
    }

    /// Update a saved view inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &SavedView) -> Result<SavedView, StoreError> {
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_SAVED_VIEW,
            id: updated.id.to_string(),
        })?;
        let id_str = updated.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        tx.execute(
            "UPDATE saved_views SET
                name = ?1, query = ?2, layout = ?3, group_by = ?4,
                sort_by = ?5, pinned_to_home = ?6, position = ?7
             WHERE id = ?8;",
            params![
                updated.name,
                updated.query,
                view_layout_to_sql(updated.layout),
                updated.group_by,
                updated.sort_by,
                i64::from(updated.pinned_to_home),
                updated.position,
                &id_str,
            ],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "name",
            &existing.name,
            &updated.name,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "query",
            &existing.query,
            &updated.query,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "layout",
            &existing.layout,
            &updated.layout,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "group_by",
            &existing.group_by,
            &updated.group_by,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "sort_by",
            &existing.sort_by,
            &updated.sort_by,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "pinned_to_home",
            &existing.pinned_to_home,
            &updated.pinned_to_home,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_SAVED_VIEW,
            &id_str,
            "position",
            &existing.position,
            &updated.position,
            &actor,
            now,
        )?;

        Ok(updated.clone())
    }

    /// Delete a saved view inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: SavedViewId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_SAVED_VIEW,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_saved_view_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_SAVED_VIEW,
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
