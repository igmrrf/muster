//! Delivered-notification log so reminders fire exactly once across restarts and processes
//! sharing the same database (SPEC §6.8).

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::repo::{ts_from_sql, ts_to_sql};

/// A delivered reminder row from `notification_log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationLogEntry {
    pub key: String,
    pub kind: String,
    pub fired_at: Timestamp,
    /// What the reminder was about, resolved from the key by [`NotificationLogRepo::list_recent`]:
    /// the task or event title, or `Daily brief`. `None` when the subject no longer exists.
    pub title: Option<String>,
}

/// Title of the subject a `notification_log` key points at (`due:<task>:…`, `due-date:<task>:…`,
/// `block:<task>:…`, `event:<event>:…`, `focus-end:<session>:…`, `brief:<date>`).
fn subject_title(conn: &Connection, key: &str) -> Result<Option<String>, StoreError> {
    let mut parts = key.splitn(3, ':');
    let (Some(prefix), Some(id)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let sql = match prefix {
        "due" | "due-date" | "block" => "SELECT title FROM tasks WHERE id = ?1;",
        "event" => "SELECT title FROM events WHERE id = ?1;",
        "focus-end" => {
            "SELECT t.title FROM focus_sessions f JOIN tasks t ON t.id = f.task_id WHERE f.id = ?1;"
        }
        "brief" => return Ok(Some("Daily brief".to_owned())),
        _ => return Ok(None),
    };
    Ok(conn
        .query_row(sql, params![id], |r| r.get::<_, String>(0))
        .optional()?)
}

/// Repository for the `notification_log` de-duplication table.
pub struct NotificationLogRepo;

impl NotificationLogRepo {
    /// List the most recently fired reminders, newest first, with each subject's title.
    pub fn list_recent(
        conn: &Connection,
        limit: usize,
    ) -> Result<Vec<NotificationLogEntry>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT key, kind, fired_at
             FROM notification_log
             ORDER BY fired_at DESC, key DESC
             LIMIT ?1;",
        )?;
        let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(100)], |row| {
            let key: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let fired_at: String = row.get(2)?;
            Ok((key, kind, fired_at))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, kind, fired_at) = row?;
            out.push(NotificationLogEntry {
                key,
                kind,
                fired_at: ts_from_sql(&fired_at, "notification_log.fired_at")?,
                title: None,
            });
        }
        drop(stmt);
        for entry in &mut out {
            entry.title = subject_title(conn, &entry.key)?;
        }
        Ok(out)
    }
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
