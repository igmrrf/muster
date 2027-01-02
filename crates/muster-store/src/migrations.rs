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
        version: 9,
        name: "0009_keep_subtasks",
        sql: include_str!("../migrations/0009_keep_subtasks.sql"),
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

/// Bookkeeping table that records every migration version applied to a database.
///
/// The runner creates it on its own (it is not a numbered migration). `PRAGMA user_version`
/// keeps the highest applied version; this table lets the runner notice a lower-numbered
/// migration that was registered after a higher one had already been applied (parallel
/// feature branches merge their reserved slots in any order) and apply it then.
pub const APPLIED_MIGRATIONS_TABLE: &str = "schema_migrations";

/// Versions recorded in [`APPLIED_MIGRATIONS_TABLE`], creating the table on first use.
///
/// A database migrated before the table existed is backfilled with every registered version
/// up to its `user_version`: the runner cannot know which of those really ran, so it trusts
/// the old version-only rule once (see `docs/adr/0005-rusqlite-with-inhouse-migrations.md`).
fn applied_versions(
    tx: &Connection,
    migrations: &[Migration],
    current: i32,
) -> Result<std::collections::BTreeSet<i32>, StoreError> {
    let exists: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1;",
        [APPLIED_MIGRATIONS_TABLE],
        |row| row.get(0),
    )?;
    if !exists {
        tx.execute_batch(&format!(
            "CREATE TABLE {APPLIED_MIGRATIONS_TABLE} (
                 version    INTEGER PRIMARY KEY,
                 name       TEXT NOT NULL,
                 applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
             );"
        ))?;
        for m in migrations.iter().filter(|m| m.version <= current) {
            record_applied(tx, m)?;
        }
    }
    let mut stmt = tx.prepare(&format!("SELECT version FROM {APPLIED_MIGRATIONS_TABLE};"))?;
    let rows = stmt.query_map([], |row| row.get::<_, i32>(0))?;
    let mut out = std::collections::BTreeSet::new();
    for row in rows {
        out.insert(row?);
    }
    Ok(out)
}

fn record_applied(tx: &Connection, m: &Migration) -> Result<(), StoreError> {
    tx.execute(
        &format!(
            "INSERT OR IGNORE INTO {APPLIED_MIGRATIONS_TABLE} (version, name) VALUES (?1, ?2);"
        ),
        rusqlite::params![m.version, m.name],
    )?;
    Ok(())
}

/// Apply a custom slice of ordered migrations transactionally up to `target_version` (or all if `None`).
///
/// Every registered migration that is not yet recorded as applied runs, in ascending version
/// order, even when its version is below the database's `user_version` (a slot that merged
/// after a higher one). `user_version` never moves backwards.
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
        let applied = applied_versions(&tx, migrations, current)?;
        let Some(migration) = migrations
            .iter()
            .find(|m| m.version <= limit && !applied.contains(&m.version))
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
        record_applied(&tx, migration)?;
        tx.pragma_update(None, "user_version", current.max(migration.version))?;
        tx.commit()?;
    }
}

/// Read-only: whether `conn` needs no migration (used by `Store::open` to skip the
/// write-locked migration pass). Must stay in step with [`apply_migrations`]'s notion of
/// "pending": `user_version` is at [`LATEST_VERSION`] **and** every registered migration is
/// recorded in [`APPLIED_MIGRATIONS_TABLE`] (a lower slot merged late is pending even at the
/// latest version). A database without the bookkeeping table answers `false`, so the locked
/// path backfills it once.
pub fn is_current(conn: &Connection) -> Result<bool, StoreError> {
    if current_user_version(conn)? != LATEST_VERSION {
        return Ok(false);
    }
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1;",
        [APPLIED_MIGRATIONS_TABLE],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let mut stmt = conn.prepare(&format!("SELECT version FROM {APPLIED_MIGRATIONS_TABLE};"))?;
    let rows = stmt.query_map([], |row| row.get::<_, i32>(0))?;
    let mut applied = std::collections::BTreeSet::new();
    for row in rows {
        applied.insert(row?);
    }
    Ok(MIGRATIONS.iter().all(|m| applied.contains(&m.version)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The read-only fast path sees a registered slot that is not recorded as
    /// applied (merged after a higher one) as pending, like the runner does.
    #[test]
    fn is_current_follows_the_applied_migrations_bookkeeping() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        assert!(is_current(&conn).unwrap());

        let lower = MIGRATIONS[MIGRATIONS.len() - 2].version;
        conn.execute(
            &format!("DELETE FROM {APPLIED_MIGRATIONS_TABLE} WHERE version = ?1;"),
            [lower],
        )
        .unwrap();
        assert_eq!(current_user_version(&conn).unwrap(), LATEST_VERSION);
        assert!(
            !is_current(&conn).unwrap(),
            "unrecorded slot {lower} counted as applied"
        );

        conn.execute_batch(&format!("DROP TABLE {APPLIED_MIGRATIONS_TABLE};"))
            .unwrap();
        assert!(
            !is_current(&conn).unwrap(),
            "legacy database skipped the backfill"
        );
        migrate(&mut conn).unwrap();
        assert!(is_current(&conn).unwrap());
    }
}
