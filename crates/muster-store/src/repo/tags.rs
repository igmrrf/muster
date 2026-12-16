//! Tag repository with case-insensitive normalization and transactional audit logging.

use muster_core::{Tag, TagId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::BatchTx;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};

pub const ENTITY_TAG: &str = "tag";

fn map_tag_row(row: &rusqlite::Row<'_>) -> Result<Tag, StoreError> {
    let id_str: String = row.get(0)?;
    Ok(Tag {
        id: TagId::parse(&id_str)?,
        name: row.get(1)?,
        color: row.get(2)?,
    })
}

pub(crate) fn insert_tag_raw(conn: &Connection, tag: &Tag) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO tags (id, name, color) VALUES (?1, ?2, ?3);",
        params![tag.id.to_string(), tag.name, tag.color],
    )?;
    Ok(())
}

pub(crate) fn delete_tag_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM tags WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_tag_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
) -> Result<(), StoreError> {
    match field {
        "name" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute("UPDATE tags SET name = ?1 WHERE id = ?2;", params![v, id])?;
        }
        "color" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute("UPDATE tags SET color = ?1 WHERE id = ?2;", params![v, id])?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "tags",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`Tag`] entities.
pub struct TagsRepo;

impl TagsRepo {
    /// Fetch a tag by ID.
    pub fn get(conn: &Connection, id: TagId) -> Result<Option<Tag>, StoreError> {
        conn.query_row(
            "SELECT id, name, color FROM tags WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_tag_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a tag by normalized case-insensitive name (leading `#` optional).
    pub fn get_by_name(conn: &Connection, raw_name: &str) -> Result<Option<Tag>, StoreError> {
        let normalized = Tag::normalize_name(raw_name)?;
        conn.query_row(
            "SELECT id, name, color FROM tags WHERE name = ?1 COLLATE NOCASE;",
            params![normalized],
            |row| Ok(map_tag_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all tags ordered alphabetically.
    pub fn list(conn: &Connection) -> Result<Vec<Tag>, StoreError> {
        let mut stmt =
            conn.prepare("SELECT id, name, color FROM tags ORDER BY name COLLATE NOCASE ASC;")?;
        let rows = stmt.query_map([], |row| Ok(map_tag_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a validated, normalized tag inside `batch` with audit logging.
    pub fn create(batch: &mut BatchTx<'_>, tag: &Tag) -> Result<Tag, StoreError> {
        let mut next = tag.clone();
        next.name = Tag::normalize_name(&tag.name)?;
        insert_tag_raw(batch.tx(), &next)?;
        let snapshot = serde_json::to_string(&next)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TAG,
            &next.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(next)
    }

    /// Return an existing tag matching `raw_name`, or create it inside `batch`.
    pub fn get_or_create(
        batch: &mut BatchTx<'_>,
        raw_name: &str,
        color: Option<String>,
    ) -> Result<Tag, StoreError> {
        if let Some(existing) = Self::get_by_name(batch.tx(), raw_name)? {
            return Ok(existing);
        }
        let tag = Tag::new(raw_name, color)?;
        Self::create(batch, &tag)
    }

    /// Update a tag inside `batch` with per-field audit logging.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Tag) -> Result<Tag, StoreError> {
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TAG,
            id: updated.id.to_string(),
        })?;
        let mut next = updated.clone();
        next.name = Tag::normalize_name(&updated.name)?;
        let id_str = next.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        tx.execute(
            "UPDATE tags SET name = ?1, color = ?2 WHERE id = ?3;",
            params![next.name, next.color, &id_str],
        )?;

        record_field_diff(
            tx,
            &bid,
            ENTITY_TAG,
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
            ENTITY_TAG,
            &id_str,
            "color",
            &existing.color,
            &next.color,
            &actor,
            now,
        )?;

        Ok(next)
    }

    /// Delete a tag inside `batch` with audit logging.
    pub fn delete(batch: &mut BatchTx<'_>, id: TagId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_TAG,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_tag_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_TAG,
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
