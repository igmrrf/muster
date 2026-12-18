//! In-house `PRAGMA user_version` transactional migration runner (ADR-0005).

use rusqlite::Connection;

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
];

/// Highest schema version known to this build.
pub const LATEST_VERSION: i32 = 6;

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
    let mut current = current_user_version(conn)?;

    if current > latest {
        return Err(StoreError::UnsupportedSchemaVersion { current, latest });
    }

    let limit = target_version.map_or(latest, |t| t.min(latest));

    for migration in migrations {
        if migration.version <= current {
            continue;
        }
        if migration.version > limit {
            break;
        }

        let tx = conn.transaction()?;
        tx.execute_batch(migration.sql)
            .map_err(|source| StoreError::Migration {
                version: migration.version,
                name: migration.name,
                source,
            })?;
        tx.pragma_update(None, "user_version", migration.version)?;
        tx.commit()?;
        current = migration.version;
    }

    Ok(current)
}
