//! Delivered-notification log so reminders fire exactly once across restarts and processes
//! sharing the same database (SPEC §6.8).

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::ts_to_sql;

/// Repository for the `notification_log` de-duplication table.
pub struct NotificationLogRepo;

impl NotificationLogRepo {
    /// Atomically claim `key`. Returns `true` when this call recorded it (i.e. the notification
    /// has not fired before), `false` when it was already logged.
    pub fn claim(
        conn: &Connection,
        key: &str,
        kind: &str,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO notification_log (key, kind, fired_at) VALUES (?1, ?2, ?3);",
            params![key, kind, ts_to_sql(now)],
        )?;
        Ok(changed == 1)
    }

    /// Whether `key` has already fired.
    pub fn is_fired(conn: &Connection, key: &str) -> Result<bool, StoreError> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM notification_log WHERE key = ?1;",
                params![key],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Delete log rows fired before `before`. Returns the number of rows removed.
    pub fn prune(conn: &Connection, before: Timestamp) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "DELETE FROM notification_log WHERE fired_at < ?1;",
            params![ts_to_sql(before)],
        )?)
    }
}
