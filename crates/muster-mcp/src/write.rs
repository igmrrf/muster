//! Write tools. Each one is a single audited batch with actor `mcp`, so the TUI's undo reverses
//! it like any other change. They are only reachable while `read_only = false`.
//!
//! A task is always resolved through [`Ctx::find_task`] first: a task in a hidden workspace
//! fails exactly like a missing one, before anything is written.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, KnownProject, KnownWorkspace, ParsedQuickAdd, Priority, QuickAddContext, Task,
    TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, parse_quick_add,
};
use muster_store::{
    BatchTx, CategoriesRepo, NewTask, ProjectsRepo, SeriesRepo, StoreError, TagsRepo, TasksRepo,
    TimeEntriesRepo, entry_secs,
};
use serde_json::{Value, json};

use crate::render::{self, Lookups};
use crate::tools::{Args, Ctx, TASK_NOT_FOUND, ToolError, ToolResult};

/// Upper bound of `log_time.minutes` (one day).
pub(crate) const MAX_LOG_MINUTES: u64 = 1440;

/// `raw` as Muster stores text it shows on one line: runs of whitespace (line breaks included)
/// become one space, as quick-add does for titles, and other control characters are dropped, so
/// the text can neither add lines to a list nor send escape sequences to a terminal.
fn single_line(raw: &str) -> String {
    let printable: String = raw
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    printable.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Refresh cached urgency after a change and mark the call as a mutation.
fn finish(ctx: &mut Ctx<'_>) {
    let _ = ctx
        .store
        .recompute_urgency(ctx.clock.now, ctx.clock.today, &ctx.settings.urgency);
    ctx.mutated = true;
}

fn rendered(ctx: &Ctx<'_>, task: &Task) -> Result<Value, ToolError> {
    let fresh = ctx
        .visible_tasks()?
        .into_iter()
        .find(|t| t.id == task.id)
        .ok_or_else(|| ToolError::failed(TASK_NOT_FOUND))?;
    let lk = Lookups::load(ctx)?;
    Ok(render::task(&fresh, &lk, &ctx.vis, &ctx.clock))
}

/// Quick-add context that knows the exposed workspaces only, so a hidden workspace parses like
/// one that does not exist.
fn quick_add_context(ctx: &Ctx<'_>, default_workspace: &str) -> Result<QuickAddContext, ToolError> {
    let conn = ctx.conn();
    let mut qa = QuickAddContext::new(ctx.clock.now.to_zoned_datetime(ctx.clock.tz.clone()));
    default_workspace.clone_into(&mut qa.default_workspace);
    qa.known_workspaces = ctx
        .vis
        .workspaces()
        .map(|w| KnownWorkspace::new(w.slug.clone()))
        .collect();
    for p in ProjectsRepo::list_all(conn, false)? {
        if let Some(slug) = ctx.vis.slug_of(p.workspace_id) {
            qa.known_projects.push(KnownProject::new(p.name, slug));
        }
    }
    qa.known_categories = CategoriesRepo::list(conn)?
        .into_iter()
        .map(|c| c.name)
        .collect();
    qa.known_tags = TagsRepo::list(conn)?.into_iter().map(|t| t.name).collect();
    qa.known_task_ids = Some(ctx.visible_tasks()?.iter().map(|t| t.display_id).collect());
    Ok(qa)
}

/// Move one task to `target` with the same series rules as the TUI and `muster done`:
/// completing a recurring instance creates the next one, reopening detaches a conflicting
/// instance, cancelling ends the series. Returns the next occurrence's date, if one was made.
fn transition(
    batch: &mut BatchTx<'_>,
    task: &Task,
    target: TaskStatus,
    today: Date,
    tz: &TimeZone,
) -> Result<Option<Date>, StoreError> {
    if task.status == target {
        return Ok(None);
    }
    if task.status.is_terminal() && target.is_open() {
        SeriesRepo::detach_if_conflicting(batch, task.id)?;
    }
    if target == TaskStatus::Done && task.series_id.is_some() && task.status.is_open() {
        let outcome = SeriesRepo::complete_instance(batch, task.id, today, tz)?;
        return Ok(outcome
            .next
            .and_then(|next| muster_core::instance_date(&next, tz)));
    }
    if task.status.is_terminal() && !task.status.can_transition_to(target) {
        TasksRepo::transition_status(batch, task.id, TaskStatus::Todo)?;
    }
    TasksRepo::transition_status(batch, task.id, target)?;
    if target == TaskStatus::Cancelled
        && task.status.is_open()
        && let Some(series) = task.series_id
    {
        SeriesRepo::end_series(batch, series)?;
    }
    Ok(None)
}

pub(crate) fn create_task(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let text = args.str("text")?;
    let qa = quick_add_context(ctx, muster_store::DEFAULT_WORKSPACE_SLUG)?;
    let mut parsed: ParsedQuickAdd =
        parse_quick_add(text, &qa).map_err(|e| ToolError::failed(format!("invalid task: {e}")))?;
    // The grammar keeps control characters, and line breaks inside quotes.
    parsed.title = single_line(&parsed.title);
    if parsed.title.is_empty() {
        return Err(ToolError::failed("title must not be empty"));
    }
    parsed.waiting_on = parsed
        .waiting_on
        .map(|w| single_line(&w))
        .filter(|w| !w.is_empty());
    for tag in &mut parsed.tags {
        tag.name = single_line(&tag.name);
    }
    // The target must be an exposed workspace; nothing falls back to another one.
    let workspace = ctx
        .vis
        .by_slug(&parsed.workspace)
        .cloned()
        .ok_or_else(|| ToolError::failed(format!("unknown workspace @{}", parsed.workspace)))?;
    let project_id = match &parsed.project {
        Some(name) => Some(
            ProjectsRepo::list_by_workspace(ctx.conn(), workspace.id, false)?
                .into_iter()
                .find(|p| p.name.eq_ignore_ascii_case(name) || p.slug.eq_ignore_ascii_case(name))
                .map(|p| p.id)
                .ok_or_else(|| {
                    ToolError::failed(format!("unknown project +{name} in @{}", workspace.slug))
                })?,
        ),
        None => None,
    };
    let category_id = match &parsed.category {
        Some(name) => Some(
            CategoriesRepo::get_by_name(ctx.conn(), name)?
                .map(|c| c.id)
                .ok_or_else(|| ToolError::failed(format!("unknown category ^{name}")))?,
        ),
        None => None,
    };
    let visible = ctx.visible_tasks()?;
    let depends_on = parsed
        .depends_on
        .iter()
        .filter_map(|d| visible.iter().find(|t| t.display_id == *d).map(|t| t.id))
        .collect();
    let (today, tz) = (ctx.clock.today, ctx.clock.tz.clone());
    let (task, _) = ctx.store.batch(AuditActor::Mcp, ctx.clock.now, |batch| {
        let mut tags = Vec::new();
        for tag in &parsed.tags {
            tags.push(TagsRepo::get_or_create(batch, &tag.name, None)?.id);
        }
        let mut input = NewTask::new(parsed.title.clone(), workspace.id);
        input.description = parsed.description.clone().unwrap_or_default();
        input.status = parsed.status;
        input.priority = parsed.priority;
        input.project_id = project_id;
        input.category_id = category_id;
        input.tags = tags;
        input.due_at = parsed.due_at.as_ref().map(|z| z.timestamp());
        input.due_has_time = parsed.due_has_time;
        input.scheduled_for = parsed.scheduled_for;
        if let Some(block) = &parsed.time_block {
            input.start_at = Some(block.start.timestamp());
            input.end_at = Some(block.end.timestamp());
        }
        input.defer_until = parsed.defer_until.as_ref().map(|z| z.timestamp());
        input.estimate_min = parsed.estimate_min;
        input.energy = parsed.energy;
        input.depends_on = depends_on;
        input.waiting_on.clone_from(&parsed.waiting_on);
        match &parsed.recurrence {
            Some(rec) => {
                SeriesRepo::create_recurring_task(batch, input, &rec.rrule, rec.mode, today, &tz)
            }
            None => TasksRepo::create(batch, input),
        }
    })?;
    finish(ctx);
    Ok(json!({
        "task": rendered(ctx, &task)?,
        "warnings": parsed.warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
    }))
}

/// Parse a `due` / `sched` value with the quick-add date grammar, in the task's workspace.
fn parse_date_token(
    ctx: &Ctx<'_>,
    task: &Task,
    token: &str,
    value: &str,
) -> Result<ParsedQuickAdd, ToolError> {
    let invalid = || ToolError::failed(format!("invalid date `{value}`"));
    if value.trim().is_empty() || value.contains(['\n', '\r']) {
        return Err(invalid());
    }
    let slug = ctx.vis.slug_of(task.workspace_id).unwrap_or_default();
    let qa = quick_add_context(ctx, slug)?;
    let parsed =
        parse_quick_add(&format!("x {token}:{}", value.trim()), &qa).map_err(|_| invalid())?;
    // The value must be one date token and nothing else: a leftover word, another token or the
    // end of a time range would be dropped without the caller knowing.
    if parsed.title != "x" || parsed.spans.len() != 1 || parsed.time_block.is_some() {
        return Err(invalid());
    }
    Ok(parsed)
}

pub(crate) fn update_task(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let task = ctx.find_task(&args.task_ref("id")?)?;
    let mut next = task.clone();
    let mut changed = false;

    if let Some(title) = args.opt_str("title")? {
        let title = single_line(title);
        if title.is_empty() {
            return Err(ToolError::failed("title must not be empty"));
        }
        next.title = title;
        changed = true;
    }
    if let Some(description) = args.opt_str("description")? {
        description.clone_into(&mut next.description);
        changed = true;
    }
    if let Some(level) = args.opt_int("priority", 0, 4)? {
        next.priority = level
            .to_string()
            .parse::<Priority>()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        changed = true;
    }
    if let Some(due) = args.nullable_str("due")? {
        match due {
            None => {
                next.due_at = None;
                next.due_has_time = false;
            }
            Some(value) => {
                let parsed = parse_date_token(ctx, &task, "due", value)?;
                let at = parsed
                    .due_at
                    .ok_or_else(|| ToolError::failed(format!("invalid date `{value}`")))?;
                next.due_at = Some(at.timestamp());
                next.due_has_time = parsed.due_has_time;
            }
        }
        changed = true;
    }
    if let Some(scheduled) = args.nullable_str("scheduled")? {
        next.scheduled_for = match scheduled {
            None => None,
            Some(value) => Some(
                parse_date_token(ctx, &task, "sched", value)?
                    .scheduled_for
                    .ok_or_else(|| ToolError::failed(format!("invalid date `{value}`")))?,
            ),
        };
        changed = true;
    }
    if let Some(project) = args.nullable_str("project")? {
        next.project_id = match project {
            None => None,
            Some(name) => {
                let name = name.trim().trim_start_matches('+');
                Some(
                    // Only projects of the task's own (exposed) workspace are candidates.
                    ProjectsRepo::list_by_workspace(ctx.conn(), task.workspace_id, false)?
                        .into_iter()
                        .find(|p| {
                            p.name.eq_ignore_ascii_case(name) || p.slug.eq_ignore_ascii_case(name)
                        })
                        .map(|p| p.id)
                        .ok_or_else(|| ToolError::failed(format!("unknown project +{name}")))?,
                )
            }
        };
        changed = true;
    }
    if let Some(category) = args.nullable_str("category")? {
        next.category_id = match category {
            None => None,
            Some(name) => {
                let name = name.trim().trim_start_matches('^');
                Some(
                    CategoriesRepo::get_by_name(ctx.conn(), name)?
                        .map(|c| c.id)
                        .ok_or_else(|| ToolError::failed(format!("unknown category ^{name}")))?,
                )
            }
        };
        changed = true;
    }
    let tags: Option<Vec<String>> = match args.opt_str_list("tags")? {
        Some(list) => {
            let names: Vec<String> = list
                .iter()
                .map(|t| single_line(t).trim_start_matches('#').to_owned())
                .collect();
            if names.iter().any(String::is_empty) {
                return Err(ToolError::failed("a tag must not be empty"));
            }
            changed = true;
            Some(names)
        }
        None => None,
    };
    let status = match args.opt_str("status")? {
        Some(raw) => {
            changed = true;
            Some(
                raw.parse::<TaskStatus>()
                    .map_err(|e| ToolError::failed(e.to_string()))?,
            )
        }
        None => None,
    };
    if !changed {
        return Err(ToolError::failed(
            "nothing to update: give at least one field besides `id`",
        ));
    }

    let (today, tz) = (ctx.clock.today, ctx.clock.tz.clone());
    let (next_occurrence, _) = ctx.store.batch(AuditActor::Mcp, ctx.clock.now, |batch| {
        if let Some(names) = &tags {
            next.tags.clear();
            for name in names {
                next.tags
                    .push(TagsRepo::get_or_create(batch, name, None)?.id);
            }
        }
        // Fields first under the current status, then the status move with its series rules.
        let staged = TasksRepo::update(batch, &next)?;
        match status {
            Some(target) => transition(batch, &staged, target, today, &tz),
            None => Ok(None),
        }
    })?;
    finish(ctx);
    Ok(json!({
        "task": rendered(ctx, &task)?,
        "next_occurrence": next_occurrence.map(|d| d.to_string()),
    }))
}

pub(crate) fn complete_task(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let task = ctx.find_task(&args.task_ref("id")?)?;
    if task.status == TaskStatus::Done {
        return Ok(json!({
            "task": rendered(ctx, &task)?,
            "already_done": true,
            "next_occurrence": null,
        }));
    }
    let (today, tz) = (ctx.clock.today, ctx.clock.tz.clone());
    let (next_occurrence, _) = ctx.store.batch(AuditActor::Mcp, ctx.clock.now, |batch| {
        transition(batch, &task, TaskStatus::Done, today, &tz)
    })?;
    finish(ctx);
    Ok(json!({
        "task": rendered(ctx, &task)?,
        "already_done": false,
        "next_occurrence": next_occurrence.map(|d| d.to_string()),
    }))
}

pub(crate) fn start_timer(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let task = ctx.find_task(&args.task_ref("id")?)?;
    if task.status.is_terminal() {
        return Err(ToolError::failed(format!(
            "task is {}; reopen it before starting a timer",
            task.status.as_str()
        )));
    }
    let (entry, _) = ctx.store.batch(AuditActor::Mcp, ctx.clock.now, |batch| {
        if task.status != TaskStatus::InProgress
            && task.status.can_transition_to(TaskStatus::InProgress)
        {
            TasksRepo::transition_status(batch, task.id, TaskStatus::InProgress)?;
        }
        // One timer runs at a time: the store stops any other, wherever its task lives.
        TimeEntriesRepo::start(batch, task.id, TimeEntrySource::Timer, None)
    })?;
    finish(ctx);
    Ok(json!({
        "task": rendered(ctx, &task)?,
        "timer_started_at": entry.start.to_string(),
    }))
}

pub(crate) fn stop_timer(ctx: &mut Ctx<'_>, _args: &Args<'_>) -> ToolResult {
    // A timer on a hidden task is not this caller's to stop: it reads as "no timer running".
    let running = match TimeEntriesRepo::get_running(ctx.conn())? {
        Some(entry) => TasksRepo::get(ctx.conn(), entry.task_id)?
            .filter(|t| !t.is_deleted() && ctx.vis.allows(t.workspace_id)),
        None => None,
    };
    let Some(task) = running else {
        return Ok(json!({ "stopped": false }));
    };
    let (stopped, _) = ctx.store.batch(
        AuditActor::Mcp,
        ctx.clock.now,
        TimeEntriesRepo::stop_running,
    )?;
    let Some(entry) = stopped else {
        return Ok(json!({ "stopped": false }));
    };
    finish(ctx);
    Ok(json!({
        "stopped": true,
        "task": task.display_id.get(),
        "title": task.title,
        "tracked_secs": entry_secs(&entry, ctx.clock.now),
    }))
}

pub(crate) fn log_time(ctx: &mut Ctx<'_>, args: &Args<'_>) -> ToolResult {
    let task = ctx.find_task(&args.task_ref("id")?)?;
    let minutes = args
        .opt_int("minutes", 1, MAX_LOG_MINUTES)?
        .ok_or_else(|| ToolError::InvalidParams("missing argument `minutes`".to_owned()))?;
    let note = args
        .opt_str("note")?
        .map(single_line)
        .filter(|n| !n.is_empty());
    let end: Timestamp = ctx.clock.now;
    let start = end
        .checked_sub(SignedDuration::from_mins(
            i64::try_from(minutes).unwrap_or(0),
        ))
        .map_err(|_| ToolError::failed("time out of range"))?;
    let entry = TimeEntry {
        id: TimeEntryId::new(),
        task_id: task.id,
        start,
        end: Some(end),
        source: TimeEntrySource::Manual,
        note,
    };
    let (saved, _) = ctx.store.batch(AuditActor::Mcp, ctx.clock.now, |batch| {
        TimeEntriesRepo::create(batch, &entry)
    })?;
    finish(ctx);
    Ok(json!({
        "task": task.display_id.get(),
        "title": task.title,
        "logged_secs": entry_secs(&saved, ctx.clock.now),
        "start": saved.start.to_string(),
        "end": saved.end.map(|t| t.to_string()),
    }))
}
