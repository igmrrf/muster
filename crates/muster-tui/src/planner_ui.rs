//! Proposal mode (`P` on Today / Calendar) and planner-backed `S` (SPEC §6.6).
//!
//! The pure planner in `muster-core` computes ghost blocks from the in-memory store snapshot on
//! the UI thread (no I/O). Proposal mode is modal: `j`/`k` select a ghost block, `x` rejects it,
//! `w` toggles Day ↔ Week, `enter` writes every block in one undoable SQLite batch through the
//! DB worker (`u` removes them all), `r` asks AI for a validated re-roll, and `esc` discards the
//! proposal without writing anything.

use std::collections::HashSet;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::civil::Date;
use muster_core::timeblock::format_duration_min;
use muster_core::{
    Context, PlanInput, PlanSpan, PlanWorkspace, Proposal, ProposedBlock, TaskId, plan,
    schedule_next_slot,
};
use muster_store::PlannedBlock;

use crate::calendar_state::{CalendarView, week_start};
use crate::db::DbRequest;
use crate::key_labels::UNDO_HINT;
use crate::keymap::{Action, DispatchContext, DispatchOutcome, KeyScope};
use crate::model::{EffectCmd, Model, Screen, ToastLevel};

/// Span shown by Proposal mode (`w` toggles Day ↔ Week).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalSpanMode {
    Day,
    /// Calendar 3-day view (the "current period" when `P` is pressed there).
    ThreeDay,
    Week,
}

impl ProposalSpanMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Day => "Day",
            Self::ThreeDay => "3-day",
            Self::Week => "Week",
        }
    }
}

/// Active proposal (ghost blocks + Unplaced drawer).
#[derive(Debug, Clone)]
pub struct ProposalState {
    /// Date `P` was pressed on (Day mode plans this date; Week mode plans its ISO week).
    pub anchor: Date,
    pub mode: ProposalSpanMode,
    pub span: PlanSpan,
    pub proposal: Proposal,
    /// Tasks rejected with `x` (kept out of re-plans, e.g. after `w`).
    pub rejected: HashSet<TaskId>,
    /// Selected ghost block index (chronological).
    pub selected: usize,
    /// The blocks come from a validated AI re-roll: `x` removes a block without re-planning.
    pub ai_rerolled: bool,
}

impl ProposalState {
    /// Currently selected ghost block.
    #[must_use]
    pub fn selected_block(&self) -> Option<&ProposedBlock> {
        self.proposal.blocks.get(self.selected)
    }
}

/// Planner UI state (one field on [`Model`]).
#[derive(Debug, Clone, Default)]
pub struct PlannerUi {
    pub proposal: Option<ProposalState>,
}

impl Model {
    /// Whether Proposal mode is active.
    #[must_use]
    pub fn proposal_active(&self) -> bool {
        self.planner.proposal.is_some()
    }

    pub(crate) fn plan_with<T>(
        &self,
        rejected: &HashSet<TaskId>,
        f: impl FnOnce(&PlanInput<'_>) -> T,
    ) -> T {
        let workspaces = PlanWorkspace::resolve_all(&self.workspaces);
        let context = match self.active_context {
            Context::All => None,
            Context::Workspace(_) => Some(self.context_workspace_ids()),
        };
        let input = PlanInput {
            now: self.now_timestamp(),
            tz: self.calendar.tz.clone(),
            workspaces: &workspaces,
            tasks: &self.tasks,
            events: &self.calendar.data.events,
            context,
            rejected: rejected.clone(),
            config: &self.config.config.planner,
        };
        f(&input)
    }

    /// Run the deterministic planner for `span` against the current snapshot.
    #[must_use]
    pub fn compute_proposal(&self, span: PlanSpan, rejected: &HashSet<TaskId>) -> Proposal {
        self.plan_with(rejected, |input| plan(input, span))
    }

    fn span_for(mode: ProposalSpanMode, anchor: Date, three_day_start: Date) -> PlanSpan {
        match mode {
            ProposalSpanMode::Day => PlanSpan::day(anchor),
            ProposalSpanMode::ThreeDay => PlanSpan {
                start: three_day_start,
                days: 3,
            },
            ProposalSpanMode::Week => PlanSpan {
                start: week_start(anchor),
                days: 7,
            },
        }
    }

    /// `P`: run the planner for the current view and enter Proposal mode.
    pub(crate) fn run_planner(&mut self, now: Instant) -> Vec<EffectCmd> {
        let (anchor, mode) = match self.screen {
            Screen::Today => (self.today_view_date(), ProposalSpanMode::Day),
            Screen::Calendar => {
                let mode = match self.calendar.view {
                    CalendarView::ThreeDay => ProposalSpanMode::ThreeDay,
                    _ => ProposalSpanMode::Week,
                };
                (self.calendar_cursor_date(), mode)
            }
            _ => return Vec::new(),
        };
        let span = Self::span_for(mode, anchor, self.three_day_start());
        if span.end() < self.cal_today() {
            self.push_toast(ToastLevel::Warn, "Cannot plan a past day", now);
            return Vec::new();
        }
        let rejected = HashSet::new();
        let proposal = self.compute_proposal(span, &rejected);
        if proposal.is_empty() {
            self.push_toast(ToastLevel::Info, "Nothing to plan", now);
            return Vec::new();
        }
        self.calendar.moving = None;
        self.calendar.clear_drag();
        self.planner.proposal = Some(ProposalState {
            anchor,
            mode,
            span,
            proposal,
            rejected,
            selected: 0,
            ai_rerolled: false,
        });
        self.dirty = true;
        Vec::new()
    }

    /// Modal key handling while Proposal mode is active (`Some` = consumed).
    pub(crate) fn proposal_pre_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        let state = self.planner.proposal.as_mut()?;
        self.pending_prefix = None;
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Some(Vec::new());
        }
        let count = state.proposal.blocks.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if count > 0 {
                    state.selected = (state.selected + 1).min(count - 1);
                }
                self.dirty = true;
                return Some(Vec::new());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                state.selected = state.selected.saturating_sub(1);
                self.dirty = true;
                return Some(Vec::new());
            }
            _ => {}
        }
        let ctx = DispatchContext {
            modal: Some(KeyScope::Proposal),
            focused_pane: None,
            screen: None,
        };
        let action = match self.keymap.dispatch(ctx, None, key) {
            DispatchOutcome::Action(action, KeyScope::Proposal) => action,
            _ => return Some(Vec::new()),
        };
        Some(match action {
            Action::ProposalAcceptAll => self.accept_proposal(now),
            Action::ProposalRejectSelected => {
                self.reject_selected_ghost(now);
                Vec::new()
            }
            Action::ProposalToggleSpan => {
                self.toggle_proposal_span(now);
                Vec::new()
            }
            Action::ProposalReroll => self.ai_plan_reroll(now),
            Action::CloseOrBack => {
                self.planner.proposal = None;
                self.push_toast(
                    ToastLevel::Info,
                    "Proposal discarded (nothing written)",
                    now,
                );
                self.dirty = true;
                Vec::new()
            }
            _ => Vec::new(),
        })
    }

    fn reject_selected_ghost(&mut self, now: Instant) {
        let Some(state) = self.planner.proposal.as_mut() else {
            return;
        };
        let Some(block) = state.selected_block().cloned() else {
            self.push_toast(ToastLevel::Info, "No ghost block selected", now);
            return;
        };
        state.rejected.insert(block.task_id);
        state.proposal.reject(block.task_id);
        if !state.ai_rerolled {
            // Re-plan the freed time, as `w` does; an AI re-roll keeps its layout.
            let (span, rejected) = (state.span, state.rejected.clone());
            let proposal = self.compute_proposal(span, &rejected);
            if let Some(state) = self.planner.proposal.as_mut() {
                state.proposal = proposal;
            }
        }
        let Some(state) = self.planner.proposal.as_mut() else {
            return;
        };
        let len = state.proposal.blocks.len();
        state.selected = state.selected.min(len.saturating_sub(1));
        let msg = format!("Rejected #{} {}", block.display_id.get(), block.title);
        self.push_toast(ToastLevel::Info, msg, now);
        self.dirty = true;
    }

    fn toggle_proposal_span(&mut self, now: Instant) {
        let Some(state) = self.planner.proposal.as_ref() else {
            return;
        };
        let mode = match state.mode {
            ProposalSpanMode::Day => ProposalSpanMode::Week,
            ProposalSpanMode::ThreeDay | ProposalSpanMode::Week => ProposalSpanMode::Day,
        };
        let anchor = state.anchor;
        let rejected = state.rejected.clone();
        let span = Self::span_for(mode, anchor, self.three_day_start());
        let proposal = self.compute_proposal(span, &rejected);
        if let Some(state) = self.planner.proposal.as_mut() {
            state.mode = mode;
            state.span = span;
            state.proposal = proposal;
            state.selected = 0;
            state.ai_rerolled = false;
        }
        self.push_toast(ToastLevel::Info, format!("Proposal: {}", mode.label()), now);
        self.dirty = true;
    }

    fn accept_proposal(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(state) = self.planner.proposal.take() else {
            return Vec::new();
        };
        self.dirty = true;
        if state.proposal.blocks.is_empty() {
            self.push_toast(ToastLevel::Info, "Nothing to accept (nothing written)", now);
            return Vec::new();
        }
        let blocks: Vec<PlannedBlock> = state
            .proposal
            .blocks
            .iter()
            .map(|b| PlannedBlock {
                task_id: b.task_id,
                block: b.interval,
                scheduled_for: b.date,
            })
            .collect();
        let summary = format!(
            "Planned {} block{} ({}){UNDO_HINT}",
            blocks.len(),
            if blocks.len() == 1 { "" } else { "s" },
            format_duration_min(state.proposal.total_min())
        );
        vec![EffectCmd::Db(DbRequest::ApplyProposal {
            blocks,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// `S` (PL-09): earliest free slot today for `task_id` via the planner (bypasses the cap).
    pub(crate) fn planner_next_slot(
        &self,
        task_id: TaskId,
        date: Date,
    ) -> Result<ProposedBlock, muster_core::UnplacedReason> {
        self.plan_with(&HashSet::new(), |input| {
            schedule_next_slot(input, task_id, date)
        })
    }
}
