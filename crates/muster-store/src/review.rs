//! Read queries behind the Shutdown and Weekly review wizards (SPEC §3.2, §6.7, §11 #4).
//!
//! Everything here is read-only: the wizards mutate through the existing task / time-entry
//! repositories (one audited batch per action, so `u` undoes it). Each query is scoped to a
//! workspace [`Context`] (a parent workspace includes its children) and works in the caller's
//! time zone, so "today", "tomorrow" and the week window match the rest of the UI.
//!
//! Definitions (documented in `docs/reviews.md`):
//! - **Incomplete today:** open, not deferred, not `someday`, with `scheduled_for <= today` or a
//!   due date on or before today, and not flagged as stale (those get their own step).
//! - **Stale rolled:** open tasks with `rollover_count >= 3` ([`ROLLOVER_REVIEW_THRESHOLD`]),
//!   not deferred and not parked in `someday`, most-rolled first.
//! - **Stale someday:** `someday` tasks whose status has been `someday` for
//!   [`STALE_SOMEDAY_DAYS`]+ days ([`status_since`]).
//! - **Waiting age:** whole days since the task entered `waiting` ([`status_since`]). Other
//!   edits and an undo do not reset either age (P-114). When no status audit row survives and
//!   the task is older than the 90-day audit retention, the age is the lower bound `90d+`
//!   ([`AgedTask::at_least`]).
//! - **Project health:** active (non-archived) projects; a project with zero open tasks in
//!   `next` status is flagged ("no next action").
//! - **Streak:** consecutive local days with at least one completion, counted back from today
//!   (or from yesterday when nothing is done yet today).

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::timeblock::local_date;
use muster_core::{
    Context, Event, EventStatus, Project, ROLLOVER_REVIEW_THRESHOLD, Task, TaskId, TaskStatus,
    TimeEntry, TimeEntrySource, Workspace, all_day_dates, day_bounds,
};
use rusqlite::Connection;

use crate::error::StoreError;
use crate::housekeeping::AUDIT_LOG_RETENTION_DAYS;
use crate::repo::audit_log::AuditLogRepo;
use crate::repo::categories::CategoriesRepo;
use crate::repo::events::EventsRepo;
use crate::repo::projects::ProjectsRepo;
use crate::repo::tasks::ENTITY_TASK;
use crate::repo::tasks::{TaskFilter, TasksRepo};
use crate::repo::time_entries::TimeEntriesRepo;
use crate::repo::workspaces::WorkspacesRepo;
use crate::report::{NO_CATEGORY_LABEL, NO_PROJECT_LABEL, TimeBucket};

/// `someday` tasks untouched for this many days are listed as stale in the Weekly review.
pub const STALE_SOMEDAY_DAYS: i64 = 30;

/// One time entry of the reviewed day, with its task's label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewEntry {
    pub entry: TimeEntry,
    pub task_display_id: i64,
    pub task_title: String,
    /// Seconds inside the reviewed day (running entries count up to `now`).
    pub secs: i64,
}

/// Data for the five Shutdown review steps.
#[derive(Debug, Clone, PartialEq)]
pub struct ShutdownReview {
    pub today: Date,
    pub tomorrow: Date,
    /// Step 1: unfinished tasks scheduled or due today (or earlier).
    pub incomplete: Vec<Task>,
    /// Step 2: tasks rolled over 3+ times.
    pub stale: Vec<Task>,
    /// Step 3: today's time entries, oldest first.
    pub entries: Vec<ReviewEntry>,
    /// Today's tasks (incomplete or completed today) without a time entry today.
    pub untracked: Vec<Task>,
    /// Total tracked today.
    pub tracked_secs: i64,
    /// Part of `tracked_secs` logged by focus sessions.
    pub focus_secs: i64,
    /// Step 5: tomorrow's events (cancelled ones dropped), by start.
    pub tomorrow_events: Vec<Event>,
    /// Step 5: open tasks due or scheduled tomorrow.
    pub tomorrow_tasks: Vec<Task>,
}

/// A task with an age in whole days (waiting age or idle time).
#[derive(Debug, Clone, PartialEq)]
pub struct AgedTask {
    pub task: Task,
    pub days: i64,
    /// `days` is a lower bound: no status audit row survives and the task is older than the
    /// audit retention horizon ([`crate::housekeeping::AUDIT_LOG_RETENTION_DAYS`]), so the
    /// rows that dated the status were probably pruned. `days` is then the horizon, shown as
    /// `90d+`, instead of the age since creation, which can overstate it.
    pub at_least: bool,
}

impl AgedTask {
    /// The age as a short label: `12d`, or `90d+` for a lower bound.
    #[must_use]
    pub fn days_label(&self) -> String {
        if self.at_least {
            format!("{}d+", self.days)
        } else {
            format!("{}d", self.days)
        }
    }
}

/// Health of one active project.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectHealth {
    pub project: Project,
    pub workspace: String,
    pub open: usize,
    pub next: usize,
    pub done: usize,
}

impl ProjectHealth {
    /// No open task in `next` status.
    #[must_use]
    pub fn needs_next_action(&self) -> bool {
        self.next == 0
    }
}

/// Weekly completion and time statistics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WeeklyStats {
    /// Tasks completed inside the week window.
    pub completed: usize,
    pub streak_days: usize,
    pub total_secs: i64,
    pub by_workspace: Vec<TimeBucket>,
    /// `workspace / project` labels.
    pub by_project: Vec<TimeBucket>,
    pub by_category: Vec<TimeBucket>,
}

/// Data for the five Weekly review steps.
#[derive(Debug, Clone, PartialEq)]
pub struct WeeklyReview {
    pub from: Timestamp,
    pub to: Timestamp,
    /// Step 1: untriaged Inbox tasks.
    pub inbox_count: usize,
    /// Step 2: `waiting` tasks, oldest first.
    pub waiting: Vec<AgedTask>,
    /// Step 2: `someday` tasks idle for [`STALE_SOMEDAY_DAYS`]+ days, oldest first.
    pub stale_someday: Vec<AgedTask>,
    /// Step 3: active projects ordered by workspace then name.
    pub projects: Vec<ProjectHealth>,
    /// Step 4.
    pub stats: WeeklyStats,
}

/// Tasks and workspaces visible under a context.
struct Scope {
    workspaces: Vec<Workspace>,
    tasks: Vec<Task>,
    context: Context,
}

impl Scope {
    fn load(conn: &Connection, context: Context) -> Result<Self, StoreError> {
        let workspaces = WorkspacesRepo::list(conn)?;
        let tasks = TasksRepo::list(conn, &TaskFilter::default())?
            .into_iter()
            .filter(|t| context.matches(t.workspace_id, &workspaces))
            .collect();
        Ok(Self {
            workspaces,
            tasks,
            context,
        })
    }

    fn visible(&self, ws: muster_core::WorkspaceId) -> bool {
        self.context.matches(ws, &self.workspaces)
    }

    fn workspace_name(&self, ws: muster_core::WorkspaceId) -> String {
        self.workspaces
            .iter()
            .find(|w| w.id == ws)
            .map_or_else(String::new, |w| w.name.clone())
    }
}

fn day_window(date: Date, tz: &TimeZone) -> Result<(Timestamp, Timestamp), StoreError> {
    let iv = day_bounds(date, tz)?;
    Ok((iv.start, iv.end))
}

fn next_day(date: Date) -> Date {
    date.tomorrow().unwrap_or(date)
}

fn is_stale_rolled(task: &Task, now: Timestamp) -> bool {
    task.status.is_open()
        && task.status != TaskStatus::Someday
        && task.rollover_count >= ROLLOVER_REVIEW_THRESHOLD
        && !task.is_deferred_at(now)
}

/// Step 1 rule: open, not deferred, not `someday`, scheduled or due on or before `today`.
fn is_incomplete_today(task: &Task, today: Date, now: Timestamp, tz: &TimeZone) -> bool {
    task.status.is_open()
        && task.status != TaskStatus::Someday
        && !task.is_deferred_at(now)
        && (task.scheduled_for.is_some_and(|d| d <= today)
            || task.due_at.is_some_and(|d| local_date(d, tz) <= today))
}

fn by_urgency(a: &Task, b: &Task) -> std::cmp::Ordering {
    b.urgency
        .total_cmp(&a.urgency)
        .then_with(|| a.display_id.cmp(&b.display_id))
}

/// Unfinished tasks scheduled or due today (or earlier), excluding stale rolled tasks.
pub fn incomplete_today(
    conn: &Connection,
    context: Context,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<Vec<Task>, StoreError> {
    let scope = Scope::load(conn, context)?;
    let today = local_date(now, tz);
    Ok(incomplete_from(&scope, today, now, tz))
}

fn incomplete_from(scope: &Scope, today: Date, now: Timestamp, tz: &TimeZone) -> Vec<Task> {
    let mut out: Vec<Task> = scope
        .tasks
        .iter()
        .filter(|t| is_incomplete_today(t, today, now, tz) && !is_stale_rolled(t, now))
        .cloned()
        .collect();
    out.sort_by(by_urgency);
    out
}

/// Open tasks rolled over 3+ times (not deferred), most-rolled first.
pub fn stale_rolled(
    conn: &Connection,
    context: Context,
    now: Timestamp,
) -> Result<Vec<Task>, StoreError> {
    let scope = Scope::load(conn, context)?;
    Ok(stale_from(&scope, now))
}

fn stale_from(scope: &Scope, now: Timestamp) -> Vec<Task> {
    let mut out: Vec<Task> = scope
        .tasks
        .iter()
        .filter(|t| is_stale_rolled(t, now))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.rollover_count
            .cmp(&a.rollover_count)
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
    out
}

/// Time entries overlapping `[from, to)` on tasks in scope, with seconds clipped to the window.
fn entries_in(
    conn: &Connection,
    scope: &Scope,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
) -> Result<Vec<ReviewEntry>, StoreError> {
    let by_id: HashMap<TaskId, &Task> = scope.tasks.iter().map(|t| (t.id, t)).collect();
    let mut out = Vec::new();
    for entry in TimeEntriesRepo::list_overlapping(conn, from, to)? {
        let Some(task) = by_id.get(&entry.task_id) else {
            continue;
        };
        let end = entry.end.unwrap_or(now).max(entry.start);
        let secs = (end.min(to).as_second() - entry.start.max(from).as_second()).max(0);
        out.push(ReviewEntry {
            task_display_id: task.display_id.get() as i64,
            task_title: task.title.clone(),
            secs,
            entry,
        });
    }
    Ok(out)
}

/// Open tasks due or scheduled on `date`.
fn tasks_on(scope: &Scope, date: Date, tz: &TimeZone) -> Vec<Task> {
    let mut out: Vec<Task> = scope
        .tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && (t.scheduled_for == Some(date)
                    || t.due_at.is_some_and(|d| local_date(d, tz) == date))
        })
        .cloned()
        .collect();
    out.sort_by(by_urgency);
    out
}

/// Visible, non-cancelled events overlapping the local day `date`, by start.
fn events_on(
    conn: &Connection,
    scope: &Scope,
    date: Date,
    tz: &TimeZone,
) -> Result<Vec<Event>, StoreError> {
    let (from, to) = day_window(date, tz)?;
    let mut out: Vec<Event> = EventsRepo::list_range(conn, from, to)?
        .into_iter()
        .filter(|e| e.status != EventStatus::Cancelled && scope.visible(e.workspace_id))
        .filter(|e| {
            if e.all_day {
                let (first, end) = all_day_dates(e.start, e.end, tz);
                first <= date && date < end
            } else {
                e.start < to && e.end > from
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.all_day
            .cmp(&a.all_day)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.title.cmp(&b.title))
    });
    Ok(out)
}

/// Load everything the Shutdown review shows for the local day of `now`.
pub fn shutdown_review(
    conn: &Connection,
    context: Context,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<ShutdownReview, StoreError> {
    let scope = Scope::load(conn, context)?;
    let today = local_date(now, tz);
    let tomorrow = next_day(today);
    let (from, to) = day_window(today, tz)?;
    let incomplete = incomplete_from(&scope, today, now, tz);
    let stale = stale_from(&scope, now);
    let entries = entries_in(conn, &scope, from, to, now)?;
    let tracked_secs = entries.iter().map(|e| e.secs).sum();
    let focus_secs = entries
        .iter()
        .filter(|e| e.entry.source == TimeEntrySource::Focus)
        .map(|e| e.secs)
        .sum();
    let tracked: HashSet<TaskId> = entries.iter().map(|e| e.entry.task_id).collect();
    let mut untracked: Vec<Task> = scope
        .tasks
        .iter()
        .filter(|t| !tracked.contains(&t.id))
        .filter(|t| {
            is_incomplete_today(t, today, now, tz)
                || (t.status == TaskStatus::Done
                    && t.completed_at.is_some_and(|c| local_date(c, tz) == today))
        })
        .cloned()
        .collect();
    untracked.sort_by(by_urgency);
    Ok(ShutdownReview {
        today,
        tomorrow,
        incomplete,
        stale,
        entries,
        untracked,
        tracked_secs,
        focus_secs,
        tomorrow_events: events_on(conn, &scope, tomorrow, tz)?,
        tomorrow_tasks: tasks_on(&scope, tomorrow, tz),
    })
}

/// Number of untriaged Inbox tasks in scope.
pub fn inbox_count(conn: &Connection, context: Context) -> Result<usize, StoreError> {
    let scope = Scope::load(conn, context)?;
    Ok(scope
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Inbox)
        .count())
}

fn age_days(since: Timestamp, now: Timestamp) -> i64 {
    (now.as_second() - since.as_second()).max(0) / 86_400
}

/// When `task` entered its current status, from the task's `status` audit rows.
///
/// The latest row that set the current status counts, except that an undo row (batch
/// [`crate::audit::UNDO_BATCH_PREFIX`]) reverting the change right before it cancels that
/// change: the task kept its status through both, so the search continues before them. With no
/// such row (the status was set on creation, or the rows were pruned) the task's `created_at`
/// is used. Unlike `updated_at`, an unrelated edit or an undo does not reset it (P-114).
pub fn status_since(conn: &Connection, task: &Task) -> Result<Timestamp, StoreError> {
    Ok(status_row_since(conn, task)?.unwrap_or(task.created_at))
}

/// [`status_since`] without the `created_at` fallback: `None` when no status audit row dates
/// the current status.
fn status_row_since(conn: &Connection, task: &Task) -> Result<Option<Timestamp>, StoreError> {
    let current = serde_json::to_string(&task.status)?;
    let rows: Vec<_> = AuditLogRepo::list_by_entity(conn, ENTITY_TASK, &task.id.to_string())?
        .into_iter()
        .filter(|r| r.entry.field == "status")
        .collect();
    let mut i = rows.len();
    while i > 0 {
        let r = &rows[i - 1];
        if r.entry.new_value.as_deref() != Some(current.as_str()) {
            break;
        }
        if i >= 2 && r.batch_id.starts_with(crate::audit::UNDO_BATCH_PREFIX) {
            let p = &rows[i - 2].entry;
            if p.old_value == r.entry.new_value && p.new_value == r.entry.old_value {
                i -= 2;
                continue;
            }
        }
        return Ok(Some(r.entry.timestamp));
    }
    Ok(None)
}

fn aged(
    conn: &Connection,
    scope: &Scope,
    status: TaskStatus,
    now: Timestamp,
    min_days: i64,
) -> Result<Vec<AgedTask>, StoreError> {
    let mut out: Vec<AgedTask> = Vec::new();
    for t in scope.tasks.iter().filter(|t| t.status == status) {
        let (days, at_least) = match status_row_since(conn, t)? {
            Some(since) => (age_days(since, now), false),
            None => {
                let days = age_days(t.created_at, now);
                if days > AUDIT_LOG_RETENTION_DAYS {
                    (AUDIT_LOG_RETENTION_DAYS, true)
                } else {
                    (days, false)
                }
            }
        };
        if days >= min_days {
            out.push(AgedTask {
                task: t.clone(),
                days,
                at_least,
            });
        }
    }
    out.sort_by(|a, b| {
        b.days
            .cmp(&a.days)
            .then_with(|| a.task.display_id.cmp(&b.task.display_id))
    });
    Ok(out)
}

/// `waiting` tasks with their age in days, oldest first.
pub fn waiting_tasks(
    conn: &Connection,
    context: Context,
    now: Timestamp,
) -> Result<Vec<AgedTask>, StoreError> {
    let scope = Scope::load(conn, context)?;
    aged(conn, &scope, TaskStatus::Waiting, now, 0)
}

/// `someday` tasks untouched for [`STALE_SOMEDAY_DAYS`]+ days, oldest first.
pub fn stale_someday(
    conn: &Connection,
    context: Context,
    now: Timestamp,
) -> Result<Vec<AgedTask>, StoreError> {
    let scope = Scope::load(conn, context)?;
    aged(conn, &scope, TaskStatus::Someday, now, STALE_SOMEDAY_DAYS)
}

/// Active projects in scope with open / next / done counts, by workspace then name.
pub fn project_health(
    conn: &Connection,
    context: Context,
) -> Result<Vec<ProjectHealth>, StoreError> {
    let scope = Scope::load(conn, context)?;
    project_health_from(conn, &scope)
}

fn project_health_from(conn: &Connection, scope: &Scope) -> Result<Vec<ProjectHealth>, StoreError> {
    let mut out: Vec<ProjectHealth> = ProjectsRepo::list_all(conn, false)?
        .into_iter()
        .filter(|p| scope.visible(p.workspace_id))
        .map(|p| {
            let tasks = scope.tasks.iter().filter(|t| t.project_id == Some(p.id));
            let (mut open, mut next, mut done) = (0, 0, 0);
            for t in tasks {
                if t.status.is_open() {
                    open += 1;
                }
                if t.status == TaskStatus::Next {
                    next += 1;
                }
                if t.status == TaskStatus::Done {
                    done += 1;
                }
            }
            ProjectHealth {
                workspace: scope.workspace_name(p.workspace_id),
                project: p,
                open,
                next,
                done,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.workspace
            .cmp(&b.workspace)
            .then_with(|| a.project.name.cmp(&b.project.name))
    });
    Ok(out)
}

fn buckets(map: BTreeMap<String, i64>) -> Vec<TimeBucket> {
    let mut v: Vec<TimeBucket> = map
        .into_iter()
        .filter(|(_, secs)| *secs > 0)
        .map(|(label, secs)| TimeBucket { label, secs })
        .collect();
    v.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.label.cmp(&b.label)));
    v
}

/// Consecutive local days with at least one completion, counted back from `today` (or from
/// yesterday when nothing is done yet today).
#[must_use]
pub fn completion_streak(done_dates: &HashSet<Date>, today: Date) -> usize {
    let mut day = if done_dates.contains(&today) {
        today
    } else {
        today.yesterday().unwrap_or(today)
    };
    let mut streak = 0;
    while done_dates.contains(&day) && streak < 3650 {
        streak += 1;
        match day.yesterday() {
            Ok(d) => day = d,
            Err(_) => break,
        }
    }
    streak
}

/// Completions, streak and time by workspace / project / category for `[from, to)`.
pub fn weekly_stats(
    conn: &Connection,
    context: Context,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<WeeklyStats, StoreError> {
    let scope = Scope::load(conn, context)?;
    weekly_stats_from(conn, &scope, from, to, now, tz)
}

fn weekly_stats_from(
    conn: &Connection,
    scope: &Scope,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<WeeklyStats, StoreError> {
    let done: Vec<Timestamp> = scope
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .filter_map(|t| t.completed_at)
        .collect();
    let completed = done.iter().filter(|c| **c >= from && **c < to).count();
    let dates: HashSet<Date> = done.iter().map(|c| local_date(*c, tz)).collect();
    let streak_days = completion_streak(&dates, local_date(now, tz));

    let projects: HashMap<_, String> = ProjectsRepo::list_all(conn, true)?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    let categories: HashMap<_, String> = CategoriesRepo::list(conn)?
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect();
    let by_id: HashMap<TaskId, &Task> = scope.tasks.iter().map(|t| (t.id, t)).collect();
    let (mut by_ws, mut by_proj, mut by_cat) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut total_secs = 0;
    let window_end = to.min(now.max(from));
    for entry in TimeEntriesRepo::list_overlapping(conn, from, to)? {
        let Some(task) = by_id.get(&entry.task_id) else {
            continue;
        };
        let end = entry.end.unwrap_or(now).max(entry.start).min(window_end);
        let secs = (end.as_second() - entry.start.max(from).as_second()).max(0);
        total_secs += secs;
        let ws = scope.workspace_name(task.workspace_id);
        let proj = task
            .project_id
            .and_then(|p| projects.get(&p).cloned())
            .unwrap_or_else(|| NO_PROJECT_LABEL.to_owned());
        let cat = task
            .category_id
            .and_then(|c| categories.get(&c).cloned())
            .unwrap_or_else(|| NO_CATEGORY_LABEL.to_owned());
        *by_proj.entry(format!("{ws} / {proj}")).or_insert(0) += secs;
        *by_ws.entry(ws).or_insert(0) += secs;
        *by_cat.entry(cat).or_insert(0) += secs;
    }
    Ok(WeeklyStats {
        completed,
        streak_days,
        total_secs,
        by_workspace: buckets(by_ws),
        by_project: buckets(by_proj),
        by_category: buckets(by_cat),
    })
}

/// Load everything the Weekly review shows for the week window `[from, to)` (the caller
/// passes the window ticket 23 uses for the weekly summary).
pub fn weekly_review(
    conn: &Connection,
    context: Context,
    from: Timestamp,
    to: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<WeeklyReview, StoreError> {
    let scope = Scope::load(conn, context)?;
    Ok(WeeklyReview {
        from,
        to,
        inbox_count: scope
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Inbox)
            .count(),
        waiting: aged(conn, &scope, TaskStatus::Waiting, now, 0)?,
        stale_someday: aged(conn, &scope, TaskStatus::Someday, now, STALE_SOMEDAY_DAYS)?,
        projects: project_health_from(conn, &scope)?,
        stats: weekly_stats_from(conn, &scope, from, to, now, tz)?,
    })
}
