//! Repository modules and shared SQLite serialization/deserialization helpers.

pub mod ai;
pub mod ai_summaries;
pub mod atlassian;
pub mod audit_log;
pub mod calendar_sync;
pub mod categories;
pub mod events;
pub mod feed_readability;
pub mod feeds;
pub mod focus;
pub mod github;
pub mod linear;
pub mod notification_log;
pub mod plan_blocks;
pub mod projects;
pub mod saved_views;
pub mod scheduler_runs;
pub mod series;
pub mod sync;
pub mod tags;
pub mod tasks;
pub mod time_blocks;
pub mod time_entries;
pub mod worklogs;
pub mod workspaces;

use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::{
    AuditActor, Energy, EventStatus, EventTransparency, Priority, TaskStatus, TimeEntrySource,
    ViewLayout, WorkspaceId, WorkspaceKind,
};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use ulid::Ulid;

use crate::error::StoreError;

/// `ids` as a JSON array, to bind to `... IN (SELECT value FROM json_each(?n))`.
pub(crate) fn workspace_ids_json(ids: &[WorkspaceId]) -> Result<String, StoreError> {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    Ok(serde_json::to_string(&ids)?)
}

/// SQL expression: how many matches of the current query FTS5 table `fts` has in its column
/// number `column`, whose text is `text`. Depends on that row alone, unlike `bm25`.
pub(crate) fn fts_match_count_sql(fts: &str, column: u8, text: &str) -> String {
    format!(
        "(length(COALESCE(highlight({fts}, {column}, '.', ''), '')) - length(COALESCE({text}, '')))"
    )
}

/// Format a [`Timestamp`] as fixed-width RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SS.NNNNNNNNNZ`)
/// so SQLite lexicographical comparisons match chronological order exactly.
#[must_use]
pub fn ts_to_sql(ts: Timestamp) -> String {
    let zdt = ts.to_zoned_datetime(TimeZone::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        zdt.year(),
        zdt.month(),
        zdt.day(),
        zdt.hour(),
        zdt.minute(),
        zdt.second(),
        zdt.subsec_nanosecond(),
    )
}

/// Parse an RFC 3339 timestamp stored in SQLite.
pub fn ts_from_sql(raw: &str, context: &'static str) -> Result<Timestamp, StoreError> {
    Timestamp::from_str(raw).map_err(|err| StoreError::InvalidData {
        context,
        reason: format!("invalid timestamp `{raw}`: {err}"),
    })
}

/// Parse an optional RFC 3339 timestamp stored in SQLite.
pub fn opt_ts_from_sql(
    raw: Option<String>,
    context: &'static str,
) -> Result<Option<Timestamp>, StoreError> {
    raw.map(|s| ts_from_sql(&s, context)).transpose()
}

/// Format a civil [`Date`] as `YYYY-MM-DD`.
#[must_use]
pub fn date_to_sql(date: Date) -> String {
    date.to_string()
}

/// Parse a civil [`Date`] stored as `YYYY-MM-DD`.
pub fn date_from_sql(raw: &str, context: &'static str) -> Result<Date, StoreError> {
    Date::from_str(raw).map_err(|err| StoreError::InvalidData {
        context,
        reason: format!("invalid date `{raw}`: {err}"),
    })
}

/// Parse an optional civil [`Date`].
pub fn opt_date_from_sql(
    raw: Option<String>,
    context: &'static str,
) -> Result<Option<Date>, StoreError> {
    raw.map(|s| date_from_sql(&s, context)).transpose()
}

pub(crate) fn workspace_kind_to_sql(kind: WorkspaceKind) -> &'static str {
    match kind {
        WorkspaceKind::Personal => "personal",
        WorkspaceKind::Company => "company",
        WorkspaceKind::Product => "product",
        WorkspaceKind::Client => "client",
    }
}

pub(crate) fn workspace_kind_from_sql(raw: &str) -> Result<WorkspaceKind, StoreError> {
    match raw {
        "personal" => Ok(WorkspaceKind::Personal),
        "company" => Ok(WorkspaceKind::Company),
        "product" => Ok(WorkspaceKind::Product),
        "client" => Ok(WorkspaceKind::Client),
        _ => Err(StoreError::InvalidData {
            context: "workspaces.kind",
            reason: format!("unknown workspace kind `{raw}`"),
        }),
    }
}

pub(crate) fn priority_from_sql(raw: i64) -> Result<Priority, StoreError> {
    match raw {
        0 => Ok(Priority::None),
        1 => Ok(Priority::Low),
        2 => Ok(Priority::Medium),
        3 => Ok(Priority::High),
        4 => Ok(Priority::Urgent),
        _ => Err(StoreError::InvalidData {
            context: "tasks.priority",
            reason: format!("priority out of range: {raw}"),
        }),
    }
}

pub(crate) fn energy_to_sql(energy: Energy) -> &'static str {
    match energy {
        Energy::Low => "low",
        Energy::Medium => "medium",
        Energy::High => "high",
    }
}

pub(crate) fn energy_from_sql(raw: &str) -> Result<Energy, StoreError> {
    match raw {
        "low" => Ok(Energy::Low),
        "medium" => Ok(Energy::Medium),
        "high" => Ok(Energy::High),
        _ => Err(StoreError::InvalidData {
            context: "tasks.energy",
            reason: format!("unknown energy `{raw}`"),
        }),
    }
}

pub(crate) fn task_status_from_sql(raw: &str) -> Result<TaskStatus, StoreError> {
    TaskStatus::from_str(raw).map_err(StoreError::Domain)
}

pub(crate) fn time_entry_source_to_sql(source: TimeEntrySource) -> &'static str {
    match source {
        TimeEntrySource::Focus => "focus",
        TimeEntrySource::Manual => "manual",
        TimeEntrySource::Timer => "timer",
    }
}

pub(crate) fn time_entry_source_from_sql(raw: &str) -> Result<TimeEntrySource, StoreError> {
    match raw {
        "focus" => Ok(TimeEntrySource::Focus),
        "manual" => Ok(TimeEntrySource::Manual),
        "timer" => Ok(TimeEntrySource::Timer),
        _ => Err(StoreError::InvalidData {
            context: "time_entries.source",
            reason: format!("unknown time entry source `{raw}`"),
        }),
    }
}

pub(crate) fn event_status_to_sql(status: EventStatus) -> &'static str {
    match status {
        EventStatus::Confirmed => "confirmed",
        EventStatus::Tentative => "tentative",
        EventStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn event_status_from_sql(raw: &str) -> Result<EventStatus, StoreError> {
    match raw {
        "confirmed" => Ok(EventStatus::Confirmed),
        "tentative" => Ok(EventStatus::Tentative),
        "cancelled" => Ok(EventStatus::Cancelled),
        _ => Err(StoreError::InvalidData {
            context: "events.status",
            reason: format!("unknown event status `{raw}`"),
        }),
    }
}

pub(crate) fn event_transparency_to_sql(transparency: EventTransparency) -> &'static str {
    match transparency {
        EventTransparency::Opaque => "opaque",
        EventTransparency::Transparent => "transparent",
    }
}

pub(crate) fn event_transparency_from_sql(raw: &str) -> Result<EventTransparency, StoreError> {
    match raw {
        "opaque" => Ok(EventTransparency::Opaque),
        "transparent" => Ok(EventTransparency::Transparent),
        _ => Err(StoreError::InvalidData {
            context: "events.transparency",
            reason: format!("unknown event transparency `{raw}`"),
        }),
    }
}

pub(crate) fn view_layout_to_sql(layout: ViewLayout) -> &'static str {
    match layout {
        ViewLayout::List => "list",
        ViewLayout::Board => "board",
        ViewLayout::Tree => "tree",
        ViewLayout::Calendar => "calendar",
    }
}

pub(crate) fn view_layout_from_sql(raw: &str) -> Result<ViewLayout, StoreError> {
    match raw {
        "list" => Ok(ViewLayout::List),
        "board" => Ok(ViewLayout::Board),
        "tree" => Ok(ViewLayout::Tree),
        "calendar" => Ok(ViewLayout::Calendar),
        _ => Err(StoreError::InvalidData {
            context: "saved_views.layout",
            reason: format!("unknown view layout `{raw}`"),
        }),
    }
}

/// Active transactional batch context shared across mutating repository calls.
///
/// Every mutation performed through [`BatchTx`] executes inside the same SQLite transaction
/// and writes [`muster_core::AuditLog`] rows sharing the same `batch_id`. If the closure
/// passed to [`crate::Store::batch`] returns `Err`, the transaction rolls back automatically
/// and neither entity rows nor audit rows are persisted.
pub struct BatchTx<'conn> {
    tx: Transaction<'conn>,
    batch_id: String,
    actor: AuditActor,
    now: Timestamp,
}

impl<'conn> BatchTx<'conn> {
    pub(crate) fn new(
        conn: &'conn mut Connection,
        actor: AuditActor,
        now: Timestamp,
    ) -> Result<Self, StoreError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Ok(Self {
            tx,
            batch_id: Ulid::generate().to_string(),
            actor,
            now,
        })
    }

    /// Borrow the underlying [`rusqlite::Transaction`] (which derefs to [`rusqlite::Connection`]).
    #[must_use]
    pub fn tx(&self) -> &Transaction<'conn> {
        &self.tx
    }

    /// The batch ID shared by all `AuditLog` rows written during this transaction.
    #[must_use]
    pub fn batch_id(&self) -> &str {
        &self.batch_id
    }

    /// Actor attributed to mutations in this batch.
    #[must_use]
    pub fn actor(&self) -> &AuditActor {
        &self.actor
    }

    /// Timestamp attributed to mutations in this batch.
    #[must_use]
    pub const fn now(&self) -> Timestamp {
        self.now
    }

    /// Persist a `recurrence_series` row inside this transaction and return its [`muster_core::SeriesId`].
    pub fn create_recurrence_series(
        &self,
        rrule: &str,
        mode: muster_core::RecurrenceMode,
        anchor: Timestamp,
    ) -> Result<muster_core::SeriesId, StoreError> {
        let sid = muster_core::SeriesId::new();
        let mode_str = match mode {
            muster_core::RecurrenceMode::Fixed => "fixed",
            muster_core::RecurrenceMode::AfterCompletion => "after_completion",
        };
        let now_str = ts_to_sql(self.now);
        let anchor_str = ts_to_sql(anchor);
        self.tx.execute(
            "INSERT INTO recurrence_series (id, rrule, mode, anchor, active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6);",
            rusqlite::params![sid.to_string(), rrule, mode_str, anchor_str, now_str, now_str],
        )?;
        Ok(sid)
    }

    pub(crate) fn commit(self) -> Result<String, StoreError> {
        let batch_id = self.batch_id;
        self.tx.commit()?;
        Ok(batch_id)
    }
}
