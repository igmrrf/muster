//! Task-first greedy placement engine (SPEC §6.6 steps 1–5) plus helpers shared with the
//! validator.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use jiff::civil::{Date, Time};
use jiff::{Timestamp, ToSpan};

use super::{
    DayLoad, PlanInput, PlanSpan, PlanWorkspace, Proposal, ProposedBlock, UnplacedReason,
    UnplacedTask,
};
use crate::entities::Event;
use crate::id::{TaskId, WorkspaceId};
use crate::status::TaskStatus;
use crate::task::{Energy, Task};
use crate::timeblock::{
    Interval, add_minutes, ceil_to_minutes, day_bounds, local_date, local_ts, pad_interval,
    subtract_busy, work_windows_for_day,
};

// ---------------------------------------------------------------------------
// Shared helpers (also used by `validate`)
// ---------------------------------------------------------------------------

/// Local "today" for the injected clock.
pub(super) fn today(input: &PlanInput<'_>) -> Date {
    local_date(input.now, &input.tz)
}

/// `ceil_to_grid(now)` when planning today (never place in the past), else `None`.
pub(super) fn cutoff_for(input: &PlanInput<'_>, date: Date) -> Option<Timestamp> {
    (date == today(input)).then(|| {
        ceil_to_minutes(input.now, i64::from(input.config.grid_min.max(1))).unwrap_or(input.now)
    })
}

/// Stored statuses that may be planned (`inbox`/`waiting`/`someday`/`done`/`cancelled` never).
pub(super) const fn is_plannable_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Todo | TaskStatus::Next | TaskStatus::InProgress
    )
}

/// `(estimate, assumed)` — missing estimates use `default_estimate_min` (`~30m?`).
pub(super) fn task_estimate(task: &Task, input: &PlanInput<'_>) -> (i64, bool) {
    task.estimate_min.map_or_else(
        || (i64::from(input.config.default_estimate_min), true),
        |e| (i64::from(e).max(1), false),
    )
}

/// Required block length for `task` (quick wins floored, otherwise the full estimate).
pub(super) fn task_block_minutes(task: &Task, input: &PlanInput<'_>) -> i64 {
    input.config.block_minutes(task_estimate(task, input).0)
}

/// Resolved planning workspace for an id.
pub(super) fn workspace<'a>(
    input: &'a PlanInput<'_>,
    id: WorkspaceId,
) -> Option<&'a PlanWorkspace> {
    input.workspaces.iter().find(|w| w.id == id)
}

/// Daily focus cap (minutes) of `ws` on `date`; `None` on days without work hours.
pub(super) fn ws_cap(ws: &PlanWorkspace, date: Date) -> Option<i64> {
    ws.work_hours
        .for_weekday(date.weekday())
        .map(|s| i64::from(s.daily_focus_cap_min))
}

/// Work windows of `ws` on `date`.
pub(super) fn ws_windows(input: &PlanInput<'_>, ws: &PlanWorkspace, date: Date) -> Vec<Interval> {
    work_windows_for_day(&ws.work_hours, date, &input.tz)
}

/// An existing task time block (counts as busy and toward its workspace's focus cap).
#[derive(Debug, Clone)]
pub(super) struct ExistingBlock {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub title: String,
    pub interval: Interval,
}

/// Interval of a stored task block (`start_at..end_at`, else estimate / 30 min).
pub(super) fn stored_block(task: &Task) -> Option<Interval> {
    let start = task.start_at?;
    let end = task
        .end_at
        .or_else(|| add_minutes(start, i64::from(task.estimate_min.unwrap_or(30).max(15))).ok())?;
    Interval::new(start, end).ok()
}

/// Every non-deleted, non-cancelled task that already has a time block.
pub(super) fn existing_blocks(tasks: &[Task]) -> Vec<ExistingBlock> {
    tasks
        .iter()
        .filter(|t| !t.is_deleted() && t.status != TaskStatus::Cancelled)
        .filter_map(|t| {
            stored_block(t).map(|interval| ExistingBlock {
                task_id: t.id,
                workspace_id: t.workspace_id,
                title: t.title.clone(),
                interval,
            })
        })
        .collect()
}

/// Civil `[first, end)` dates covered by an all-day event. Events stored at local midnight use
/// local dates; events stored at UTC midnight (provider date-only values) use UTC dates.
pub(super) fn all_day_dates(ev: &Event, input: &PlanInput<'_>) -> (Date, Date) {
    crate::timeblock::all_day_dates(ev.start, ev.end, &input.tz)
}

/// A busy calendar interval on a day: raw event span and its buffered span.
#[derive(Debug, Clone)]
pub(super) struct EventBusy {
    pub title: String,
    pub raw: Interval,
    pub padded: Interval,
}

/// `blocks_planner` events (all workspaces) that make time busy on `date`. Transparent and
/// cancelled events never block; an opaque all-day event blocks the whole day.
pub(super) fn event_busy(input: &PlanInput<'_>, date: Date) -> Vec<EventBusy> {
    let Ok(day) = day_bounds(date, &input.tz) else {
        return Vec::new();
    };
    let buffer = i64::from(input.config.event_buffer_min);
    let mut out = Vec::new();
    for ev in input.events {
        if !ev.blocks_time() {
            continue;
        }
        if ev.all_day {
            let (first, end) = all_day_dates(ev, input);
            if first <= date && date < end {
                out.push(EventBusy {
                    title: ev.title.clone(),
                    raw: day,
                    padded: day,
                });
            }
            continue;
        }
        let Ok(raw) = Interval::new(ev.start, ev.end) else {
            continue;
        };
        let padded = pad_interval(raw, buffer, buffer);
        if padded.overlaps(&day) {
            out.push(EventBusy {
                title: ev.title.clone(),
                raw,
                padded,
            });
        }
    }
    out
}

/// Local wall-clock interval `[start, end)` on `date`.
pub(super) fn wall_interval(
    input: &PlanInput<'_>,
    date: Date,
    band: (Time, Time),
) -> Option<Interval> {
    let start = local_ts(date, band.0, &input.tz).ok()?;
    let end = local_ts(date, band.1, &input.tz).ok()?;
    Interval::new(start, end).ok()
}

/// Whether `task` is a candidate for the plan horizon (status, context, rejection, deferral and
/// PL-03 inclusion rules). Dependency resolution happens afterwards.
fn is_candidate(
    input: &PlanInput<'_>,
    task: &Task,
    today: Date,
    horizon_end: Date,
    lookahead_end: Date,
) -> bool {
    if task.is_deleted()
        || !is_plannable_status(task.status)
        || task.start_at.is_some()
        || input.rejected.contains(&task.id)
    {
        return false;
    }
    if let Some(ctx) = &input.context
        && !ctx.contains(&task.workspace_id)
    {
        return false;
    }
    if let Some(defer) = task.defer_until
        && local_date(defer, &input.tz) > horizon_end
    {
        return false;
    }
    let due_date = task.due_at.map(|d| local_date(d, &input.tz));
    task.status == TaskStatus::InProgress
        || task.status == TaskStatus::Next
        || due_date.is_some_and(|d| d < today || d <= lookahead_end)
        || task.scheduled_for.is_some_and(|s| s <= horizon_end)
}

fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(days.days()).unwrap_or(date)
}

// ---------------------------------------------------------------------------
// Slot search
// ---------------------------------------------------------------------------

/// Earliest start in `free` at or after `not_before`, aligned to the grid, that fits `dur`
/// minutes, optionally starting inside `band` and finishing by `deadline`.
fn find_slot(
    free: &[Interval],
    dur: i64,
    not_before: Option<Timestamp>,
    band: Option<Interval>,
    deadline: Option<Timestamp>,
    grid: i64,
) -> Option<Interval> {
    for slot in free {
        let mut start = slot.start;
        if let Some(nb) = not_before {
            start = start.max(nb);
        }
        if let Some(b) = band {
            start = start.max(b.start);
        }
        let Ok(start) = ceil_to_minutes(start, grid) else {
            continue;
        };
        if let Some(b) = band
            && start >= b.end
        {
            continue;
        }
        let Ok(end) = add_minutes(start, dur) else {
            continue;
        };
        if end > slot.end {
            continue;
        }
        if let Some(dl) = deadline
            && end > dl
        {
            // Later slots finish even later.
            return None;
        }
        return Some(Interval { start, end });
    }
    None
}

/// Placement outcome flags.
struct Placement {
    interval: Interval,
    off_peak: bool,
    past_due: bool,
}

/// PL-08 preference order: matching band (+ deadline), any band before the deadline, then the
/// earliest slot anywhere (`off-peak` / `⚠ past due` flags).
fn place_with_preferences(
    input: &PlanInput<'_>,
    task: &Task,
    date: Date,
    free: &[Interval],
    dur: i64,
    not_before: Option<Timestamp>,
) -> Option<Placement> {
    let grid = i64::from(input.config.grid_min.max(1));
    let band = task
        .energy
        .and_then(|e| wall_interval(input, date, input.config.band(e)));
    let deadline = task.due_at.filter(|_| task.due_has_time);
    let in_band = |iv: &Interval| band.is_none_or(|b| iv.start >= b.start && iv.start < b.end);
    let flags = |iv: Interval, past_due: bool| Placement {
        interval: iv,
        off_peak: task.energy.is_some() && !in_band(&iv),
        past_due,
    };
    if let Some(dl) = deadline {
        if let Some(iv) = find_slot(free, dur, not_before, band, Some(dl), grid) {
            return Some(flags(iv, false));
        }
        if let Some(iv) = find_slot(free, dur, not_before, None, Some(dl), grid) {
            return Some(flags(iv, false));
        }
        if let Some(iv) = find_slot(free, dur, not_before, band, None, grid) {
            return Some(flags(iv, true));
        }
        return find_slot(free, dur, not_before, None, None, grid).map(|iv| flags(iv, true));
    }
    if let Some(iv) = find_slot(free, dur, not_before, band, None, grid) {
        return Some(flags(iv, false));
    }
    find_slot(free, dur, not_before, None, None, grid).map(|iv| flags(iv, false))
}

// ---------------------------------------------------------------------------
// Planner
// ---------------------------------------------------------------------------

struct Cand<'t> {
    task: &'t Task,
    estimate_assumed: bool,
    dur: i64,
    /// Prerequisites that are themselves in the pool (placed first).
    prereqs: Vec<TaskId>,
    /// Earliest start from already-blocked prerequisites (`end + task_buffer`) and `defer_until`.
    fixed_not_before: Option<Timestamp>,
    /// First day the task may be placed (explicit future `scheduled_for`, deferral date).
    earliest_day: Option<Date>,
    eff: f64,
}

/// Per-day mutable planning state.
struct DayState {
    date: Date,
    cutoff: Option<Timestamp>,
    events: Vec<Interval>,
    existing: Vec<Interval>,
    proposed: Vec<Interval>,
    used: HashMap<WorkspaceId, i64>,
}

fn rank(a: &Cand<'_>, b: &Cand<'_>) -> Ordering {
    b.eff
        .total_cmp(&a.eff)
        .then_with(|| b.task.urgency.total_cmp(&a.task.urgency))
        .then_with(|| a.task.display_id.cmp(&b.task.display_id))
}

/// Run the deterministic planner over `span` (Day = 1 day, Week = 7 days; past days skipped).
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn plan(input: &PlanInput<'_>, span: PlanSpan) -> Proposal {
    let cfg = input.config;
    let today = today(input);
    let days: Vec<Date> = span.dates().filter(|d| *d >= today).collect();
    let horizon_end = span.end();
    let lookahead_end = add_days(horizon_end, i64::from(cfg.lookahead_days));
    let task_buffer = i64::from(cfg.task_buffer_min);
    let by_id: HashMap<TaskId, &Task> = input.tasks.iter().map(|t| (t.id, t)).collect();
    let existing = existing_blocks(input.tasks);

    // 1. Candidate pool (PL-03).
    let mut pool: Vec<&Task> = if days.is_empty() {
        Vec::new()
    } else {
        input
            .tasks
            .iter()
            .filter(|t| is_candidate(input, t, today, horizon_end, lookahead_end))
            .collect()
    };

    // 2. Drop derived-blocked tasks whose open prerequisites are neither time-blocked nor in
    //    the pool (fixpoint: excluding a task can exclude its dependents).
    loop {
        let ids: HashSet<TaskId> = pool.iter().map(|t| t.id).collect();
        let before = pool.len();
        pool.retain(|t| {
            t.depends_on.iter().all(|dep| match by_id.get(dep) {
                None => true,
                Some(p) if p.is_deleted() || !p.status.is_open() => true,
                Some(p) if p.start_at.is_some() => true,
                Some(p) => ids.contains(&p.id),
            })
        });
        if pool.len() == before {
            break;
        }
    }
    let pool_ids: HashSet<TaskId> = pool.iter().map(|t| t.id).collect();

    // 3. Candidate records + topological order (Kahn); cycle members stay unplaced.
    let mut cands: HashMap<TaskId, Cand<'_>> = HashMap::new();
    for t in &pool {
        let (_, assumed) = task_estimate(t, input);
        let mut prereqs = Vec::new();
        let mut fixed_nb = t.defer_until;
        for dep in &t.depends_on {
            let Some(p) = by_id.get(dep) else { continue };
            if p.is_deleted() || !p.status.is_open() {
                continue;
            }
            if pool_ids.contains(&p.id) {
                if !prereqs.contains(&p.id) {
                    prereqs.push(p.id);
                }
            } else if let Some(iv) = stored_block(p) {
                let nb = add_minutes(iv.end, task_buffer).unwrap_or(iv.end);
                fixed_nb = Some(fixed_nb.map_or(nb, |cur| cur.max(nb)));
            }
        }
        let mut earliest_day = t.scheduled_for.filter(|s| *s > span.start);
        if let Some(defer) = t.defer_until {
            let dd = local_date(defer, &input.tz);
            earliest_day = Some(earliest_day.map_or(dd, |e| e.max(dd)));
        }
        cands.insert(
            t.id,
            Cand {
                task: t,
                estimate_assumed: assumed,
                dur: task_block_minutes(t, input),
                prereqs,
                fixed_not_before: fixed_nb,
                earliest_day,
                eff: t.urgency,
            },
        );
    }
    let mut dependents: HashMap<TaskId, Vec<TaskId>> = HashMap::new();
    let mut indegree: HashMap<TaskId, usize> = HashMap::new();
    for (id, c) in &cands {
        indegree.insert(*id, c.prereqs.len());
        for p in &c.prereqs {
            dependents.entry(*p).or_default().push(*id);
        }
    }
    let mut queue: VecDeque<TaskId> = {
        let mut zero: Vec<TaskId> = indegree
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(id, _)| *id)
            .collect();
        zero.sort();
        zero.into()
    };
    let mut topo = Vec::new();
    while let Some(id) = queue.pop_front() {
        topo.push(id);
        let mut next: Vec<TaskId> = Vec::new();
        for d in dependents.get(&id).into_iter().flatten() {
            if let Some(n) = indegree.get_mut(d) {
                *n -= 1;
                if *n == 0 {
                    next.push(*d);
                }
            }
        }
        next.sort();
        queue.extend(next);
    }
    let mut unplaced: Vec<UnplacedTask> = Vec::new();
    let topo_set: HashSet<TaskId> = topo.iter().copied().collect();
    let mut cyclic: Vec<TaskId> = cands
        .keys()
        .filter(|id| !topo_set.contains(id))
        .copied()
        .collect();
    cyclic.sort();
    for id in cyclic {
        if let Some(c) = cands.remove(&id) {
            let title = c
                .prereqs
                .first()
                .and_then(|p| by_id.get(p))
                .map_or_else(String::new, |p| p.title.clone());
            unplaced.push(unplaced_of(c.task, UnplacedReason::BlockedBy { title }));
        }
    }

    // 4. Urgency inheritance: effective = max(own, max dependent effective) (reverse topo).
    for id in topo.iter().rev() {
        let inherited = dependents
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|d| cands.get(d).map(|c| c.eff))
            .fold(f64::NEG_INFINITY, f64::max);
        if let Some(c) = cands.get_mut(id) {
            c.eff = c.eff.max(inherited);
        }
    }

    // 5. Day-by-day greedy placement with spillover.
    let mut placed: HashMap<TaskId, (Date, Interval)> = HashMap::new();
    let mut blocks: Vec<ProposedBlock> = Vec::new();
    let mut last_reason: HashMap<TaskId, UnplacedReason> = HashMap::new();
    let mut max_slot_seen: HashMap<TaskId, i64> = HashMap::new();
    let mut order: Vec<TaskId> = topo
        .iter()
        .copied()
        .filter(|id| cands.contains_key(id))
        .collect();
    order.sort_by(|a, b| rank(&cands[a], &cands[b]));

    for &date in &days {
        let mut state = DayState {
            date,
            cutoff: cutoff_for(input, date),
            events: event_busy(input, date)
                .into_iter()
                .map(|e| e.padded)
                .collect(),
            existing: existing
                .iter()
                .map(|b| pad_interval(b.interval, task_buffer, task_buffer))
                .collect(),
            proposed: blocks
                .iter()
                .map(|b| pad_interval(b.interval, task_buffer, task_buffer))
                .collect(),
            used: HashMap::new(),
        };
        if let Ok(day) = day_bounds(date, &input.tz) {
            for b in &existing {
                if b.interval.start >= day.start && b.interval.start < day.end {
                    *state.used.entry(b.workspace_id).or_default() += b.interval.duration_min();
                }
            }
        }
        let mut attempted: HashSet<TaskId> = HashSet::new();
        loop {
            let next = order.iter().copied().find(|id| {
                if placed.contains_key(id) || attempted.contains(id) {
                    return false;
                }
                let c = &cands[id];
                if c.earliest_day.is_some_and(|e| e > date) {
                    return false;
                }
                c.prereqs
                    .iter()
                    .all(|p| placed.contains_key(p) || attempted.contains(p))
            });
            let Some(id) = next else { break };
            attempted.insert(id);
            let c = &cands[&id];
            if let Some(p) = c.prereqs.iter().find(|p| !placed.contains_key(p)) {
                last_reason.insert(
                    id,
                    UnplacedReason::BlockedBy {
                        title: by_id.get(p).map_or_else(String::new, |t| t.title.clone()),
                    },
                );
                continue;
            }
            let mut not_before = c.fixed_not_before;
            for p in &c.prereqs {
                if let Some((_, iv)) = placed.get(p) {
                    let nb = add_minutes(iv.end, task_buffer).unwrap_or(iv.end);
                    not_before = Some(not_before.map_or(nb, |cur| cur.max(nb)));
                }
            }
            match attempt(input, c, &mut state, not_before, &mut max_slot_seen) {
                Ok(p) => {
                    placed.insert(id, (date, p.interval));
                    blocks.push(ProposedBlock {
                        task_id: id,
                        display_id: c.task.display_id,
                        title: c.task.title.clone(),
                        workspace_id: c.task.workspace_id,
                        date,
                        interval: p.interval,
                        estimate_assumed: c.estimate_assumed,
                        off_peak: p.off_peak,
                        past_due: p.past_due,
                        energy: c.task.energy,
                        effective_urgency: c.eff,
                    });
                    last_reason.remove(&id);
                }
                Err(reason) => {
                    last_reason.insert(id, reason);
                }
            }
        }
    }

    for id in &order {
        if placed.contains_key(id) {
            continue;
        }
        let c = &cands[id];
        let reason = last_reason.remove(id).unwrap_or_else(|| {
            c.prereqs
                .iter()
                .find(|p| !placed.contains_key(p))
                .and_then(|p| by_id.get(p))
                .map_or(UnplacedReason::NoFreeSlot, |p| UnplacedReason::BlockedBy {
                    title: p.title.clone(),
                })
        });
        unplaced.push(unplaced_of(c.task, reason));
    }

    blocks.sort_by(|a, b| {
        a.interval
            .start
            .cmp(&b.interval.start)
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
    let load = day_loads(input, &days, &existing, &blocks, &pool_ids, &by_id);
    Proposal {
        span,
        blocks,
        unplaced,
        load,
    }
}

fn unplaced_of(task: &Task, reason: UnplacedReason) -> UnplacedTask {
    UnplacedTask {
        task_id: task.id,
        display_id: task.display_id,
        title: task.title.clone(),
        workspace_id: task.workspace_id,
        reason,
    }
}

/// Try to place one candidate on `state.date`.
fn attempt(
    input: &PlanInput<'_>,
    c: &Cand<'_>,
    state: &mut DayState,
    not_before: Option<Timestamp>,
    max_slot_seen: &mut HashMap<TaskId, i64>,
) -> Result<Placement, UnplacedReason> {
    let task = c.task;
    let Some(ws) = workspace(input, task.workspace_id) else {
        return Err(UnplacedReason::NoFreeSlot);
    };
    let Some(cap) = ws_cap(ws, state.date) else {
        return Err(UnplacedReason::NoFreeSlot);
    };
    let mut windows = ws_windows(input, ws, state.date);
    if let Some(cut) = state.cutoff {
        windows = clip_after(&windows, cut);
    }
    // A cap that is already used up is the real reason, whatever the free slots (P-40).
    let used = state.used.get(&ws.id).copied().unwrap_or(0);
    if used >= cap {
        return Err(UnplacedReason::CapReached {
            workspace: ws.slug.clone(),
            cap_min: cap,
        });
    }
    // Largest usable slot before this plan's own placements (breakdown hint vs "no free slot").
    let mut raw_busy = state.events.clone();
    raw_busy.extend(state.existing.iter().copied());
    let raw_free = subtract_busy(&windows, &raw_busy);
    let raw_max = max_usable_slot(&raw_free, input.config);
    let seen = max_slot_seen.entry(task.id).or_insert(0);
    *seen = (*seen).max(raw_max);
    let seen = *seen;
    // A task larger than every free slot gets the breakdown hint even when the cap is also hit.
    if seen > 0 && c.dur > seen {
        return Err(UnplacedReason::TooLarge {
            needs_min: c.dur,
            max_slot_min: seen,
        });
    }
    if used + c.dur > cap {
        return Err(UnplacedReason::CapReached {
            workspace: ws.slug.clone(),
            cap_min: cap,
        });
    }

    raw_busy.extend(state.proposed.iter().copied());
    let free = subtract_busy(&windows, &raw_busy);
    let nb = match (not_before, state.cutoff) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    match place_with_preferences(input, task, state.date, &free, c.dur, nb) {
        Some(p) => {
            let buffer = i64::from(input.config.task_buffer_min);
            state
                .proposed
                .push(pad_interval(p.interval, buffer, buffer));
            *state.used.entry(ws.id).or_default() += c.dur;
            Ok(p)
        }
        None => Err(UnplacedReason::NoFreeSlot),
    }
}

/// Longest free slot that could hold any block: gaps shorter than `quick_win_min` are unusable
/// (Ex2), so they never become the breakdown hint's "max slot" (P-40). `0` = none.
fn max_usable_slot(free: &[Interval], config: &super::PlannerConfig) -> i64 {
    free.iter()
        .map(Interval::duration_min)
        .filter(|m| *m >= i64::from(config.quick_win_min))
        .max()
        .unwrap_or(0)
}

/// Clip windows so nothing starts before `cut`.
fn clip_after(windows: &[Interval], cut: Timestamp) -> Vec<Interval> {
    windows
        .iter()
        .filter_map(|w| Interval::new(w.start.max(cut), w.end).ok())
        .collect()
}

fn day_loads(
    input: &PlanInput<'_>,
    days: &[Date],
    existing: &[ExistingBlock],
    blocks: &[ProposedBlock],
    pool: &HashSet<TaskId>,
    by_id: &HashMap<TaskId, &Task>,
) -> Vec<DayLoad> {
    let pool_ws: HashSet<WorkspaceId> = pool
        .iter()
        .filter_map(|id| by_id.get(id).map(|t| t.workspace_id))
        .collect();
    let mut out = Vec::new();
    for &date in days {
        let Ok(day) = day_bounds(date, &input.tz) else {
            continue;
        };
        for ws in input.workspaces {
            if let Some(ctx) = &input.context
                && !ctx.contains(&ws.id)
            {
                continue;
            }
            let Some(cap) = ws_cap(ws, date) else {
                continue;
            };
            let existing_min: i64 = existing
                .iter()
                .filter(|b| {
                    b.workspace_id == ws.id
                        && b.interval.start >= day.start
                        && b.interval.start < day.end
                })
                .map(|b| b.interval.duration_min())
                .sum();
            let proposed_min: i64 = blocks
                .iter()
                .filter(|b| b.workspace_id == ws.id && b.date == date)
                .map(ProposedBlock::duration_min)
                .sum();
            if existing_min == 0 && proposed_min == 0 && !pool_ws.contains(&ws.id) {
                continue;
            }
            out.push(DayLoad {
                date,
                workspace_id: ws.id,
                workspace: ws.slug.clone(),
                existing_min,
                proposed_min,
                cap_min: cap,
            });
        }
    }
    out
}

/// `S` on Today (PL-09): earliest free slot on `date` for `task_id`, respecting its workspace's
/// `work_hours`, event buffers, existing blocks, the `now` cutoff and the end of any
/// time-blocked open prerequisite, but bypassing the daily focus cap and energy preferences.
pub fn schedule_next_slot(
    input: &PlanInput<'_>,
    task_id: TaskId,
    date: Date,
) -> Result<ProposedBlock, UnplacedReason> {
    let task = input
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .ok_or(UnplacedReason::NoFreeSlot)?;
    let ws = workspace(input, task.workspace_id).ok_or(UnplacedReason::NoFreeSlot)?;
    if date < today(input) {
        return Err(UnplacedReason::NoFreeSlot);
    }
    let (_, assumed) = task_estimate(task, input);
    let dur = task_block_minutes(task, input);
    let buffer = i64::from(input.config.task_buffer_min);
    let cutoff = cutoff_for(input, date);
    let mut windows = ws_windows(input, ws, date);
    if let Some(cut) = cutoff {
        windows = clip_after(&windows, cut);
    }
    let mut busy: Vec<Interval> = event_busy(input, date)
        .into_iter()
        .map(|e| e.padded)
        .collect();
    busy.extend(
        existing_blocks(input.tasks)
            .into_iter()
            .filter(|b| b.task_id != task.id)
            .map(|b| pad_interval(b.interval, buffer, buffer)),
    );
    let free = subtract_busy(&windows, &busy);
    let grid = i64::from(input.config.grid_min.max(1));
    // Never before a time-blocked open prerequisite ends (+ task buffer), as `plan` does (P-43).
    let by_id: HashMap<TaskId, &Task> = input.tasks.iter().map(|t| (t.id, t)).collect();
    let dep_nb = task
        .depends_on
        .iter()
        .filter_map(|d| by_id.get(d))
        .filter(|p| !p.is_deleted() && p.status.is_open())
        .filter_map(|p| stored_block(p))
        .map(|iv| add_minutes(iv.end, buffer).unwrap_or(iv.end))
        .max();
    let not_before = match (cutoff, dep_nb) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    match find_slot(&free, dur, not_before, None, None, grid) {
        Some(interval) => Ok(ProposedBlock {
            task_id: task.id,
            display_id: task.display_id,
            title: task.title.clone(),
            workspace_id: task.workspace_id,
            date,
            interval,
            estimate_assumed: assumed,
            off_peak: task.energy.is_some_and(|e| {
                wall_interval(input, date, input.config.band(e))
                    .is_some_and(|b| interval.start < b.start || interval.start >= b.end)
            }),
            past_due: task.due_has_time && task.due_at.is_some_and(|d| interval.end > d),
            energy: task.energy,
            effective_urgency: task.urgency,
        }),
        None => {
            let max_slot = max_usable_slot(&free, input.config);
            if max_slot > 0 && dur > max_slot {
                Err(UnplacedReason::TooLarge {
                    needs_min: dur,
                    max_slot_min: max_slot,
                })
            } else {
                Err(UnplacedReason::NoFreeSlot)
            }
        }
    }
}

/// Energy level label (`high` / `medium` / `low`).
#[must_use]
pub const fn energy_label(e: Energy) -> &'static str {
    match e {
        Energy::High => "high",
        Energy::Medium => "medium",
        Energy::Low => "low",
    }
}
