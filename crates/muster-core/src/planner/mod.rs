//! Deterministic auto-schedule planner and proposal validator (SPEC §6.6, PL-01..PL-10).
//!
//! Everything here is pure and zero-I/O: callers pass the clock (`now`), the display
//! [`TimeZone`], workspaces, tasks, and calendar events explicitly, and receive a
//! [`Proposal`] of ghost blocks plus reasoned [`UnplacedTask`]s. Accepting a proposal (writing
//! the blocks) is the caller's job (`muster-store`), so the same engine backs the TUI Proposal
//! mode, `S` (schedule at next free slot), and `muster plan`.
//!
//! [`validate_proposal`] re-checks every invariant (free slots, buffers, `work_hours`, daily
//! focus cap, dependency order, no splitting / minimum block size) for any candidate schedule,
//! so AI re-rolls (ticket 24) can be verified against the same rules.

mod engine;
mod validate;

use std::collections::HashSet;
use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::config::ConfigError;
use crate::entities::Event;
use crate::id::{DisplayId, TaskId, WorkspaceId};
use crate::task::{Energy, Task};
use crate::timeblock::{Interval, format_duration_min};
use crate::workspace::{WorkHours, Workspace};

pub use engine::{energy_label, plan, schedule_next_slot};
pub use validate::{ProposalViolation, validate_proposal};

/// `[planner]` section of `config.toml` (SPEC §6.6; all values configurable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlannerConfig {
    /// Estimate assumed for tasks without `estimate_min` (rendered `~30m?`).
    pub default_estimate_min: u32,
    /// Padding before and after `blocks_planner` calendar events.
    pub event_buffer_min: u32,
    /// Gap kept between consecutive task blocks.
    pub task_buffer_min: u32,
    /// Minimum block length for normal tasks (`estimate_min >= min_block_min`).
    pub min_block_min: u32,
    /// Floor for quick-win tasks (`estimate_min < min_block_min`) packed into small gaps.
    pub quick_win_min: u32,
    /// Start-time alignment grid in minutes.
    pub grid_min: u32,
    /// Extra days after the horizon whose due tasks are still candidates (`horizon_end + 3d`).
    pub lookahead_days: u32,
    /// `high` energy band as `HH:MM-HH:MM` (local wall clock).
    pub energy_high: String,
    /// `medium` energy band as `HH:MM-HH:MM`.
    pub energy_medium: String,
    /// `low` energy band as `HH:MM-HH:MM`.
    pub energy_low: String,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            default_estimate_min: 30,
            event_buffer_min: 10,
            task_buffer_min: 0,
            min_block_min: 25,
            quick_win_min: 15,
            grid_min: 5,
            lookahead_days: 3,
            energy_high: "08:00-12:00".to_owned(),
            energy_medium: "12:00-15:30".to_owned(),
            energy_low: "15:30-22:00".to_owned(),
        }
    }
}

/// Parse a `HH:MM-HH:MM` wall-clock band.
fn parse_band(raw: &str) -> Option<(Time, Time)> {
    let (a, b) = raw.trim().split_once('-')?;
    let parse = |s: &str| -> Option<Time> {
        let (h, m) = s.trim().split_once(':')?;
        Time::new(h.parse().ok()?, m.parse().ok()?, 0, 0).ok()
    };
    let (start, end) = (parse(a)?, parse(b)?);
    (start < end).then_some((start, end))
}

impl PlannerConfig {
    /// Validate ranges and energy band syntax.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        let err = |field: &str, message: &str| ConfigError::Validation {
            path: path.to_owned(),
            field: format!("planner.{field}"),
            message: message.to_owned(),
        };
        if self.default_estimate_min == 0 || self.default_estimate_min > 24 * 60 {
            return Err(err("default_estimate_min", "must be between 1 and 1440"));
        }
        if self.grid_min == 0 || self.grid_min > 60 {
            return Err(err("grid_min", "must be between 1 and 60"));
        }
        if self.quick_win_min == 0 || self.quick_win_min > self.min_block_min {
            return Err(err("quick_win_min", "must be between 1 and min_block_min"));
        }
        if self.event_buffer_min > 240 || self.task_buffer_min > 240 {
            return Err(err(
                "event_buffer_min",
                "buffers must be at most 240 minutes",
            ));
        }
        for (field, raw) in [
            ("energy_high", &self.energy_high),
            ("energy_medium", &self.energy_medium),
            ("energy_low", &self.energy_low),
        ] {
            if parse_band(raw).is_none() {
                return Err(err(field, "expected HH:MM-HH:MM with start before end"));
            }
        }
        Ok(())
    }

    /// Wall-clock band for an energy level (falls back to the default band if unparsable).
    #[must_use]
    pub fn band(&self, energy: Energy) -> (Time, Time) {
        let defaults = Self::default();
        let (raw, fallback) = match energy {
            Energy::High => (&self.energy_high, &defaults.energy_high),
            Energy::Medium => (&self.energy_medium, &defaults.energy_medium),
            Energy::Low => (&self.energy_low, &defaults.energy_low),
        };
        parse_band(raw)
            .or_else(|| parse_band(fallback))
            .unwrap_or((Time::midnight(), Time::constant(23, 59, 0, 0)))
    }

    /// Block length for a task estimate: quick wins (`< min_block_min`) are floored to
    /// `quick_win_min`; everything else is placed at its full estimate (never split).
    #[must_use]
    pub fn block_minutes(&self, estimate_min: i64) -> i64 {
        let est = estimate_min.max(1);
        if est < i64::from(self.min_block_min) {
            est.max(i64::from(self.quick_win_min))
        } else {
            est
        }
    }
}

/// A workspace with resolved (inherited) `work_hours` for planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanWorkspace {
    pub id: WorkspaceId,
    /// Display slug (`@acme`), used in `cap reached: @acme 6h limit`.
    pub slug: String,
    pub work_hours: WorkHours,
}

impl PlanWorkspace {
    /// Resolve every workspace's effective `work_hours` (child inherits from parent, §5.3).
    #[must_use]
    pub fn resolve_all(workspaces: &[Workspace]) -> Vec<Self> {
        workspaces
            .iter()
            .map(|w| Self {
                id: w.id,
                slug: format!("@{}", w.slug.trim_start_matches('@')),
                work_hours: w
                    .resolve_settings_in(workspaces)
                    .map(|s| s.work_hours)
                    .unwrap_or_else(|_| w.kind.default_work_hours()),
            })
            .collect()
    }
}

/// Dates covered by a plan: `days` consecutive local days from `start` (Day = 1, Week = 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlanSpan {
    pub start: Date,
    pub days: u16,
}

impl PlanSpan {
    /// Single-day span.
    #[must_use]
    pub const fn day(date: Date) -> Self {
        Self {
            start: date,
            days: 1,
        }
    }

    /// Iterate the span's dates in order.
    pub fn dates(&self) -> impl Iterator<Item = Date> + '_ {
        let start = self.start;
        (0..i64::from(self.days))
            .filter_map(move |i| start.checked_add(jiff::Span::new().days(i)).ok())
    }

    /// Last date in the span.
    #[must_use]
    pub fn end(&self) -> Date {
        self.dates().last().unwrap_or(self.start)
    }
}

/// Everything the planner reads (all slices are the full store snapshot; nothing is mutated).
#[derive(Debug, Clone)]
pub struct PlanInput<'a> {
    /// Injected clock (Today planning starts at `ceil_to_5m(now)`).
    pub now: Timestamp,
    /// Display / planning time zone (work hours and energy bands are local wall clock).
    pub tz: TimeZone,
    /// All workspaces with resolved `work_hours`.
    pub workspaces: &'a [PlanWorkspace],
    /// All tasks (existing time blocks and prerequisites are read from here too).
    pub tasks: &'a [Task],
    /// All calendar events (any workspace; `blocks_planner` ones subtract free time).
    pub events: &'a [Event],
    /// Active context: candidate tasks are filtered to these workspaces (`None` = `@all`).
    pub context: Option<HashSet<WorkspaceId>>,
    /// Tasks rejected with `x` in Proposal mode (kept out of re-plans).
    pub rejected: HashSet<TaskId>,
    pub config: &'a PlannerConfig,
}

/// One proposed (ghost) time block.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedBlock {
    pub task_id: TaskId,
    pub display_id: DisplayId,
    pub title: String,
    pub workspace_id: WorkspaceId,
    /// Local planning date of the block.
    pub date: Date,
    pub interval: Interval,
    /// `true` when the estimate was missing and `default_estimate_min` was assumed (`~30m?`).
    pub estimate_assumed: bool,
    /// Placed outside the task's preferred energy band.
    pub off_peak: bool,
    /// Timed deadline could not be met (`⚠ past due`).
    pub past_due: bool,
    pub energy: Option<Energy>,
    /// `max(own urgency, max dependent urgency)` used for ordering.
    pub effective_urgency: f64,
}

impl ProposedBlock {
    /// Block length in minutes.
    #[must_use]
    pub fn duration_min(&self) -> i64 {
        self.interval.duration_min()
    }

    /// `45m` or `~30m?` (assumed estimate).
    #[must_use]
    pub fn duration_label(&self) -> String {
        let d = format_duration_min(self.duration_min());
        if self.estimate_assumed {
            format!("~{d}?")
        } else {
            d
        }
    }
}

/// Why a candidate could not be placed (one-line reason in the **Unplaced (N)** drawer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnplacedReason {
    /// The workspace's daily focus cap would be exceeded.
    CapReached { workspace: String, cap_min: i64 },
    /// No free slot of the required size remains.
    NoFreeSlot,
    /// The task exceeds every free slot of the day (breakdown hint).
    TooLarge { needs_min: i64, max_slot_min: i64 },
    /// A prerequisite in the pool could not be placed (cascade skip).
    BlockedBy { title: String },
}

impl fmt::Display for UnplacedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapReached { workspace, cap_min } => write!(
                f,
                "cap reached: {workspace} {} limit",
                format_duration_min(*cap_min)
            ),
            Self::NoFreeSlot => f.write_str("no free slot"),
            Self::TooLarge {
                needs_min,
                max_slot_min,
            } => write!(
                f,
                "needs {}; max slot {} \u{2014} press B to break down",
                format_duration_min(*needs_min),
                format_duration_min(*max_slot_min)
            ),
            Self::BlockedBy { title } => write!(f, "blocked by {title}"),
        }
    }
}

/// A candidate left out of the proposal, with its reason. Accepting never mutates these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnplacedTask {
    pub task_id: TaskId,
    pub display_id: DisplayId,
    pub title: String,
    pub workspace_id: WorkspaceId,
    pub reason: UnplacedReason,
}

/// Focus-cap usage for one workspace on one day (`2h15m / 6h`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayLoad {
    pub date: Date,
    pub workspace_id: WorkspaceId,
    pub workspace: String,
    /// Minutes of existing task time blocks (count toward the cap).
    pub existing_min: i64,
    /// Minutes proposed by this plan.
    pub proposed_min: i64,
    pub cap_min: i64,
}

/// Planner output: ghost blocks (chronological), reasoned unplaced candidates, and cap usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub span: PlanSpan,
    pub blocks: Vec<ProposedBlock>,
    pub unplaced: Vec<UnplacedTask>,
    pub load: Vec<DayLoad>,
}

impl Proposal {
    /// `true` when the candidate pool was empty ("Nothing to plan").
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.unplaced.is_empty()
    }

    /// Sum of proposed block minutes.
    #[must_use]
    pub fn total_min(&self) -> i64 {
        self.blocks.iter().map(ProposedBlock::duration_min).sum()
    }

    /// Drop the block for `task_id` (Proposal mode `x`); returns whether one was removed.
    pub fn reject(&mut self, task_id: TaskId) -> bool {
        let before = self.blocks.len();
        self.blocks.retain(|b| b.task_id != task_id);
        let removed = self.blocks.len() != before;
        if removed {
            self.recompute_load();
        }
        removed
    }

    fn recompute_load(&mut self) {
        for load in &mut self.load {
            load.proposed_min = self
                .blocks
                .iter()
                .filter(|b| b.workspace_id == load.workspace_id && b.date == load.date)
                .map(ProposedBlock::duration_min)
                .sum();
        }
    }
}

#[cfg(test)]
mod tests;
