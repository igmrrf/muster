//! Workspace repository enforcing ADR-0001 two-level nesting and transactional audit logging.

use jiff::Timestamp;
use muster_core::{
    LinkedAccountRef, WorkHours, Workspace, WorkspaceId, WorkspaceKind, validate_slug,
    validate_workspace_hierarchy,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::ai::AiRepo;
use crate::repo::ai_summaries::AiSummariesRepo;
use crate::repo::audit_log::{
    AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, record_field_diff, record_raw,
};
use crate::repo::{
    BatchTx, ts_from_sql, ts_to_sql, workspace_kind_from_sql, workspace_kind_to_sql,
};

pub const ENTITY_WORKSPACE: &str = "workspace";

fn map_workspace_row(row: &rusqlite::Row<'_>) -> Result<Workspace, StoreError> {
    let id_str: String = row.get(0)?;
    let name: String = row.get(1)?;
    let slug: String = row.get(2)?;
    let color: Option<String> = row.get(3)?;
    let icon: Option<String> = row.get(4)?;
    let kind_str: String = row.get(5)?;
    let parent_str: Option<String> = row.get(6)?;
    let work_hours_json: Option<String> = row.get(7)?;
    let ai_enabled_int: Option<i64> = row.get(8)?;
    let ai_provider: Option<String> = row.get(9)?;
    let linked_accounts_json: String = row.get(10)?;
    let created_str: String = row.get(11)?;
    let updated_str: String = row.get(12)?;

    let work_hours: Option<WorkHours> = work_hours_json
        .map(|j| serde_json::from_str(&j))
        .transpose()?;
    let linked_accounts: Vec<LinkedAccountRef> = serde_json::from_str(&linked_accounts_json)?;

    Ok(Workspace {
        id: WorkspaceId::parse(&id_str)?,
        name,
        slug,
        color,
        icon,
        kind: workspace_kind_from_sql(&kind_str)?,
        parent_id: parent_str.map(|s| WorkspaceId::parse(&s)).transpose()?,
        work_hours,
        ai_enabled: ai_enabled_int.map(|v| v != 0),
        ai_provider,
        linked_accounts,
        created_at: ts_from_sql(&created_str, "workspaces.created_at")?,
        updated_at: ts_from_sql(&updated_str, "workspaces.updated_at")?,
    })
}

pub(crate) fn insert_workspace_raw(conn: &Connection, ws: &Workspace) -> Result<(), StoreError> {
    let work_hours_json = ws
        .work_hours
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let linked_accounts_json = serde_json::to_string(&ws.linked_accounts)?;
    conn.execute(
        "INSERT INTO workspaces (
            id, name, slug, color, icon, kind, parent_id,
            work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
            created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);",
        params![
            ws.id.to_string(),
            ws.name,
            ws.slug,
            ws.color,
            ws.icon,
            workspace_kind_to_sql(ws.kind),
            ws.parent_id.map(|id| id.to_string()),
            work_hours_json,
            ws.ai_enabled.map(i64::from),
            ws.ai_provider,
            linked_accounts_json,
            ts_to_sql(ws.created_at),
            ts_to_sql(ws.updated_at),
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_workspace_raw(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute("DELETE FROM workspaces WHERE id = ?1;", params![id])?;
    Ok(())
}

pub(crate) fn apply_workspace_field(
    conn: &Connection,
    id: &str,
    field: &str,
    value_json: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now_str = ts_to_sql(now);
    match field {
        "name" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET name = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "slug" => {
            let v: String = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET slug = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "color" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET color = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "icon" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET icon = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "kind" => {
            let v: WorkspaceKind = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET kind = ?1, updated_at = ?2 WHERE id = ?3;",
                params![workspace_kind_to_sql(v), now_str, id],
            )?;
        }
        "parent_id" => {
            let v: Option<WorkspaceId> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET parent_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(|p| p.to_string()), now_str, id],
            )?;
        }
        "work_hours" => {
            let v: Option<WorkHours> = serde_json::from_str(value_json)?;
            let j = v.as_ref().map(serde_json::to_string).transpose()?;
            conn.execute(
                "UPDATE workspaces SET work_hours_json = ?1, updated_at = ?2 WHERE id = ?3;",
                params![j, now_str, id],
            )?;
        }
        "ai_enabled" => {
            let v: Option<bool> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET ai_enabled = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v.map(i64::from), now_str, id],
            )?;
        }
        "ai_provider" => {
            let v: Option<String> = serde_json::from_str(value_json)?;
            conn.execute(
                "UPDATE workspaces SET ai_provider = ?1, updated_at = ?2 WHERE id = ?3;",
                params![v, now_str, id],
            )?;
        }
        "linked_accounts" => {
            let v: Vec<LinkedAccountRef> = serde_json::from_str(value_json)?;
            let j = serde_json::to_string(&v)?;
            conn.execute(
                "UPDATE workspaces SET linked_accounts_json = ?1, updated_at = ?2 WHERE id = ?3;",
                params![j, now_str, id],
            )?;
        }
        other => {
            return Err(StoreError::InvalidData {
                context: "workspaces",
                reason: format!("unknown auditable field `{other}`"),
            });
        }
    }
    Ok(())
}

/// Repository for [`Workspace`] entities.
pub struct WorkspacesRepo;

impl WorkspacesRepo {
    /// Fetch a workspace by ID.
    pub fn get(conn: &Connection, id: WorkspaceId) -> Result<Option<Workspace>, StoreError> {
        conn.query_row(
            "SELECT id, name, slug, color, icon, kind, parent_id,
                    work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
                    created_at, updated_at
             FROM workspaces WHERE id = ?1;",
            params![id.to_string()],
            |row| Ok(map_workspace_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// Fetch a workspace by case-insensitive slug (leading `@` optional).
    pub fn get_by_slug(conn: &Connection, slug: &str) -> Result<Option<Workspace>, StoreError> {
        let normalized = validate_slug(slug)?;
        conn.query_row(
            "SELECT id, name, slug, color, icon, kind, parent_id,
                    work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
                    created_at, updated_at
             FROM workspaces WHERE slug = ?1 COLLATE NOCASE;",
            params![normalized],
            |row| Ok(map_workspace_row(row)),
        )
        .optional()?
        .transpose()
    }

    /// List all workspaces ordered by parent_id (top-level first) then name.
    pub fn list(conn: &Connection) -> Result<Vec<Workspace>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, name, slug, color, icon, kind, parent_id,
                    work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
                    created_at, updated_at
             FROM workspaces
             ORDER BY (parent_id IS NOT NULL) ASC, name COLLATE NOCASE ASC;",
        )?;
        let rows = stmt.query_map([], |row| Ok(map_workspace_row(row)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List direct child workspaces of `parent_id`.
    pub fn list_children(
        conn: &Connection,
        parent_id: WorkspaceId,
    ) -> Result<Vec<Workspace>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, name, slug, color, icon, kind, parent_id,
                    work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
                    created_at, updated_at
             FROM workspaces
             WHERE parent_id = ?1
             ORDER BY name COLLATE NOCASE ASC;",
        )?;
        let rows = stmt.query_map(params![parent_id.to_string()], |row| {
            Ok(map_workspace_row(row))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Create a workspace inside `batch`, enforcing the 2-level hierarchy invariant and recording audit log.
    pub fn create(batch: &mut BatchTx<'_>, ws: &Workspace) -> Result<Workspace, StoreError> {
        if let Some(ref wh) = ws.work_hours {
            wh.validate()?;
        }
        let existing = Self::list(batch.tx())?;
        validate_workspace_hierarchy(ws, &existing)?;

        let mut normalized = ws.clone();
        normalized.slug = validate_slug(&ws.slug)?;
        normalized.created_at = batch.now();
        normalized.updated_at = batch.now();

        insert_workspace_raw(batch.tx(), &normalized)?;
        let snapshot = serde_json::to_string(&normalized)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_WORKSPACE,
            &normalized.id.to_string(),
            AUDIT_FIELD_CREATE,
            None,
            Some(snapshot),
            batch.actor(),
            batch.now(),
        )?;
        Ok(normalized)
    }

    /// Update an existing workspace inside `batch`, recording per-field audit log diffs.
    pub fn update(batch: &mut BatchTx<'_>, updated: &Workspace) -> Result<Workspace, StoreError> {
        let existing = Self::get(batch.tx(), updated.id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_WORKSPACE,
            id: updated.id.to_string(),
        })?;

        if let Some(ref wh) = updated.work_hours {
            wh.validate()?;
        }
        let all = Self::list(batch.tx())?;
        validate_workspace_hierarchy(updated, &all)?;
        let ai_change = effective_ai_change(&all, updated);

        let mut next = updated.clone();
        next.slug = validate_slug(&updated.slug)?;
        next.created_at = existing.created_at;
        next.updated_at = batch.now();

        let id_str = next.id.to_string();
        let tx = batch.tx();
        let bid = batch.batch_id().to_owned();
        let actor = batch.actor().clone();
        let now = batch.now();

        let work_hours_json = next
            .work_hours
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let linked_accounts_json = serde_json::to_string(&next.linked_accounts)?;

        // P-105: an update that leaves every affected workspace's effective `ai` and
        // `ai_provider` as they were (e.g. `inherit (on)` -> `on`) keeps the cached summaries
        // that the raw-column trigger (migration 0016) deletes.
        let keep = if ai_change.changed {
            Vec::new()
        } else {
            AiSummariesRepo::stash_scoped(tx, &ai_change.affected)?
        };
        tx.execute(
            "UPDATE workspaces SET
                name = ?1, slug = ?2, color = ?3, icon = ?4, kind = ?5, parent_id = ?6,
                work_hours_json = ?7, ai_enabled = ?8, ai_provider = ?9, linked_accounts_json = ?10,
                updated_at = ?11
             WHERE id = ?12;",
            params![
                next.name,
                next.slug,
                next.color,
                next.icon,
                workspace_kind_to_sql(next.kind),
                next.parent_id.map(|p| p.to_string()),
                work_hours_json,
                next.ai_enabled.map(i64::from),
                next.ai_provider,
                linked_accounts_json,
                ts_to_sql(now),
                &id_str,
            ],
        )?;
        AiSummariesRepo::restore_stash(tx, &keep)?;
        if !ai_change.turned_off.is_empty() {
            AiRepo::revoke_consent_workspaces(tx, &ai_change.turned_off)?;
        }

        record_field_diff(
            tx,
            &bid,
            ENTITY_WORKSPACE,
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
            ENTITY_WORKSPACE,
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
            ENTITY_WORKSPACE,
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
            ENTITY_WORKSPACE,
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
            ENTITY_WORKSPACE,
            &id_str,
            "kind",
            &existing.kind,
            &next.kind,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_WORKSPACE,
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
            ENTITY_WORKSPACE,
            &id_str,
            "work_hours",
            &existing.work_hours,
            &next.work_hours,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_WORKSPACE,
            &id_str,
            "ai_enabled",
            &existing.ai_enabled,
            &next.ai_enabled,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_WORKSPACE,
            &id_str,
            "ai_provider",
            &existing.ai_provider,
            &next.ai_provider,
            &actor,
            now,
        )?;
        record_field_diff(
            tx,
            &bid,
            ENTITY_WORKSPACE,
            &id_str,
            "linked_accounts",
            &existing.linked_accounts,
            &next.linked_accounts,
            &actor,
            now,
        )?;

        Ok(next)
    }

    /// Delete a workspace by ID inside `batch`, recording an audit snapshot.
    pub fn delete(batch: &mut BatchTx<'_>, id: WorkspaceId) -> Result<(), StoreError> {
        let existing = Self::get(batch.tx(), id)?.ok_or_else(|| StoreError::NotFound {
            entity: ENTITY_WORKSPACE,
            id: id.to_string(),
        })?;
        let id_str = id.to_string();
        delete_workspace_raw(batch.tx(), &id_str)?;
        let snapshot = serde_json::to_string(&existing)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_WORKSPACE,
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

/// How a workspace update changes effective AI settings (the workspace and its children).
struct AiChange {
    /// The updated workspace and its children (before or after the update).
    affected: Vec<WorkspaceId>,
    /// Any affected workspace's effective `ai` or `ai_provider` changes.
    changed: bool,
    /// Affected workspaces whose effective `ai` goes from on to off.
    turned_off: Vec<WorkspaceId>,
}

fn effective_ai_change(before: &[Workspace], updated: &Workspace) -> AiChange {
    let after: Vec<Workspace> = before
        .iter()
        .map(|w| {
            if w.id == updated.id {
                updated.clone()
            } else {
                w.clone()
            }
        })
        .collect();
    let effective = |list: &[Workspace], id: WorkspaceId| {
        list.iter().find(|w| w.id == id).map(|w| {
            let parent = w.parent_id.and_then(|p| list.iter().find(|x| x.id == p));
            let s = w.resolve_settings(parent);
            (s.ai_enabled, s.ai_provider)
        })
    };
    let affected: Vec<WorkspaceId> = before
        .iter()
        .filter(|w| w.id == updated.id || w.parent_id == Some(updated.id))
        .map(|w| w.id)
        .collect();
    let mut changed = false;
    let mut turned_off = Vec::new();
    for id in &affected {
        let (old, new) = (effective(before, *id), effective(&after, *id));
        changed |= old != new;
        if old.as_ref().is_some_and(|o| o.0) && new.as_ref().is_some_and(|n| !n.0) {
            turned_off.push(*id);
        }
    }
    AiChange {
        affected,
        changed,
        turned_off,
    }
}
