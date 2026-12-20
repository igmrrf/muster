//! Pure synchronous SQLite storage layer for Muster.
//!
//! Strictly free of `tokio` and async runtime dependencies (SPEC §13.1, §13.2, ADR-0005).

pub mod audit;
pub mod error;
pub mod housekeeping;
pub mod migrations;
pub mod query;
pub mod repo;
pub mod report;
pub mod review;
pub mod rollover;
pub mod seed;
pub mod workspace_config;

use std::path::Path;

use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::{AuditActor, UrgencyConfig};
use rusqlite::Connection;

pub use audit::UndoToken;
pub use error::StoreError;
pub use housekeeping::{AUDIT_LOG_RETENTION_DAYS, TRASH_RETENTION_DAYS};
pub use migrations::{LATEST_VERSION, MIGRATIONS, Migration};
pub use query::{
    CompiledQuery, QueryClock, QueryOptions, SearchHit, SearchKind, compile_task_query,
    fts5_all_terms, fts5_phrase, global_search, query_tasks,
};
pub use repo::BatchTx;
pub use repo::ai::{AiConsent, AiRepo, AiUsageTotals, NewAiUsage};
pub use repo::ai_summaries::{AiSummariesRepo, AiSummaryRow, scope_key};
pub use repo::atlassian::{
    AtlassianAccountRow, AtlassianAccountUpsert, AtlassianRepo, AtlassianSiteRow,
    AtlassianSiteUpsert,
};
pub use repo::audit_log::{AUDIT_FIELD_CREATE, AUDIT_FIELD_DELETE, AuditLogRecord, AuditLogRepo};
pub use repo::calendar_sync::{
    CalendarBinding, CalendarRow, CalendarSyncRepo, EventSyncMeta, OP_DELETE_EVENT,
    OP_DELETE_TIME_BLOCK, OP_UPSERT_EVENT, PROVIDER_GOOGLE, PROVIDER_ICS, RemoteEvent,
    TaskBlockLink,
};
pub use repo::categories::CategoriesRepo;
pub use repo::events::EventsRepo;
pub use repo::feed_readability::{CachedArticle, READABILITY_CACHE_DAYS};
pub use repo::feeds::{
    FEED_RETENTION_DAYS, FeedItemRecord, FeedItemSourceRecord, FeedMuteRecord, FeedSource,
    FeedSourceKind, FeedSourceSpec, FeedsRepo, NewFeedItem, SourceReconcileReport, UpsertReport,
};
pub use repo::focus::{FocusKind, FocusRepo, FocusSession};
pub use repo::github::{
    CiState, GithubCache, GithubCacheUpdate, GithubItem, GithubItemKind, GithubNotification,
    GithubRepo, GithubSkip, PulseSample,
};
pub use repo::linear::{
    LINEAR_CLOSED_TYPES, LinearCache, LinearCycle, LinearIssue, LinearRepo, LinearState,
};
pub use repo::notification_log::NotificationLogRepo;
pub use repo::plan_blocks::{
    ApplyReport, ENTITY_SYNC_OUTBOX, OUTBOX_OP_TIME_BLOCK, PlanBlocksRepo, PlannedBlock,
};
pub use repo::projects::ProjectsRepo;
pub use repo::saved_views::SavedViewsRepo;
pub use repo::scheduler_runs::{INTERRUPTED_DETAIL, RunOutcome, SchedulerRun, SchedulerRunsRepo};
pub use repo::series::{
    ENTITY_SERIES, InstanceOutcome, SeriesEditScope, SeriesRepo, SeriesTemplate, StoredSeries,
};
pub use repo::sync::{
    AccountSettings, AuthState, HEALTH_OPS_LIMIT, NewConflict, NewOutboxOp, OP_COMMENT, OP_STATUS,
    OP_WORKLOG, OutboxOp, OutboxStatus, Resolution, SKIP_NET_NOOP, SyncAccount, SyncConflict,
    SyncHealth, SyncRepo,
};
pub use repo::tags::TagsRepo;
pub use repo::tasks::{NewTask, TaskFilter, TasksRepo};
pub use repo::time_blocks::{LOCAL_CALENDAR_ID, NewLocalEvent, TimeBlocksRepo};
pub use repo::time_entries::{TimeEntriesRepo, entry_secs};
pub use repo::worklogs::{WORKLOG_MIN_SECS, WorklogsRepo, worklog_seconds};
pub use repo::workspaces::WorkspacesRepo;
pub use report::{ReportEntry, TimeBucket, TimeReport, csv_field, time_entries_csv, time_report};
pub use review::{
    AgedTask, ProjectHealth, ReviewEntry, STALE_SOMEDAY_DAYS, ShutdownReview, WeeklyReview,
    WeeklyStats, shutdown_review, weekly_review,
};
pub use rollover::{RolloverReport, list_rollover_review};
pub use seed::{DEFAULT_WORKSPACE_SLUG, SeedReport};
pub use workspace_config::{WorkspaceConfigReport, apply_workspace_config};

/// Synchronous SQLite database handle configured for Muster's WAL runtime model.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (or create) a SQLite database at `path`, configure WAL pragmas, run all pending
    /// schema migrations, and idempotently seed the default `Personal` workspace and 8 categories.
    ///
    /// The migration check and the seed each take the write lock (`BEGIN IMMEDIATE`), so they
    /// run only when a plain read shows there is work to do: opening an up-to-date, seeded
    /// database never queues behind another process's write (ticket 28 P-48).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let mut store = Self::open_unmigrated(path)?;
        if !store.is_ready()? {
            store.migrate()?;
            store.seed_defaults(Timestamp::now())?;
        }
        Ok(store)
    }

    /// Read-only check: schema at [`LATEST_VERSION`] and every default seeded. Any doubt (a
    /// table missing on a fresh file) answers `false`, which takes the locked path.
    fn is_ready(&self) -> Result<bool, StoreError> {
        if !migrations::is_current(&self.conn)? {
            return Ok(false);
        }
        let names: Vec<&str> = muster_core::SEEDED_CATEGORIES
            .iter()
            .map(|c| c.name)
            .collect();
        let placeholders = vec!["?"; names.len()].join(", ");
        let sql = format!(
            "SELECT (SELECT COUNT(*) FROM workspaces WHERE slug = ?1 COLLATE NOCASE),
                    (SELECT COUNT(DISTINCT name) FROM categories WHERE name IN ({placeholders}));"
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = vec![&seed::DEFAULT_WORKSPACE_SLUG];
        params.extend(names.iter().map(|n| n as &dyn rusqlite::ToSql));
        let ready = self.conn.query_row(&sql, params.as_slice(), |r| {
            Ok(r.get::<_, i64>(0)? > 0
                && usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0) == names.len())
        });
        match ready {
            Ok(ready) => Ok(ready),
            // A database without the tables yet: let the locked path create them.
            Err(rusqlite::Error::SqliteFailure(_, _)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Open an in-memory SQLite database, run all pending migrations, and seed defaults.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let mut store = Self::open_in_memory_unmigrated()?;
        store.migrate()?;
        store.seed_defaults(Timestamp::now())?;
        Ok(store)
    }

    /// Open a SQLite database at `path` with WAL pragmas configured, without running migrations
    /// or seeding (useful for step-by-step migration tests and fixture DBs).
    pub fn open_unmigrated(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        configure_pragmas(&conn)?;
        Ok(Self { conn })
    }

    /// Open an in-memory SQLite database with pragmas configured, without running migrations
    /// or seeding.
    pub fn open_in_memory_unmigrated() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        configure_pragmas(&conn)?;
        Ok(Self { conn })
    }

    /// Borrow the underlying [`rusqlite::Connection`].
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Mutably borrow the underlying [`rusqlite::Connection`].
    #[must_use]
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Read SQLite's `PRAGMA data_version` counter for multi-process WAL change detection (§13.2).
    pub fn data_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version;", [], |row| row.get(0))?)
    }

    /// Read the database's current `PRAGMA user_version` schema version.
    pub fn user_version(&self) -> Result<i32, StoreError> {
        migrations::current_user_version(&self.conn)
    }

    /// Run all pending forward migrations up to [`LATEST_VERSION`].
    pub fn migrate(&mut self) -> Result<i32, StoreError> {
        migrations::migrate(&mut self.conn)
    }

    /// Run pending forward migrations up to `target_version` (inclusive).
    pub fn migrate_to(&mut self, target_version: i32) -> Result<i32, StoreError> {
        migrations::migrate_to(&mut self.conn, target_version)
    }

    /// Idempotently seed the default `Personal` workspace and 8 default categories.
    pub fn seed_defaults(&mut self, now: Timestamp) -> Result<SeedReport, StoreError> {
        seed::seed_defaults(&mut self.conn, now)
    }

    /// Execute one or more repository mutations inside a single SQLite transaction, sharing one
    /// `AuditLog` batch ID and returning an [`UndoToken`].
    ///
    /// If `f` returns `Err`, the SQLite transaction rolls back automatically and neither entity
    /// writes nor `AuditLog` entries are persisted.
    pub fn batch<T, F>(
        &mut self,
        actor: AuditActor,
        now: Timestamp,
        f: F,
    ) -> Result<(T, UndoToken), StoreError>
    where
        F: FnOnce(&mut BatchTx<'_>) -> Result<T, StoreError>,
    {
        let mut batch = BatchTx::new(&mut self.conn, actor, now)?;
        let value = f(&mut batch)?;
        let batch_id = batch.commit()?;
        Ok((value, UndoToken::new(batch_id)))
    }

    /// Undo all mutations recorded under `token` atomically.
    pub fn undo(
        &mut self,
        token: &UndoToken,
        actor: &AuditActor,
        now: Timestamp,
    ) -> Result<usize, StoreError> {
        audit::undo(&mut self.conn, token, actor, now)
    }

    /// Redo all mutations recorded under `token` atomically.
    pub fn redo(
        &mut self,
        token: &UndoToken,
        actor: &AuditActor,
        now: Timestamp,
    ) -> Result<usize, StoreError> {
        audit::redo(&mut self.conn, token, actor, now)
    }

    /// Hard-purge soft-deleted tasks older than 30 days (leaving `cancelled` tasks untouched).
    pub fn purge_trash(&mut self, now: Timestamp) -> Result<usize, StoreError> {
        housekeeping::purge_trash(&mut self.conn, now)
    }

    /// Prune `audit_log` rows older than 90 days.
    pub fn prune_audit_log(&mut self, now: Timestamp) -> Result<usize, StoreError> {
        housekeeping::prune_audit_log(&mut self.conn, now)
    }

    /// Prune unsaved feed items unseen for `retention_days` (saved items are kept forever, §7.3).
    pub fn prune_feed_items(
        &mut self,
        now: Timestamp,
        retention_days: i64,
    ) -> Result<usize, StoreError> {
        FeedsRepo::prune_items(&mut self.conn, now, retention_days)
    }

    /// Recompute and persist cached §5.5 urgency scores for all non-deleted tasks.
    pub fn recompute_urgency(
        &mut self,
        now: Timestamp,
        today: Date,
        config: &UrgencyConfig,
    ) -> Result<usize, StoreError> {
        housekeeping::recompute_urgency(&mut self.conn, now, today, config)
    }

    /// Run the daily rollover job (§6.7) for `today` in its own audited transaction.
    ///
    /// Idempotent: a second run on the same `today` finds no candidates and changes nothing.
    pub fn run_daily_rollover(
        &mut self,
        today: Date,
        now: Timestamp,
    ) -> Result<RolloverReport, StoreError> {
        let (report, _) = self.batch(AuditActor::User, now, |batch| {
            rollover::run_daily_rollover(batch, today)
        })?;
        Ok(report)
    }

    /// Open tasks flagged for the Shutdown review after 3+ rollovers (§6.7).
    pub fn list_rollover_review(&self) -> Result<Vec<muster_core::Task>, StoreError> {
        rollover::list_rollover_review(&self.conn)
    }

    /// Load all recurrence series keyed by id (including ended ones).
    pub fn list_series(
        &self,
    ) -> Result<std::collections::HashMap<muster_core::SeriesId, StoredSeries>, StoreError> {
        Ok(SeriesRepo::list(&self.conn)?
            .into_iter()
            .map(|s| (s.series.id, s))
            .collect())
    }

    /// Load a map of `series_id -> "every:<rrule>"` (or `"every!:<rrule>"`) for display.
    pub fn list_recurrence_rules(
        &self,
    ) -> Result<std::collections::HashMap<muster_core::SeriesId, String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, mode, rrule FROM recurrence_series;")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (id_str, mode, rrule) = row?;
            if let Ok(sid) = muster_core::SeriesId::parse(&id_str) {
                let prefix = if mode == "after_completion" {
                    "every!:"
                } else {
                    "every:"
                };
                out.insert(sid, format!("{prefix}{rrule}"));
            }
        }
        Ok(out)
    }
}

/// `PRAGMA busy_timeout` in milliseconds; also bounds the WAL switch retry below.
const BUSY_TIMEOUT_MS: u64 = 5000;

fn configure_pragmas(conn: &Connection) -> Result<(), StoreError> {
    // busy_timeout first: switching/confirming WAL mode takes a lock, and concurrent opens by
    // the daemon, TUIs and CLI must wait for it instead of failing with SQLITE_BUSY.
    conn.execute_batch(&format!("PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};"))?;
    enable_wal(conn)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

/// Switch to WAL, retrying while another connection holds the lock.
///
/// When several processes open a brand-new database at once, `PRAGMA journal_mode = WAL` can
/// return `SQLITE_BUSY` immediately without consulting the busy handler, so `busy_timeout` alone
/// does not cover it. Retry with a short sleep for up to the busy timeout.
fn enable_wal(conn: &Connection) -> Result<(), StoreError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(BUSY_TIMEOUT_MS);
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL;", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(_) => return Ok(()),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
}
