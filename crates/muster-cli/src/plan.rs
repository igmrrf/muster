//! `muster plan [--day DATE | --week] [--apply] [--json]`: run the deterministic planner
//! (SPEC §6.6, §14) against the local store. Local command: plain sync SQLite, no async runtime.
//!
//! Without `--apply` the proposal is only printed. With `--apply` every block is written in one
//! audited SQLite batch (the same atomic path as Proposal mode `enter` in the TUI).

use std::collections::HashMap;
use std::fmt::Write as _;

use jiff::ToSpan;
use jiff::civil::Date;
use muster_core::planner::energy_label;
use muster_core::timeblock::format_duration_min;
use muster_core::{
    AuditActor, Config, Event, PlanInput, PlanSpan, PlanWorkspace, Proposal, ProposedBlock, Task,
    UnplacedReason, Workspace, WorkspaceId, plan,
};
use muster_store::{
    PlanBlocksRepo, PlannedBlock, Store, TaskFilter, TasksRepo, TimeBlocksRepo, WorkspacesRepo,
};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::{Clock, Output};

/// Parse `--day`: `YYYY-MM-DD`, `today`, or `tomorrow`.
pub fn parse_day(raw: &str, today: Date) -> Result<Date, CliError> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "today" => return Ok(today),
        "tomorrow" => return Ok(today.tomorrow().unwrap_or(today)),
        _ => {}
    }
    trimmed.parse::<Date>().map_err(|_| {
        CliError::user(format!(
            "invalid --day `{raw}`: expected YYYY-MM-DD, today or tomorrow"
        ))
        .with_hint("e.g. muster plan --day 2026-12-21".to_owned())
    })
}

fn reason_code(r: &UnplacedReason) -> &'static str {
    match r {
        UnplacedReason::CapReached { .. } => "cap_reached",
        UnplacedReason::NoFreeSlot => "no_free_slot",
        UnplacedReason::TooLarge { .. } => "too_large",
        UnplacedReason::BlockedBy { .. } => "blocked_by",
    }
}

/// Run the planner (and optionally apply it).
pub fn run(
    store: &mut Store,
    config: &Config,
    day: Option<&str>,
    week: bool,
    apply: bool,
) -> Result<Output, CliError> {
    run_with_clock(store, config, day, week, apply, &Clock::system())
}

/// [`run`] with an injected clock (tests).
pub fn run_with_clock(
    store: &mut Store,
    config: &Config,
    day: Option<&str>,
    week: bool,
    apply: bool,
    clock: &Clock,
) -> Result<Output, CliError> {
    let planned = compute(store, config, day, week, clock)?;
    let proposal = planned.proposal.clone();
    emit(store, config, &planned, &proposal, apply, clock)
}

/// The deterministic proposal plus the planner input it was computed from (shared with
/// `plan --ai`, which re-rolls and validates against exactly this input).
pub struct Planned {
    pub span: PlanSpan,
    pub mode: &'static str,
    pub workspaces: Vec<Workspace>,
    pub tasks: Vec<Task>,
    pub events: Vec<Event>,
    pub resolved: Vec<PlanWorkspace>,
    pub proposal: Proposal,
}

impl Planned {
    /// Planner input (whole store, no context filter, no rejections).
    #[must_use]
    pub fn input<'a>(&'a self, config: &'a Config, clock: &Clock) -> PlanInput<'a> {
        PlanInput {
            now: clock.now,
            tz: clock.tz.clone(),
            workspaces: &self.resolved,
            tasks: &self.tasks,
            events: &self.events,
            context: None,
            rejected: std::collections::HashSet::new(),
            config: &config.planner,
        }
    }
}

/// Resolve the span and run the deterministic planner (no writes besides urgency refresh).
pub fn compute(
    store: &mut Store,
    config: &Config,
    day: Option<&str>,
    week: bool,
    clock: &Clock,
) -> Result<Planned, CliError> {
    let target = day.map_or(Ok(clock.today), |raw| parse_day(raw, clock.today))?;
    let (span, mode) = if week {
        let offset = i64::from(target.weekday().to_monday_zero_offset());
        let start = target.checked_sub(offset.days()).unwrap_or(target);
        (PlanSpan { start, days: 7 }, "week")
    } else {
        (PlanSpan::day(target), "day")
    };
    if span.end() < clock.today {
        return Err(
            CliError::user(format!("cannot plan {}: it is in the past", span.end()))
                .with_hint("pass today or a future --day".to_owned()),
        );
    }
    let _ = store.recompute_urgency(clock.now, clock.today, &config.urgency);
    let workspaces = WorkspacesRepo::list(store.connection())?;
    let tasks = TasksRepo::list(store.connection(), &TaskFilter::default())?;
    let events = TimeBlocksRepo::list_events(store.connection())?;
    let resolved = PlanWorkspace::resolve_all(&workspaces);
    let mut planned = Planned {
        span,
        mode,
        workspaces,
        tasks,
        events,
        resolved,
        proposal: Proposal {
            span,
            blocks: Vec::new(),
            unplaced: Vec::new(),
            load: Vec::new(),
        },
    };
    planned.proposal = plan(&planned.input(config, clock), span);
    Ok(planned)
}

/// Print `proposal` (and write it with `--apply`, in one audited batch).
pub fn emit(
    store: &mut Store,
    config: &Config,
    planned: &Planned,
    proposal: &Proposal,
    apply: bool,
    clock: &Clock,
) -> Result<Output, CliError> {
    let slugs: HashMap<WorkspaceId, String> = planned
        .resolved
        .iter()
        .map(|w| (w.id, w.slug.clone()))
        .collect();
    let mut applied = None;
    if apply && !proposal.blocks.is_empty() {
        let blocks: Vec<PlannedBlock> = proposal
            .blocks
            .iter()
            .map(|b| PlannedBlock {
                task_id: b.task_id,
                block: b.interval,
                scheduled_for: b.date,
            })
            .collect();
        let (report, token) = store
            .batch(AuditActor::User, clock.now, |batch| {
                PlanBlocksRepo::apply(batch, &blocks)
            })
            .map_err(|e| CliError::user(format!("could not apply the proposal: {e}")))?;
        let _ = store.recompute_urgency(clock.now, clock.today, &config.urgency);
        applied = Some((report, token));
    }

    let json = render_json(proposal, planned.mode, clock, &slugs, applied.as_ref());
    let human = render_human(
        proposal,
        planned.mode,
        clock,
        &slugs,
        apply,
        applied.as_ref(),
    );
    Ok(Output::new(human, json))
}

fn block_json(b: &ProposedBlock, clock: &Clock, slugs: &HashMap<WorkspaceId, String>) -> Value {
    json!({
        "id": b.display_id.get(),
        "ulid": b.task_id.to_string(),
        "title": b.title,
        "workspace": slugs.get(&b.workspace_id),
        "date": b.date.to_string(),
        "start": b.interval.start.to_string(),
        "end": b.interval.end.to_string(),
        "start_local": clock.hm(b.interval.start),
        "end_local": clock.hm(b.interval.end),
        "duration_min": b.duration_min(),
        "estimate_assumed": b.estimate_assumed,
        "energy": b.energy.map(energy_label),
        "off_peak": b.off_peak,
        "past_due": b.past_due,
    })
}

fn render_json(
    p: &Proposal,
    mode: &str,
    clock: &Clock,
    slugs: &HashMap<WorkspaceId, String>,
    applied: Option<&(muster_store::ApplyReport, muster_store::UndoToken)>,
) -> Value {
    json!({
        "mode": mode,
        "span": {
            "start": p.span.start.to_string(),
            "end": p.span.end().to_string(),
            "days": p.span.days,
        },
        "nothing_to_plan": p.is_empty(),
        "total_min": p.total_min(),
        "blocks": p.blocks.iter().map(|b| block_json(b, clock, slugs)).collect::<Vec<_>>(),
        "unplaced": p.unplaced.iter().map(|u| json!({
            "id": u.display_id.get(),
            "ulid": u.task_id.to_string(),
            "title": u.title,
            "workspace": slugs.get(&u.workspace_id),
            "reason": u.reason.to_string(),
            "reason_code": reason_code(&u.reason),
        })).collect::<Vec<_>>(),
        "load": p.load.iter().map(|l| json!({
            "date": l.date.to_string(),
            "workspace": l.workspace,
            "existing_min": l.existing_min,
            "proposed_min": l.proposed_min,
            "cap_min": l.cap_min,
        })).collect::<Vec<_>>(),
        "applied": applied.is_some(),
        "written": applied.map_or(0, |(r, _)| r.written),
        "outbox_enqueued": applied.map_or(0, |(r, _)| r.outbox_enqueued),
        "undo_batch_id": applied.map(|(_, t)| t.batch_id().to_owned()),
    })
}

fn render_human(
    p: &Proposal,
    mode: &str,
    clock: &Clock,
    slugs: &HashMap<WorkspaceId, String>,
    apply: bool,
    applied: Option<&(muster_store::ApplyReport, muster_store::UndoToken)>,
) -> String {
    if p.is_empty() {
        return "Nothing to plan".to_owned();
    }
    let mut out = String::new();
    let heading = if mode == "week" {
        format!(
            "Proposal · Week · {} - {}",
            p.span.start.strftime("%a %d %b"),
            p.span.end().strftime("%a %d %b %Y")
        )
    } else {
        format!("Proposal · Day · {}", p.span.start.strftime("%a %d %b %Y"))
    };
    let _ = writeln!(out, "{heading}");
    if p.blocks.is_empty() {
        let _ = writeln!(out, "  (no blocks fit)");
    } else {
        let title_w = p
            .blocks
            .iter()
            .map(|b| b.title.chars().count() + format!("#{} ", b.display_id.get()).len())
            .max()
            .unwrap_or(10)
            .clamp(10, 48);
        let day_col = if mode == "week" { "DAY     " } else { "" };
        let _ = writeln!(
            out,
            "  {day_col}{:<11}  {:<title_w$}  {:<6}  {:<10}  FLAGS",
            "TIME", "TASK", "EST", "WORKSPACE"
        );
        for b in &p.blocks {
            let day = if mode == "week" {
                format!("{:<8}", b.date.strftime("%a %d").to_string())
            } else {
                String::new()
            };
            let mut task = format!("#{} {}", b.display_id.get(), b.title);
            if task.chars().count() > title_w {
                task = task
                    .chars()
                    .take(title_w.saturating_sub(1))
                    .collect::<String>()
                    + "…";
            }
            let mut flags = Vec::new();
            if let Some(e) = b.energy {
                flags.push(energy_label(e).to_owned());
            }
            if b.off_peak {
                flags.push("off-peak".to_owned());
            }
            if b.past_due {
                flags.push("⚠ past due".to_owned());
            }
            let _ = writeln!(
                out,
                "  {day}{}-{}  {:<title_w$}  {:<6}  {:<10}  {}",
                clock.hm(b.interval.start),
                clock.hm(b.interval.end),
                task,
                b.duration_label(),
                slugs.get(&b.workspace_id).map_or("", String::as_str),
                flags.join(" ")
            );
        }
    }
    if !p.unplaced.is_empty() {
        let _ = writeln!(out, "Unplaced ({})", p.unplaced.len());
        for u in &p.unplaced {
            let _ = writeln!(out, "  #{} {} - {}", u.display_id.get(), u.title, u.reason);
        }
    }
    let loads: Vec<String> = p
        .load
        .iter()
        .filter(|l| mode == "day" || l.proposed_min > 0)
        .map(|l| {
            let day = if mode == "week" {
                format!("{} ", l.date.strftime("%a %d"))
            } else {
                String::new()
            };
            format!(
                "{day}{} {} / {}",
                l.workspace,
                format_duration_min(l.existing_min + l.proposed_min),
                format_duration_min(l.cap_min)
            )
        })
        .collect();
    if !loads.is_empty() {
        let _ = writeln!(out, "Focus cap: {}", loads.join(", "));
    }
    let total = format_duration_min(p.total_min());
    match applied {
        Some((report, _)) => {
            let mut line = format!(
                "Applied {} block{} ({total}) in one batch.",
                report.written,
                if report.written == 1 { "" } else { "s" }
            );
            if report.outbox_enqueued > 0 {
                let _ = write!(
                    line,
                    " {} queued for Google Calendar.",
                    report.outbox_enqueued
                );
            }
            let _ = write!(out, "{line}");
        }
        None if apply => {
            let _ = write!(out, "Nothing to apply.");
        }
        None => {
            let _ = write!(
                out,
                "{} block{} ({total}) proposed. Run with --apply to write them.",
                p.blocks.len(),
                if p.blocks.len() == 1 { "" } else { "s" }
            );
        }
    }
    out
}
