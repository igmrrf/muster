//! Idempotent bootstrap seeding of default `Personal` workspace and 8 default categories (§5.3, §5.6).

use jiff::Timestamp;
use muster_core::{CategoryId, DEFAULT_STEP, SEEDED_CATEGORIES, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::ts_to_sql;

/// Slug of the default seeded Personal workspace.
pub const DEFAULT_WORKSPACE_SLUG: &str = "personal";

/// Result of running idempotent default database seeding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedReport {
    /// ID of the `Personal` workspace (newly inserted or already existing).
    pub personal_workspace_id: WorkspaceId,
    /// Whether the `Personal` workspace was created by this call.
    pub created_personal_workspace: bool,
    /// Number of default categories inserted by this call (`0` unless it created Personal).
    pub inserted_categories: usize,
}

/// Seed the default `Personal` workspace and, together with it, the 8 default categories
/// (`Technical`, `Research`, `Reviews`, `Meetings`, `Admin`, `Errand`, `Health`, `Finance`)
/// idempotently. Categories are only inserted when this call creates the Personal workspace.
pub fn seed_defaults(conn: &mut Connection, now: Timestamp) -> Result<SeedReport, StoreError> {
    // IMMEDIATE: take the write lock up front (waiting via busy_timeout) so concurrent opens by
    // the daemon, TUIs and CLI never hit a read-to-write upgrade SQLITE_BUSY.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now_str = ts_to_sql(now);

    let existing_personal: Option<String> = tx
        .query_row(
            "SELECT id FROM workspaces WHERE slug = ?1 COLLATE NOCASE;",
            params![DEFAULT_WORKSPACE_SLUG],
            |row| row.get(0),
        )
        .optional()?;

    let (personal_workspace_id, created_personal_workspace) = match existing_personal {
        Some(id_str) => (WorkspaceId::parse(&id_str)?, false),
        None => {
            let id = WorkspaceId::new();
            tx.execute(
                "INSERT INTO workspaces (
                    id, name, slug, color, icon, kind, parent_id,
                    work_hours_json, ai_enabled, ai_provider, linked_accounts_json,
                    created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, 'personal', NULL, NULL, NULL, NULL, '[]', ?6, ?7);",
                params![
                    id.to_string(),
                    "Personal",
                    DEFAULT_WORKSPACE_SLUG,
                    "blue",
                    "󰋜",
                    &now_str,
                    &now_str,
                ],
            )?;
            (id, true)
        }
    };

    // Categories are seeded with the Personal workspace only, i.e. on a fresh database: a
    // seeded category the user deleted or renamed (`muster category rm` / `rename`) must not
    // come back on the next open.
    let mut inserted_categories = 0usize;
    let seeds: &[_] = if created_personal_workspace {
        &SEEDED_CATEGORIES
    } else {
        &[]
    };
    for (idx, seed) in seeds.iter().enumerate() {
        let id = CategoryId::new();
        let position = ((idx + 1) as f64) * DEFAULT_STEP;
        let changed = tx.execute(
            "INSERT OR IGNORE INTO categories (id, name, color, icon, position)
             VALUES (?1, ?2, ?3, ?4, ?5);",
            params![id.to_string(), seed.name, seed.color, seed.icon, position],
        )?;
        inserted_categories += changed;
    }

    tx.commit()?;

    Ok(SeedReport {
        personal_workspace_id,
        created_personal_workspace,
        inserted_categories,
    })
}
