//! Category repository with transactional audit logging.

use muster_core::{Category, CategoryId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::BatchTx;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};

pub const ENTITY_CATEGORY: &str = "category";

fn map_category_row(row: &rusqlite::Row<'_>) -> Result<Category, StoreError> {
    let id_str: String = row.get(0)?;
    Ok(Category {
        id: CategoryId::parse(&id_str)?,
        name: row.get(1)?,
        color: row.get(2)?,
        icon: row.get(3)?,
        position: row.get(4)?,
    })
}

pub(crate) fn insert_category_raw(conn: &Connection, cat: &Category) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO categories (id, name, color, icon, position)
         VALUES (?1, ?2, ?3, ?4, ?5);",
        params![
            cat.id.to_string(),
            cat.name,
            cat.color,
            cat.icon,
            cat.position
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_category_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM categories WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_category_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
) -> Result<(), StoreError> {
    match field {
        "name" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE categories SET name = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "color" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE categories SET color = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "icon" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE categories SET icon = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        "position" => {
            let v: f64 = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE categories SET position = ?1 WHERE id = ?2;",
                params![v, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "categories",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`Category`] entities.
pub struct CategoriesRepo;

impl CategoriesRepo {
    /// Fetch a category by ID.
    pub fn get(conn: &Connection, id: CategoryId) -> Result<Option<Category>, StoreError> {
        conn.query_row(
            "SELECT id, name, color, icon, position FROM categories WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_category_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a category by case-insensitive name.
    pub fn get_by_name(conn: &Connection, name: &str) -> Result<Option<Category>, StoreError> {
        conn.query_row(
            "SELECT id, name, color, icon, position FROM categories WHERE name = ?1 COLLATE NOCASE;",
            params![name.trim()],
            |row| Ok(map_category_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all categories ordered by position then name.
    pub fn list(conn: &Connection) -> Result<Vec<Category>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, name, color, icon, position
             FROM categories
             ORDER BY position ASC, name COLLATE NOCASE ASC;",
        )?;
        let rows = stmt.query_map([], |row| Ok(map_category_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a category inside `batch` with audit logging.
    pub fn create(batch: &mut BatchTx<'_>, cat: &Category) -> Result<Category, StoreError> {
        insert_category_raw(batch.tx(), cat)?;
        let snapshot = serde_json::to_string(cat)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_CATEGORY,
            &cat.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(cat.clone())
    }

    /// Update a category inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Category) -> Result<Category, StoreError> {
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_CATEGORY,
            id: updated.id.to_string(),
        })?;
        let id_str = updated.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        tx.execute(
            "UPDATE categories SET name = ?1, color = ?2, icon = ?3, position = ?4 WHERE id = ?5;",
            params![
                updated.name,
                updated.color,
                updated.icon,
                updated.position,
                &id_str,
            ],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_CATEGORY,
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
            ENTITY_CATEGORY,
            &id_str,
            "color",
            &existing.color,
            &updated.color,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_CATEGORY,
            &id_str,
            "icon",
            &existing.icon,
            &updated.icon,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_CATEGORY,
            &id_str,
            "position",
            &existing.position,
            &updated.position,
            &actor,
            now,
        )?;

        Ok(updated.clone())
    }

    /// Delete a category inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: CategoryId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_CATEGORY,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_category_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_CATEGORY,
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
