//! AuditLog repository and low-level recording helpers (§5.6).

use std::str::FromStr;

use jiff::Timestamp;
use muster_core::{AuditActor, AuditLog, AuditLogId};
use rusqlite::{Connection, params};
use serde::Serialize;

use crate::error::StoreError;
use crate::repo::{ts_from_sql, ts_to_sql};

/// Special `audit_log.field` value representing entity creation (JSON snapshot in `new_value`).
pub const AUDIT_FIELD_CREATE: &str = "__create__";

/// Special `audit_log.field` value representing entity deletion (JSON snapshot in `old_value`).
pub const AUDIT_FIELD_DELETE: &str = "__delete__";

/// Stored `audit_log` row paired with its batch ID and monotonic SQLite `rowid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLogRecord {
    pub rowid: i64,
    pub batch_id: String,
    pub entry: AuditLog,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_raw(
    conn: &Connection,
    batch_id: &str,
    entity_type: &str,
    entity_id: &str,
    field: &str,
    old_value: Option<String>,
    new_value: Option<String>,
    actor: &AuditActor,
    timestamp: Timestamp,
) -> Result<AuditLogId, StoreError> {
    let id = AuditLogId::new();
    conn.execute(
        "INSERT INTO audit_log (
            id, batch_id, entity_type, entity_id, field, old_value, new_value, actor, timestamp
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9);",
        params![
            id.to_string(),
            batch_id,
            entity_type,
            entity_id,
            field,
            old_value,
            new_value,
            actor.to_string(),
            ts_to_sql(timestamp),
        ],
    )?;
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_field_diff<T: PartialEq + Serialize>(
    conn: &Connection,
    batch_id: &str,
    entity_type: &str,
    entity_id: &str,
    field: &str,
    old: &T,
    new: &T,
    actor: &AuditActor,
    timestamp: Timestamp,
) -> Result<bool, StoreError> {
    if old == new {
        return Ok(false);
    }
    let old_json = serde_json::to_string(old)?;
    let new_json = serde_json::to_string(new)?;
    record_raw(
        conn,
        batch_id,
        entity_type,
        entity_id,
        field,
        Some(old_json),
        Some(new_json),
        actor,
        timestamp,
    )?;
    Ok(true)
}

fn map_audit_row(row: &rusqlite::Row<'_>) -> Result<AuditLogRecord, StoreError> {
    let rowid: i64 = row.get(0)?;
    let id_str: String = row.get(1)?;
    let batch_id: String = row.get(2)?;
    let entity_type: String = row.get(3)?;
    let entity_id: String = row.get(4)?;
    let field: String = row.get(5)?;
    let old_value: Option<String> = row.get(6)?;
    let new_value: Option<String> = row.get(7)?;
    let actor_str: String = row.get(8)?;
    let ts_str: String = row.get(9)?;

    Ok(AuditLogRecord {
        rowid,
        batch_id,
        entry: AuditLog {
            id: AuditLogId::parse(&id_str)?,
            entity_type,
            entity_id,
            field,
            old_value,
            new_value,
            actor: AuditActor::from_str(&actor_str)?,
            timestamp: ts_from_sql(&ts_str, "audit_log.timestamp")?,
        },
    })
}

/// Read-only queries over the immutable `audit_log` table.
pub struct AuditLogRepo;

impl AuditLogRepo {
    /// List all audit entries for a given `(entity_type, entity_id)` in chronological order.
    pub fn list_by_entity(
        conn: &Connection,
        entity_type: &str,
        entity_id: &str,
    ) -> Result<Vec<AuditLogRecord>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT rowid, id, batch_id, entity_type, entity_id, field, old_value, new_value, actor, timestamp
             FROM audit_log
             WHERE entity_type = ?1 AND entity_id = ?2
             ORDER BY rowid ASC;",
        )?;
        let rows = stmt.query_map(params![entity_type, entity_id], |row| {
            Ok(map_audit_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List all audit entries sharing `batch_id` in chronological (`rowid ASC`) order.
    pub fn list_by_batch(
        conn: &Connection,
        batch_id: &str,
    ) -> Result<Vec<AuditLogRecord>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT rowid, id, batch_id, entity_type, entity_id, field, old_value, new_value, actor, timestamp
             FROM audit_log
             WHERE batch_id = ?1
             ORDER BY rowid ASC;",
        )?;
        let rows = stmt.query_map(params![batch_id], |row| Ok(map_audit_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List the most recent `limit` audit entries (newest first).
    pub fn list_recent(conn: &Connection, limit: usize) -> Result<Vec<AuditLogRecord>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT rowid, id, batch_id, entity_type, entity_id, field, old_value, new_value, actor, timestamp
             FROM audit_log
             ORDER BY rowid DESC
             LIMIT ?1;",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| Ok(map_audit_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Return total number of rows in `audit_log`.
    pub fn count(conn: &Connection) -> Result<usize, StoreError> {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM audit_log;", [], |row| row.get(0))?;
        Ok(n as usize)
    }
}
