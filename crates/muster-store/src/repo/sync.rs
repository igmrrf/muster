//! Sync engine persistence: the per-account FIFO `sync_outbox`, account health
//! (`sync_accounts`), pull cursors (`sync_cursors`) and two-sided conflicts (`sync_conflicts`)
//! (SPEC §9, §9.4; ticket 16).
//!
//! Outbox rows enqueued by a user's local write (a status change on a linked External task) are
//! audited in that write's batch, so `u` (undo) also drops the queued push. Everything the sync
//! engine records afterwards (attempts, backoff, health, cursors) is operational bookkeeping and
//! is written directly, outside the undo history. No credential is ever stored in these tables.

use std::str::FromStr;

use jiff::Timestamp;
use muster_core::{AuditActor, Task, TaskId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::audit_log::{AUDIT_FIELD_CREATE, record_raw};
use crate::repo::plan_blocks::{ENTITY_SYNC_OUTBOX, OutboxRow, insert_outbox_raw};
use crate::repo::{BatchTx, opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Prefix of a transport failure's recorded `last_error` (`ProviderError::Network`'s display):
/// only these ops are released early by a reconnect ([`SyncRepo::release_backoff`]).
pub const NETWORK_ERROR_PREFIX: &str = "network error:";

/// Outbox operation: push a status change (coalescible).
pub const OP_STATUS: &str = "status";

/// `last_error` prefix of a status row folded into an earlier one by [`SyncRepo::coalesce`]
/// (followed by the id of the row that carries the merged change).
pub const COALESCED_INTO_PREFIX: &str = "coalesced into ";
/// `last_error` of a status row completed unsent because its coalesced run was a net no-op.
pub const SKIP_NET_NOOP: &str = "coalesced: net no-op";
/// Outbox operation: post a comment (never coalesced).
pub const OP_COMMENT: &str = "comment";
/// Outbox operation: push a worklog (never coalesced).
pub const OP_WORKLOG: &str = "worklog";

/// Lifecycle of an outbox row (`sync_outbox.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    Pending,
    InFlight,
    Failed,
    Completed,
}

impl OutboxStatus {
    /// Stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InFlight => "in_flight",
            Self::Failed => "failed",
            Self::Completed => "completed",
        }
    }
}

impl FromStr for OutboxStatus {
    type Err = StoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "pending" => Self::Pending,
            "in_flight" => Self::InFlight,
            "failed" => Self::Failed,
            "completed" => Self::Completed,
            other => {
                return Err(StoreError::InvalidData {
                    context: "sync_outbox.status",
                    reason: format!("unknown status `{other}`"),
                });
            }
        })
    }
}

/// One `sync_outbox` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxOp {
    pub id: String,
    pub provider: String,
    pub account_id: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub payload_json: String,
    pub status: OutboxStatus,
    /// Sends attempted (every outcome).
    pub attempts: u32,
    /// Transient (5xx / network) failures counted against the automatic retry budget.
    pub retries: u32,
    pub next_retry_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl OutboxOp {
    /// Parsed payload (`{}` when the stored JSON is invalid).
    #[must_use]
    pub fn payload(&self) -> Value {
        serde_json::from_str(&self.payload_json).unwrap_or_else(|_| json!({}))
    }

    /// Account key used for FIFO grouping (`""` = the provider's default account).
    #[must_use]
    pub fn account_key(&self) -> &str {
        self.account_id.as_deref().unwrap_or("")
    }
}

/// Credential / authorization health of an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    /// Not checked yet.
    #[default]
    Unknown,
    /// Last request authenticated.
    Ok,
    /// No credential in the secret store.
    Missing,
    /// The provider answered 401/403: re-run `muster auth`.
    Expired,
}

impl AuthState {
    /// Stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Expired => "expired",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "ok" => Self::Ok,
            "missing" => Self::Missing,
            "expired" => Self::Expired,
            _ => Self::Unknown,
        }
    }
}

/// One `sync_accounts` row: push flags mirrored from config plus health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAccount {
    pub provider: String,
    pub account_id: String,
    pub label: Option<String>,
    pub enabled: bool,
    pub push_status: bool,
    pub push_worklogs: bool,
    pub auth_state: AuthState,
    pub last_pull_at: Option<Timestamp>,
    pub last_full_at: Option<Timestamp>,
    pub last_push_at: Option<Timestamp>,
    pub last_success_at: Option<Timestamp>,
    pub rate_limited_until: Option<Timestamp>,
    pub last_error: Option<String>,
    pub updated_at: Timestamp,
}

impl SyncAccount {
    /// Rate-limit window still open at `now`.
    #[must_use]
    pub fn rate_limited_at(&self, now: Timestamp) -> Option<Timestamp> {
        self.rate_limited_until.filter(|until| *until > now)
    }

    /// Most recent pull or push.
    #[must_use]
    pub fn last_sync(&self) -> Option<Timestamp> {
        match (self.last_pull_at, self.last_push_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Config-derived account settings written by [`SyncRepo::upsert_account`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSettings {
    pub provider: String,
    pub account_id: String,
    pub label: Option<String>,
    pub enabled: bool,
    pub push_status: bool,
    pub push_worklogs: bool,
}

/// An unresolved two-sided conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflict {
    pub id: String,
    pub provider: String,
    pub account_id: Option<String>,
    pub outbox_id: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub summary: String,
    pub local_json: String,
    pub remote_json: String,
    pub detected_at: Timestamp,
}

/// Input for [`SyncRepo::record_conflict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewConflict {
    pub provider: String,
    pub account_id: Option<String>,
    pub outbox_id: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub summary: String,
    pub local_json: String,
    pub remote_json: String,
}

/// How the user resolved a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Re-queue the local change, overriding the remote precondition.
    KeepLocal,
    /// Drop the local change; the next pull applies the remote state.
    KeepRemote,
}

impl Resolution {
    /// Stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::KeepLocal => "keep_local",
            Self::KeepRemote => "keep_remote",
        }
    }
}

/// Input for [`SyncRepo::enqueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOutboxOp {
    pub provider: String,
    pub account_id: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub payload: Value,
}

/// Everything the Sync panel, status pill, `muster sync --status` and `muster auth status`
/// show: accounts, open outbox rows (pending / in flight / failed) and open conflicts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncHealth {
    pub accounts: Vec<SyncAccount>,
    /// Open outbox rows, oldest first (capped at [`HEALTH_OPS_LIMIT`]).
    pub ops: Vec<OutboxOp>,
    pub conflicts: Vec<SyncConflict>,
    pub pending: usize,
    pub in_flight: usize,
    pub failed: usize,
    /// Mirrored Google / ICS calendars with their flags (ticket 17).
    #[serde(default)]
    pub calendars: Vec<crate::repo::calendar_sync::CalendarRow>,
}

/// Maximum open outbox rows returned by [`SyncRepo::health`].
pub const HEALTH_OPS_LIMIT: usize = 200;

const OP_COLS: &str = "id, provider, account_id, entity_type, entity_id, operation, payload_json,
     status, attempts, retries, next_retry_at, last_error, created_at, updated_at";

const ACCOUNT_COLS: &str = "provider, account_id, label, enabled, push_status, push_worklogs,
     auth_state, last_pull_at, last_full_at, last_push_at, last_success_at, rate_limited_until,
     last_error, updated_at";

fn op_from_row(r: &Row<'_>) -> rusqlite::Result<(OutboxOp, String, String, Option<String>)> {
    let created: String = r.get(12)?;
    let updated: String = r.get(13)?;
    let next: Option<String> = r.get(10)?;
    let status: String = r.get(7)?;
    let op = OutboxOp {
        id: r.get(0)?,
        provider: r.get(1)?,
        account_id: r.get(2)?,
        entity_type: r.get(3)?,
        entity_id: r.get(4)?,
        operation: r.get(5)?,
        payload_json: r.get(6)?,
        status: OutboxStatus::from_str(&status).unwrap_or(OutboxStatus::Failed),
        attempts: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        retries: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        next_retry_at: None,
        last_error: r.get(11)?,
        created_at: Timestamp::UNIX_EPOCH,
        updated_at: Timestamp::UNIX_EPOCH,
    };
    Ok((op, created, updated, next))
}

fn finish_op(raw: (OutboxOp, String, String, Option<String>)) -> Result<OutboxOp, StoreError> {
    let (mut op, created, updated, next) = raw;
    op.created_at = ts_from_sql(&created, "sync_outbox.created_at")?;
    op.updated_at = ts_from_sql(&updated, "sync_outbox.updated_at")?;
    op.next_retry_at = opt_ts_from_sql(next, "sync_outbox.next_retry_at")?;
    Ok(op)
}

fn query_ops(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<OutboxOp>, StoreError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, op_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(finish_op(row?)?);
    }
    Ok(out)
}

fn account_from_row(r: &Row<'_>) -> rusqlite::Result<[Option<String>; 14]> {
    let mut out: [Option<String>; 14] = Default::default();
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = match i {
            3..=5 => Some(r.get::<_, i64>(i)?.to_string()),
            _ => r.get(i)?,
        };
    }
    Ok(out)
}

fn finish_account(raw: [Option<String>; 14]) -> Result<SyncAccount, StoreError> {
    let [
        provider,
        account_id,
        label,
        enabled,
        push_status,
        push_worklogs,
        auth,
        pull,
        full,
        push,
        success,
        rate,
        err,
        updated,
    ] = raw;
    let flag = |v: Option<String>| v.as_deref() == Some("1");
    Ok(SyncAccount {
        provider: provider.unwrap_or_default(),
        account_id: account_id.unwrap_or_default(),
        label,
        enabled: flag(enabled),
        push_status: flag(push_status),
        push_worklogs: flag(push_worklogs),
        auth_state: AuthState::parse(auth.as_deref().unwrap_or("")),
        last_pull_at: opt_ts_from_sql(pull, "sync_accounts.last_pull_at")?,
        last_full_at: opt_ts_from_sql(full, "sync_accounts.last_full_at")?,
        last_push_at: opt_ts_from_sql(push, "sync_accounts.last_push_at")?,
        last_success_at: opt_ts_from_sql(success, "sync_accounts.last_success_at")?,
        rate_limited_until: opt_ts_from_sql(rate, "sync_accounts.rate_limited_until")?,
        last_error: err,
        updated_at: ts_from_sql(
            updated.as_deref().unwrap_or("1970-01-01T00:00:00Z"),
            "sync_accounts.updated_at",
        )?,
    })
}

/// Repository for sync engine state.
pub struct SyncRepo;

impl SyncRepo {
    // ----------------------------------------------------------------- accounts

    /// Insert or refresh an account's config-derived settings, keeping its health columns.
    pub fn upsert_account(
        conn: &Connection,
        s: &AccountSettings,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO sync_accounts (provider, account_id, label, enabled, push_status,
                                        push_worklogs, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (provider, account_id) DO UPDATE SET
                label = excluded.label, enabled = excluded.enabled,
                push_status = excluded.push_status, push_worklogs = excluded.push_worklogs;",
            params![
                s.provider,
                s.account_id,
                s.label,
                i64::from(s.enabled),
                i64::from(s.push_status),
                i64::from(s.push_worklogs),
                ts_to_sql(now)
            ],
        )?;
        Ok(())
    }

    /// Delete health rows of accounts no longer configured (`keep` = `(provider, account)`).
    pub fn retain_accounts(
        conn: &Connection,
        keep: &[(String, String)],
    ) -> Result<usize, StoreError> {
        let mut removed = 0;
        for a in Self::list_accounts(conn)? {
            if !keep
                .iter()
                .any(|(p, id)| *p == a.provider && *id == a.account_id)
            {
                removed += conn.execute(
                    "DELETE FROM sync_accounts WHERE provider = ?1 AND account_id = ?2;",
                    params![a.provider, a.account_id],
                )?;
            }
        }
        Ok(removed)
    }

    /// All accounts ordered by provider, account id.
    pub fn list_accounts(conn: &Connection) -> Result<Vec<SyncAccount>, StoreError> {
        let sql = format!(
            "SELECT {ACCOUNT_COLS} FROM sync_accounts ORDER BY provider ASC, account_id ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], account_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(finish_account(row?)?);
        }
        Ok(out)
    }

    /// One account.
    pub fn get_account(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Option<SyncAccount>, StoreError> {
        let sql = format!(
            "SELECT {ACCOUNT_COLS} FROM sync_accounts WHERE provider = ?1 AND account_id = ?2;"
        );
        conn.query_row(&sql, params![provider, account_id], account_from_row)
            .optional()?
            .map(finish_account)
            .transpose()
    }

    /// Record the account's auth state (and an optional error).
    pub fn set_auth_state(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        state: AuthState,
        error: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_accounts SET auth_state = ?3,
                 last_error = CASE WHEN ?4 IS NULL THEN last_error ELSE ?4 END, updated_at = ?5
             WHERE provider = ?1 AND account_id = ?2;",
            params![provider, account_id, state.as_str(), error, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// A successful pull (`full` = a full reconcile): clears the error and auth/rate state.
    pub fn record_pull(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        full: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let ts = ts_to_sql(now);
        conn.execute(
            "UPDATE sync_accounts SET last_pull_at = ?3,
                 last_full_at = CASE WHEN ?4 = 1 THEN ?3 ELSE last_full_at END,
                 last_success_at = ?3, auth_state = 'ok', last_error = NULL,
                 rate_limited_until = NULL, updated_at = ?3
             WHERE provider = ?1 AND account_id = ?2;",
            params![provider, account_id, ts, i64::from(full)],
        )?;
        Ok(())
    }

    /// A successful push: clears the error and auth state.
    pub fn record_push(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let ts = ts_to_sql(now);
        conn.execute(
            "UPDATE sync_accounts SET last_push_at = ?3, last_success_at = ?3,
                 auth_state = 'ok', last_error = NULL, updated_at = ?3
             WHERE provider = ?1 AND account_id = ?2;",
            params![provider, account_id, ts],
        )?;
        Ok(())
    }

    /// Open (or extend) the account's rate-limit window.
    pub fn set_rate_limited(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        until: Timestamp,
        error: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_accounts SET rate_limited_until = ?3, last_error = ?4, updated_at = ?5
             WHERE provider = ?1 AND account_id = ?2;",
            params![
                provider,
                account_id,
                ts_to_sql(until),
                error,
                ts_to_sql(now)
            ],
        )?;
        Ok(())
    }

    /// The provider answered something other than `429`: close any rate-limit window and drop
    /// its `HTTP 429` error so the panel does not keep showing a stale limit.
    pub fn clear_rate_limit(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_accounts SET rate_limited_until = NULL,
                 last_error = CASE WHEN rate_limited_until IS NOT NULL THEN NULL ELSE last_error END,
                 updated_at = ?3
             WHERE provider = ?1 AND account_id = ?2 AND rate_limited_until IS NOT NULL;",
            params![provider, account_id, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// Record an account-level error (network failure, provider unavailable, ...).
    pub fn set_account_error(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        error: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_accounts SET last_error = ?3, updated_at = ?4
             WHERE provider = ?1 AND account_id = ?2;",
            params![provider, account_id, error, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// Push flags for the account linked to `ext` (`None` account = the provider's first).
    fn push_flags(
        conn: &Connection,
        provider: &str,
        account_id: Option<&str>,
    ) -> Result<Option<(String, bool, bool)>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT account_id, push_status, push_worklogs FROM sync_accounts
                 WHERE provider = ?1 AND enabled = 1 AND (?2 IS NULL OR account_id = ?2)
                 ORDER BY account_id ASC LIMIT 1;",
                params![provider, account_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? == 1,
                        r.get::<_, i64>(2)? == 1,
                    ))
                },
            )
            .optional()?)
    }

    // ------------------------------------------------------------ linked tasks

    /// Task linked to `(provider, account, remote_id)` (refs without an account match any).
    pub fn find_linked_task(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        remote_id: &str,
    ) -> Result<Option<TaskId>, StoreError> {
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM tasks
                 WHERE external_ref_json IS NOT NULL
                   AND json_extract(external_ref_json, '$.provider') = ?1
                   AND json_extract(external_ref_json, '$.id') = ?3
                   AND IFNULL(json_extract(external_ref_json, '$.account_id'), ?2) = ?2
                 ORDER BY deleted_at IS NOT NULL, created_at ASC LIMIT 1;",
                params![provider, account_id, remote_id],
                |r| r.get(0),
            )
            .optional()?;
        id.map(|s| TaskId::parse(&s).map_err(StoreError::from))
            .transpose()
    }

    /// Open, non-deleted tasks linked to `(provider, account)` with their remote ids (full
    /// reconcile: anything not returned by a full listing was removed or reassigned remotely).
    pub fn open_linked_tasks(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Vec<(TaskId, String)>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, json_extract(external_ref_json, '$.id') FROM tasks
             WHERE external_ref_json IS NOT NULL AND deleted_at IS NULL
               AND status NOT IN ('done', 'cancelled')
               AND json_extract(external_ref_json, '$.provider') = ?1
               AND IFNULL(json_extract(external_ref_json, '$.account_id'), ?2) = ?2
             ORDER BY created_at ASC;",
        )?;
        let rows = stmt.query_map(params![provider, account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, remote) = row?;
            out.push((TaskId::parse(&id)?, remote.unwrap_or_default()));
        }
        Ok(out)
    }

    /// Done / cancelled, non-deleted tasks linked to `(provider, account)` and still assigned to
    /// the user, with their remote ids and last-synced `remote_status` (a full pull lets the
    /// provider re-check those whose recorded remote state is still open, SPEC §9). Tasks a
    /// reconcile closed as reassigned away are not included.
    pub fn closed_linked_tasks(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Vec<(TaskId, String, Option<String>)>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, json_extract(external_ref_json, '$.id'),
                    json_extract(external_ref_json, '$.remote_status') FROM tasks
             WHERE external_ref_json IS NOT NULL AND deleted_at IS NULL
               AND status IN ('done', 'cancelled')
               AND IFNULL(json_extract(external_ref_json, '$.assigned_to_me'), 0) = 1
               AND json_extract(external_ref_json, '$.provider') = ?1
               AND IFNULL(json_extract(external_ref_json, '$.account_id'), ?2) = ?2
             ORDER BY created_at ASC;",
        )?;
        let rows = stmt.query_map(params![provider, account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, remote, status) = row?;
            out.push((TaskId::parse(&id)?, remote.unwrap_or_default(), status));
        }
        Ok(out)
    }

    /// Record the remote status an acknowledged push left on the linked item
    /// (`external_ref.remote_status`, remote-owned), so the next pull compares against what was
    /// pushed. Only touches the task still linked to `remote_id`; returns whether it did.
    ///
    /// The mapped local status is not known here, so the recorded mapping is cleared; use
    /// [`Self::record_pushed_remote_state`] when the caller knows it.
    pub fn record_pushed_remote_status(
        conn: &Connection,
        task_id: &str,
        remote_id: &str,
        remote_status: &str,
    ) -> Result<bool, StoreError> {
        Self::record_pushed_remote_state(conn, task_id, remote_id, remote_status, None)
    }

    /// [`Self::record_pushed_remote_status`] plus the local status the provider's status map
    /// gives that remote state (`external_ref.remote_mapped`), so a later remote move back
    /// (In Progress → To Do) is recognised as a real change (ticket 28 P-103).
    pub fn record_pushed_remote_state(
        conn: &Connection,
        task_id: &str,
        remote_id: &str,
        remote_status: &str,
        mapped: Option<muster_core::TaskStatus>,
    ) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "UPDATE tasks
                SET external_ref_json = CASE WHEN ?4 IS NULL
                    THEN json_remove(json_set(external_ref_json, '$.remote_status', ?3),
                                     '$.remote_mapped')
                    ELSE json_set(external_ref_json, '$.remote_status', ?3, '$.remote_mapped', ?4)
                    END
              WHERE id = ?1 AND external_ref_json IS NOT NULL
                AND json_extract(external_ref_json, '$.id') = ?2;",
            params![
                task_id,
                remote_id,
                remote_status,
                mapped.map(|m| m.as_str())
            ],
        )? == 1)
    }

    // ------------------------------------------------------------------ cursors

    /// Stored pull cursor for `(provider, scope)`.
    pub fn get_cursor(
        conn: &Connection,
        provider: &str,
        scope: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(conn
            .query_row(
                "SELECT cursor FROM sync_cursors WHERE provider = ?1 AND scope_key = ?2;",
                params![provider, scope],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Store (or clear, `None`) the pull cursor.
    pub fn set_cursor(
        conn: &Connection,
        provider: &str,
        scope: &str,
        cursor: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO sync_cursors (provider, scope_key, cursor, last_synced_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (provider, scope_key) DO UPDATE SET
                cursor = excluded.cursor, last_synced_at = excluded.last_synced_at,
                last_error = NULL;",
            params![provider, scope, cursor, ts_to_sql(now)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------- outbox

    /// Enqueue an operation outside the undo history (e.g. an explicit "post comment").
    pub fn enqueue(
        conn: &Connection,
        op: &NewOutboxOp,
        now: Timestamp,
    ) -> Result<String, StoreError> {
        let row = outbox_row(op, now);
        insert_outbox_raw(conn, &row)?;
        Ok(row.id)
    }

    /// Enqueue an operation inside a user batch, audited so undo removes the queued push.
    pub fn enqueue_audited(
        batch: &mut BatchTx<'_>,
        op: &NewOutboxOp,
    ) -> Result<String, StoreError> {
        let row = outbox_row(op, batch.now());
        insert_outbox_raw(batch.tx(), &row)?;
        record_raw(
            batch.tx(),
            batch.batch_id(),
            ENTITY_SYNC_OUTBOX,
            &row.id,
            AUDIT_FIELD_CREATE,
            None,
            Some(serde_json::to_string(&row)?),
            batch.actor(),
            batch.now(),
        )?;
        Ok(row.id)
    }

    /// Called by [`crate::TasksRepo::update`]: queue a status push when a user (not the sync
    /// engine itself) changes the status of an External task whose account has
    /// `push_status = true`. Returns the new outbox id.
    pub(crate) fn on_task_updated(
        batch: &mut BatchTx<'_>,
        before: &Task,
        after: &Task,
    ) -> Result<Option<String>, StoreError> {
        if before.status == after.status || matches!(batch.actor(), AuditActor::Sync { .. }) {
            return Ok(None);
        }
        let Some(ext) = after.external_ref.as_ref() else {
            return Ok(None);
        };
        let Some((account, push_status, _)) =
            Self::push_flags(batch.tx(), &ext.provider, ext.account_id.as_deref())?
        else {
            return Ok(None);
        };
        if !push_status {
            return Ok(None);
        }
        let op = NewOutboxOp {
            provider: ext.provider.clone(),
            account_id: Some(account),
            entity_type: "task".to_owned(),
            entity_id: after.id.to_string(),
            operation: OP_STATUS.to_owned(),
            payload: json!({
                "remote_id": ext.id,
                "from": before.status.as_str(),
                "to": after.status.as_str(),
            }),
        };
        Self::enqueue_audited(batch, &op).map(Some)
    }

    /// Pending rows of one account in FIFO order (`account_id` `None` = default account).
    pub fn pending_for_account(
        conn: &Connection,
        provider: &str,
        account_id: Option<&str>,
    ) -> Result<Vec<OutboxOp>, StoreError> {
        let sql = format!(
            "SELECT {OP_COLS} FROM sync_outbox
             WHERE status = 'pending' AND provider = ?1 AND IFNULL(account_id, '') = IFNULL(?2, '')
             ORDER BY created_at ASC, rowid ASC;"
        );
        query_ops(conn, &sql, &[&provider, &account_id])
    }

    /// Distinct `(provider, account)` pairs with pending rows.
    pub fn pending_accounts(
        conn: &Connection,
    ) -> Result<Vec<(String, Option<String>)>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT provider, account_id FROM sync_outbox WHERE status = 'pending'
             ORDER BY provider ASC, account_id ASC;",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// One row by id.
    pub fn get_op(conn: &Connection, id: &str) -> Result<Option<OutboxOp>, StoreError> {
        let sql = format!("SELECT {OP_COLS} FROM sync_outbox WHERE id = ?1;");
        Ok(query_ops(conn, &sql, &[&id])?.into_iter().next())
    }

    /// Whether `entity_id` has a pending / in-flight status push (shared-field merge guard).
    pub fn has_pending_status_push(conn: &Connection, entity_id: &str) -> Result<bool, StoreError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_outbox WHERE entity_id = ?1 AND operation = 'status'
               AND status IN ('pending', 'in_flight');",
            params![entity_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Claim a pending row for one send attempt (`pending` → `in_flight`).
    ///
    /// The claim is a single conditional `UPDATE`, so it is atomic across connections: it
    /// returns `false` when the row is no longer pending (another drainer claimed, completed or
    /// discarded it), and the caller must not send it.
    pub fn mark_in_flight(conn: &Connection, id: &str, now: Timestamp) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "UPDATE sync_outbox SET status = 'in_flight', attempts = attempts + 1, updated_at = ?2
             WHERE id = ?1 AND status = 'pending';",
            params![id, ts_to_sql(now)],
        )? == 1)
    }

    /// Take (or renew) the drain lease for one account until `expires_at`.
    ///
    /// Only one `owner` drains an account at a time, which keeps each op sent once and the
    /// account's FIFO order intact when several processes drain the same database. The upsert
    /// is one atomic statement: it succeeds when no lease exists, the caller already owns it,
    /// or the current lease expired before `now` (a crashed holder). Returns whether `owner`
    /// holds the lease afterwards.
    pub fn claim_drain(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        owner: &str,
        expires_at: Timestamp,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        Ok(conn.execute(
            "INSERT INTO sync_drain_locks (provider, account_id, owner, expires_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (provider, account_id) DO UPDATE
                SET owner = excluded.owner, expires_at = excluded.expires_at
                WHERE sync_drain_locks.owner = excluded.owner
                   OR sync_drain_locks.expires_at <= ?5;",
            params![
                provider,
                account_id,
                owner,
                ts_to_sql(expires_at),
                ts_to_sql(now)
            ],
        )? == 1)
    }

    /// Current holder of an account's drain lease and its expiry, if any (live or not).
    pub fn drain_holder(
        conn: &Connection,
        provider: &str,
        account_id: &str,
    ) -> Result<Option<(String, Timestamp)>, StoreError> {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT owner, expires_at FROM sync_drain_locks
                 WHERE provider = ?1 AND account_id = ?2;",
                params![provider, account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(owner, at)| Ok((owner, ts_from_sql(&at, "sync_drain_locks.expires_at")?)))
            .transpose()
    }

    /// Every drain lease still live at `now`, as `(provider, account, owner, expires_at)`
    /// (`muster sync --status`).
    pub fn live_drain_locks(
        conn: &Connection,
        now: Timestamp,
    ) -> Result<Vec<(String, String, String, Timestamp)>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT provider, account_id, owner, expires_at FROM sync_drain_locks
             WHERE expires_at > ?1 ORDER BY provider, account_id;",
        )?;
        let rows = stmt.query_map(params![ts_to_sql(now)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (p, a, o, at) = row?;
            out.push((p, a, o, ts_from_sql(&at, "sync_drain_locks.expires_at")?));
        }
        Ok(out)
    }

    /// Drop the lease of `dead_owner` (a drainer whose process no longer runs) and send its
    /// account's abandoned in-flight rows back to pending, as the 5-minute stale recovery
    /// would. Returns whether the lease was still `dead_owner`'s.
    pub fn reclaim_dead_drain(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        dead_owner: &str,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let removed = conn.execute(
            "DELETE FROM sync_drain_locks WHERE provider = ?1 AND account_id = ?2 AND owner = ?3;",
            params![provider, account_id, dead_owner],
        )? == 1;
        if removed {
            conn.execute(
                "UPDATE sync_outbox SET status = 'pending', updated_at = ?3
                 WHERE status = 'in_flight' AND provider = ?1 AND IFNULL(account_id, '') = ?2;",
                params![provider, account_id, ts_to_sql(now)],
            )?;
        }
        Ok(removed)
    }

    /// Give up the drain lease taken by [`Self::claim_drain`] (no-op if `owner` lost it).
    pub fn release_drain(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        owner: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "DELETE FROM sync_drain_locks WHERE provider = ?1 AND account_id = ?2 AND owner = ?3;",
            params![provider, account_id, owner],
        )?;
        Ok(())
    }

    /// Reconnect: the account answered a request again, so pending ops waiting out a network
    /// (transport) error backoff become due now (their retry count is kept). Ops backing off
    /// from a `5xx` keep their schedule: a successful pull says reads work, not that the write
    /// API recovered (ticket 28 P-63). Ops held by a rate-limit window or an auth-expired
    /// account are left alone. `updated_at` is kept, so the debounce does not restart. Returns
    /// the rows released.
    pub fn release_backoff(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        now: Timestamp,
    ) -> Result<usize, StoreError> {
        let ts = ts_to_sql(now);
        Ok(conn.execute(
            "UPDATE sync_outbox SET next_retry_at = NULL
             WHERE status = 'pending' AND provider = ?1 AND account_id = ?2
               AND retries > 0 AND next_retry_at IS NOT NULL AND next_retry_at > ?3
               AND last_error LIKE ?4 || '%'
               AND NOT EXISTS (
                   SELECT 1 FROM sync_accounts a
                   WHERE a.provider = ?1 AND a.account_id = ?2
                     AND (a.auth_state = 'expired'
                          OR (a.rate_limited_until IS NOT NULL AND a.rate_limited_until > ?3)));",
            params![provider, account_id, ts, NETWORK_ERROR_PREFIX],
        )?)
    }

    /// The provider acknowledged the row.
    pub fn mark_completed(conn: &Connection, id: &str, now: Timestamp) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_outbox SET status = 'completed', next_retry_at = NULL, last_error = NULL,
                 updated_at = ?2 WHERE id = ?1;",
            params![id, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// Back to pending until `next_retry_at`; `transient` counts against the retry budget.
    pub fn mark_retry(
        conn: &Connection,
        id: &str,
        next_retry_at: Timestamp,
        error: &str,
        transient: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_outbox SET status = 'pending', next_retry_at = ?2, last_error = ?3,
                 retries = retries + ?4, updated_at = ?5 WHERE id = ?1;",
            params![
                id,
                ts_to_sql(next_retry_at),
                error,
                i64::from(transient),
                ts_to_sql(now)
            ],
        )?;
        Ok(())
    }

    /// Terminal failure (no automatic retry; the user can Retry / Discard).
    pub fn mark_failed(
        conn: &Connection,
        id: &str,
        error: &str,
        count_retry: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_outbox SET status = 'failed', next_retry_at = NULL, last_error = ?2,
                 retries = retries + ?3, updated_at = ?4 WHERE id = ?1;",
            params![id, error, i64::from(count_retry), ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// Coalesce: `keep` takes `payload` (and `updated_at` of the newest merged row so the
    /// debounce restarts); `merged` rows complete as `coalesced into <keep>`.
    pub fn coalesce(
        conn: &Connection,
        keep: &str,
        payload: &Value,
        updated_at: Timestamp,
        merged: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_outbox SET payload_json = ?2, updated_at = ?3 WHERE id = ?1;",
            params![keep, payload.to_string(), ts_to_sql(updated_at)],
        )?;
        for id in merged {
            conn.execute(
                "UPDATE sync_outbox SET status = 'completed', last_error = ?2, updated_at = ?3
                 WHERE id = ?1;",
                params![id, format!("{COALESCED_INTO_PREFIX}{keep}"), ts_to_sql(now)],
            )?;
        }
        Ok(())
    }

    /// Complete a row without sending it (e.g. a coalesced no-op `todo → done → todo`).
    pub fn mark_skipped(
        conn: &Connection,
        id: &str,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_outbox SET status = 'completed', last_error = ?2, updated_at = ?3
             WHERE id = ?1;",
            params![id, reason, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// `r`: re-queue one failed or waiting row for an immediate send. Returns whether it existed.
    pub fn retry_op(conn: &Connection, id: &str, now: Timestamp) -> Result<bool, StoreError> {
        let n = conn.execute(
            "UPDATE sync_outbox SET status = 'pending', next_retry_at = NULL, retries = 0,
                 updated_at = ?2
             WHERE id = ?1 AND status IN ('pending', 'failed');",
            params![id, ts_to_sql(now)],
        )?;
        if n > 0 {
            Self::clear_auth_block_for_op(conn, id, now)?;
        }
        Ok(n > 0)
    }

    /// `R`: re-queue every failed or waiting row and lift auth-expired blocks so the next flush
    /// tries again. Rate-limit windows are kept (the provider asked us to wait).
    pub fn retry_all(conn: &Connection, now: Timestamp) -> Result<usize, StoreError> {
        let ts = ts_to_sql(now);
        let n = conn.execute(
            "UPDATE sync_outbox SET status = 'pending', next_retry_at = NULL, retries = 0,
                 updated_at = ?1 WHERE status IN ('pending', 'failed');",
            params![ts],
        )?;
        conn.execute(
            "UPDATE sync_accounts SET auth_state = 'unknown', updated_at = ?1
             WHERE auth_state = 'expired';",
            params![ts],
        )?;
        Ok(n)
    }

    fn clear_auth_block_for_op(
        conn: &Connection,
        id: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE sync_accounts SET auth_state = 'unknown', updated_at = ?2
             WHERE auth_state = 'expired' AND (provider, account_id) IN
                (SELECT provider, account_id FROM sync_outbox WHERE id = ?1);",
            params![id, ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// `d`: drop a queued row for good. Returns whether it existed.
    pub fn discard_op(conn: &Connection, id: &str) -> Result<bool, StoreError> {
        conn.execute(
            "UPDATE sync_conflicts SET outbox_id = NULL WHERE outbox_id = ?1;",
            params![id],
        )?;
        Ok(conn.execute(
            "DELETE FROM sync_outbox WHERE id = ?1 AND status != 'in_flight';",
            params![id],
        )? > 0)
    }

    /// Rows left `in_flight` by a crashed process before `before` go back to pending.
    pub fn reset_stale_in_flight(
        conn: &Connection,
        before: Timestamp,
        now: Timestamp,
    ) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "UPDATE sync_outbox SET status = 'pending', updated_at = ?2
             WHERE status = 'in_flight' AND updated_at < ?1;",
            params![ts_to_sql(before), ts_to_sql(now)],
        )?)
    }

    /// Delete completed rows last touched before `before` (housekeeping).
    pub fn prune_completed(conn: &Connection, before: Timestamp) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "DELETE FROM sync_outbox WHERE status = 'completed' AND updated_at < ?1
               AND id NOT IN (SELECT outbox_id FROM sync_conflicts WHERE outbox_id IS NOT NULL);",
            params![ts_to_sql(before)],
        )?)
    }

    // ---------------------------------------------------------------- conflicts

    /// Record a two-sided conflict and pause its outbox row (status `failed`).
    pub fn record_conflict(
        conn: &Connection,
        c: &NewConflict,
        now: Timestamp,
    ) -> Result<String, StoreError> {
        let id = Ulid::generate().to_string();
        conn.execute(
            "INSERT INTO sync_conflicts (id, provider, account_id, outbox_id, entity_type,
                                         entity_id, summary, local_json, remote_json, detected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                id,
                c.provider,
                c.account_id,
                c.outbox_id,
                c.entity_type,
                c.entity_id,
                c.summary,
                c.local_json,
                c.remote_json,
                ts_to_sql(now)
            ],
        )?;
        Ok(id)
    }

    /// Unresolved conflicts, oldest first.
    pub fn open_conflicts(conn: &Connection) -> Result<Vec<SyncConflict>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, provider, account_id, outbox_id, entity_type, entity_id, summary,
                    local_json, remote_json, detected_at
             FROM sync_conflicts WHERE resolved_at IS NULL ORDER BY detected_at ASC, id ASC;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                SyncConflict {
                    id: r.get(0)?,
                    provider: r.get(1)?,
                    account_id: r.get(2)?,
                    outbox_id: r.get(3)?,
                    entity_type: r.get(4)?,
                    entity_id: r.get(5)?,
                    summary: r.get(6)?,
                    local_json: r.get(7)?,
                    remote_json: r.get(8)?,
                    detected_at: Timestamp::UNIX_EPOCH,
                },
                r.get::<_, String>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (mut c, at) = row?;
            c.detected_at = ts_from_sql(&at, "sync_conflicts.detected_at")?;
            out.push(c);
        }
        Ok(out)
    }

    /// Resolve a conflict: Keep Local re-queues its outbox row with `force = true` (the push
    /// overrides the remote precondition); Keep Remote drops the row so the next pull wins.
    /// Returns `false` when the conflict is unknown or already resolved.
    pub fn resolve_conflict(
        conn: &Connection,
        id: &str,
        resolution: Resolution,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let outbox: Option<Option<String>> = conn
            .query_row(
                "SELECT outbox_id FROM sync_conflicts WHERE id = ?1 AND resolved_at IS NULL;",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(outbox) = outbox else {
            return Ok(false);
        };
        let ts = ts_to_sql(now);
        if let Some(op_id) = outbox.as_deref() {
            match resolution {
                Resolution::KeepLocal => {
                    if let Some(op) = Self::get_op(conn, op_id)? {
                        let mut payload = op.payload();
                        payload["force"] = json!(true);
                        conn.execute(
                            "UPDATE sync_outbox SET status = 'pending', payload_json = ?2,
                                 next_retry_at = NULL, retries = 0, last_error = NULL,
                                 updated_at = ?3 WHERE id = ?1;",
                            params![op_id, payload.to_string(), ts],
                        )?;
                    }
                }
                Resolution::KeepRemote => {
                    conn.execute(
                        "UPDATE sync_outbox SET status = 'completed',
                             last_error = 'discarded: kept remote', updated_at = ?2
                         WHERE id = ?1;",
                        params![op_id, ts],
                    )?;
                    // Calendar items: re-read the calendar so the remote version is applied.
                    crate::repo::calendar_sync::resync_for_keep_remote(conn, op_id)?;
                }
            }
        }
        conn.execute(
            "UPDATE sync_conflicts SET resolution = ?2, resolved_at = ?3 WHERE id = ?1;",
            params![id, resolution.as_str(), ts],
        )?;
        Ok(true)
    }

    // ------------------------------------------------------------------- health

    /// Snapshot for the Sync panel, status pill and CLI.
    pub fn health(conn: &Connection) -> Result<SyncHealth, StoreError> {
        let accounts = Self::list_accounts(conn)?;
        // A failed op paused by an open conflict is shown (and counted) once, as the conflict
        // (ticket 28 P-54).
        let not_conflicted =
            "NOT (status = 'failed' AND id IN (SELECT outbox_id FROM sync_conflicts
                 WHERE resolved_at IS NULL AND outbox_id IS NOT NULL))";
        let sql = format!(
            "SELECT {OP_COLS} FROM sync_outbox WHERE status IN ('pending', 'in_flight', 'failed')
               AND {not_conflicted}
             ORDER BY created_at ASC, rowid ASC LIMIT {HEALTH_OPS_LIMIT};"
        );
        let ops = query_ops(conn, &sql, &[])?;
        let count = |status: &str| -> Result<usize, StoreError> {
            let n: i64 = conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM sync_outbox WHERE status = ?1 AND {not_conflicted};"
                ),
                params![status],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(0))
        };
        Ok(SyncHealth {
            accounts,
            ops,
            conflicts: Self::open_conflicts(conn)?,
            pending: count("pending")?,
            in_flight: count("in_flight")?,
            failed: count("failed")?,
            calendars: crate::repo::calendar_sync::CalendarSyncRepo::list_calendars(conn)?,
        })
    }
}

fn outbox_row(op: &NewOutboxOp, now: Timestamp) -> OutboxRow {
    OutboxRow {
        id: Ulid::generate().to_string(),
        provider: op.provider.clone(),
        account_id: op.account_id.clone(),
        entity_type: op.entity_type.clone(),
        entity_id: op.entity_id.clone(),
        operation: op.operation.clone(),
        payload_json: op.payload.to_string(),
        created_at: ts_to_sql(now),
    }
}
