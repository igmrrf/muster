//! DB-worker side of Focus mode, time tracking, reports and reminders.
//!
//! Runs on the dedicated SQLite worker thread; never on the UI thread (SPEC §13.2).

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::config::NotificationsConfig;
use muster_core::{AuditActor, TaskId, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource};
use muster_daemon::Notification;
use muster_store::{
    BatchTx, FocusKind, FocusRepo, FocusSession, Store, StoreError, TasksRepo, TimeEntriesRepo,
    TimeReport, time_entries_csv, time_report,
};

use crate::db::{DbResponse, StoreSnapshot, load_snapshot};
use crate::key_labels::UNDO_HINT;

/// What a focus request did (used to phrase toasts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusAction {
    Started(FocusKind),
    Paused,
    Resumed,
    Extended(i64),
    Finished { completed: bool },
}

/// Focus / time-tracking requests handled by the DB worker.
#[derive(Debug, Clone)]
pub enum TimeRequest {
    /// Start a focus or break session (auto-stops any other timer / session).
    StartFocus {
        task_id: TaskId,
        kind: FocusKind,
        planned_secs: i64,
        cycle_index: u32,
    },
    PauseFocus,
    ResumeFocus,
    ExtendFocus {
        secs: i64,
    },
    /// End the active session (`completed` = finished vs. stopped early).
    FinishFocus {
        completed: bool,
    },
    /// Load all time entries for a task (Detail time-entry list).
    LoadTaskEntries(TaskId),
    /// Manual time entry CRUD (undoable via AuditLog).
    CreateEntry(TimeEntry),
    UpdateEntry(TimeEntry),
    DeleteEntry(TimeEntryId),
    /// Aggregate a report for `[from, to)`.
    LoadReport {
        from: Timestamp,
        to: Timestamp,
    },
    /// Write a CSV export of `[from, to)` to `path`.
    ExportCsv {
        from: Timestamp,
        to: Timestamp,
        path: PathBuf,
    },
    /// Compute and claim due reminder notifications.
    CollectNotifications(Box<NotificationsConfig>),
}

/// Responses for [`TimeRequest`]s.
#[derive(Debug, Clone)]
pub enum TimeResponse {
    FocusUpdated {
        snapshot: Box<StoreSnapshot>,
        /// The session affected by the request (for `Finished`, the ended session).
        session: Option<FocusSession>,
        action: FocusAction,
    },
    TaskEntriesLoaded {
        task_id: TaskId,
        entries: Vec<TimeEntry>,
    },
    ReportLoaded(Box<TimeReport>),
    CsvExported {
        path: PathBuf,
        rows: usize,
    },
    NotificationsDue(Vec<Notification>),
}

/// Before a new timer auto-stops a running `space` timer on another task, move that task from
/// `in_progress` back to `todo`, so its next `space` restarts the timer in one press. Tasks
/// listed in `skip` are being toggled by the same batch and are left alone.
pub(crate) fn release_auto_stopped_task(
    batch: &mut BatchTx<'_>,
    next_task: TaskId,
    skip: &[TaskId],
) -> Result<(), StoreError> {
    let Some(running) = TimeEntriesRepo::get_running(batch.tx())? else {
        return Ok(());
    };
    if running.source != TimeEntrySource::Timer
        || running.task_id == next_task
        || skip.contains(&running.task_id)
    {
        return Ok(());
    }
    if TasksRepo::get(batch.tx(), running.task_id)?
        .is_some_and(|t| t.status == TaskStatus::InProgress)
    {
        TasksRepo::transition_status(batch, running.task_id, TaskStatus::Todo)?;
    }
    Ok(())
}

/// Keep the single task timer in sync with a `space` start/stop status toggle. `batch_ids` are
/// all tasks toggled by the same keypress.
pub(crate) fn sync_task_timer(
    batch: &mut BatchTx<'_>,
    task_id: TaskId,
    target: TaskStatus,
    timer_started: &mut bool,
    batch_ids: &[TaskId],
) -> Result<(), StoreError> {
    if target == TaskStatus::InProgress {
        if !*timer_started {
            release_auto_stopped_task(batch, task_id, batch_ids)?;
            TimeEntriesRepo::start(batch, task_id, TimeEntrySource::Timer, None)?;
            *timer_started = true;
        }
    } else if let Some(running) = TimeEntriesRepo::get_running(batch.tx())?
        && running.task_id == task_id
    {
        TimeEntriesRepo::stop_running(batch)?;
    }
    Ok(())
}

fn focus_op<F>(store: &mut Store, action: FocusAction, f: F) -> Result<DbResponse>
where
    F: FnOnce(&mut BatchTx<'_>) -> Result<Option<FocusSession>, StoreError>,
{
    let (session, _) = store.batch(AuditActor::User, Timestamp::now(), f)?;
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::Time(TimeResponse::FocusUpdated {
        snapshot: Box::new(snapshot),
        session,
        action,
    }))
}

fn entry_mutation<F>(store: &mut Store, summary: String, f: F) -> Result<DbResponse>
where
    F: FnOnce(&mut BatchTx<'_>) -> Result<(), StoreError>,
{
    let ((), undo_token) = store.batch(AuditActor::User, Timestamp::now(), f)?;
    let snapshot = load_snapshot(store)?;
    Ok(DbResponse::MutationApplied {
        snapshot,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

/// Handle one [`TimeRequest`] on the worker thread.
pub(crate) fn handle_time_request(store: &mut Store, req: TimeRequest) -> Result<DbResponse> {
    match req {
        TimeRequest::StartFocus {
            task_id,
            kind,
            planned_secs,
            cycle_index,
        } => focus_op(store, FocusAction::Started(kind), |b| {
            release_auto_stopped_task(b, task_id, &[])?;
            FocusRepo::start(b, task_id, kind, planned_secs, cycle_index).map(Some)
        }),
        TimeRequest::PauseFocus => focus_op(store, FocusAction::Paused, FocusRepo::pause),
        TimeRequest::ResumeFocus => focus_op(store, FocusAction::Resumed, FocusRepo::resume),
        TimeRequest::ExtendFocus { secs } => focus_op(store, FocusAction::Extended(secs), |b| {
            FocusRepo::extend(b, secs)
        }),
        TimeRequest::FinishFocus { completed } => {
            focus_op(store, FocusAction::Finished { completed }, |b| {
                FocusRepo::finish(b, completed)
            })
        }
        TimeRequest::LoadTaskEntries(task_id) => {
            let entries = TimeEntriesRepo::list_by_task(store.connection(), task_id)?;
            Ok(DbResponse::Time(TimeResponse::TaskEntriesLoaded {
                task_id,
                entries,
            }))
        }
        TimeRequest::CreateEntry(entry) => {
            let summary = format!("Logged time entry{UNDO_HINT}");
            entry_mutation(store, summary, |b| {
                TimeEntriesRepo::create(b, &entry).map(|_| ())
            })
        }
        TimeRequest::UpdateEntry(mut entry) => {
            let summary = format!("Updated time entry{UNDO_HINT}");
            entry_mutation(store, summary, |b| {
                // An edit changes times and note only: a focus (or timer) entry keeps its
                // source, whichever screen the edit came from.
                if let Some(existing) = TimeEntriesRepo::get(b.tx(), entry.id)? {
                    entry.source = existing.source;
                }
                TimeEntriesRepo::update(b, &entry).map(|_| ())
            })
        }
        TimeRequest::DeleteEntry(id) => {
            let summary = format!("Deleted time entry{UNDO_HINT}");
            entry_mutation(store, summary, |b| TimeEntriesRepo::delete(b, id))
        }
        TimeRequest::LoadReport { from, to } => {
            let report = time_report(store.connection(), from, to, Timestamp::now())?;
            Ok(DbResponse::Time(TimeResponse::ReportLoaded(Box::new(
                report,
            ))))
        }
        TimeRequest::ExportCsv { from, to, path } => {
            let csv = time_entries_csv(store.connection(), from, to, Timestamp::now())?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create export directory `{}`", parent.display())
                })?;
            }
            std::fs::write(&path, csv.as_bytes())
                .with_context(|| format!("failed to write `{}`", path.display()))?;
            let rows = csv.matches("\r\n").count().saturating_sub(1);
            Ok(DbResponse::Time(TimeResponse::CsvExported { path, rows }))
        }
        TimeRequest::CollectNotifications(cfg) => {
            let now = Timestamp::now();
            let due = muster_daemon::due_notifications(store, now, &cfg, &TimeZone::system())?;
            if !due.is_empty() {
                let detail = format!("{} notification(s)", due.len());
                let holder = format!("tui pid {}", std::process::id());
                let _ = muster_store::SchedulerRunsRepo::record(
                    store.connection(),
                    "reminders",
                    &holder,
                    std::process::id(),
                    now,
                    muster_store::RunOutcome::Ok,
                    Some(&detail),
                );
            }
            Ok(DbResponse::Time(TimeResponse::NotificationsDue(due)))
        }
    }
}
