//! Pure proposal validator (SPEC §6.6 step 6, PL-10): every schedule — deterministic or an AI
//! re-roll — must pass these invariants before it may be accepted.

use std::collections::{HashMap, HashSet};
use std::fmt;

use jiff::civil::Date;

use super::engine::{
    cutoff_for, event_busy, existing_blocks, is_plannable_status, stored_block, task_block_minutes,
    today, workspace, ws_cap, ws_windows,
};
use super::{PlanInput, PlanSpan, ProposedBlock};
use crate::id::TaskId;
use crate::timeblock::{Interval, day_bounds, local_date, pad_interval};

/// A typed invariant violation found by [`validate_proposal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalViolation {
    /// The block references a task that does not exist (or is deleted).
    UnknownTask { task_id: TaskId },
    /// The task may not be planned (excluded status, already time-blocked).
    NotPlannable { task_id: TaskId, reason: String },
    /// More than one block for the same task (no splitting: `0..1` block per task).
    Split { task_id: TaskId, blocks: usize },
    /// Block length differs from the task's required length (partial / split placement).
    WrongDuration {
        task_id: TaskId,
        expected_min: i64,
        actual_min: i64,
    },
    /// Block shorter than `min_block_min` (or the quick-win floor).
    BelowMinBlock {
        task_id: TaskId,
        actual_min: i64,
        min_min: i64,
    },
    /// Start time not on the alignment grid.
    OffGrid { task_id: TaskId },
    /// Block date outside the plan span, in the past, or not on its stated day.
    OutsideSpan { task_id: TaskId },
    /// Block starts before `ceil_to_grid(now)` on today.
    BeforeNow { task_id: TaskId },
    /// Block not fully inside its workspace's `work_hours` on that day.
    OutsideWorkHours { task_id: TaskId },
    /// Block overlaps a busy event, an existing block, or another proposed block.
    OccupiedSlot { task_id: TaskId, with: String },
    /// Block violates `event_buffer_min` / `task_buffer_min` around an event or block.
    Buffer {
        task_id: TaskId,
        with: String,
        buffer_min: i64,
    },
    /// Workspace daily focus cap exceeded (existing + proposed task blocks).
    CapExceeded {
        workspace: String,
        date: Date,
        used_min: i64,
        cap_min: i64,
    },
    /// Dependent placed before its prerequisite ends (or prerequisite not scheduled earlier).
    DependencyOrder { task_id: TaskId, prereq_id: TaskId },
    /// Task pulled earlier than its explicit `scheduled_for` or its `defer_until`.
    TooEarly { task_id: TaskId },
}

impl fmt::Display for ProposalViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTask { task_id } => write!(f, "unknown task {task_id}"),
            Self::NotPlannable { task_id, reason } => {
                write!(f, "task {task_id} is not plannable: {reason}")
            }
            Self::Split { task_id, blocks } => {
                write!(f, "task {task_id} split into {blocks} blocks")
            }
            Self::WrongDuration {
                task_id,
                expected_min,
                actual_min,
            } => write!(
                f,
                "task {task_id} block is {actual_min}m, expected {expected_min}m (no splitting)"
            ),
            Self::BelowMinBlock {
                task_id,
                actual_min,
                min_min,
            } => write!(
                f,
                "task {task_id} block is {actual_min}m, below the {min_min}m minimum"
            ),
            Self::OffGrid { task_id } => write!(f, "task {task_id} block is off the start grid"),
            Self::OutsideSpan { task_id } => {
                write!(f, "task {task_id} block is outside the plan span")
            }
            Self::BeforeNow { task_id } => write!(f, "task {task_id} block starts in the past"),
            Self::OutsideWorkHours { task_id } => {
                write!(f, "task {task_id} block is outside work hours")
            }
            Self::OccupiedSlot { task_id, with } => {
                write!(f, "task {task_id} block overlaps {with}")
            }
            Self::Buffer {
                task_id,
                with,
                buffer_min,
            } => write!(
                f,
                "task {task_id} block violates the {buffer_min}m buffer around {with}"
            ),
            Self::CapExceeded {
                workspace,
                date,
                used_min,
                cap_min,
            } => write!(
                f,
                "{workspace} on {date}: {used_min}m planned exceeds the {cap_min}m focus cap"
            ),
            Self::DependencyOrder { task_id, prereq_id } => write!(
                f,
                "task {task_id} is scheduled before its prerequisite {prereq_id} finishes"
            ),
            Self::TooEarly { task_id } => write!(
                f,
                "task {task_id} is scheduled before its scheduled_for / defer date"
            ),
        }
    }
}

/// Validate a candidate schedule against every planner invariant (free slots, buffers,
/// `work_hours`, daily focus cap, dependency order, no splitting / minimum block size).
///
/// Returns `Ok(())` when the schedule is acceptable, otherwise every violation found.
#[allow(clippy::too_many_lines)]
pub fn validate_proposal(
    input: &PlanInput<'_>,
    span: PlanSpan,
    blocks: &[ProposedBlock],
) -> Result<(), Vec<ProposalViolation>> {
    let cfg = input.config;
    let mut out = Vec::new();
    let today = today(input);
    let span_dates: HashSet<Date> = span.dates().collect();
    let grid = i64::from(cfg.grid_min.max(1));
    let event_buffer = i64::from(cfg.event_buffer_min);
    let task_buffer = i64::from(cfg.task_buffer_min);
    let tasks: HashMap<TaskId, &crate::task::Task> =
        input.tasks.iter().map(|t| (t.id, t)).collect();
    let existing = existing_blocks(input.tasks);

    let mut counts: HashMap<TaskId, usize> = HashMap::new();
    for b in blocks {
        *counts.entry(b.task_id).or_default() += 1;
    }
    let mut split_reported: HashSet<TaskId> = HashSet::new();
    let proposed_by_task: HashMap<TaskId, &ProposedBlock> =
        blocks.iter().map(|b| (b.task_id, b)).collect();

    for (idx, b) in blocks.iter().enumerate() {
        let id = b.task_id;
        let Some(task) = tasks.get(&id).copied().filter(|t| !t.is_deleted()) else {
            out.push(ProposalViolation::UnknownTask { task_id: id });
            continue;
        };
        if counts[&id] > 1 && split_reported.insert(id) {
            out.push(ProposalViolation::Split {
                task_id: id,
                blocks: counts[&id],
            });
        }
        if !is_plannable_status(task.status) {
            out.push(ProposalViolation::NotPlannable {
                task_id: id,
                reason: format!("status {}", task.status.as_str()),
            });
        } else if task.start_at.is_some() {
            out.push(ProposalViolation::NotPlannable {
                task_id: id,
                reason: "already time-blocked".to_owned(),
            });
        }

        // Size: no splitting, minimum block.
        let expected = task_block_minutes(task, input);
        let actual = b.interval.duration_min();
        let floor = if expected < i64::from(cfg.min_block_min) {
            i64::from(cfg.quick_win_min)
        } else {
            i64::from(cfg.min_block_min)
        };
        if actual < floor {
            out.push(ProposalViolation::BelowMinBlock {
                task_id: id,
                actual_min: actual,
                min_min: floor,
            });
        } else if actual != expected {
            out.push(ProposalViolation::WrongDuration {
                task_id: id,
                expected_min: expected,
                actual_min: actual,
            });
        }

        // Grid alignment.
        let secs = b.interval.start.as_second();
        if secs.rem_euclid(grid * 60) != 0 || b.interval.start.subsec_nanosecond() != 0 {
            out.push(ProposalViolation::OffGrid { task_id: id });
        }

        // Day / span / now.
        let date = local_date(b.interval.start, &input.tz);
        let in_day = day_bounds(date, &input.tz).is_ok_and(|d| b.interval.end <= d.end);
        if date != b.date || !span_dates.contains(&date) || date < today || !in_day {
            out.push(ProposalViolation::OutsideSpan { task_id: id });
        }
        if let Some(cut) = cutoff_for(input, date)
            && b.interval.start < cut
        {
            out.push(ProposalViolation::BeforeNow { task_id: id });
        }
        if task
            .scheduled_for
            .is_some_and(|s| s > date && s > span.start)
            || task.defer_until.is_some_and(|d| d > b.interval.start)
        {
            out.push(ProposalViolation::TooEarly { task_id: id });
        }

        // Work hours of the task's own workspace.
        let ws = workspace(input, task.workspace_id);
        let inside = ws.is_some_and(|ws| {
            ws_windows(input, ws, date)
                .iter()
                .any(|w| w.start <= b.interval.start && b.interval.end <= w.end)
        });
        if !inside {
            out.push(ProposalViolation::OutsideWorkHours { task_id: id });
        }

        // Busy events (+ event buffer).
        for ev in event_busy(input, date) {
            if b.interval.overlaps(&ev.raw) {
                out.push(ProposalViolation::OccupiedSlot {
                    task_id: id,
                    with: format!("event `{}`", ev.title),
                });
            } else if b.interval.overlaps(&ev.padded) {
                out.push(ProposalViolation::Buffer {
                    task_id: id,
                    with: format!("event `{}`", ev.title),
                    buffer_min: event_buffer,
                });
            }
        }
        // Existing task blocks (+ task buffer).
        for e in existing.iter().filter(|e| e.task_id != id) {
            check_block_pair(
                &mut out,
                id,
                b.interval,
                e.interval,
                &format!("block `{}`", e.title),
                task_buffer,
            );
        }
        // Other proposed blocks (each pair reported once).
        for other in blocks.iter().skip(idx + 1).filter(|o| o.task_id != id) {
            check_block_pair(
                &mut out,
                id,
                b.interval,
                other.interval,
                &format!("proposed block `{}`", other.title),
                task_buffer,
            );
        }

        // Dependencies: every open prerequisite must finish (plus buffer) before this starts.
        for dep in &task.depends_on {
            let Some(p) = tasks.get(dep) else { continue };
            if p.is_deleted() || !p.status.is_open() {
                continue;
            }
            let prereq_end = proposed_by_task
                .get(dep)
                .map(|pb| pb.interval.end)
                .or_else(|| stored_block(p).map(|iv| iv.end));
            let ok = prereq_end.is_some_and(|end| {
                crate::timeblock::add_minutes(end, task_buffer).unwrap_or(end) <= b.interval.start
            });
            if !ok {
                out.push(ProposalViolation::DependencyOrder {
                    task_id: id,
                    prereq_id: *dep,
                });
            }
        }
    }

    // Daily focus caps (only ws-days that receive proposed blocks).
    let mut proposed_load: HashMap<(crate::id::WorkspaceId, Date), i64> = HashMap::new();
    for b in blocks {
        if let Some(t) = tasks.get(&b.task_id) {
            let date = local_date(b.interval.start, &input.tz);
            *proposed_load.entry((t.workspace_id, date)).or_default() += b.interval.duration_min();
        }
    }
    let mut keys: Vec<_> = proposed_load.keys().copied().collect();
    keys.sort_by_key(|(ws, d)| (*d, *ws));
    for (ws_id, date) in keys {
        let Some(ws) = workspace(input, ws_id) else {
            continue;
        };
        let Some(cap) = ws_cap(ws, date) else {
            continue;
        };
        let Ok(day) = day_bounds(date, &input.tz) else {
            continue;
        };
        let existing_min: i64 = existing
            .iter()
            .filter(|e| {
                e.workspace_id == ws_id
                    && e.interval.start >= day.start
                    && e.interval.start < day.end
            })
            .map(|e| e.interval.duration_min())
            .sum();
        let used = existing_min + proposed_load[&(ws_id, date)];
        if used > cap {
            out.push(ProposalViolation::CapExceeded {
                workspace: ws.slug.clone(),
                date,
                used_min: used,
                cap_min: cap,
            });
        }
    }

    if out.is_empty() { Ok(()) } else { Err(out) }
}

fn check_block_pair(
    out: &mut Vec<ProposalViolation>,
    task_id: TaskId,
    a: Interval,
    b: Interval,
    with: &str,
    buffer: i64,
) {
    if a.overlaps(&b) {
        out.push(ProposalViolation::OccupiedSlot {
            task_id,
            with: with.to_owned(),
        });
    } else if buffer > 0 && a.overlaps(&pad_interval(b, buffer, buffer)) {
        out.push(ProposalViolation::Buffer {
            task_id,
            with: with.to_owned(),
            buffer_min: buffer,
        });
    }
}
