//! Planner AI re-roll (`plan`, `high` effort, 90 s timeout, JSON schema; SPEC §6.6, §10.1).
//!
//! The deterministic [`Proposal`] is always computed first. The re-roll sends the proposal's
//! *eligible* part only:
//!
//! - candidate tasks (placed and unplaced) of eligible workspaces, with their required block
//!   length, due, priority, dependencies and current slot;
//! - eligible work hours and focus caps for every day of the span;
//! - every block of an excluded workspace (deterministic proposal blocks and existing time
//!   blocks) as an opaque `"Busy"` interval (start / end only); excluded `blocks_planner`
//!   calendar events reach the payload as `"Busy"` through the privacy guard;
//! - `x`-rejected tasks never appear (the planner already dropped them, and [`decode`] refuses
//!   any reference to them).
//!
//! [`decode`] rebuilds a full proposal from the reply: the excluded workspaces' deterministic
//! blocks stay pinned, the AI blocks replace the eligible ones, and the result must pass
//! [`muster_core::validate_proposal`]. Any schema error, unknown / excluded / rejected task,
//! dropped block or invariant violation is a [`PlanRejection`]: the caller keeps the
//! deterministic proposal and mutates nothing.

use std::collections::{HashMap, HashSet};
use std::fmt;

use jiff::Timestamp;
use jiff::civil::DateTime;
use muster_core::timeblock::{Interval, local_date};
use muster_core::{
    PlanInput, PlanSpan, Proposal, ProposalViolation, ProposedBlock, Task, TaskId, UnplacedReason,
    WorkspaceId, validate_proposal,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::require_stop;
use crate::AiError;
use crate::json::parse_structured;
use crate::privacy::{Scope, redact_text};
use crate::session::Prompt;
use crate::wire::ChatResponse;

/// Schema name sent with the request.
pub const SCHEMA_NAME: &str = "muster_plan";

/// Everything a re-roll needs (the same planner input the deterministic proposal used).
#[derive(Clone, Copy)]
pub struct PlanContext<'a, 'b> {
    pub input: &'a PlanInput<'b>,
    pub span: PlanSpan,
    /// The deterministic proposal (after `x` rejections).
    pub proposal: &'a Proposal,
    /// The prepared call's scope (eligible workspaces and their names).
    pub scope: &'a Scope,
}

/// A task the AI may (re)place.
#[derive(Debug, Clone, PartialEq)]
struct Candidate<'a> {
    task: &'a Task,
    minutes: i64,
    /// The deterministic block, when the planner placed it.
    placed: Option<&'a ProposedBlock>,
    unplaced: Option<&'a UnplacedReason>,
}

fn reason_code(r: &UnplacedReason) -> &'static str {
    match r {
        UnplacedReason::CapReached { .. } => "cap_reached",
        UnplacedReason::NoFreeSlot => "no_free_slot",
        UnplacedReason::TooLarge { .. } => "too_large",
        UnplacedReason::BlockedBy { .. } => "blocked_by",
    }
}

impl<'a> PlanContext<'a, '_> {
    fn eligible(&self) -> HashSet<WorkspaceId> {
        self.scope.included_ids()
    }

    fn task(&self, id: TaskId) -> Option<&'a Task> {
        self.input
            .tasks
            .iter()
            .find(|t| t.id == id && !t.is_deleted())
    }

    fn block_minutes(&self, task: &Task) -> i64 {
        let cfg = self.input.config;
        let est = task
            .estimate_min
            .map_or(i64::from(cfg.default_estimate_min), |e| i64::from(e).max(1));
        cfg.block_minutes(est)
    }

    /// Eligible candidates keyed by display id (placed first, then unplaced).
    fn candidates(&self) -> Vec<Candidate<'a>> {
        let eligible = self.eligible();
        let mut out = Vec::new();
        for b in &self.proposal.blocks {
            if let Some(task) = self.task(b.task_id)
                && eligible.contains(&task.workspace_id)
                && !self.input.rejected.contains(&task.id)
            {
                out.push(Candidate {
                    task,
                    minutes: b.duration_min(),
                    placed: Some(b),
                    unplaced: None,
                });
            }
        }
        for u in &self.proposal.unplaced {
            if let Some(task) = self.task(u.task_id)
                && eligible.contains(&task.workspace_id)
                && !self.input.rejected.contains(&task.id)
            {
                out.push(Candidate {
                    task,
                    minutes: self.block_minutes(task),
                    placed: None,
                    unplaced: Some(&u.reason),
                });
            }
        }
        out
    }

    /// Tasks to put in the privacy payload (the candidate tasks only).
    #[must_use]
    pub fn payload_tasks(&self) -> Vec<Task> {
        self.candidates()
            .into_iter()
            .map(|c| c.task.clone())
            .collect()
    }

    fn local(&self, ts: Timestamp) -> String {
        ts.to_zoned_datetime(self.input.tz.clone())
            .datetime()
            .strftime("%Y-%m-%dT%H:%M")
            .to_string()
    }

    fn in_span(&self, iv: Interval) -> bool {
        let start = local_date(iv.start, &self.input.tz);
        let end = local_date(iv.end, &self.input.tz);
        end >= self.span.start && start <= self.span.end()
    }

    /// Blocks of excluded workspaces in the span (pinned proposal blocks + existing blocks).
    fn busy(&self) -> Vec<Value> {
        let eligible = self.eligible();
        let mut ivs: Vec<Interval> = self
            .proposal
            .blocks
            .iter()
            .filter(|b| !eligible.contains(&b.workspace_id))
            .map(|b| b.interval)
            .collect();
        for t in self.input.tasks.iter().filter(|t| !t.is_deleted()) {
            if eligible.contains(&t.workspace_id) {
                continue;
            }
            if let Some(iv) = existing(t)
                && self.in_span(iv)
            {
                ivs.push(iv);
            }
        }
        ivs.sort_by_key(|iv| iv.start);
        ivs.into_iter()
            .map(|iv| json!({"title": "Busy", "start": self.local(iv.start), "end": self.local(iv.end)}))
            .collect()
    }
}

fn existing(t: &Task) -> Option<Interval> {
    let start = t.start_at?;
    let end = t.end_at?;
    Interval::new(start, end).ok()
}

/// The tasks of a proposal (placed and unplaced; `x`-rejected tasks are never in it): what
/// callers pass to `prepare`, whose privacy guard then drops the excluded workspaces' tasks.
#[must_use]
pub fn proposal_tasks(proposal: &Proposal, tasks: &[Task]) -> Vec<Task> {
    let ids: HashSet<TaskId> = proposal
        .blocks
        .iter()
        .map(|b| b.task_id)
        .chain(proposal.unplaced.iter().map(|u| u.task_id))
        .collect();
    tasks
        .iter()
        .filter(|t| ids.contains(&t.id) && !t.is_deleted())
        .cloned()
        .collect()
}

/// JSON schema of the reply (all fields required; see [`super::parse::schema`]).
#[must_use]
pub fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["blocks", "rationale"],
        "properties": {
            "blocks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "start", "end"],
                    "properties": {
                        "id": { "type": "integer", "description": "Task id from the request" },
                        "start": { "type": "string", "description": "YYYY-MM-DDTHH:MM local" },
                        "end": { "type": "string", "description": "YYYY-MM-DDTHH:MM local" }
                    }
                }
            },
            "rationale": { "type": "string", "description": "One or two sentences" }
        }
    })
}

/// Stable prompt part (question added with [`question`]).
#[must_use]
pub fn prompt() -> Prompt {
    Prompt {
        system: format!("{} JSON shape: {}", SYSTEM, schema()),
        question: String::new(),
        schema: Some((SCHEMA_NAME.to_owned(), schema())),
        max_tokens: 2000,
    }
}

const SYSTEM: &str = "You are Muster's day planner. Revise the proposed schedule of time blocks for \
                 the listed tasks. Hard rules: one block per task with exactly its `minutes`; \
                 blocks start on the grid; stay inside the task's workspace work hours on that \
                 day; respect the daily focus cap; never overlap events, `Busy` intervals, \
                 existing blocks or each other, keeping the buffers; a task starts only after \
                 every listed prerequisite ends; never schedule before `now`. Keep every task \
                 that the proposal already placed; you may add unplaced tasks when they fit. \
                 Use only task ids from the request. Reply with JSON only.";

/// The volatile request: span, rules, work hours, candidates, existing blocks and `Busy`.
#[must_use]
pub fn question(ctx: &PlanContext<'_, '_>) -> String {
    let cfg = ctx.input.config;
    let tz = &ctx.input.tz;
    let names: HashMap<WorkspaceId, &str> = ctx
        .scope
        .included
        .iter()
        .map(|e| (e.id, e.name.as_str()))
        .collect();
    let cands = ctx.candidates();
    let ids: HashMap<TaskId, u64> = cands
        .iter()
        .map(|c| (c.task.id, c.task.display_id.get()))
        .collect();

    let mut hours = Vec::new();
    for date in ctx.span.dates() {
        for pw in ctx.input.workspaces.iter() {
            let Some(name) = names.get(&pw.id) else {
                continue;
            };
            if let Some(day) = pw.work_hours.for_weekday(date.weekday()) {
                hours.push(json!({
                    "workspace": redact_text(name),
                    "date": date.to_string(),
                    "windows": day.windows.iter()
                        .map(|w| format!("{}-{}", w.start.strftime("%H:%M"), w.end.strftime("%H:%M")))
                        .collect::<Vec<_>>(),
                    "focus_cap_min": day.daily_focus_cap_min,
                }));
            }
        }
    }

    let tasks: Vec<Value> = cands
        .iter()
        .map(|c| {
            let t = c.task;
            let deps: Vec<u64> = t
                .depends_on
                .iter()
                .filter_map(|d| ids.get(d).copied())
                .collect();
            json!({
                "id": t.display_id.get(),
                "title": redact_text(&t.title),
                "workspace": names.get(&t.workspace_id).map(|n| redact_text(n)),
                "minutes": c.minutes,
                "priority": t.priority.level(),
                "due": t.due_at.map(|d| ctx.local(d)),
                "depends_on": deps,
                "proposed": c.placed.map(|b| json!({"start": ctx.local(b.interval.start), "end": ctx.local(b.interval.end)})),
                "unplaced_reason": c.unplaced.map(reason_code),
            })
        })
        .collect();

    let eligible = ctx.eligible();
    let mut existing_blocks: Vec<Value> = Vec::new();
    for t in ctx.input.tasks.iter().filter(|t| !t.is_deleted()) {
        if !eligible.contains(&t.workspace_id) || ids.contains_key(&t.id) {
            continue;
        }
        if let Some(iv) = existing(t)
            && ctx.in_span(iv)
        {
            existing_blocks.push(json!({
                "title": redact_text(&t.title),
                "start": ctx.local(iv.start),
                "end": ctx.local(iv.end),
            }));
        }
    }

    let body = json!({
        "timezone": tz.iana_name().unwrap_or("local"),
        "now": ctx.local(ctx.input.now),
        "span": { "start": ctx.span.start.to_string(), "days": ctx.span.days },
        "rules": {
            "grid_min": cfg.grid_min,
            "event_buffer_min": cfg.event_buffer_min,
            "task_buffer_min": cfg.task_buffer_min,
            "min_block_min": cfg.min_block_min,
            "quick_win_min": cfg.quick_win_min,
            "no_splitting": true,
        },
        "work_hours": hours,
        "tasks": tasks,
        "existing_blocks": existing_blocks,
        "busy": ctx.busy(),
    });
    format!("Revise this proposal (JSON only):\n{body}")
}

#[derive(Debug, Deserialize)]
struct RawPlan {
    blocks: Vec<RawBlock>,
    #[serde(default)]
    rationale: String,
}

#[derive(Debug, Deserialize)]
struct RawBlock {
    id: i64,
    start: String,
    end: String,
}

/// A validated AI re-roll.
#[derive(Debug, Clone, PartialEq)]
pub struct Revised {
    pub proposal: Proposal,
    pub rationale: String,
}

/// Why an AI plan was not used (the deterministic proposal is kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRejection {
    /// Refusal, truncation or schema error.
    Reply(AiError),
    /// Unknown, excluded or `x`-rejected task id.
    UnknownTask(i64),
    /// The same task appears twice.
    Duplicate(u64),
    /// A deterministically placed task is missing from the reply.
    Dropped(u64),
    /// Unparseable or reversed time.
    BadTime(String),
    /// `validate_proposal` violations, plus a readable summary (`#id` instead of ULIDs).
    Invalid(Vec<ProposalViolation>, String),
}

impl fmt::Display for PlanRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reply(e) => write!(f, "{e}"),
            Self::UnknownTask(id) => write!(f, "it references unknown or excluded task #{id}"),
            Self::Duplicate(id) => write!(f, "it places #{id} twice"),
            Self::Dropped(id) => write!(f, "it dropped #{id}, which the proposal placed"),
            Self::BadTime(t) => write!(f, "invalid time `{t}`"),
            Self::Invalid(_, summary) => f.write_str(summary),
        }
    }
}

impl From<AiError> for PlanRejection {
    fn from(e: AiError) -> Self {
        Self::Reply(e)
    }
}

fn parse_local(ctx: &PlanContext<'_, '_>, raw: &str) -> Result<Timestamp, PlanRejection> {
    raw.trim()
        .parse::<DateTime>()
        .ok()
        .and_then(|dt| dt.to_zoned_datetime(ctx.input.tz.clone()).ok())
        .map(|z| z.timestamp())
        .ok_or_else(|| PlanRejection::BadTime(raw.to_owned()))
}

/// Decode, rebuild and validate an AI plan.
pub fn decode(ctx: &PlanContext<'_, '_>, resp: &ChatResponse) -> Result<Revised, PlanRejection> {
    let raw: RawPlan = parse_structured(require_stop(resp)?)?;
    let cands = ctx.candidates();
    let by_display: HashMap<u64, &Candidate<'_>> =
        cands.iter().map(|c| (c.task.display_id.get(), c)).collect();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut ai_blocks: Vec<ProposedBlock> = Vec::new();
    for b in &raw.blocks {
        let c = u64::try_from(b.id)
            .ok()
            .and_then(|id| by_display.get(&id))
            .ok_or(PlanRejection::UnknownTask(b.id))?;
        let id = c.task.display_id.get();
        if !seen.insert(id) {
            return Err(PlanRejection::Duplicate(id));
        }
        let start = parse_local(ctx, &b.start)?;
        let end = parse_local(ctx, &b.end)?;
        let interval = Interval::new(start, end)
            .map_err(|_| PlanRejection::BadTime(format!("{} - {}", b.start, b.end)))?;
        let t = c.task;
        ai_blocks.push(ProposedBlock {
            task_id: t.id,
            display_id: t.display_id,
            title: t.title.clone(),
            workspace_id: t.workspace_id,
            date: local_date(start, &ctx.input.tz),
            interval,
            estimate_assumed: c
                .placed
                .map_or(t.estimate_min.is_none(), |p| p.estimate_assumed),
            off_peak: false,
            past_due: t.due_has_time && t.due_at.is_some_and(|d| end > d),
            energy: t.energy,
            effective_urgency: c.placed.map_or(t.urgency, |p| p.effective_urgency),
        });
    }
    if let Some(c) = cands
        .iter()
        .find(|c| c.placed.is_some() && !seen.contains(&c.task.display_id.get()))
    {
        return Err(PlanRejection::Dropped(c.task.display_id.get()));
    }
    let eligible = ctx.eligible();
    let mut blocks: Vec<ProposedBlock> = ctx
        .proposal
        .blocks
        .iter()
        .filter(|b| !eligible.contains(&b.workspace_id))
        .cloned()
        .collect();
    blocks.extend(ai_blocks);
    blocks.sort_by(|a, b| {
        a.interval
            .start
            .cmp(&b.interval.start)
            .then(a.display_id.get().cmp(&b.display_id.get()))
    });
    validate_proposal(ctx.input, ctx.span, &blocks).map_err(|v| {
        let mut first: Vec<String> = v.iter().take(2).map(ToString::to_string).collect();
        for s in &mut first {
            for t in ctx.input.tasks {
                let id = t.id.to_string();
                if s.contains(&id) {
                    *s = s.replace(&id, &format!("#{}", t.display_id.get()));
                }
            }
        }
        let mut summary = first.join("; ");
        if v.len() > 2 {
            summary.push_str(&format!(" (+{} more)", v.len() - 2));
        }
        PlanRejection::Invalid(v, summary)
    })?;

    let placed: HashSet<TaskId> = blocks.iter().map(|b| b.task_id).collect();
    let unplaced = ctx
        .proposal
        .unplaced
        .iter()
        .filter(|u| !placed.contains(&u.task_id))
        .cloned()
        .collect();
    let mut load = ctx.proposal.load.clone();
    for l in &mut load {
        l.proposed_min = blocks
            .iter()
            .filter(|b| b.workspace_id == l.workspace_id && b.date == l.date)
            .map(ProposedBlock::duration_min)
            .sum();
    }
    Ok(Revised {
        proposal: Proposal {
            span: ctx.span,
            blocks,
            unplaced,
            load,
        },
        rationale: super::clean_line(&raw.rationale),
    })
}
