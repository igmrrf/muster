//! Dedicated off-thread SQLite worker communicating with the TUI Elm loop via `mpsc`
//! (SPEC §13.2: UI thread never performs blocking SQLite I/O).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::{
    AuditActor, Category, CategoryId, DEFAULT_STEP, ParsedQuickAdd, Project, ProjectId,
    RecurrenceMode, RecurrenceSeries, SavedView, SavedViewId, SeriesId, Tag, Task, TaskId,
    TaskStatus, TimeEntry, UrgencyConfig, Workspace, WorkspaceId,
};
use muster_store::{
    AuditLogRecord, AuditLogRepo, CategoriesRepo, FocusSession, NewTask, ProjectsRepo,
    SavedViewsRepo, SearchHit, SeriesEditScope, SeriesRepo, Store, TagsRepo, TaskFilter, TasksRepo,
    TimeEntriesRepo, UndoToken, WorkspacesRepo, global_search,
};
use muster_store::{NewLocalEvent, TimeBlocksRepo};

use crate::calendar_state::{BlockRef, CalendarData, EVENT_WINDOW_DAYS, TIME_ENTRY_LOOKBACK_DAYS};
use crate::key_labels::UNDO_HINT;

use crate::tasks_state::ts_to_local_zoned;

/// Snapshot of local store state delivered to the TUI model.
#[derive(Debug, Clone, Default)]
pub struct StoreSnapshot {
    pub workspaces: Vec<Workspace>,
    pub projects: Vec<Project>,
    pub categories: Vec<Category>,
    pub tags: Vec<Tag>,
    /// All tasks including soft-deleted ones (filtered by `visible_tasks()` / `trash_tasks()`).
    pub tasks: Vec<Task>,
    /// Map of `series_id -> "every: <rrule>"` for recurring tasks.
    pub recurrence_rules: HashMap<SeriesId, String>,
    /// Recurrence series (rule, mode, anchor, EXDATEs, current occurrence) keyed by id (§6.7).
    pub recurrence_series: HashMap<SeriesId, RecurrenceSeries>,
    pub running_timer: Option<TimeEntry>,
    /// Active Focus / Pomodoro session, if any (running or paused).
    pub focus_session: Option<FocusSession>,
    /// Tracked seconds per task from closed entries (the running timer is added live by the UI).
    pub tracked_secs: HashMap<TaskId, i64>,
    pub data_version: i64,
    /// Saved views incl. the 11 built-in smart lists (§6.5).
    pub saved_views: Vec<SavedView>,
    /// Events and recent time entries for Today / Calendar (§6.3, §8.1).
    pub calendar: CalendarData,
    /// Sync accounts, open outbox ops and conflicts (status pill, Settings → Sync).
    pub sync: muster_store::SyncHealth,
    /// GitHub widget cache.
    pub github: muster_store::GithubCache,
    /// Linear widget cache.
    pub linear: muster_store::LinearCache,
    /// Home `jira` widget cache.
    pub jira: crate::home::jira::JiraCache,
    /// Recently fired reminders from `notification_log`.
    pub fired_reminders: Vec<muster_store::NotificationLogEntry>,
    /// Recent changes made by an MCP client, for the session undo stack.
    pub agent_changes: AgentChanges,
}

/// Mutation batches an MCP client (`muster mcp`) wrote, as seen in the newest audit rows.
///
/// The session undo stack only knows this session's own batches; the model adopts the ones
/// listed here that arrived after its previous snapshot, so the undo key reverses an agent's
/// write like any other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentChanges {
    /// Highest audit `rowid` when the snapshot was taken (0 for an empty log).
    pub high_water: i64,
    /// `(last audit rowid, batch id)` per batch with actor `mcp`, oldest first.
    pub batches: Vec<(i64, String)>,
}

/// How many of the newest audit rows a snapshot scans for agent batches.
const AGENT_CHANGE_WINDOW: usize = 200;

fn load_agent_changes(store: &Store) -> Result<AgentChanges> {
    // Newest first.
    let recent = AuditLogRepo::list_recent(store.connection(), AGENT_CHANGE_WINDOW)?;
    let high_water = recent.first().map_or(0, |r| r.rowid);
    let mut batches: Vec<(i64, String)> = Vec::new();
    for record in recent {
        if record.entry.actor == AuditActor::Mcp
            && !batches.iter().any(|(_, id)| *id == record.batch_id)
        {
            batches.push((record.rowid, record.batch_id));
        }
    }
    batches.reverse();
    Ok(AgentChanges {
        high_water,
        batches,
    })
}

/// Kind of time block created with `a` at the cursor slot (§8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewBlockKind {
    /// Local calendar event (optional meeting link).
    Event {
        title: String,
        meet_url: Option<String>,
    },
    /// Time-blocked task.
    Task { title: String },
}

/// Payload submitted by the floating Quick-add modal for transactional SQLite persistence.
#[derive(Debug, Clone)]
pub struct QuickAddSubmission {
    pub parsed: ParsedQuickAdd,
    /// Create workspace if not found (confirmed by user in Quick-add).
    pub create_workspace: bool,
    /// Create project if not found (confirmed by user in Quick-add).
    pub create_project: bool,
    /// Create category if not found (confirmed by user in Quick-add).
    pub create_category: bool,
    /// Whether to open the Detail pane immediately after creation (`shift-enter`).
    pub open_detail: bool,
    /// Urgency config for score recomputation.
    pub urgency_config: UrgencyConfig,
    /// `config.toml` text at submit time: a hand-written `[workspaces.<slug>]` table seeds a
    /// workspace this capture creates (empty: no table, so a `company` workspace with AI off).
    pub config_text: String,
}

/// Commands sent from the UI thread to the background DB worker.
#[derive(Debug, Clone)]
pub enum DbRequest {
    /// Load workspaces, projects, categories, tags, tasks, and running focus timer.
    LoadSnapshot,
    /// Check SQLite `PRAGMA data_version`; reloads snapshot if changed.
    CheckDataVersion(i64),
    /// Stop any running focus timer in SQLite (used by `[s] Stop timer & quit`).
    StopRunningTimer,
    /// Persist a parsed Quick-add capture atomically (auto-creating tags & confirmed entities).
    CreateFromQuickAdd(Box<QuickAddSubmission>),
    /// Update one or more tasks atomically in a single AuditLog batch (supports multi-select & reorder).
    UpdateTasks {
        tasks: Vec<Task>,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Transition status for one or more tasks atomically.
    TransitionStatus {
        task_ids: Vec<TaskId>,
        target: TaskStatus,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Toggle `in_progress` <-> `todo` for one or more tasks atomically.
    ToggleInProgress {
        task_ids: Vec<TaskId>,
        urgency_config: UrgencyConfig,
    },
    /// Replace tags on one or more tasks, auto-creating any new tag names.
    SetTaskTags {
        task_ids: Vec<TaskId>,
        tag_names: Vec<String>,
        urgency_config: UrgencyConfig,
    },
    /// Create category `name` (confirmed in the `c` / detail Category prompt) and assign it to
    /// `task_ids` in one undoable batch. An existing name (any case) is reused, never duplicated.
    CreateCategoryAndAssign {
        task_ids: Vec<TaskId>,
        name: String,
        urgency_config: UrgencyConfig,
    },
    /// Create project `name` in `workspace_id` (confirmed on the detail Project row) and file
    /// `task_ids` under it in that workspace, in one undoable batch. An existing project with
    /// the same slug or name (any case) in the workspace is reused.
    CreateProjectAndAssign {
        task_ids: Vec<TaskId>,
        workspace_id: WorkspaceId,
        name: String,
        urgency_config: UrgencyConfig,
        /// When editing an open recurring instance, the chosen scope (`None` for non-recurring).
        scope: Option<SeriesEditScope>,
    },
    /// Soft-delete one or more tasks (move to Trash).
    SoftDeleteTasks {
        task_ids: Vec<TaskId>,
        urgency_config: UrgencyConfig,
    },
    /// Restore one or more soft-deleted tasks from Trash.
    RestoreTasks {
        task_ids: Vec<TaskId>,
        urgency_config: UrgencyConfig,
    },
    /// Create a subtask under `parent_id`.
    CreateSubtask {
        parent_id: TaskId,
        title: String,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        urgency_config: UrgencyConfig,
    },
    /// Undo a previous mutation batch via its [`UndoToken`].
    Undo {
        token: UndoToken,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Redo a previously undone mutation batch via its [`UndoToken`].
    Redo {
        token: UndoToken,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Load audit timeline records for a task (displayed in the Detail pane).
    LoadTaskAudit(TaskId),
    /// Skip recurring instance(s): record `EXDATE`, cancel, and materialise the next instance.
    SkipInstances {
        task_ids: Vec<TaskId>,
        urgency_config: UrgencyConfig,
    },
    /// Apply edits to recurring instance(s) with "this instance" / "this and following" scope.
    EditRecurring {
        tasks: Vec<Task>,
        scope: SeriesEditScope,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Set, change (splitting the series), or clear (`None`) a task's recurrence rule.
    SetRecurrence {
        task_id: TaskId,
        rule: Option<(String, RecurrenceMode)>,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Run the day-start rollover job for `today` (idempotent, §6.7).
    RunDailyRollover {
        today: Date,
        urgency_config: UrgencyConfig,
    },
    /// Focus mode / time tracking / notification requests.
    Time(crate::time_db::TimeRequest),
    /// Settings → Workspaces CRUD.
    Workspace(crate::home::workspace_db::WorkspaceOp),
    /// `a` on a feed item: `Read: <title>` + link + `#reading`.
    CreateReadingTask(crate::feeds::task_db::ReadingTaskRequest),
    /// Global FTS5 search over tasks, events, and feed items (palette `/`).
    GlobalSearch { seq: u64, text: String },
    /// Create a custom saved view (undoable).
    SaveView {
        view: Box<SavedView>,
        summary: String,
    },
    /// Update a saved view's name / query / layout (undoable).
    UpdateView {
        view: Box<SavedView>,
        summary: String,
    },
    /// Delete a custom saved view (undoable).
    DeleteView { id: SavedViewId, summary: String },
    /// Create a local event or time-blocked task at the cursor slot (`a`, §8.1).
    CreateTimeBlock {
        kind: NewBlockKind,
        workspace_id: WorkspaceId,
        block: muster_core::Interval,
        date: Date,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Move / resize an event or task block (`m` + `hjkl`, `+`/`-`, drag, `S`).
    SetTimeBlock {
        target: BlockRef,
        block: muster_core::Interval,
        scheduled_for: Option<Date>,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Accept a planner proposal: write every block in one undoable batch.
    ApplyProposal {
        blocks: Vec<muster_store::PlannedBlock>,
        summary: String,
        urgency_config: UrgencyConfig,
    },
    /// Settings → Sync panel action: retry / retry all / discard / resolve.
    Sync(crate::sync_ui::SyncPanelOp),
    /// AI usage / consent load and writes.
    Ai(crate::ai_ui::AiDbOp),
    /// AI summary snapshot / cache reads and writes.
    AiSummary(crate::ai_summary_ui::SummaryDbOp),
    /// Interactive AI data loads and Breakdown subtask creation.
    AiInteractive(crate::ai_interactive_ui::InteractiveDbOp),
    /// Shutdown / Weekly review data load (read-only).
    Review(crate::review::db::ReviewDbOp),
    /// Also load events overlapping `[from, to)` into this and every later snapshot (the
    /// viewed Calendar / Today range when it lies outside the window around now).
    /// Answers with a fresh [`DbResponse::SnapshotLoaded`].
    SetEventView { from: Timestamp, to: Timestamp },
    /// Gracefully stop the worker thread.
    Shutdown,
}

/// Responses sent from the background DB worker back to the UI thread.
#[derive(Debug, Clone)]
pub enum DbResponse {
    SnapshotLoaded(StoreSnapshot),
    MutationApplied {
        snapshot: StoreSnapshot,
        undo_token: UndoToken,
        summary: String,
        created_task_id: Option<TaskId>,
        open_detail: bool,
    },
    UndoApplied {
        snapshot: StoreSnapshot,
        summary: String,
    },
    RedoApplied {
        snapshot: StoreSnapshot,
        summary: String,
    },
    TaskAuditLoaded {
        task_id: TaskId,
        records: Vec<AuditLogRecord>,
    },
    TimerStopped {
        stopped: bool,
    },
    /// Daily rollover finished; `rolled` tasks moved to today.
    RolloverApplied {
        snapshot: StoreSnapshot,
        rolled: usize,
    },
    /// Focus mode / time tracking / notification responses.
    Time(crate::time_db::TimeResponse),
    /// Results for a [`DbRequest::GlobalSearch`].
    SearchResults {
        seq: u64,
        hits: Vec<SearchHit>,
    },
    /// AI usage / consent rows after an [`DbRequest::Ai`] op.
    Ai(crate::ai_ui::AiDbResult),
    /// Result of a [`DbRequest::AiSummary`] op.
    AiSummary(crate::ai_summary_ui::SummaryDbResult),
    /// Data loaded for an interactive AI call.
    AiInteractive(crate::ai_interactive_ui::InteractiveLoaded),
    /// Data for an open review wizard.
    Review(crate::review::db::ReviewDbResult),
    /// A Settings → Sync action was persisted (`flush` = ask for an immediate sync).
    SyncPanel {
        snapshot: StoreSnapshot,
        message: String,
        flush: bool,
    },
    /// Hand-edited `config.toml` `[workspaces.*]` privacy keys were applied
    /// ([`crate::home::workspace_db::WorkspaceOp::ApplyConfig`]): slugs of the rows written and
    /// the values that could not be applied.
    WorkspaceConfigApplied {
        snapshot: StoreSnapshot,
        updated: Vec<String>,
        warnings: Vec<String>,
    },
    Error(String),
}

/// Handle to the dedicated off-thread SQLite worker.
pub struct DbWorker {
    tx: Sender<DbRequest>,
    rx: Receiver<DbResponse>,
    handle: Option<JoinHandle<()>>,
}

impl DbWorker {
    /// Spawn a background worker connected to a SQLite database file (creating parent dirs as needed).
    pub fn spawn_path(db_path: PathBuf) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create data directory `{}`", parent.display())
            })?;
        }
        Self::spawn_with(move || Store::open(&db_path).map_err(|e| anyhow::anyhow!("{e}")))
    }

    /// Spawn a background worker backed by an in-memory SQLite database (for headless tests).
    pub fn spawn_in_memory() -> Result<Self> {
        Self::spawn_with(|| Store::open_in_memory().map_err(|e| anyhow::anyhow!("{e}")))
    }

    fn spawn_with<F>(open_store: F) -> Result<Self>
    where
        F: FnOnce() -> Result<Store> + Send + 'static,
    {
        let (req_tx, req_rx) = mpsc::channel::<DbRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<DbResponse>();

        let handle = thread::Builder::new()
            .name("muster-db-worker".to_owned())
            .spawn(move || {
                let mut store = match open_store() {
                    Ok(s) => s,
                    Err(err) => {
                        let _ =
                            resp_tx.send(DbResponse::Error(format!("database open failed: {err}")));
                        return;
                    }
                };

                while let Ok(req) = req_rx.recv() {
                    if matches!(req, DbRequest::Shutdown) {
                        break;
                    }
                    let resp = handle_request(&mut store, req);
                    if let Some(r) = resp
                        && resp_tx.send(r).is_err()
                    {
                        break;
                    }
                }
            })
            .context("failed to spawn muster DB worker thread")?;

        Ok(Self {
            tx: req_tx,
            rx: resp_rx,
            handle: Some(handle),
        })
    }

    /// Send a non-blocking request to the worker thread.
    pub fn send(&self, req: DbRequest) {
        let _ = self.tx.send(req);
    }

    /// Drain all currently available responses without blocking the UI thread.
    pub fn drain_responses(&self) -> Vec<DbResponse> {
        let mut out = Vec::new();
        while let Ok(resp) = self.rx.try_recv() {
            out.push(resp);
        }
        out
    }

    /// Wait for the next response with a timeout (useful in tests and shutdown).
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<DbResponse> {
        self.rx.recv_timeout(timeout).ok()
    }
}

impl Drop for DbWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(DbRequest::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_request(store: &mut Store, req: DbRequest) -> Option<DbResponse> {
    match req {
        DbRequest::LoadSnapshot => Some(
            load_snapshot(store)
                .map(DbResponse::SnapshotLoaded)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CheckDataVersion(known) => match store.data_version() {
            Ok(current) if current != known => Some(
                load_snapshot(store)
                    .map(DbResponse::SnapshotLoaded)
                    .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
            ),
            Ok(_) => None,
            Err(err) => Some(DbResponse::Error(err.to_string())),
        },
        DbRequest::SetEventView { from, to } => {
            EVENT_VIEW.set(Some((from, to)));
            Some(
                load_snapshot(store)
                    .map(DbResponse::SnapshotLoaded)
                    .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
            )
        }
        DbRequest::StopRunningTimer => {
            let result = store.batch(AuditActor::User, Timestamp::now(), |batch| {
                TimeEntriesRepo::stop_running(batch)
            });
            Some(match result {
                Ok((stopped, _)) => DbResponse::TimerStopped {
                    stopped: stopped.is_some(),
                },
                Err(err) => DbResponse::Error(err.to_string()),
            })
        }
        DbRequest::CreateFromQuickAdd(sub) => Some(
            create_from_quick_add(store, *sub).unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::UpdateTasks {
            tasks,
            summary,
            urgency_config,
        } => Some(
            update_tasks(store, tasks, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::TransitionStatus {
            task_ids,
            target,
            summary,
            urgency_config,
        } => Some(
            transition_status(store, task_ids, target, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::ToggleInProgress {
            task_ids,
            urgency_config,
        } => Some(
            toggle_in_progress(store, task_ids, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SetTaskTags {
            task_ids,
            tag_names,
            urgency_config,
        } => Some(
            set_task_tags(store, task_ids, tag_names, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CreateCategoryAndAssign {
            task_ids,
            name,
            urgency_config,
        } => Some(
            create_category_and_assign(store, &task_ids, &name, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CreateProjectAndAssign {
            task_ids,
            workspace_id,
            name,
            urgency_config,
            scope,
        } => Some(
            create_project_and_assign(
                store,
                &task_ids,
                workspace_id,
                &name,
                &urgency_config,
                scope,
            )
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SoftDeleteTasks {
            task_ids,
            urgency_config,
        } => Some(
            soft_delete_tasks(store, task_ids, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::RestoreTasks {
            task_ids,
            urgency_config,
        } => Some(
            restore_tasks(store, task_ids, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CreateSubtask {
            parent_id,
            title,
            workspace_id,
            project_id,
            urgency_config,
        } => Some(
            create_subtask(
                store,
                parent_id,
                title,
                workspace_id,
                project_id,
                &urgency_config,
            )
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Undo {
            token,
            summary,
            urgency_config,
        } => Some(
            run_undo(store, &token, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Redo {
            token,
            summary,
            urgency_config,
        } => Some(
            run_redo(store, &token, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::LoadTaskAudit(task_id) => Some(
            AuditLogRepo::list_by_entity(store.connection(), "task", &task_id.to_string())
                .map(|records| DbResponse::TaskAuditLoaded { task_id, records })
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SkipInstances {
            task_ids,
            urgency_config,
        } => Some(
            skip_instances(store, task_ids, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::EditRecurring {
            tasks,
            scope,
            summary,
            urgency_config,
        } => Some(
            edit_recurring(store, tasks, scope, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SetRecurrence {
            task_id,
            rule,
            summary,
            urgency_config,
        } => Some(
            set_recurrence(store, task_id, rule, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::RunDailyRollover {
            today,
            urgency_config,
        } => Some(
            run_rollover(store, today, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Time(req) => Some(
            crate::time_db::handle_time_request(store, req)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Ai(op) => Some(crate::ai_ui::handle_ai_op(store, op)),
        DbRequest::AiSummary(op) => Some(crate::ai_summary_ui::handle_summary_op(store, op)),
        DbRequest::Review(op) => Some(crate::review::db::handle_review_op(store, op)),
        DbRequest::AiInteractive(op) => {
            Some(crate::ai_interactive_ui::handle_interactive_op(store, op))
        }
        DbRequest::Sync(op) => Some(
            crate::sync_ui::handle_sync_op(store, op)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Workspace(op) => Some(
            crate::home::workspace_db::handle_workspace_op(store, op)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CreateReadingTask(req) => Some(
            crate::feeds::task_db::create_reading_task(store, req)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::GlobalSearch { seq, text } => Some(
            global_search(store.connection(), &text, 8)
                .map(|hits| DbResponse::SearchResults { seq, hits })
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SaveView { view, summary } => Some(
            mutate_views(store, summary, |batch| {
                SavedViewsRepo::create(batch, &view).map(|_| ())
            })
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::UpdateView { view, summary } => Some(
            mutate_views(store, summary, |batch| {
                SavedViewsRepo::update(batch, &view).map(|_| ())
            })
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::DeleteView { id, summary } => Some(
            mutate_views(store, summary, |batch| SavedViewsRepo::delete(batch, id))
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::CreateTimeBlock {
            kind,
            workspace_id,
            block,
            date,
            summary,
            urgency_config,
        } => Some(
            create_time_block(
                store,
                kind,
                workspace_id,
                block,
                date,
                summary,
                &urgency_config,
            )
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::SetTimeBlock {
            target,
            block,
            scheduled_for,
            summary,
            urgency_config,
        } => Some(
            set_time_block(
                store,
                target,
                block,
                scheduled_for,
                summary,
                &urgency_config,
            )
            .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::ApplyProposal {
            blocks,
            summary,
            urgency_config,
        } => Some(
            apply_proposal(store, &blocks, summary, &urgency_config)
                .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
        ),
        DbRequest::Shutdown => None,
    }
}

fn apply_proposal(
    store: &mut Store,
    blocks: &[muster_store::PlannedBlock],
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (report, undo_token) = store.batch(AuditActor::User, now, |batch| {
        muster_store::PlanBlocksRepo::apply(batch, blocks)
    })?;
    let summary = if report.outbox_enqueued > 0 {
        format!(
            "{summary} - {} queued for Google Calendar",
            report.outbox_enqueued
        )
    } else {
        summary
    };
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn mutate_views<F>(store: &mut Store, summary: String, f: F) -> Result<DbResponse>
where
    F: FnOnce(&mut muster_store::BatchTx<'_>) -> Result<(), muster_store::StoreError>,
{
    let (_, undo_token) = store.batch(AuditActor::User, Timestamp::now(), f)?;
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn create_time_block(
    store: &mut Store,
    kind: NewBlockKind,
    workspace_id: WorkspaceId,
    block: muster_core::Interval,
    date: Date,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (created_task_id, undo_token) =
        store.batch(AuditActor::User, now, |batch| match &kind {
            NewBlockKind::Event { title, meet_url } => {
                TimeBlocksRepo::create_local_event(
                    batch,
                    &NewLocalEvent {
                        workspace_id,
                        title: title.clone(),
                        block,
                        meet_url: meet_url.clone(),
                    },
                )?;
                Ok(None)
            }
            NewBlockKind::Task { title } => {
                TimeBlocksRepo::create_task_block(batch, workspace_id, title, block, date)
                    .map(|t| Some(t.id))
            }
        })?;
    let mut resp = mutation_response(store, now, urgency_config, undo_token, summary)?;
    if let DbResponse::MutationApplied {
        created_task_id: slot,
        ..
    } = &mut resp
    {
        *slot = created_task_id;
    }
    Ok(resp)
}

fn set_time_block(
    store: &mut Store,
    target: BlockRef,
    block: muster_core::Interval,
    scheduled_for: Option<Date>,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| match target {
        BlockRef::Event(id) => TimeBlocksRepo::set_event_block(batch, id, block).map(|_| ()),
        BlockRef::Task(id) => {
            TimeBlocksRepo::set_task_block(batch, id, block, scheduled_for).map(|_| ())
        }
    })?;
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn local_tz() -> TimeZone {
    TimeZone::system()
}

fn mutation_response(
    store: &mut Store,
    now: Timestamp,
    urgency_config: &UrgencyConfig,
    undo_token: UndoToken,
    summary: String,
) -> Result<DbResponse> {
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn skip_instances(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let today = today_local();
    let tz = local_tz();
    let (next_dates, undo_token) = store.batch(AuditActor::User, now, |batch| {
        let mut next_dates = Vec::new();
        for id in &task_ids {
            let out = SeriesRepo::skip_instance(batch, *id, today, &tz)?;
            if let Some(next) = out.next {
                next_dates.push(muster_core::instance_date(&next, &tz));
            }
        }
        Ok(next_dates)
    })?;
    let summary = match next_dates.as_slice() {
        [Some(d)] => format!("Skipped occurrence - next {d}{UNDO_HINT}"),
        _ => format!("Skipped {} occurrence(s){UNDO_HINT}", task_ids.len()),
    };
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn edit_recurring(
    store: &mut Store,
    tasks: Vec<Task>,
    scope: SeriesEditScope,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let tz = local_tz();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        for t in &tasks {
            SeriesRepo::edit_instance(batch, t, scope, &tz)?;
        }
        Ok(())
    })?;
    let suffix = match scope {
        SeriesEditScope::ThisInstance => "this instance",
        SeriesEditScope::ThisAndFollowing => "this and following",
    };
    mutation_response(
        store,
        now,
        urgency_config,
        undo_token,
        format!("{summary} ({suffix})"),
    )
}

fn set_recurrence(
    store: &mut Store,
    task_id: TaskId,
    rule: Option<(String, RecurrenceMode)>,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let tz = local_tz();
    let today = today_local();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        SeriesRepo::set_rule(
            batch,
            task_id,
            rule.as_ref().map(|(r, m)| (r.as_str(), *m)),
            today,
            &tz,
        )
    })?;
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn run_rollover(
    store: &mut Store,
    today: Date,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let report = store.run_daily_rollover(today, now)?;
    if !report.rolled.is_empty() {
        let _ = store.recompute_urgency(now, today, urgency_config);
    }
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::RolloverApplied {
        snapshot,
        rolled: report.rolled.len(),
    })
}

pub(crate) fn today_local() -> jiff::civil::Date {
    ts_to_local_zoned(Timestamp::now()).date()
}

fn create_from_quick_add(store: &mut Store, sub: QuickAddSubmission) -> Result<DbResponse> {
    let now = Timestamp::now();
    let open_detail = sub.open_detail;
    let (created_task, undo_token) = persist_quick_add(store, &sub, now)?;

    let _ = store.recompute_urgency(now, today_local(), &sub.urgency_config);
    let snapshot = load_snapshot(store)?;
    let summary = format!(
        "Added #{} {}",
        created_task.display_id.get(),
        created_task.title
    );

    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: Some(created_task.id),
        open_detail,
    })
}

/// Persist a parsed Quick-add capture in one audited transaction (resolving or creating the
/// workspace / project / category per the submission's confirm flags, auto-creating tags, and
/// materialising recurring captures as a series + first instance). Shared by the TUI worker and
/// the synchronous `mr add` CLI path (SPEC §6.1, §13.2).
pub fn persist_quick_add(
    store: &mut Store,
    sub: &QuickAddSubmission,
    now: Timestamp,
) -> Result<(Task, UndoToken)> {
    let parsed = &sub.parsed;
    // A workspace this capture creates is built like one created in Settings: from the
    // hand-written config table under its slug, else `company` with AI off.
    let new_workspace = if sub.create_workspace
        && WorkspacesRepo::get_by_slug(store.connection(), &parsed.workspace)?.is_none()
    {
        let slug = parsed.workspace.trim().to_ascii_lowercase();
        let existing = WorkspacesRepo::list(store.connection())?;
        Some(
            crate::home::workspace_config::new_workspace_from_config(
                &sub.config_text,
                &slug,
                capitalize_slug(&slug),
                &existing,
                now,
            )
            .map_err(anyhow::Error::msg)?,
        )
    } else {
        None
    };
    let result = store.batch(AuditActor::User, now, |batch| {
        // 1. Resolve or create workspace
        let ws = if let Some(existing) = WorkspacesRepo::get_by_slug(batch.tx(), &parsed.workspace)?
        {
            existing
        } else if let Some(created) = &new_workspace {
            WorkspacesRepo::create(batch, created)?
        } else {
            WorkspacesRepo::get_by_slug(batch.tx(), "personal")?.ok_or_else(|| {
                muster_store::StoreError::NotFound {
                    entity: "workspace",
                    id: parsed.workspace.clone(),
                }
            })?
        };

        // 2. Resolve or create project
        let project_id = if let Some(proj_name) = &parsed.project {
            let proj_slug = slugify(proj_name);
            let existing =
                ProjectsRepo::get_by_slug(batch.tx(), ws.id, &proj_slug)?.or_else(|| {
                    ProjectsRepo::list_by_workspace(batch.tx(), ws.id, false)
                        .ok()
                        .and_then(|list| {
                            list.into_iter()
                                .find(|p| p.name.eq_ignore_ascii_case(proj_name))
                        })
                });
            if let Some(p) = existing {
                Some(p.id)
            } else if sub.create_project {
                let p = Project {
                    id: ProjectId::new(),
                    workspace_id: ws.id,
                    name: proj_name.clone(),
                    slug: proj_slug,
                    description: String::new(),
                    color: None,
                    icon: None,
                    archived: false,
                    position: DEFAULT_STEP,
                    created_at: now,
                    updated_at: now,
                };
                Some(ProjectsRepo::create(batch, &p)?.id)
            } else {
                None
            }
        } else {
            None
        };

        // 3. Resolve or create category
        let category_id = if let Some(cat_name) = &parsed.category {
            if let Some(c) = CategoriesRepo::get_by_name(batch.tx(), cat_name)? {
                Some(c.id)
            } else if sub.create_category {
                let c = Category {
                    id: CategoryId::new(),
                    name: cat_name.clone(),
                    color: None,
                    icon: None,
                    position: DEFAULT_STEP,
                };
                Some(CategoriesRepo::create(batch, &c)?.id)
            } else {
                None
            }
        } else {
            None
        };

        // 4. Auto-create tags
        let mut tag_ids = Vec::new();
        for pt in &parsed.tags {
            let tag = TagsRepo::get_or_create(batch, &pt.name, None)?;
            tag_ids.push(tag.id);
        }

        // 5. Resolve dependencies by display ID
        let mut depends_on = Vec::new();
        for disp_id in &parsed.depends_on {
            if let Some(dep_task) = TasksRepo::get_by_display_id(batch.tx(), *disp_id)? {
                depends_on.push(dep_task.id);
            }
        }

        // 6./7. Create Task (recurring captures become a series + first instance, §6.7)
        let mut input = NewTask::new(parsed.title.clone(), ws.id);
        input.description = parsed.description.clone().unwrap_or_default();
        input.status = parsed.status;
        input.priority = parsed.priority;
        input.project_id = project_id;
        input.category_id = category_id;
        input.tags = tag_ids;
        input.due_at = parsed.due_at.as_ref().map(|z| z.timestamp());
        input.due_has_time = parsed.due_has_time;
        input.scheduled_for = parsed.scheduled_for;
        if let Some(tb) = &parsed.time_block {
            input.start_at = Some(tb.start.timestamp());
            input.end_at = Some(tb.end.timestamp());
        }
        input.defer_until = parsed.defer_until.as_ref().map(|z| z.timestamp());
        input.estimate_min = parsed.estimate_min;
        input.energy = parsed.energy;
        input.depends_on = depends_on;
        input.waiting_on = parsed.waiting_on.clone();

        if let Some(rec) = &parsed.recurrence {
            SeriesRepo::create_recurring_task(
                batch,
                input,
                &rec.rrule,
                rec.mode,
                today_local(),
                &local_tz(),
            )
        } else {
            TasksRepo::create(batch, input)
        }
    })?;
    Ok(result)
}

fn update_tasks(
    store: &mut Store,
    tasks: Vec<Task>,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        for t in &tasks {
            TasksRepo::update(batch, t)?;
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn transition_status(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    target: TaskStatus,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (next_dates, undo_token) = apply_status_transition(store, &task_ids, target, now)?;
    let summary = match next_dates.as_slice() {
        [] => summary,
        [Some(d)] => format!("{summary} - next {d}"),
        many => format!("{summary} - {} next instance(s)", many.len()),
    };
    mutation_response(store, now, urgency_config, undo_token, summary)
}

/// Transition `task_ids` to `target` in one audited batch with the §5.4 / §6.7 rules shared by the
/// TUI and the `mr done` CLI path: completing a recurring instance materialises exactly one next
/// instance, reopening detaches conflicting series instances, cancelling ends the series.
/// Returns the next-instance dates (one per completed recurring instance) and the undo token.
pub fn apply_status_transition(
    store: &mut Store,
    task_ids: &[TaskId],
    target: TaskStatus,
    now: Timestamp,
) -> Result<(Vec<Option<jiff::civil::Date>>, UndoToken)> {
    let today = today_local();
    let tz = local_tz();
    let result = store.batch(AuditActor::User, now, |batch| {
        let mut next_dates: Vec<Option<jiff::civil::Date>> = Vec::new();
        for id in task_ids {
            if let Some(task) = TasksRepo::get(batch.tx(), *id)? {
                if task.status == target {
                    continue;
                }
                // Reopening a closed instance whose series already has an open successor
                // detaches it so the single-open-instance invariant holds (ADR-0003).
                if task.status.is_terminal() && target.is_open() {
                    SeriesRepo::detach_if_conflicting(batch, *id)?;
                }
                // Completing a recurring instance materialises exactly one next instance.
                if target == TaskStatus::Done && task.series_id.is_some() && task.status.is_open() {
                    let out = SeriesRepo::complete_instance(batch, *id, today, &tz)?;
                    if let Some(next) = out.next {
                        next_dates.push(muster_core::instance_date(&next, &tz));
                    }
                    continue;
                }
                // Re-open terminal tasks before transitioning if needed (e.g. Done -> Next).
                if task.status.is_terminal() && !task.status.can_transition_to(target) {
                    TasksRepo::transition_status(batch, *id, TaskStatus::Todo)?;
                }
                TasksRepo::transition_status(batch, *id, target)?;
                // Cancelling an open recurring instance ends its series (no successor).
                if target == TaskStatus::Cancelled
                    && task.status.is_open()
                    && let Some(sid) = task.series_id
                {
                    SeriesRepo::end_series(batch, sid)?;
                }
            }
        }
        Ok(next_dates)
    })?;
    Ok(result)
}

fn toggle_in_progress(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let mut started_count = 0usize;
    let mut stopped_count = 0usize;
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        let mut timer_started = false;
        for id in &task_ids {
            if let Some(task) = TasksRepo::get(batch.tx(), *id)? {
                let target = if task.status == TaskStatus::InProgress {
                    stopped_count += 1;
                    TaskStatus::Todo
                } else {
                    started_count += 1;
                    TaskStatus::InProgress
                };
                TasksRepo::transition_status(batch, *id, target)?;
                // `space` start/stop also drives the single active task timer (§11 #2): starting
                // auto-stops any other running timer; stopping closes this task's timer.
                crate::time_db::sync_task_timer(batch, *id, target, &mut timer_started, &task_ids)?;
            }
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    let summary = if started_count > 0 && stopped_count == 0 {
        format!("Started {started_count} task(s)")
    } else if stopped_count > 0 && started_count == 0 {
        format!("Paused {stopped_count} task(s)")
    } else {
        format!("Toggled {} task(s)", started_count + stopped_count)
    };
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

/// A new category named `name` (trimmed) placed after every `existing` one; no colour or icon.
/// Shared by the TUI confirm-to-create prompt and `muster category add`.
#[must_use]
pub fn new_category(name: &str, existing: &[Category]) -> Category {
    let last = existing.iter().map(|c| c.position).fold(0.0_f64, f64::max);
    Category {
        id: CategoryId::new(),
        name: name.trim().to_owned(),
        color: None,
        icon: None,
        position: last + DEFAULT_STEP,
    }
}

fn create_category_and_assign(
    store: &mut Store,
    task_ids: &[TaskId],
    name: &str,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let name = name.trim();
    if name.is_empty() {
        anyhow::bail!("category name must not be empty");
    }
    let ((category, created, assigned), undo_token) =
        store.batch(AuditActor::User, now, |batch| {
            let (category, created) = match CategoriesRepo::get_by_name(batch.tx(), name)? {
                Some(existing) => (existing, false),
                None => {
                    let existing = CategoriesRepo::list(batch.tx())?;
                    (
                        CategoriesRepo::create(batch, &new_category(name, &existing))?,
                        true,
                    )
                }
            };
            let mut assigned = 0_usize;
            for id in task_ids {
                if let Some(mut task) = TasksRepo::get(batch.tx(), *id)? {
                    task.category_id = Some(category.id);
                    TasksRepo::update(batch, &task)?;
                    assigned += 1;
                }
            }
            Ok((category, created, assigned))
        })?;
    let verb = if created { "Created" } else { "Set" };
    let summary = format!("{verb} category ^{} - {assigned} task(s)", category.name);
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn create_project_and_assign(
    store: &mut Store,
    task_ids: &[TaskId],
    workspace_id: WorkspaceId,
    name: &str,
    urgency_config: &UrgencyConfig,
    scope: Option<SeriesEditScope>,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let tz = local_tz();
    let name = name.trim();
    let slug = slugify(name);
    if slug.is_empty() {
        anyhow::bail!("project name needs a letter or digit");
    }
    let ((project, created, assigned), undo_token) =
        store.batch(AuditActor::User, now, |batch| {
            let existing = match ProjectsRepo::get_by_slug(batch.tx(), workspace_id, &slug)? {
                Some(p) => Some(p),
                None => ProjectsRepo::list_by_workspace(batch.tx(), workspace_id, true)?
                    .into_iter()
                    .find(|p| p.name.eq_ignore_ascii_case(name)),
            };
            let (project, created) = match existing {
                // Naming an archived project brings it back rather than hiding the task in it.
                Some(mut p) if p.archived => {
                    p.archived = false;
                    p.updated_at = now;
                    (ProjectsRepo::update(batch, &p)?, false)
                }
                Some(p) => (p, false),
                None => {
                    let p = Project {
                        id: ProjectId::new(),
                        workspace_id,
                        name: name.to_owned(),
                        slug: slug.clone(),
                        description: String::new(),
                        color: None,
                        icon: None,
                        archived: false,
                        position: DEFAULT_STEP,
                        created_at: now,
                        updated_at: now,
                    };
                    (ProjectsRepo::create(batch, &p)?, true)
                }
            };
            let mut assigned = 0_usize;
            for id in task_ids {
                if let Some(mut task) = TasksRepo::get(batch.tx(), *id)? {
                    task.workspace_id = workspace_id;
                    task.project_id = Some(project.id);
                    if let Some(scope) = scope {
                        SeriesRepo::edit_instance(batch, &task, scope, &tz)?;
                    } else {
                        TasksRepo::update(batch, &task)?;
                    }
                    assigned += 1;
                }
            }
            Ok((project, created, assigned))
        })?;
    let verb = if created { "Created" } else { "Set" };
    let suffix = match scope {
        Some(SeriesEditScope::ThisInstance) => " (this instance)",
        Some(SeriesEditScope::ThisAndFollowing) => " (this and following)",
        None => "",
    };
    let summary = format!(
        "{verb} project +{} - {assigned} task(s){suffix}",
        project.name
    );
    mutation_response(store, now, urgency_config, undo_token, summary)
}

fn set_task_tags(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    tag_names: Vec<String>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        let mut tag_ids = Vec::new();
        for name in &tag_names {
            let trimmed = name.trim().trim_start_matches('#');
            if !trimmed.is_empty() {
                let tag = TagsRepo::get_or_create(batch, trimmed, None)?;
                tag_ids.push(tag.id);
            }
        }
        for id in &task_ids {
            TasksRepo::set_tags(batch, *id, tag_ids.clone())?;
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary: format!("Updated tags on {} task(s)", task_ids.len()),
        created_task_id: None,
        open_detail: false,
    })
}

fn soft_delete_tasks(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let count = task_ids.len();
    let today = today_local();
    let tz = local_tz();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        for id in &task_ids {
            // Recurring instances record an EXDATE and keep the series going (§6.7).
            SeriesRepo::delete_instance(batch, *id, today, &tz)?;
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    let summary = if count == 1 {
        format!("Task deleted{UNDO_HINT}")
    } else {
        format!("{count} tasks deleted{UNDO_HINT}")
    };
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn restore_tasks(
    store: &mut Store,
    task_ids: Vec<TaskId>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let count = task_ids.len();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        for id in &task_ids {
            SeriesRepo::restore_instance(batch, *id)?;
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    let summary = format!("Restored {count} task(s) from Trash");
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn create_subtask(
    store: &mut Store,
    parent_id: TaskId,
    title: String,
    workspace_id: WorkspaceId,
    project_id: Option<ProjectId>,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    let (created, undo_token) = store.batch(AuditActor::User, now, |batch| {
        let mut input = NewTask::new(title.clone(), workspace_id);
        input.status = TaskStatus::Todo;
        input.parent_id = Some(parent_id);
        input.project_id = project_id;
        TasksRepo::create(batch, input)
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary: format!(
            "Added subtask #{} {}",
            created.display_id.get(),
            created.title
        ),
        created_task_id: Some(created.id),
        open_detail: false,
    })
}

fn run_undo(
    store: &mut Store,
    token: &UndoToken,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    store.undo(token, &AuditActor::User, now)?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    let base = summary.strip_suffix(UNDO_HINT).unwrap_or(&summary);
    Ok(DbResponse::UndoApplied {
        snapshot,
        // The model appends the bound redo key (`keys.toml`) to the toast.
        summary: format!("Undid: {base}"),
    })
}

fn run_redo(
    store: &mut Store,
    token: &UndoToken,
    summary: String,
    urgency_config: &UrgencyConfig,
) -> Result<DbResponse> {
    let now = Timestamp::now();
    store.redo(token, &AuditActor::User, now)?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::RedoApplied {
        snapshot,
        summary: format!("Redid: {summary}"),
    })
}

thread_local! {
    /// Extra event range set by [`DbRequest::SetEventView`]. Worker-scoped: each `DbWorker`
    /// owns one thread, and every snapshot it builds (reloads, mutation results) includes it.
    static EVENT_VIEW: std::cell::Cell<Option<(Timestamp, Timestamp)>> =
        const { std::cell::Cell::new(None) };
}

/// Events of the window around now plus the viewed range set with
/// [`DbRequest::SetEventView`], each event once, ordered by start.
fn load_snapshot_events(store: &Store) -> Result<Vec<muster_core::Event>> {
    let conn = store.connection();
    let span = jiff::SignedDuration::from_hours(24 * EVENT_WINDOW_DAYS);
    let now = Timestamp::now();
    let mut events = TimeBlocksRepo::list_events_between(
        conn,
        now.checked_sub(span).unwrap_or(Timestamp::MIN),
        now.checked_add(span).unwrap_or(Timestamp::MAX),
    )?;
    if let Some((from, to)) = EVENT_VIEW.get() {
        let seen: std::collections::HashSet<_> = events.iter().map(|e| e.id).collect();
        let extra = TimeBlocksRepo::list_events_between(conn, from, to)?;
        events.extend(extra.into_iter().filter(|e| !seen.contains(&e.id)));
        events.sort_by_key(|e| e.start);
    }
    Ok(events)
}

pub(crate) fn load_snapshot(store: &Store) -> Result<StoreSnapshot> {
    let conn = store.connection();
    let workspaces = WorkspacesRepo::list(conn)?;
    let projects = ProjectsRepo::list_all(conn, false)?;
    let categories = CategoriesRepo::list(conn)?;
    let tags = TagsRepo::list(conn)?;
    let tasks = TasksRepo::list(
        conn,
        &TaskFilter {
            include_deleted: true,
            ..TaskFilter::default()
        },
    )?;
    let recurrence_rules = store.list_recurrence_rules()?;
    let recurrence_series = store
        .list_series()?
        .into_iter()
        .map(|(id, stored)| (id, stored.series))
        .collect();
    let running_timer = TimeEntriesRepo::get_running(conn)?;
    let focus_session = muster_store::FocusRepo::active(conn)?;
    let now = Timestamp::now();
    let mut tracked_secs = TimeEntriesRepo::tracked_secs_by_task(conn, now)?;
    if let Some(run) = &running_timer
        && let Some(total) = tracked_secs.get_mut(&run.task_id)
    {
        *total -= muster_store::entry_secs(run, now);
    }
    let since = Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(
            24 * TIME_ENTRY_LOOKBACK_DAYS,
        ))
        .unwrap_or(Timestamp::UNIX_EPOCH);
    let calendar = CalendarData {
        events: load_snapshot_events(store)?,
        time_entries: TimeBlocksRepo::list_time_entries_since(conn, since)?,
        read_only_events: muster_store::CalendarSyncRepo::read_only_event_ids(conn)?,
    };
    let data_version = store.data_version()?;
    let saved_views = SavedViewsRepo::list(conn)?;
    let sync = muster_store::SyncRepo::health(conn)?;
    let pulse_since = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date()
        .checked_sub(jiff::Span::new().days(13))
        .unwrap_or(jiff::civil::Date::MIN);
    let github = muster_store::GithubRepo::cache(conn, pulse_since)?;
    let linear = muster_store::LinearRepo::cache(conn)?;
    let jira = crate::home::jira::load(store)?;
    let fired_reminders = muster_store::NotificationLogRepo::list_recent(conn, 100)?;
    let agent_changes = load_agent_changes(store)?;

    Ok(StoreSnapshot {
        workspaces,
        projects,
        categories,
        tags,
        tasks,
        recurrence_rules,
        recurrence_series,
        running_timer,
        focus_session,
        tracked_secs,
        data_version,
        saved_views,
        calendar,
        sync,
        github,
        linear,
        jira,
        fired_reminders,
        agent_changes,
    })
}

pub(crate) fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn capitalize_slug(slug: &str) -> String {
    let leaf = slug.rsplit('/').next().unwrap_or(slug);
    let mut chars = leaf.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "Workspace".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn off_thread_worker_loads_seeded_personal_workspace() {
        let worker = DbWorker::spawn_in_memory().unwrap();
        worker.send(DbRequest::LoadSnapshot);
        let resp = worker
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should respond");
        match resp {
            DbResponse::SnapshotLoaded(snap) => {
                assert!(!snap.workspaces.is_empty());
                assert!(snap.workspaces.iter().any(|w| w.slug == "personal"));
                assert!(!snap.categories.is_empty());
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[test]
    fn snapshot_lists_agent_batches_oldest_first_and_ignores_user_batches() {
        let mut store = Store::open_in_memory().unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap();
        let now = Timestamp::now();
        let mut create = |actor: AuditActor, title: &str| {
            store
                .batch(actor, now, |batch| {
                    TasksRepo::create(batch, NewTask::new(title, ws.id))
                })
                .unwrap()
                .1
        };
        create(AuditActor::User, "Mine");
        let first = create(AuditActor::Mcp, "Agent one");
        create(AuditActor::User, "Mine too");
        let second = create(AuditActor::Mcp, "Agent two");
        let changes = load_snapshot(&store).unwrap().agent_changes;
        let ids: Vec<&str> = changes.batches.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(ids, [first.batch_id(), second.batch_id()]);
        assert!(changes.batches[0].0 < changes.batches[1].0);
        assert_eq!(changes.high_water, changes.batches[1].0);
    }

    #[test]
    fn undo_toast_hints_ctrl_r_redo() {
        let worker = DbWorker::spawn_in_memory().unwrap();
        let parsed = muster_core::parse_quick_add(
            "Undo hint test",
            &muster_core::QuickAddContext::new(crate::tasks_state::ts_to_local_zoned(
                Timestamp::now(),
            )),
        )
        .unwrap();
        worker.send(DbRequest::CreateFromQuickAdd(Box::new(
            QuickAddSubmission {
                parsed,
                create_workspace: false,
                create_project: false,
                create_category: false,
                open_detail: false,
                urgency_config: UrgencyConfig::default(),
                config_text: String::new(),
            },
        )));
        let undo_token = match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            DbResponse::MutationApplied { undo_token, .. } => undo_token,
            other => panic!("unexpected response: {other:?}"),
        };
        worker.send(DbRequest::Undo {
            token: undo_token,
            summary: format!("Completed 1 task(s){UNDO_HINT}"),
            urgency_config: UrgencyConfig::default(),
        });
        match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            DbResponse::UndoApplied { summary, .. } => {
                assert!(
                    summary.starts_with("Undid: "),
                    "expected Undid prefix: {summary}"
                );
                assert!(
                    !summary.contains("redo"),
                    "the worker leaves the redo key to the model: {summary}"
                );
                assert!(
                    !summary.contains("u undo"),
                    "should not contain u undo: {summary}"
                );
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
}
