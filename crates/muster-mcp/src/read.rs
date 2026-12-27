//! Read tools. None of them writes: not even the cached urgency scores are refreshed here.
//!
//! Every query is scoped or filtered by [`crate::visibility::Visibility`] before anything is
//! rendered, so a hidden workspace contributes no task, event, count or name.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use muster_core::query::EvalContext;
use muster_core::{
    Event, PlanInput, PlanSpan, PlanWorkspace, SortKey, Task, TaskId, TaskStatus, UnplacedReason,
    Workspace, WorkspaceId, parse_query, plan, workspace_kind_name,
};
use muster_store::report::report_entries;
use muster_store::{
    EventsRepo, FocusRepo, ProjectsRepo, TasksRepo, TimeBlocksRepo, TimeEntriesRepo, entry_secs,
    fts5_all_terms,
};
use serde_json::{Value, json};

use crate::render::{self, Lookups};
use crate::tools::{Args, Clock, Ctx, TASK_NOT_FOUND, ToolError, ToolResult};

/// Upper bound of `list_tasks.limit`.
pub(crate) const MAX_LIST_LIMIT: u64 = 200;
/// Upper bound of `search.limit` (per kind).
pub(crate) const MAX_SEARCH_LIMIT: u64 = 50;
/// Upper bound of `get_calendar.days`.
pub(crate) const MAX_CALENDAR_DAYS: u64 = 31;

/// `YYYY-MM-DD`, `today` or `tomorrow`.
fn parse_day(raw: &str, today: Date) -> Result<Date, ToolError> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "today" => Ok(today),
        "tomorrow" => Ok(today.tomorrow().unwrap_or(today)),
        _ => trimmed.parse::<Date>().map_err(|_| {
            ToolError::failed(format!(
                "invalid date `{raw}`: expected YYYY-MM-DD, today or tomorrow"
            ))
        }),
    }
}

/// Events of exposed workspaces overlapping `[from, to)`, on calendars the user shows.
///
/// The store applies the scope, not a filter afterwards: it shows an event of a shared calendar
/// once, and must not pick the copy of a hidden workspace for that.
fn visible_events(ctx: &Ctx<'_>, from: Timestamp, to: Timestamp) -> Result<Vec<Event>, ToolError> {
    Ok(EventsRepo::list_range_within(
        ctx.conn(),
        &ctx.vis.ids(),
        from,
        to,
    )?)
}

/// The order `query_tasks` gives in SQL; unset dates last.
fn sort_order(sort: SortKey, a: &Task, b: &Task) -> Ordering {
    let urgency = || b.urgency.total_cmp(&a.urgency);
    let first = match sort {
        SortKey::Position => Ordering::Equal,
        SortKey::Urgency => urgency(),
        SortKey::Due => (a.due_at.is_none(), a.due_at).cmp(&(b.due_at.is_none(), b.due_at)),
        SortKey::Completed => b.completed_at.cmp(&a.completed_at),
        SortKey::Priority => b
            .priority
            .level()
            .cmp(&a.priority.level())
            .then_with(urgency),
    };
    first
        .then_with(|| a.position.total_cmp(&b.position))
        .then_with(|| a.created_at.cmp(&b.created_at))
}

pub(crate) fn list_tasks(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let raw = args.opt_str("query")?.unwrap_or("").trim();
    let limit = args.opt_int("limit", 1, MAX_LIST_LIMIT)?.unwrap_or(50);
    let sort = match args.opt_str("sort")?.unwrap_or("urgency") {
        "urgency" => SortKey::Urgency,
        "due" => SortKey::Due,
        "priority" => SortKey::Priority,
        "position" => SortKey::Position,
        "completed" => SortKey::Completed,
        other => {
            return Err(ToolError::InvalidParams(format!(
                "argument `sort` must be one of urgency, due, priority, position, completed (got `{other}`)"
            )));
        }
    };
    let mut query =
        parse_query(raw).map_err(|e| ToolError::failed(format!("invalid query: {e}")))?;
    if !query.constrains_status()
        && let Ok(open) = parse_query("status:open")
    {
        query = query.and(open);
    }
    // Evaluated in memory over the visible tasks, workspaces and projects, not in SQL over the
    // whole database: a term such as `is:blocked` or `@parent` then has nothing hidden to match.
    let tasks = ctx.visible_tasks()?;
    let lk = Lookups::load(ctx)?;
    let workspaces: Vec<Workspace> = ctx.vis.workspaces().cloned().collect();
    let eval = EvalContext::new(
        ctx.clock.now,
        ctx.clock.today,
        ctx.clock.tz.clone(),
        &workspaces,
        &lk.projects.values().cloned().collect::<Vec<_>>(),
        &lk.categories.values().cloned().collect::<Vec<_>>(),
        &lk.tags.values().cloned().collect::<Vec<_>>(),
        &tasks,
    );
    // Snoozed tasks stay out, as in `muster ls` and the smart lists.
    let mut found: Vec<Task> = tasks
        .iter()
        .filter(|t| !t.is_deferred_at(ctx.clock.now) && query.matches(t, &eval))
        .cloned()
        .collect();
    found.sort_by(|a, b| sort_order(sort, a, b));
    let total = found.len();
    found.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    Ok(json!({
        "tasks": render::tasks(&found, &lk, &ctx.vis, &ctx.clock),
        "count": found.len(),
        "total": total,
        "truncated": total > found.len(),
    }))
}

pub(crate) fn get_task(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let id = ctx.find_task(&args.task_ref("id")?)?.id;
    let lk = Lookups::load(ctx)?;
    let others = ctx.visible_tasks()?;
    let by_id: HashMap<TaskId, &Task> = others.iter().map(|t| (t.id, t)).collect();
    let task = *by_id
        .get(&id)
        .ok_or_else(|| ToolError::failed(TASK_NOT_FOUND))?;
    let open = muster_core::open_task_ids(&others);
    let entries = TimeEntriesRepo::list_by_task(ctx.conn(), task.id)?;
    let tracked: i64 = entries.iter().map(|e| entry_secs(e, ctx.clock.now)).sum();
    let mut out = render::task(task, &lk, &ctx.vis, &ctx.clock);
    out["depends_on"] = json!(
        task.depends_on
            .iter()
            .filter_map(|id| by_id.get(id).map(|t| t.display_id.get()))
            .collect::<Vec<_>>()
    );
    out["blocked"] = json!(muster_core::is_blocked(task, &open));
    out["parent"] = json!(
        task.parent_id
            .and_then(|id| by_id.get(&id).map(|t| t.display_id.get()))
    );
    out["subtasks"] = json!(
        others
            .iter()
            .filter(|t| t.parent_id == Some(task.id))
            .map(|t| json!({ "id": t.display_id.get(), "title": t.title, "status": t.status.as_str() }))
            .collect::<Vec<_>>()
    );
    out["tracked_secs"] = json!(tracked);
    out["timer_running"] = json!(entries.iter().any(|e| e.end.is_none()));
    Ok(json!({ "task": out }))
}

/// Highest-urgency actionable task among `tasks` (all of them visible).
fn pick_next<'a>(tasks: &'a [Task], clock: &Clock) -> Option<&'a Task> {
    let open = muster_core::open_task_ids(tasks);
    tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && !matches!(t.status, TaskStatus::Waiting | TaskStatus::Someday)
                && !t.is_deferred_at(clock.now)
                && !muster_core::is_blocked(t, &open)
        })
        .max_by(|a, b| {
            a.urgency
                .partial_cmp(&b.urgency)
                .unwrap_or(Ordering::Equal)
                .then_with(|| b.display_id.get().cmp(&a.display_id.get()))
        })
}

/// The running timer, when it belongs to a visible task.
pub(crate) fn timer(ctx: &Ctx<'_>) -> Result<Value, ToolError> {
    let Some(entry) = TimeEntriesRepo::get_running(ctx.conn())? else {
        return Ok(Value::Null);
    };
    let Some(task) = TasksRepo::get(ctx.conn(), entry.task_id)?
        .filter(|t| !t.is_deleted() && ctx.vis.allows(t.workspace_id))
    else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "task": task.display_id.get(),
        "title": task.title,
        "workspace": ctx.vis.slug_of(task.workspace_id),
        "started_at": entry.start.to_string(),
        "elapsed_secs": entry_secs(&entry, ctx.clock.now),
    }))
}

/// The agenda for today (`get_today` and `muster://today`).
pub(crate) fn today(ctx: &Ctx<'_>) -> ToolResult {
    let clock = &ctx.clock;
    let tasks = ctx.visible_tasks()?;
    let mut overdue = Vec::new();
    let mut due_today = Vec::new();
    let mut scheduled = Vec::new();
    for t in tasks.iter().filter(|t| t.status.is_open()) {
        if t.is_overdue_at(clock.now, clock.today, &clock.tz) {
            overdue.push(t);
        } else if t.due_at.is_some_and(|d| clock.date_of(d) == clock.today) {
            due_today.push(t);
        } else if t.scheduled_for == Some(clock.today)
            || t.start_at.is_some_and(|s| clock.date_of(s) == clock.today)
        {
            scheduled.push(t);
        }
    }
    let day_start = clock.start_of(clock.today);
    let day_end = clock.start_of(clock.today.tomorrow().unwrap_or(clock.today));
    let events: Vec<Event> = visible_events(ctx, day_start, day_end)?
        .into_iter()
        .filter(|e| {
            if e.all_day {
                muster_core::all_day_covers(e.start, e.end, &clock.tz, clock.today)
            } else {
                e.end > day_start && e.start < day_end
            }
        })
        .collect();
    let done_today: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.completed_at
                .is_some_and(|c| clock.date_of(c) == clock.today)
        })
        .collect();
    let lk = Lookups::load(ctx)?;
    let list = |items: &[&Task]| render::tasks(items.iter().copied(), &lk, &ctx.vis, clock);
    Ok(json!({
        "date": clock.today.to_string(),
        "overdue": list(&overdue),
        "due_today": list(&due_today),
        "scheduled": list(&scheduled),
        "events": events.iter().map(|e| render::event(e, &ctx.vis)).collect::<Vec<_>>(),
        "done_today": list(&done_today),
        "next": pick_next(&tasks, clock).map(|t| render::task(t, &lk, &ctx.vis, clock)),
        "timer": timer(ctx)?,
    }))
}

pub(crate) fn get_today(ctx: &mut Ctx<'_>, _args: &Args<'_>) -> ToolResult {
    today(ctx)
}

pub(crate) fn get_calendar(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let clock = &ctx.clock;
    let from = match args.opt_str("from")? {
        Some(raw) => parse_day(raw, clock.today)?,
        None => clock.today,
    };
    let days = args.opt_int("days", 1, MAX_CALENDAR_DAYS)?.unwrap_or(1);
    let to = from
        .checked_add(i64::try_from(days).unwrap_or(1).days())
        .map_err(|_| ToolError::failed("date out of range"))?;
    let (from_ts, to_ts) = (clock.start_of(from), clock.start_of(to));
    let mut by_day: BTreeMap<Date, Vec<Value>> = BTreeMap::new();
    let mut d = from;
    while d < to {
        by_day.insert(d, Vec::new());
        d = d.tomorrow().unwrap_or(to);
    }
    for e in visible_events(ctx, from_ts, to_ts)? {
        let item = |e: &Event| {
            let mut v = render::event(e, &ctx.vis);
            v["kind"] = json!("event");
            v
        };
        if e.all_day {
            let (first, end) = muster_core::all_day_dates(e.start, e.end, &clock.tz);
            let mut day = first.max(from);
            while day < end && day < to {
                if let Some(v) = by_day.get_mut(&day) {
                    v.push(item(&e));
                }
                day = day.tomorrow().unwrap_or(to);
            }
        } else if e.end > from_ts
            && e.start < to_ts
            && let Some(v) = by_day.get_mut(&clock.date_of(e.start.max(from_ts)))
        {
            v.push(item(&e));
        }
    }
    for t in ctx.visible_tasks()? {
        if !t.status.is_open() {
            continue;
        }
        let workspace = ctx.vis.slug_of(t.workspace_id);
        if let Some(start) = t.start_at {
            if let Some(v) = by_day.get_mut(&clock.date_of(start)) {
                v.push(json!({
                    "kind": "time_block",
                    "task": t.display_id.get(),
                    "title": t.title,
                    "workspace": workspace,
                    "start": start.to_string(),
                    "end": t.end_at.map(|e| e.to_string()),
                    "all_day": false,
                }));
            }
        } else if let Some(day) = t.scheduled_for
            && let Some(v) = by_day.get_mut(&day)
        {
            v.push(json!({
                "kind": "scheduled",
                "task": t.display_id.get(),
                "title": t.title,
                "workspace": workspace,
                "all_day": true,
            }));
        }
    }
    Ok(json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "days": by_day
            .into_iter()
            .map(|(day, items)| json!({ "date": day.to_string(), "items": items }))
            .collect::<Vec<_>>(),
    }))
}

pub(crate) fn search(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let text = args.str("query")?;
    let limit =
        usize::try_from(args.opt_int("limit", 1, MAX_SEARCH_LIMIT)?.unwrap_or(10)).unwrap_or(10);
    let kinds: HashSet<&str> = match args.opt_str_list("kinds")? {
        Some(list) => {
            if let Some(bad) = list
                .iter()
                .find(|k| !matches!(**k, "task" | "event" | "feed"))
            {
                return Err(ToolError::InvalidParams(format!(
                    "argument `kinds` may contain task, event and feed (got `{bad}`)"
                )));
            }
            list.into_iter().collect()
        }
        None => ["task", "event", "feed"].into_iter().collect(),
    };
    let mut hits = Vec::new();
    // Rebuilt from letters and digits only and bound as a parameter: FTS operators in the
    // caller's text are plain words.
    let Some(fts) = fts5_all_terms(text) else {
        return Ok(json!({ "hits": hits }));
    };
    if kinds.contains("task") {
        for t in TasksRepo::search_fts_within(ctx.conn(), &ctx.vis.ids(), &fts)?
            .into_iter()
            .take(limit)
        {
            hits.push(json!({
                "kind": "task",
                "id": t.display_id.get(),
                "title": t.title,
                "status": t.status.as_str(),
                "workspace": ctx.vis.slug_of(t.workspace_id),
            }));
        }
    }
    if kinds.contains("event") {
        for e in EventsRepo::search_fts_within(ctx.conn(), &ctx.vis.ids(), &fts)?
            .into_iter()
            .filter(|e| e.visible)
            .take(limit)
        {
            let mut hit = render::event(&e, &ctx.vis);
            hit["kind"] = json!("event");
            hits.push(hit);
        }
    }
    if kinds.contains("feed") {
        // Feed items belong to no workspace.
        let mut stmt = ctx
            .conn()
            .prepare(
                "SELECT f.title, f.canonical_url, f.published_at
             FROM feed_items_fts JOIN feed_items f ON f.rowid = feed_items_fts.rowid
             WHERE feed_items_fts MATCH ?1 AND f.is_muted = 0
             ORDER BY bm25(feed_items_fts) ASC, f.published_at DESC LIMIT ?2;",
            )
            .map_err(muster_store::StoreError::from)?;
        let rows = stmt
            .query_map(
                rusqlite::params![fts, i64::try_from(limit).unwrap_or(10)],
                |row| {
                    Ok(json!({
                        "kind": "feed",
                        "title": row.get::<_, String>(0)?,
                        "url": row.get::<_, String>(1)?,
                        "published_at": row.get::<_, Option<String>>(2)?,
                    }))
                },
            )
            .map_err(muster_store::StoreError::from)?;
        for row in rows {
            hits.push(row.map_err(muster_store::StoreError::from)?);
        }
    }
    Ok(json!({ "hits": hits }))
}

pub(crate) fn get_summary(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let clock = &ctx.clock;
    let period = args.opt_str("period")?.unwrap_or("daily");
    let tomorrow = clock.today.tomorrow().unwrap_or(clock.today);
    let (from, to) = match period {
        "daily" => (clock.today, tomorrow),
        "standup" => (clock.today.yesterday().unwrap_or(clock.today), tomorrow),
        "weekly" => {
            let offset = i64::from(clock.today.weekday().to_monday_zero_offset());
            let monday = clock
                .today
                .checked_sub(offset.days())
                .unwrap_or(clock.today);
            (monday, monday.checked_add(7.days()).unwrap_or(tomorrow))
        }
        other => {
            return Err(ToolError::InvalidParams(format!(
                "argument `period` must be daily, weekly or standup (got `{other}`)"
            )));
        }
    };
    let (from_ts, to_ts) = (clock.start_of(from), clock.start_of(to));
    let tasks = ctx.visible_tasks()?;
    let open = muster_core::open_task_ids(&tasks);
    let in_window = |ts: Timestamp| ts >= from_ts && ts < to_ts;
    let completed: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done && t.completed_at.is_some_and(in_window))
        .collect();
    let in_progress: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::InProgress)
        .collect();
    let overdue: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.is_overdue_at(clock.now, clock.today, &clock.tz))
        .collect();
    let due: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && !t.is_overdue_at(clock.now, clock.today, &clock.tz)
                && t.due_at.is_some_and(in_window)
        })
        .collect();
    let waiting: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && (t.status == TaskStatus::Waiting || muster_core::is_blocked(t, &open))
        })
        .collect();
    let events: Vec<Event> = visible_events(ctx, from_ts, to_ts)?
        .into_iter()
        .filter(|e| e.end > from_ts && e.start < to_ts)
        .collect();
    // Tracked time, per exposed workspace only.
    let workspace_of: HashMap<TaskId, WorkspaceId> =
        tasks.iter().map(|t| (t.id, t.workspace_id)).collect();
    let mut tracked: BTreeMap<String, i64> = BTreeMap::new();
    for entry in report_entries(ctx.conn(), from_ts, to_ts, clock.now)? {
        if let Some(slug) = workspace_of
            .get(&entry.task_id)
            .and_then(|ws| ctx.vis.slug_of(*ws))
        {
            *tracked.entry(slug.to_owned()).or_insert(0) += entry.secs_in_window;
        }
    }
    let tracked_secs: i64 = tracked.values().sum();
    let lk = Lookups::load(ctx)?;
    let list = |items: &[&Task]| render::tasks(items.iter().copied(), &lk, &ctx.vis, clock);
    let headline = format!(
        "{} done, {} in progress, {} due, {} overdue, {} waiting or blocked, {} event(s), {} min tracked",
        completed.len(),
        in_progress.len(),
        due.len(),
        overdue.len(),
        waiting.len(),
        events.len(),
        tracked_secs / 60,
    );
    Ok(json!({
        "period": period,
        "from": from.to_string(),
        "to": to.to_string(),
        "headline": headline,
        "completed": list(&completed),
        "in_progress": list(&in_progress),
        "due": list(&due),
        "overdue": list(&overdue),
        "waiting": list(&waiting),
        "events": events.iter().map(|e| render::event(e, &ctx.vis)).collect::<Vec<_>>(),
        "tracked": tracked
            .iter()
            .map(|(workspace, secs)| json!({ "workspace": workspace, "secs": secs }))
            .collect::<Vec<_>>(),
        "tracked_secs": tracked_secs,
    }))
}

/// The exposed workspaces (`list_workspaces` and `muster://workspaces`).
pub(crate) fn workspaces(ctx: &Ctx<'_>) -> ToolResult {
    let tasks = ctx.visible_tasks()?;
    let mut out = Vec::new();
    for w in ctx.vis.workspaces() {
        let projects: Vec<String> = ProjectsRepo::list_by_workspace(ctx.conn(), w.id, false)?
            .into_iter()
            .map(|p| p.name)
            .collect();
        let open = tasks
            .iter()
            .filter(|t| t.workspace_id == w.id && t.status.is_open())
            .count();
        out.push(json!({
            "slug": w.slug,
            "name": w.name,
            "kind": workspace_kind_name(w.kind),
            "parent": ctx.vis.parent_slug(w),
            "projects": projects,
            "open_tasks": open,
        }));
    }
    Ok(json!({ "workspaces": out }))
}

pub(crate) fn list_workspaces(ctx: &mut Ctx<'_>, _args: &Args<'_>) -> ToolResult {
    workspaces(ctx)
}

/// The running timer and focus session (`muster://focus/current`).
pub(crate) fn focus(ctx: &Ctx<'_>) -> ToolResult {
    let timer = timer(ctx)?;
    // A session is only reported together with its (visible) task's timer or break.
    let session = match FocusRepo::active(ctx.conn())? {
        Some(s)
            if TasksRepo::get(ctx.conn(), s.task_id)?
                .is_some_and(|t| !t.is_deleted() && ctx.vis.allows(t.workspace_id)) =>
        {
            json!({
                "kind": s.kind.as_str(),
                "started_at": s.started_at.to_string(),
                "planned_secs": s.planned_secs,
                "remaining_secs": s.remaining_secs(ctx.clock.now),
                "paused": s.segment_start.is_none(),
            })
        }
        _ => Value::Null,
    };
    Ok(json!({
        "active": !timer.is_null() || !session.is_null(),
        "timer": timer,
        "focus_session": session,
    }))
}

fn reason_code(reason: &UnplacedReason) -> &'static str {
    match reason {
        UnplacedReason::CapReached { .. } => "cap_reached",
        UnplacedReason::NoFreeSlot => "no_free_slot",
        UnplacedReason::TooLarge { .. } => "too_large",
        UnplacedReason::BlockedBy { .. } => "blocked_by",
    }
}

pub(crate) fn propose_plan(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let clock = &ctx.clock;
    let target = match args.opt_str("day")? {
        Some(raw) => parse_day(raw, clock.today)?,
        None => clock.today,
    };
    let week = args.opt_bool("week")?.unwrap_or(false);
    let span = if week {
        let offset = i64::from(target.weekday().to_monday_zero_offset());
        PlanSpan {
            start: target.checked_sub(offset.days()).unwrap_or(target),
            days: 7,
        }
    } else {
        PlanSpan::day(target)
    };
    if span.end() < clock.today {
        return Err(ToolError::failed(format!(
            "cannot plan {}: it is in the past",
            span.end()
        )));
    }
    // The planner sees exposed workspaces only: their tasks, their events, their caps. Work
    // hours are resolved against the full list so a child keeps what it inherits.
    let workspaces: Vec<PlanWorkspace> = PlanWorkspace::resolve_all(ctx.vis.all_unfiltered())
        .into_iter()
        .filter(|w| ctx.vis.allows(w.id))
        .collect();
    let tasks = ctx.visible_tasks()?;
    let events = TimeBlocksRepo::list_events_within(ctx.conn(), &ctx.vis.ids())?;
    let input = PlanInput {
        now: clock.now,
        tz: clock.tz.clone(),
        workspaces: &workspaces,
        tasks: &tasks,
        events: &events,
        context: None,
        rejected: HashSet::new(),
        config: &ctx.settings.planner,
    };
    let proposal = plan(&input, span);
    Ok(json!({
        "mode": if week { "week" } else { "day" },
        "span": {
            "start": proposal.span.start.to_string(),
            "end": proposal.span.end().to_string(),
            "days": proposal.span.days,
        },
        "nothing_to_plan": proposal.is_empty(),
        "total_min": proposal.total_min(),
        "blocks": proposal.blocks.iter().map(|b| json!({
            "task": b.display_id.get(),
            "title": b.title,
            "workspace": ctx.vis.slug_of(b.workspace_id),
            "date": b.date.to_string(),
            "start": b.interval.start.to_string(),
            "end": b.interval.end.to_string(),
            "start_local": clock.hm(b.interval.start),
            "end_local": clock.hm(b.interval.end),
            "duration_min": b.duration_min(),
            "estimate_assumed": b.estimate_assumed,
            "off_peak": b.off_peak,
            "past_due": b.past_due,
        })).collect::<Vec<_>>(),
        "unplaced": proposal.unplaced.iter().map(|u| json!({
            "task": u.display_id.get(),
            "title": u.title,
            "workspace": ctx.vis.slug_of(u.workspace_id),
            "reason": u.reason.to_string(),
            "reason_code": reason_code(&u.reason),
        })).collect::<Vec<_>>(),
        "load": proposal.load.iter().filter(|l| ctx.vis.allows(l.workspace_id)).map(|l| json!({
            "date": l.date.to_string(),
            "workspace": ctx.vis.slug_of(l.workspace_id),
            "existing_min": l.existing_min,
            "proposed_min": l.proposed_min,
            "cap_min": l.cap_min,
        })).collect::<Vec<_>>(),
        "applied": false,
    }))
}
