//! In-house `PRAGMA user_version` transactional migration runner (ADR-0005).

use rusqlite::{Connection, TransactionBehavior};

use crate::error::StoreError;

/// A single forward-only SQLite schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Target `PRAGMA user_version` after this migration succeeds (strictly ascending, >= 1).
    pub version: i32,
    /// Short human-readable migration name.
    pub name: &'static str,
    /// SQL batch executed inside a single transaction.
    pub sql: &'static str,
}

/// Ordered list of all embedded Muster SQLite migrations.
///
/// Versions are strictly ascending but need not be contiguous (parallel feature branches reserve
/// their own version numbers).
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_initial",
        sql: include_str!("../migrations/0001_initial.sql"),
    },
    Migration {
        version: 2,
        name: "0002_smart_lists",
        sql: include_str!("../migrations/0002_smart_lists.sql"),
    },
    Migration {
        version: 3,
        name: "0003_recurrence_series_lifecycle",
        sql: include_str!("../migrations/0003_recurrence_series_lifecycle.sql"),
    },
    Migration {
        version: 4,
        name: "0004_focus_time_notifications",
        sql: include_str!("../migrations/0004_focus_time_notifications.sql"),
    },
    Migration {
        version: 6,
        name: "0006_feed_engine",
        sql: include_str!("../migrations/0006_feed_engine.sql"),
    },
    Migration {
        version: 8,
        name: "0008_scheduler_runs",
        sql: include_str!("../migrations/0008_scheduler_runs.sql"),
    },
    Migration {
        version: 10,
        name: "0010_sync_engine",
        sql: include_str!("../migrations/0010_sync_engine.sql"),
    },
    Migration {
        version: 11,
        name: "0011_calendar_sync",
        sql: include_str!("../migrations/0011_calendar_sync.sql"),
    },
    Migration {
        version: 12,
        name: "0012_github_cache",
        sql: include_str!("../migrations/0012_github_cache.sql"),
    },
    Migration {
        version: 13,
        name: "0013_ai_usage_consent",
        sql: include_str!("../migrations/0013_ai_usage_consent.sql"),
    },
    Migration {
        version: 14,
        name: "0014_linear_cache",
        sql: include_str!("../migrations/0014_linear_cache.sql"),
    },
    Migration {
        version: 15,
        name: "0015_atlassian_jira",
        sql: include_str!("../migrations/0015_atlassian_jira.sql"),
    },
    Migration {
        version: 16,
        name: "0016_ai_summaries",
        sql: include_str!("../migrations/0016_ai_summaries.sql"),
    },
];

/// Highest schema version known to this build.
pub const LATEST_VERSION: i32 = 16;

/// Read the current `PRAGMA user_version` from `conn`.
pub fn current_user_version(conn: &Connection) -> Result<i32, StoreError> {
    Ok(conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?)
}

/// Migrate `conn` forward to [`LATEST_VERSION`], running each pending migration in its own
/// SQLite transaction. Idempotent when already at [`LATEST_VERSION`].
pub fn migrate(conn: &mut Connection) -> Result<i32, StoreError> {
    apply_migrations(conn, MIGRATIONS, None)
}

/// Migrate `conn` forward up to `target_version` (inclusive). Useful for step-by-step upgrade tests.
pub fn migrate_to(conn: &mut Connection, target_version: i32) -> Result<i32, StoreError> {
    apply_migrations(conn, MIGRATIONS, Some(target_version))
}

/// Apply a custom slice of ordered migrations transactionally up to `target_version` (or all if `None`).
pub fn apply_migrations(
    conn: &mut Connection,
    migrations: &[Migration],
    target_version: Option<i32>,
) -> Result<i32, StoreError> {
    let latest = migrations.last().map_or(0, |m| m.version);
    let limit = target_version.map_or(latest, |t| t.min(latest));

    loop {
        // IMMEDIATE: take the write lock before reading `user_version`, so two processes opening a
        // fresh database at once (daemon, TUIs, CLI) serialise here; the loser re-reads the
        // version after the winner commits and skips migrations that are already applied.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = current_user_version(&tx)?;
        if current > latest {
            return Err(StoreError::UnsupportedSchemaVersion { current, latest });
        }
        let Some(migration) = migrations
            .iter()
            .find(|m| m.version > current && m.version <= limit)
        else {
            tx.commit()?;
            return Ok(current);
        };
        tx.execute_batch(migration.sql)
            .map_err(|source| StoreError::Migration {
                version: migration.version,
                name: migration.name,
                source,
            })?;
        tx.pragma_update(None, "user_version", migration.version)?;
        tx.commit()?;
    }
}
