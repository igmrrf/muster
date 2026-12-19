//! Worklog pushes for time entries on linked External tasks (SPEC §9.3; ticket 20).
//!
//! When a timer stops on a task mirrored from a Jira (`atlassian`) account with
//! `push_worklogs = true` (other providers have no worklogs and are never queued), the stop
//! queues one `worklog` outbox op in the same undoable batch (so `u` removes it again).
//! Entries shorter than [`WORKLOG_MIN_SECS`] are never pushed; longer ones are rounded up to
//! the next whole minute. The created remote worklog id is stored in
//! `time_entries.remote_worklog_id`, which makes the push idempotent: an entry that already has
//! one is never sent again, and is never queued again by the explicit "push worklogs" action.

use muster_core::{AuditActor, TaskId, TimeEntry, TimeEntryId};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::error::StoreError;
use crate::repo::BatchTx;
use crate::repo::sync::{NewOutboxOp, OP_WORKLOG, SyncRepo};
use crate::repo::tasks::TasksRepo;
use crate::repo::time_entries::TimeEntriesRepo;

/// Shortest time entry pushed as a worklog.
pub const WORKLOG_MIN_SECS: i64 = 60;

/// Worklog length for an entry of `secs`: `None` below [`WORKLOG_MIN_SECS`], else rounded up
/// to the next whole minute.
#[must_use]
pub fn worklog_seconds(secs: i64) -> Option<u64> {
    if secs < WORKLOG_MIN_SECS {
        return None;
    }
    let minutes = (secs + 59) / 60;
    u64::try_from(minutes * 60).ok()
}

/// Worklog queueing and the `remote_worklog_id` record.
#[derive(Debug, Clone, Copy)]
pub struct WorklogsRepo;

impl WorklogsRepo {
    /// Remote worklog id recorded for an entry.
    pub fn remote_worklog_id(
        conn: &Connection,
        entry: TimeEntryId,
    ) -> Result<Option<String>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT remote_worklog_id FROM time_entries WHERE id = ?1;",
                params![entry.to_string()],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Record the remote worklog created for an entry (operational, outside the undo history).
    pub fn set_remote_worklog_id(
        conn: &Connection,
        entry: TimeEntryId,
        remote_id: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE time_entries SET remote_worklog_id = ?2 WHERE id = ?1;",
            params![entry.to_string(), remote_id],
        )?;
        Ok(())
    }

    /// Whether a worklog op for `entry` is waiting to be sent.
    fn queued(conn: &Connection, entry: TimeEntryId) -> Result<bool, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_outbox WHERE operation = 'worklog'
               AND json_extract(payload_json, '$.time_entry_id') = ?1
               AND status IN ('pending', 'in_flight');",
            params![entry.to_string()],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// `(account, push_worklogs)` of the sync account a linked task belongs to.
    fn account_flags(
        conn: &Connection,
        provider: &str,
        account_id: Option<&str>,
    ) -> Result<Option<(String, bool)>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT account_id, push_worklogs FROM sync_accounts
                 WHERE provider = ?1 AND enabled = 1 AND (?2 IS NULL OR account_id = ?2)
                 ORDER BY account_id ASC LIMIT 1;",
                params![provider, account_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? == 1)),
            )
            .optional()?)
    }

    /// Queue a worklog for a finished `entry` when its task is linked to a Jira (`atlassian`)
    /// account with `push_worklogs = true`. Returns the outbox id, or `None` when nothing was
    /// queued (unlinked or non-Jira task, opt-out, too short, already pushed or queued, sync
    /// actor).
    pub fn enqueue_entry(
        batch: &mut BatchTx<'_>,
        entry: &TimeEntry,
        require_opt_in: bool,
    ) -> Result<Option<String>, StoreError> {
        if matches!(batch.actor(), AuditActor::Sync { .. }) {
            return Ok(None);
        }
        let Some(end) = entry.end else {
            return Ok(None);
        };
        let Some(seconds) = worklog_seconds(crate::repo::time_entries::entry_secs(entry, end))
        else {
            return Ok(None);
        };
        let Some(task) = TasksRepo::get(batch.tx(), entry.task_id)? else {
            return Ok(None);
        };
        let Some(ext) = task.external_ref.as_ref() else {
            return Ok(None);
        };
        // Only Jira accepts worklogs; another provider's `push_worklogs` would fail every op.
        if ext.provider != muster_core::atlassian_config::PROVIDER {
            return Ok(None);
        }
        let Some((account, push_worklogs)) =
            Self::account_flags(batch.tx(), &ext.provider, ext.account_id.as_deref())?
        else {
            return Ok(None);
        };
        if require_opt_in && !push_worklogs {
            return Ok(None);
        }
        if Self::remote_worklog_id(batch.tx(), entry.id)?.is_some()
            || Self::queued(batch.tx(), entry.id)?
        {
            return Ok(None);
        }
        let op = NewOutboxOp {
            provider: ext.provider.clone(),
            account_id: Some(account),
            entity_type: "task".to_owned(),
            entity_id: task.id.to_string(),
            operation: OP_WORKLOG.to_owned(),
            payload: json!({
                "remote_id": ext.id,
                "time_entry_id": entry.id.to_string(),
                "seconds": seconds,
                "started_at": entry.start.to_string(),
            }),
        };
        SyncRepo::enqueue_audited(batch, &op).map(Some)
    }

    /// Called when a running timer stops (timer stop, focus end, starting another timer).
    pub(crate) fn on_entry_stopped(
        batch: &mut BatchTx<'_>,
        entry: &TimeEntry,
    ) -> Result<Option<String>, StoreError> {
        Self::enqueue_entry(batch, entry, true)
    }

    /// Explicit "push worklogs" action for one task: queue every finished entry of at least a
    /// minute that has no remote worklog yet and is not already queued. Returns the number of
    /// queued ops; `Err` when the task is not linked to a sync account.
    pub fn enqueue_task(batch: &mut BatchTx<'_>, task_id: TaskId) -> Result<usize, StoreError> {
        let mut queued = 0;
        for entry in TimeEntriesRepo::list_by_task(batch.tx(), task_id)? {
            if Self::enqueue_entry(batch, &entry, false)?.is_some() {
                queued += 1;
            }
        }
        Ok(queued)
    }

    /// `(provider, account, push_worklogs)` of the account a task is linked to.
    pub fn task_account(
        conn: &Connection,
        task_id: TaskId,
    ) -> Result<Option<(String, String, bool)>, StoreError> {
        let Some(task) = TasksRepo::get(conn, task_id)? else {
            return Ok(None);
        };
        let Some(ext) = task.external_ref.as_ref() else {
            return Ok(None);
        };
        Ok(
            Self::account_flags(conn, &ext.provider, ext.account_id.as_deref())?
                .map(|(account, push)| (ext.provider.clone(), account, push)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_up_to_the_minute_with_a_one_minute_floor() {
        assert_eq!(worklog_seconds(0), None);
        assert_eq!(worklog_seconds(59), None);
        assert_eq!(worklog_seconds(60), Some(60));
        assert_eq!(worklog_seconds(61), Some(120));
        assert_eq!(worklog_seconds(119), Some(120));
        assert_eq!(worklog_seconds(3600), Some(3600));
        assert_eq!(worklog_seconds(3601), Some(3660));
    }
}
