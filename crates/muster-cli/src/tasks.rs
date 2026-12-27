//! Synchronous task commands: `add`, `ls`, `today`, `next`, `done`, `start`, `stop`, `edit`,
//! `cal` (SPEC §6.1, §6.3, §6.5, §8.1, §11 #2, §14).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use jiff::ToSpan;
use jiff::civil::Date;
use muster_core::{
    AuditActor, DisplayId, ParsedQuickAdd, Task, TaskId, TaskStatus, TimeEntrySource,
    UrgencyConfig, parse_query, parse_quick_add,
};
use muster_store::{
    CategoriesRepo, EventsRepo, ProjectsRepo, QueryClock, QueryOptions, Store, TagsRepo,
    TaskFilter, TasksRepo, TimeEntriesRepo, WorkspacesRepo, query_tasks,
};
use muster_tui::home::workspace_config;
use muster_tui::quick_add::build_quick_add_context;
use muster_tui::{QuickAddSubmission, apply_status_transition, persist_quick_add};
use serde_json::{Value, json};

use crate::error::{CliError, closest_match};
use crate::output::{Clock, Lookups, Output, format_secs, task_json, task_line};

/// Load name lookups for rendering.
pub fn lookups(store: &Store) -> Result<Lookups, CliError> {
    let conn = store.connection();
    let ws = WorkspacesRepo::list(conn)?;
    let mut projects = Vec::new();
    for w in &ws {
        projects.extend(ProjectsRepo::list_by_workspace(conn, w.id, true)?);
    }
    let cats = CategoriesRepo::list(conn)?;
    let tags = TagsRepo::list(conn)?;
    let mut lk = Lookups::new(&ws, &projects, &cats, &tags);
    lk.badges = muster_store::GithubRepo::badges(conn)?;
    Ok(lk)
}

fn all_tasks(store: &Store) -> Result<Vec<Task>, CliError> {
    Ok(TasksRepo::list(store.connection(), &TaskFilter::default())?)
}

/// Parse quick-add text against the store's catalog (unknown `+project` flagged like the TUI).
pub fn parse_against_store(store: &Store, text: &str) -> Result<ParsedQuickAdd, CliError> {
    let conn = store.connection();
    let ws = WorkspacesRepo::list(conn)?;
    let mut projects = Vec::new();
    for w in &ws {
        projects.extend(ProjectsRepo::list_by_workspace(conn, w.id, false)?);
    }
    let cats = CategoriesRepo::list(conn)?;
    let tags = TagsRepo::list(conn)?;
    let tasks = all_tasks(store)?;
    let ctx = build_quick_add_context(
        None,
        &ws,
        &projects,
        &cats,
        &tags,
        &tasks,
        jiff::Timestamp::now(),
    );
    let mut parsed =
        parse_quick_add(text, &ctx).map_err(|e| CliError::user(format!("invalid task: {e}")))?;
    if let Some(name) = parsed.project.clone()
        && parsed.unresolved.project.is_none()
    {
        let ws_id = ws
            .iter()
            .find(|w| w.slug.eq_ignore_ascii_case(&parsed.workspace))
            .map(|w| w.id);
        let in_ws: Vec<&muster_core::Project> = projects
            .iter()
            .filter(|p| Some(p.workspace_id) == ws_id)
            .collect();
        let exists = in_ws
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name) || p.slug.eq_ignore_ascii_case(&name));
        if !exists {
            let suggestion = closest_match(&name, in_ws.iter().map(|p| p.name.as_str()));
            parsed.unresolved.project = Some(muster_core::UnresolvedEntity { name, suggestion });
        }
    }
    // With no categories at all the parser cannot flag an unknown `^category`.
    if let Some(name) = parsed.category.clone()
        && parsed.unresolved.category.is_none()
        && !cats.iter().any(|c| c.name.eq_ignore_ascii_case(&name))
    {
        parsed.unresolved.category = Some(muster_core::UnresolvedEntity {
            name,
            suggestion: None,
        });
    }
    // Fill in closest matches the parser could not suggest.
    if let Some(u) = parsed.unresolved.workspace.as_mut()
        && u.suggestion.is_none()
    {
        u.suggestion = closest_match(&u.name, ws.iter().map(|w| w.slug.as_str()));
    }
    if let Some(u) = parsed.unresolved.category.as_mut()
        && u.suggestion.is_none()
    {
        u.suggestion = closest_match(&u.name, cats.iter().map(|c| c.name.as_str()));
    }
    Ok(parsed)
}

fn unknown_entity_error(parsed: &ParsedQuickAdd) -> Option<CliError> {
    let u = &parsed.unresolved;
    let (sigil, label, ent) = if let Some(e) = &u.workspace {
        ('@', "workspace", e)
    } else if let Some(e) = &u.project {
        ('+', "project", e)
    } else if let Some(e) = &u.category {
        ('^', "category", e)
    } else {
        return None;
    };
    let hint = match &ent.suggestion {
        Some(s) => format!(
            "did you mean {sigil}{s}? Pass --create to create {sigil}{} instead",
            ent.name
        ),
        None => format!("pass --create to create {sigil}{}", ent.name),
    };
    Some(CliError::user(format!("unknown {label} {sigil}{}", ent.name)).with_hint(hint))
}

/// Parse and persist `text`, creating unknown entities only when `create` is set.
pub fn create_task_from_text(
    store: &mut Store,
    text: &str,
    create: bool,
    urgency: &UrgencyConfig,
) -> Result<Task, CliError> {
    create_task_with_warnings(store, text, create, urgency, None).map(|(task, _)| task)
}

/// [`create_task_from_text`] plus the quick-add parser's non-fatal warnings (duplicate tokens,
/// an unparsed `every:`, an unknown `dep:`, a DST-shifted block), as the TUI preview shows them.
///
/// A workspace created by `create` is seeded from the hand-written `[workspaces.<slug>]` table
/// in `config_file` (else a `company` workspace with AI off), and its table is then written to
/// `config_file` the way Settings mirrors a new workspace.
fn create_task_with_warnings(
    store: &mut Store,
    text: &str,
    create: bool,
    urgency: &UrgencyConfig,
    config_file: Option<&Path>,
) -> Result<(Task, Vec<String>), CliError> {
    let parsed = parse_against_store(store, text)?;
    if !create && let Some(err) = unknown_entity_error(&parsed) {
        return Err(err);
    }
    let mut warnings: Vec<String> = parsed.warnings.iter().map(ToString::to_string).collect();
    let config_text = config_file
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let before = WorkspacesRepo::list(store.connection())?;
    let creates_workspace = create
        && !before
            .iter()
            .any(|w| w.slug.eq_ignore_ascii_case(parsed.workspace.trim()));
    if creates_workspace {
        // Refuse up front, as a user error, a table the new workspace cannot take faithfully.
        let slug = parsed.workspace.trim().to_ascii_lowercase();
        if let Err(msg) = workspace_config::new_workspace_from_config(
            &config_text,
            &slug,
            slug.clone(),
            &before,
            jiff::Timestamp::now(),
        ) {
            return Err(CliError::user(format!("@{slug} not created: {msg}"))
                .with_hint("see docs/configuration.md, [workspaces.<slug>]"));
        }
    }
    let task = persist_parsed(store, parsed, create, create, create, urgency, config_text)?;
    if creates_workspace && let Some(path) = config_file {
        let after = WorkspacesRepo::list(store.connection())?;
        if let Err(e) = muster_tui::home::persist::update_file(path, |text| {
            workspace_config::sync_workspaces(text, &before, &after)
        }) {
            warnings.push(format!(
                "workspace created, but config.toml not updated: {e}"
            ));
        }
    }
    Ok((task, warnings))
}

/// Append `  warning: …` lines to a human rendering.
fn push_warning_lines(human: &mut String, warnings: &[String]) {
    for w in warnings {
        human.push_str(&format!("\n  warning: {w}"));
    }
}

/// The onboarding wizard's first task (SPEC §6.1 applied to step 4, mirrored by
/// `muster_tui::onboarding::FirstTaskPlan` so the preview shows exactly what Enter does):
/// - a new `+project` is created under the filed workspace (step 4 labels it `(new)` before
///   Enter, the wizard's inline confirm-to-create) and new `#tags` are auto-created;
/// - an unknown `@workspace` is **never** created: the task is filed under `@personal`
///   (workspaces are only added on step 2, which sets their kind and AI privacy);
/// - an unknown `^category` is **never** created: the task is saved without a category.
///
/// Returns the task plus one note per unknown entity that was left out.
pub fn create_onboarding_task(
    store: &mut Store,
    text: &str,
    urgency: &UrgencyConfig,
) -> Result<(Task, Vec<String>), CliError> {
    let parsed = parse_against_store(store, text)?;
    let mut notes = Vec::new();
    if WorkspacesRepo::get_by_slug(store.connection(), &parsed.workspace)?.is_none() {
        notes.push(format!(
            "@{} is not a workspace (not created): task filed under @personal",
            parsed.workspace
        ));
    }
    if let Some(cat) = &parsed.category
        && CategoriesRepo::get_by_name(store.connection(), cat)?.is_none()
    {
        notes.push(format!(
            "^{cat} is not a category (not created): task saved without one"
        ));
    }
    let task = persist_parsed(store, parsed, false, true, false, urgency, String::new())?;
    Ok((task, notes))
}

/// Persist a parsed capture with per-entity create flags (unknown + not created = fallback:
/// `@personal` workspace, no project, no category).
fn persist_parsed(
    store: &mut Store,
    parsed: ParsedQuickAdd,
    create_workspace: bool,
    create_project: bool,
    create_category: bool,
    urgency: &UrgencyConfig,
    config_text: String,
) -> Result<Task, CliError> {
    let sub = QuickAddSubmission {
        parsed,
        create_workspace,
        create_project,
        create_category,
        open_detail: false,
        urgency_config: urgency.clone(),
        config_text,
    };
    let now = jiff::Timestamp::now();
    let (task, _undo) = persist_quick_add(store, &sub, now)?;
    let clock = Clock::system();
    let _ = store.recompute_urgency(now, clock.today, urgency);
    Ok(TasksRepo::get(store.connection(), task.id)?.unwrap_or(task))
}

/// `mr add`. `config_file` is `config.toml`: a workspace created with `create` is seeded from
/// its hand-written `[workspaces.<slug>]` table and mirrored back into it.
pub fn add(
    store: &mut Store,
    text: &str,
    create: bool,
    preview: bool,
    urgency: &UrgencyConfig,
    config_file: Option<&Path>,
) -> Result<Output, CliError> {
    let clock = Clock::system();
    if preview {
        let parsed = parse_against_store(store, text)?;
        let unknown = unknown_entity_error(&parsed).map(|e| e.message);
        let j = json!({
            "preview": true,
            "title": parsed.title,
            "workspace": parsed.workspace,
            "project": parsed.project,
            "category": parsed.category,
            "tags": parsed.tags.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
            "priority": parsed.priority.level(),
            "status": parsed.status.as_str(),
            "due_at": parsed.due_at.as_ref().map(|z| z.timestamp().to_string()),
            "due_has_time": parsed.due_has_time,
            "scheduled_for": parsed.scheduled_for.map(|d| d.to_string()),
            "estimate_min": parsed.estimate_min,
            "recurrence": parsed.recurrence.as_ref().map(|r| r.rrule.clone()),
            "unknown": unknown,
            "warnings": parsed.warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let mut human = format!(
            "Preview (not saved): {}  @{}",
            parsed.title, parsed.workspace
        );
        if let Some(p) = &parsed.project {
            human.push_str(&format!(" +{p}"));
        }
        for t in &parsed.tags {
            human.push_str(&format!(" #{}", t.name));
        }
        if let Some(due) = &parsed.due_at {
            // Show the local time too when the text set one.
            if parsed.due_has_time {
                let ts = due.timestamp();
                human.push_str(&format!(" due {} {}", clock.date_of(ts), clock.hm(ts)));
            } else {
                human.push_str(&format!(" due {}", due.date()));
            }
        }
        if let Some(u) = unknown {
            human.push_str(&format!("\n  warning: {u} (needs --create)"));
        }
        let warnings: Vec<String> = parsed.warnings.iter().map(ToString::to_string).collect();
        push_warning_lines(&mut human, &warnings);
        return Ok(Output::new(human, j));
    }
    let (task, warnings) = create_task_with_warnings(store, text, create, urgency, config_file)?;
    let lk = lookups(store)?;
    let mut human = format!("Added #{} {}", task.display_id.get(), task.title);
    push_warning_lines(&mut human, &warnings);
    let mut j = task_json(&task, &lk, &clock);
    j["warnings"] = json!(warnings);
    Ok(Output::new(human, j))
}

/// Resolve a user task reference (`12`, `#12`, or a ULID) to a live task (exit 2 if missing).
pub fn resolve_task(store: &Store, raw: &str) -> Result<Task, CliError> {
    let trimmed = raw.trim().trim_start_matches('#');
    let found = if let Ok(n) = trimmed.parse::<u64>() {
        let id =
            DisplayId::new(n).map_err(|_| CliError::user(format!("invalid task id `{raw}`")))?;
        TasksRepo::get_by_display_id(store.connection(), id)?
    } else if let Ok(id) = trimmed.parse::<TaskId>() {
        TasksRepo::get(store.connection(), id)?
    } else {
        return Err(CliError::user(format!("invalid task id `{raw}`"))
            .with_hint("use the number shown by `muster ls`, e.g. 12 or #12"));
    };
    match found {
        Some(t) if !t.is_deleted() => Ok(t),
        _ => Err(CliError::not_found(format!("task {raw} not found"))
            .with_hint("run `muster ls` to see task ids")),
    }
}

/// `mr ls [query]`.
pub fn ls(
    store: &mut Store,
    query: Option<&str>,
    urgency: &UrgencyConfig,
) -> Result<Output, CliError> {
    let clock = Clock::system();
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let raw = query.unwrap_or("").trim();
    for (token, suggested) in missing_colon_filter_hints(raw) {
        eprintln!("hint: '{token}' was treated as free text; use '{suggested}' to filter by field");
    }
    let mut q = parse_query(raw).map_err(|e| {
        CliError::user(format!("invalid query: {e}")).with_hint("see docs/queries.md")
    })?;
    if !q.constrains_status() {
        let open = parse_query("status:open").map_err(|e| CliError::internal(e.to_string()))?;
        q = q.and(open);
    }
    let qc = QueryClock {
        now: clock.now,
        today: clock.today,
        tz: clock.tz.clone(),
    };
    let tasks = query_tasks(
        store.connection(),
        &q,
        &qc,
        QueryOptions {
            sort: muster_core::SortKey::Urgency,
            ..QueryOptions::default()
        },
    )?;
    let lk = lookups(store)?;
    let human = if tasks.is_empty() {
        "No matching tasks".to_owned()
    } else {
        tasks
            .iter()
            .map(|t| task_line(t, &lk, &clock))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let j = Value::Array(tasks.iter().map(|t| task_json(t, &lk, &clock)).collect());
    Ok(Output::new(human, j))
}

fn blocked_ids(tasks: &[Task]) -> HashSet<TaskId> {
    let open = muster_core::open_task_ids(tasks);
    tasks
        .iter()
        .filter(|t| muster_core::is_blocked(t, &open))
        .map(|t| t.id)
        .collect()
}

/// Highest-urgency actionable task (open, not waiting/someday, not deferred, not blocked).
#[must_use]
pub fn pick_next<'a>(tasks: &'a [Task], clock: &Clock) -> Option<&'a Task> {
    let blocked = blocked_ids(tasks);
    tasks
        .iter()
        .filter(|t| {
            !t.is_deleted()
                && t.status.is_open()
                && !matches!(t.status, TaskStatus::Waiting | TaskStatus::Someday)
                && !t.is_deferred_at(clock.now)
                && !blocked.contains(&t.id)
        })
        .max_by(|a, b| {
            a.urgency
                .partial_cmp(&b.urgency)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.display_id.get().cmp(&a.display_id.get()))
        })
}

fn next_line(task: &Task, clock: &Clock) -> String {
    let mut s = format!("#{} {}", task.display_id.get(), task.title);
    if task.priority != muster_core::Priority::None {
        s.push_str(&format!(" !{}", task.priority.level()));
    }
    if let Some(due) = crate::output::due_label(task, clock) {
        s.push_str(&format!(" (due {due})"));
    }
    s
}

/// `mr next`.
pub fn next(store: &mut Store, urgency: &UrgencyConfig) -> Result<Output, CliError> {
    let clock = Clock::system();
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let tasks = all_tasks(store)?;
    let lk = lookups(store)?;
    Ok(match pick_next(&tasks, &clock) {
        Some(t) => Output::new(next_line(t, &clock), task_json(t, &lk, &clock)),
        None => Output::new("No next task", Value::Null),
    })
}

/// `mr today`: single status-bar line; full buckets in JSON.
pub fn today(store: &mut Store, urgency: &UrgencyConfig) -> Result<Output, CliError> {
    let clock = Clock::system();
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let tasks = all_tasks(store)?;
    let live: Vec<&Task> = tasks
        .iter()
        .filter(|t| !t.is_deleted() && t.status.is_open())
        .collect();
    let mut overdue = Vec::new();
    let mut due_today = Vec::new();
    let mut scheduled = Vec::new();
    for t in &live {
        if t.is_overdue_at(clock.now, clock.today, &clock.tz) {
            overdue.push(*t);
        } else if t.due_at.is_some_and(|d| clock.date_of(d) == clock.today) {
            due_today.push(*t);
        } else if t.scheduled_for == Some(clock.today)
            || t.start_at.is_some_and(|s| clock.date_of(s) == clock.today)
        {
            scheduled.push(*t);
        }
    }
    let day_start = clock.start_of(clock.today);
    let day_end = clock.start_of(clock.today.tomorrow().unwrap_or(clock.today));
    let events: Vec<_> = EventsRepo::list_range(store.connection(), day_start, day_end)?
        .into_iter()
        .filter(|e| {
            if e.all_day {
                muster_core::all_day_covers(e.start, e.end, &clock.tz, clock.today)
            } else {
                e.end > day_start && e.start < day_end
            }
        })
        .collect();
    let done_today = tasks
        .iter()
        .filter(|t| {
            t.completed_at
                .is_some_and(|c| clock.date_of(c) == clock.today)
        })
        .count();
    let next = pick_next(&tasks, &clock);

    let mut parts = Vec::new();
    if !overdue.is_empty() {
        parts.push(format!("{} overdue", overdue.len()));
    }
    if !due_today.is_empty() {
        parts.push(format!("{} due", due_today.len()));
    }
    if !scheduled.is_empty() {
        parts.push(format!("{} scheduled", scheduled.len()));
    }
    if !events.is_empty() {
        parts.push(format!(
            "{} event{}",
            events.len(),
            if events.len() == 1 { "" } else { "s" }
        ));
    }
    if done_today > 0 {
        parts.push(format!("{done_today} done"));
    }
    let mut line = format!("Today {}: ", clock.today.strftime("%a %d %b"));
    line.push_str(&if parts.is_empty() {
        "clear".to_owned()
    } else {
        parts.join(" · ")
    });
    if let Some(n) = next {
        line.push_str(&format!(" · next {}", next_line(n, &clock)));
    }
    let lk = lookups(store)?;
    let arr = |v: &[&Task]| Value::Array(v.iter().map(|t| task_json(t, &lk, &clock)).collect());
    let j = json!({
        "date": clock.today.to_string(),
        "line": line,
        "overdue": arr(&overdue),
        "due_today": arr(&due_today),
        "scheduled": arr(&scheduled),
        "events": events.iter().map(|e| json!({
            "title": e.title,
            "start": e.start.to_string(),
            "end": e.end.to_string(),
            "all_day": e.all_day,
        })).collect::<Vec<_>>(),
        "done_today": done_today,
        "next": next.map(|t| task_json(t, &lk, &clock)),
    });
    Ok(Output::new(line, j))
}

/// `mr done <id>...` (all ids validated first; any unknown id fails with exit 2, no changes).
pub fn done(
    store: &mut Store,
    ids: &[String],
    urgency: &UrgencyConfig,
) -> Result<Output, CliError> {
    let clock = Clock::system();
    let mut targets = Vec::new();
    for raw in ids {
        targets.push(resolve_task(store, raw)?);
    }
    let task_ids: Vec<TaskId> = targets.iter().map(|t| t.id).collect();
    let (next_dates, _) = apply_status_transition(store, &task_ids, TaskStatus::Done, clock.now)?;
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let lk = lookups(store)?;
    let mut lines = Vec::new();
    let mut out = Vec::new();
    for t in &targets {
        let updated = TasksRepo::get(store.connection(), t.id)?.unwrap_or_else(|| t.clone());
        let was = if t.status == TaskStatus::Done {
            " (already done)"
        } else {
            ""
        };
        lines.push(format!(
            "Done #{} {}{was}",
            updated.display_id.get(),
            updated.title
        ));
        out.push(task_json(&updated, &lk, &clock));
    }
    for d in next_dates.iter().flatten() {
        lines.push(format!("  next occurrence {d}"));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "done": out,
            "next_occurrences": next_dates.iter().flatten().map(ToString::to_string).collect::<Vec<_>>(),
        }),
    ))
}

/// `mr start <id>`: in-progress + timer (auto-stops any other timer).
pub fn start(store: &mut Store, raw: &str, urgency: &UrgencyConfig) -> Result<Output, CliError> {
    let clock = Clock::system();
    let task = resolve_task(store, raw)?;
    if task.status.is_terminal() {
        return Err(CliError::user(format!(
            "task #{} is {}; reopen it before starting",
            task.display_id.get(),
            task.status.as_str()
        )));
    }
    let previous = TimeEntriesRepo::get_running(store.connection())?;
    let (entry, _) = store.batch(AuditActor::User, clock.now, |batch| {
        if task.status != TaskStatus::InProgress
            && task.status.can_transition_to(TaskStatus::InProgress)
        {
            TasksRepo::transition_status(batch, task.id, TaskStatus::InProgress)?;
        }
        TimeEntriesRepo::start(batch, task.id, TimeEntrySource::Timer, None)
    })?;
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let mut human = format!(
        "Started #{} {} (timer running)",
        task.display_id.get(),
        task.title
    );
    let mut stopped = Value::Null;
    if let Some(prev) = previous.filter(|p| p.task_id != task.id)
        && let Some(pt) = TasksRepo::get(store.connection(), prev.task_id)?
    {
        human.push_str(&format!(
            "\n  stopped timer on #{} {}",
            pt.display_id.get(),
            pt.title
        ));
        stopped = json!(pt.display_id.get());
    }
    let updated = TasksRepo::get(store.connection(), task.id)?.unwrap_or(task);
    let lk = lookups(store)?;
    Ok(Output::new(
        human,
        json!({
            "task": task_json(&updated, &lk, &clock),
            "timer_started_at": entry.start.to_string(),
            "stopped_task": stopped,
        }),
    ))
}

/// `mr stop`: stop the running timer (exit 0 with `stopped: false` when none runs).
pub fn stop(store: &mut Store) -> Result<Output, CliError> {
    let clock = Clock::system();
    let (stopped, _) = store.batch(AuditActor::User, clock.now, TimeEntriesRepo::stop_running)?;
    let Some(entry) = stopped else {
        return Ok(Output::new("No timer running", json!({ "stopped": false })));
    };
    let secs = muster_store::entry_secs(&entry, clock.now);
    let task = TasksRepo::get(store.connection(), entry.task_id)?;
    let (id, title) = task.as_ref().map_or((0, String::new()), |t| {
        (t.display_id.get(), t.title.clone())
    });
    Ok(Output::new(
        format!("Stopped #{id} {title} after {}", format_secs(secs)),
        json!({ "stopped": true, "task": id, "title": title, "tracked_secs": secs }),
    ))
}

/// `mr edit <id>`: `$VISUAL`/`$EDITOR` front-matter round-trip.
pub fn edit(store: &mut Store, raw: &str, urgency: &UrgencyConfig) -> Result<Output, CliError> {
    let clock = Clock::system();
    let task = resolve_task(store, raw)?;
    let edited = muster_tui::run_external_editor(&task, None)
        .map_err(|e| CliError::user(format!("edit failed: {e:#}")))?;
    let lk = lookups(store)?;
    if edited == task {
        return Ok(Output::new(
            format!("No changes to #{}", task.display_id.get()),
            json!({ "changed": false, "task": task_json(&task, &lk, &clock) }),
        ));
    }
    if edited.title.trim().is_empty() {
        return Err(CliError::user("title must not be empty"));
    }
    store.batch(AuditActor::User, clock.now, |batch| {
        if edited.status != task.status {
            let mut staged = edited.clone();
            staged.status = task.status;
            staged.completed_at = task.completed_at;
            TasksRepo::update(batch, &staged)?;
            TasksRepo::transition_status(batch, task.id, edited.status)
        } else {
            TasksRepo::update(batch, &edited)
        }
    })?;
    let _ = store.recompute_urgency(clock.now, clock.today, urgency);
    let updated = TasksRepo::get(store.connection(), task.id)?.unwrap_or(edited);
    Ok(Output::new(
        format!("Updated #{} {}", updated.display_id.get(), updated.title),
        json!({ "changed": true, "task": task_json(&updated, &lk, &clock) }),
    ))
}

/// One agenda row for `mr cal`.
#[derive(Debug, Clone)]
struct AgendaItem {
    kind: &'static str,
    title: String,
    start: Option<jiff::Timestamp>,
    end: Option<jiff::Timestamp>,
    all_day: bool,
    task_id: Option<u64>,
}

/// `mr cal [--week]`.
pub fn cal(store: &Store, week: bool) -> Result<Output, CliError> {
    cal_at(store, week, &Clock::system())
}

/// `mr cal` against an explicit clock (time zone and "today" injectable for tests).
///
/// All-day events are date-only: each one is listed on every civil day it covers, using the
/// same local-midnight / UTC-date rule as the planner ([`muster_core::all_day_dates`]).
pub fn cal_at(store: &Store, week: bool, clock: &Clock) -> Result<Output, CliError> {
    let (from, days) = if week {
        let offset = i64::from(clock.today.weekday().to_monday_zero_offset());
        (
            clock
                .today
                .checked_sub(offset.days())
                .unwrap_or(clock.today),
            7,
        )
    } else {
        (clock.today, 1)
    };
    let to = from.checked_add(days.days()).unwrap_or(from);
    let (from_ts, to_ts) = (clock.start_of(from), clock.start_of(to));
    let mut by_day: BTreeMap<Date, Vec<AgendaItem>> = BTreeMap::new();
    let mut d = from;
    while d < to {
        by_day.insert(d, Vec::new());
        d = d.tomorrow().unwrap_or(to);
    }
    for e in EventsRepo::list_range(store.connection(), from_ts, to_ts)? {
        if e.all_day {
            let (first, end) = muster_core::all_day_dates(e.start, e.end, &clock.tz);
            let mut day = first.max(from);
            while day < end && day < to {
                if let Some(v) = by_day.get_mut(&day) {
                    v.push(AgendaItem {
                        kind: "event",
                        title: e.title.clone(),
                        start: Some(e.start),
                        end: Some(e.end),
                        all_day: true,
                        task_id: None,
                    });
                }
                day = day.tomorrow().unwrap_or(to);
            }
            continue;
        }
        if e.end <= from_ts || e.start >= to_ts {
            continue;
        }
        let day = clock.date_of(e.start.max(from_ts));
        if let Some(v) = by_day.get_mut(&day) {
            v.push(AgendaItem {
                kind: "event",
                title: e.title.clone(),
                start: Some(e.start),
                end: Some(e.end),
                all_day: e.all_day,
                task_id: None,
            });
        }
    }
    for t in all_tasks(store)? {
        if t.is_deleted() || !t.status.is_open() {
            continue;
        }
        if let Some(s) = t.start_at {
            let day = clock.date_of(s);
            if let Some(v) = by_day.get_mut(&day) {
                v.push(AgendaItem {
                    kind: "task",
                    title: t.title.clone(),
                    start: Some(s),
                    end: t.end_at,
                    all_day: false,
                    task_id: Some(t.display_id.get()),
                });
            }
        } else if let Some(day) = t.scheduled_for
            && let Some(v) = by_day.get_mut(&day)
        {
            v.push(AgendaItem {
                kind: "scheduled",
                title: t.title.clone(),
                start: None,
                end: None,
                all_day: true,
                task_id: Some(t.display_id.get()),
            });
        }
    }
    let mut lines = Vec::new();
    let mut jdays = Vec::new();
    for (day, mut items) in by_day {
        items.sort_by_key(|i| (!i.all_day, i.start));
        if week || !items.is_empty() {
            lines.push(day.strftime("%a %d %b").to_string());
        }
        for i in &items {
            let when = match (i.all_day, i.start, i.end) {
                (true, _, _) | (false, None, _) => "all day    ".to_owned(),
                (false, Some(s), Some(e)) => format!("{}-{}", clock.hm(s), clock.hm(e)),
                (false, Some(s), None) => format!("{}      ", clock.hm(s)),
            };
            let title = i
                .task_id
                .map_or_else(|| i.title.clone(), |id| format!("#{id} {}", i.title));
            lines.push(format!("  {when}  {title}  ({})", i.kind));
        }
        jdays.push(json!({
            "date": day.to_string(),
            "items": items.iter().map(|i| json!({
                "kind": i.kind,
                "title": i.title,
                "task_id": i.task_id,
                "start": i.start.map(|t| t.to_string()),
                "end": i.end.map(|t| t.to_string()),
                "all_day": i.all_day,
            })).collect::<Vec<_>>(),
        }));
    }
    if lines.is_empty() {
        lines.push(format!(
            "{}: no events or time blocks",
            clock.today.strftime("%a %d %b")
        ));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({ "from": from.to_string(), "to": to.to_string(), "days": jdays }),
    ))
}

const FILTER_KEYS: &[&str] = &[
    "due",
    "sched",
    "scheduled",
    "created",
    "updated",
    "modified",
    "completed",
    "est",
    "estimate",
    "priority",
    "pri",
    "prio",
];

fn missing_colon_filter_hints(raw: &str) -> Vec<(String, String)> {
    let mut hints = Vec::new();
    let mut in_quotes = false;
    for token in raw.split_whitespace() {
        let quote_count = token.bytes().filter(|&b| b == b'"').count();
        if in_quotes {
            if quote_count % 2 == 1 {
                in_quotes = false;
            }
            continue;
        }
        if token.starts_with('"') {
            if quote_count % 2 == 1 {
                in_quotes = true;
            }
            continue;
        }
        let (neg, body) = token.strip_prefix('-').map_or(("", token), |r| ("-", r));
        // Longest key first, so `scheduled<x` is not taken for `sched` + `uled<x`.
        let key = FILTER_KEYS
            .iter()
            .filter(|key| body.starts_with(**key))
            .max_by_key(|key| key.len());
        let Some(&key) = key else {
            continue;
        };
        let after_key = &body[key.len()..];
        for op in ["<=", ">=", "<", ">", "="] {
            if let Some(rest) = after_key.strip_prefix(op)
                && !rest.is_empty()
            {
                let suggested = if op == "=" {
                    format!("{neg}{key}:{rest}")
                } else {
                    format!("{neg}{key}:{op}{rest}")
                };
                hints.push((token.to_owned(), suggested));
                break;
            }
        }
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_colon_filter_hints_detects_operators_and_skips_valid_or_quoted() {
        assert_eq!(
            missing_colon_filter_hints("due<2026-12-25"),
            vec![("due<2026-12-25".to_owned(), "due:<2026-12-25".to_owned())]
        );
        assert_eq!(
            missing_colon_filter_hints("priority>=high est<=30m due=today"),
            vec![
                ("priority>=high".to_owned(), "priority:>=high".to_owned()),
                ("est<=30m".to_owned(), "est:<=30m".to_owned()),
                ("due=today".to_owned(), "due:today".to_owned()),
            ]
        );
        assert!(missing_colon_filter_hints("due:<2026-12-25").is_empty());
        assert!(missing_colon_filter_hints("\"due<2026-12-25\"").is_empty());
        assert!(missing_colon_filter_hints("due date").is_empty());
    }

    #[test]
    fn missing_colon_filter_hints_prefers_the_longest_key() {
        for (raw, suggested) in [
            ("scheduled<2026-12-25", "scheduled:<2026-12-25"),
            ("sched<2026-12-25", "sched:<2026-12-25"),
            ("estimate<30m", "estimate:<30m"),
            ("est>=1h", "est:>=1h"),
            ("prio<high", "prio:<high"),
            ("priority>=high", "priority:>=high"),
            ("pri=urgent", "pri:urgent"),
            ("modified>-2d", "modified:>-2d"),
            ("-completed<=today", "-completed:<=today"),
        ] {
            assert_eq!(
                missing_colon_filter_hints(raw),
                vec![(raw.to_owned(), suggested.to_owned())],
                "{raw}"
            );
        }
    }

    #[test]
    fn ls_status_alias_and_completed_skip_the_open_only_default() {
        assert!(parse_query("st:done").unwrap().constrains_status());
        assert!(parse_query("completed:>=-7d").unwrap().constrains_status());
        assert!(!parse_query("\"status:done\"").unwrap().constrains_status());
    }
}
