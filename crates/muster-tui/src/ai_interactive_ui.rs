//! Interactive AI in the TUI (SPEC §10.1, §10.2): **Parse with AI** (`ctrl-a` in Quick-add),
//! **AI re-roll** (`r` in Proposal mode), **Task breakdown** (`B` on a task) and
//! **Ask Muster** (`?` query in the Command Palette).
//!
//! Every call reuses the shared AI pipeline unchanged: this module loads fresh usage / consent
//! rows *and* the feature's own data (the period's events, FTS5 hits) through the DB worker
//! ([`InteractiveDbOp`]), runs [`muster_ai::session::prepare`] on exactly that data, adds the
//! feature question, and opens the shared [`AiDialog`] (consent → budget → preview → send).
//! When the dialog reaches `Done` / `Failed` for one of our jobs, the result is routed back here
//! and the dialog closes:
//!
//! - parse: the validated task is rewritten as quick-add text, so the usual preview chips show
//!   it; nothing is saved until the user presses `enter`;
//! - plan: the AI schedule must pass `validate_proposal`, otherwise the deterministic proposal
//!   stays with an error toast (nothing is written either way until `enter`);
//! - breakdown: a checklist modal; `enter` creates only the ticked subtasks in one undoable
//!   transaction;
//! - ask: the answer streams into the Ask modal; its history lives in memory only.
//!
//! Calendar events follow the summaries' shared mechanism: each request names the
//! [`EventWindow`] of its own period (plan: the proposal span's local days; ask: ±14 days
//! around now; parse / breakdown: none), the DB worker loads the events overlapping it into
//! [`LoadedData::events`], and `prepare()` never sees the Calendar screen's loaded range.
//! Plan sends exactly the window's events, hidden calendars' included (the planner counts
//! them as busy). Ask sends the window's visible events of the active context plus FTS5 event
//! hits ([`LoadedData::event_hits`], any date) only from workspaces eligible for the routed
//! provider, never from hidden calendars; its FTS5 task hits are filtered the same way.
//!
//! `ai = false` (or a provider pin mismatch) declines before anything is sent: the Quick-add
//! shows an `AI off` indicator, breakdown and ask show a notice, and plan keeps the
//! deterministic proposal.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_ai::budget::Trigger;
use muster_ai::features::{self, ask, breakdown, parse, plan};
use muster_ai::privacy::{self, Limits, Scope};
use muster_ai::route::{self, Feature, Overrides};
use muster_ai::session::{self, PrepareInput, Prepared, Prompt};
use muster_ai::{CancelToken, ChatResponse, FinishReason};
use muster_core::{
    AuditActor, Context, Event, PlanSpan, ProjectId, Task, TaskId, TaskStatus, UrgencyConfig,
    WorkspaceId, parse_quick_add,
};
use muster_store::query::{SearchHit, SearchKind};
use muster_store::{AiRepo, EventsRepo, NewTask, Store, TasksRepo, TimeBlocksRepo};

use crate::ai_ui::{AiData, AiDialog, AiStage, EventWindow};
use crate::db::{DbRequest, DbResponse, load_snapshot, today_local};
use crate::key_labels::UNDO_HINT;
use crate::model::{EffectCmd, Model, Overlay, ToastLevel};
use crate::quick_add::{QuickAddState, build_quick_add_context};

/// Days around now searched by Ask Muster when the question has no FTS5 hit.
pub const ASK_WINDOW_DAYS: i64 = 14;
/// Recent / open context tasks added to Ask Muster's FTS5 hits.
pub const ASK_CONTEXT_TASKS: usize = 25;
/// FTS5 task hits and event hits Ask sends at most (each), after the eligibility filter.
pub const ASK_FTS_HITS: usize = 30;
/// FTS5 rows the DB worker reads per kind before Ask filters them (a memory bound only).
pub const ASK_FTS_SCAN: usize = 2000;

/// Ask's FTS5 hits that may be offered to `prepare()`: tasks of `eligible` workspaces and
/// visible events of `eligible` workspaces, at most [`ASK_FTS_HITS`] of each. The filter runs
/// before the cap, so excluded matches never crowd out eligible ones.
#[must_use]
pub fn eligible_fts_hits(
    tasks: &[Task],
    events: &[Event],
    eligible: &std::collections::HashSet<WorkspaceId>,
) -> (Vec<Task>, Vec<Event>) {
    let tasks = tasks
        .iter()
        .filter(|t| eligible.contains(&t.workspace_id))
        .take(ASK_FTS_HITS)
        .cloned()
        .collect();
    let events = events
        .iter()
        .filter(|e| e.visible && eligible.contains(&e.workspace_id))
        .take(ASK_FTS_HITS)
        .cloned()
        .collect();
    (tasks, events)
}

/// What a pending load / call is for.
#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    /// `ctrl-a`: the Quick-add text at the time of the trigger.
    Parse {
        text: String,
    },
    /// `r`: the proposal span at the time of the trigger.
    Plan {
        span: PlanSpan,
    },
    Breakdown {
        task_id: TaskId,
    },
    /// Index of the Ask turn being answered.
    Ask {
        turn: usize,
    },
}

/// Inline Quick-add state of the last `ctrl-a` (shown while the input is unchanged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAddNote {
    /// The AI parse rewrote the input; the chips show the result.
    Parsed { input: String, pill: String },
    /// Declined before sending (privacy) or failed (non-destructive).
    Notice { input: String, text: String },
}

/// One suggested subtask in the Breakdown checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownItem {
    pub subtask: breakdown::Subtask,
    pub accepted: bool,
}

/// Breakdown checklist modal (`B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownModal {
    pub task_id: TaskId,
    pub display_id: u64,
    pub title: String,
    pub items: Vec<BreakdownItem>,
    pub selected: usize,
    pub pill: String,
}

/// State of an Ask turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnState {
    /// Waiting for local retrieval / consent / the first token.
    Waiting,
    Done,
    Failed(String),
}

/// One question and its answer (memory only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskTurn {
    pub question: String,
    pub answer: String,
    pub state: TurnState,
}

/// Ask Muster modal (`?` in the Command Palette). Dropped on close and on quit: never persisted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskModal {
    pub input: String,
    pub turns: Vec<AskTurn>,
    /// Selected `#id` reference of the last answer (`tab` cycles, `enter` on empty input jumps).
    pub selected_ref: Option<usize>,
    /// Scope pill of the last call.
    pub pill: Option<String>,
}

impl AskModal {
    /// `#id` references of the last completed answer that exist locally.
    #[must_use]
    pub fn refs(&self, tasks: &[Task]) -> Vec<u64> {
        self.turns
            .iter()
            .rev()
            .find(|t| t.state == TurnState::Done)
            .map(|t| {
                ask::task_refs(&t.answer)
                    .into_iter()
                    .filter(|n| {
                        tasks
                            .iter()
                            .any(|t| t.display_id.get() == *n && !t.is_deleted())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Interactive AI state (one field on [`Model`]).
#[derive(Debug, Clone, Default)]
pub struct InteractiveUi {
    /// Waiting for [`InteractiveDbOp::Load`] (`seq`, purpose).
    pub loading: Option<(u64, Purpose)>,
    /// The shared AI dialog job that belongs to us, and its purpose.
    pub pending: Option<(u64, Purpose)>,
    pub quick_add_note: Option<QuickAddNote>,
    pub breakdown: Option<BreakdownModal>,
    pub ask: Option<AskModal>,
    pub next_seq: u64,
    /// Provider that Parse with AI routes to, resolved once per Quick-add session and only when
    /// the Quick-add target needs the privacy indicator (`Some(None)` = Parse not routable).
    pub parse_route: Option<Option<String>>,
}

/// DB worker operations for interactive AI.
#[derive(Debug, Clone, PartialEq)]
pub enum InteractiveDbOp {
    /// Usage + consent rows, events overlapping `window`, and FTS5 hits for `fts`.
    Load {
        seq: u64,
        window: Option<EventWindow>,
        fts: Option<String>,
    },
    /// Create accepted Breakdown subtasks in one audited (single-undo) transaction.
    CreateSubtasks {
        parent_id: TaskId,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        subtasks: Vec<breakdown::Subtask>,
        summary: String,
        urgency_config: UrgencyConfig,
    },
}

/// Data loaded for a call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedData {
    pub ai: AiData,
    /// Events overlapping the requested window (hidden calendars' events included).
    pub events: Vec<Event>,
    /// FTS5 event hits of any date and workspace (Ask filters them before `prepare()`).
    pub event_hits: Vec<Event>,
    /// FTS5 task hits (not deleted).
    pub tasks: Vec<Task>,
}

/// Result of [`InteractiveDbOp::Load`].
#[derive(Debug, Clone, PartialEq)]
pub struct InteractiveLoaded {
    pub seq: u64,
    pub data: Result<LoadedData, String>,
}

/// Run an [`InteractiveDbOp`] on the DB worker.
pub fn handle_interactive_op(store: &mut Store, op: InteractiveDbOp) -> DbResponse {
    match op {
        InteractiveDbOp::Load { seq, window, fts } => {
            DbResponse::AiInteractive(InteractiveLoaded {
                seq,
                data: load(store, window, fts.as_deref()).map_err(|e| e.to_string()),
            })
        }
        InteractiveDbOp::CreateSubtasks {
            parent_id,
            workspace_id,
            project_id,
            subtasks,
            summary,
            urgency_config,
        } => create_subtasks(
            store,
            parent_id,
            workspace_id,
            project_id,
            &subtasks,
            summary,
            &urgency_config,
        )
        .unwrap_or_else(|e| DbResponse::Error(e.to_string())),
    }
}

fn load(
    store: &Store,
    window: Option<EventWindow>,
    fts: Option<&str>,
) -> Result<LoadedData, muster_store::StoreError> {
    let conn = store.connection();
    let now = Timestamp::now();
    let ai = AiData {
        month_usage: session::month_totals(conn, now, &jiff::tz::TimeZone::system())?,
        grants: AiRepo::consents(conn)?,
    };
    let mut events: Vec<Event> = Vec::new();
    let mut event_hits: Vec<Event> = Vec::new();
    let mut tasks: Vec<Task> = Vec::new();
    if let Some(q) = fts {
        // Not capped to the sent count here: Ask filters by eligibility first.
        tasks = TasksRepo::search_fts(conn, q, false)?
            .into_iter()
            .take(ASK_FTS_SCAN)
            .collect();
        event_hits = EventsRepo::search_fts(conn, q)?
            .into_iter()
            .take(ASK_FTS_SCAN)
            .collect();
    }
    if let Some(w) = window {
        // Same half-open overlap as `ai_ui::load_window_events`, but hidden calendars' events
        // are kept: the planner counts them as busy (`Event::visible`), so a re-roll must see
        // them (masked by the privacy guard like any other event).
        for e in TimeBlocksRepo::list_events(conn)? {
            if e.end > w.from && e.start < w.to {
                events.push(e);
            }
        }
    }
    events.sort_by_key(|e| e.start);
    Ok(LoadedData {
        ai,
        events,
        event_hits,
        tasks,
    })
}

fn create_subtasks(
    store: &mut Store,
    parent_id: TaskId,
    workspace_id: WorkspaceId,
    project_id: Option<ProjectId>,
    subtasks: &[breakdown::Subtask],
    summary: String,
    urgency_config: &UrgencyConfig,
) -> anyhow::Result<DbResponse> {
    let now = Timestamp::now();
    let (_, undo_token) = store.batch(AuditActor::User, now, |batch| {
        for s in subtasks {
            let mut input = NewTask::new(s.title.clone(), workspace_id);
            input.status = TaskStatus::Todo;
            input.parent_id = Some(parent_id);
            input.project_id = project_id;
            input.estimate_min = s.estimate_min;
            TasksRepo::create(batch, input)?;
        }
        Ok(())
    })?;
    let _ = store.recompute_urgency(now, today_local(), urgency_config);
    Ok(DbResponse::MutationApplied {
        snapshot: load_snapshot(store)?,
        undo_token,
        summary,
        created_task_id: None,
        open_detail: false,
    })
}

fn is_ctrl(key: &KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(x) if x.eq_ignore_ascii_case(&c))
}

impl Model {
    /// Resolved `ai = true` for a workspace (inheritance and kind defaults applied).
    fn ws_ai_enabled(&self, id: WorkspaceId) -> bool {
        self.workspaces
            .iter()
            .find(|w| w.id == id)
            .and_then(|w| w.resolve_settings_in(&self.workspaces).ok())
            .is_some_and(|s| s.ai_enabled)
    }

    /// Workspaces a Quick-add capture is aimed at: the active context's workspace and the
    /// parsed `@workspace`.
    fn quick_add_targets(&self, qa: &QuickAddState) -> Vec<WorkspaceId> {
        let mut ids = Vec::new();
        if let Context::Workspace(id) = self.active_context {
            ids.push(id);
        }
        if let Some(ws) = qa.parsed.as_ref().and_then(|p| {
            self.workspaces
                .iter()
                .find(|w| w.slug.eq_ignore_ascii_case(&p.workspace))
        }) && !ids.contains(&ws.id)
        {
            ids.push(ws.id);
        }
        ids
    }

    /// Resolved `ai` / `ai_provider` of a workspace, as `(slug, ai_enabled, pin)`.
    fn ws_ai_settings(&self, id: WorkspaceId) -> Option<(String, bool, Option<String>)> {
        let ws = self.workspaces.iter().find(|w| w.id == id)?;
        let s = ws.resolve_settings_in(&self.workspaces).ok();
        Some((
            ws.slug.clone(),
            s.as_ref().is_some_and(|s| s.ai_enabled),
            s.and_then(|s| s.ai_provider),
        ))
    }

    /// SPEC §10.2 block for one workspace: `ai = false` always blocks; an `ai_provider` pin
    /// blocks when it differs from the routed `provider`.
    fn ws_ai_block(&self, id: WorkspaceId, provider: Option<&str>) -> Option<String> {
        let (slug, enabled, pin) = self.ws_ai_settings(id)?;
        if !enabled {
            return Some(format!("AI off for @{slug}"));
        }
        match (pin, provider) {
            (Some(pin), Some(p)) if pin != p => Some(format!("@{slug} pinned to {pin}")),
            _ => None,
        }
    }

    /// `true` when a Quick-add target has `ai = false` or an `ai_provider` pin (the only
    /// cases where the indicator depends on the routed provider).
    fn quick_add_needs_route(&self, qa: &QuickAddState) -> bool {
        self.quick_add_targets(qa).into_iter().any(|id| {
            self.ws_ai_settings(id)
                .is_some_and(|(_, enabled, pin)| !enabled || pin.is_some())
        })
    }

    /// Provider id Parse with AI routes to right now (`None` = AI off or not configured).
    fn resolve_parse_provider(&self) -> Option<String> {
        route::route(
            &self.config.config.ai,
            Feature::Parse,
            &Overrides::default(),
            self.ai.env.as_ref(),
            self.ai.secrets.as_ref(),
        )
        .ok()
        .map(|r| r.spec.id)
    }

    /// Why `ctrl-a` is blocked for this Quick-add input under `provider`.
    fn quick_add_block_for(&self, qa: &QuickAddState, provider: Option<&str>) -> Option<String> {
        self.quick_add_targets(qa)
            .into_iter()
            .find_map(|id| self.ws_ai_block(id, provider))
    }

    /// Quick-add privacy indicator (`AI off for @slug` / `@slug pinned to <id>`). Shown only
    /// when Parse with AI is routable (SPEC §6.1, §10: AI stays silent without a provider) and
    /// the active context or parsed `@workspace` may not go to that provider.
    #[must_use]
    pub fn quick_add_ai_block(&self, qa: &QuickAddState) -> Option<String> {
        if !self.quick_add_needs_route(qa) {
            return None;
        }
        let provider = match &self.interactive.parse_route {
            Some(cached) => cached.clone(),
            None => self.resolve_parse_provider(),
        }?;
        self.quick_add_block_for(qa, Some(&provider))
    }

    /// Fail-closed check on the prepared call: the capture may be sent only when the workspace
    /// it is aimed at is in this call's eligible scope (resolved `ai = true`, pin equal to the
    /// routed provider, inside the active context).
    fn parse_target_block(&self, slug: &str, prepared: &Prepared) -> Option<String> {
        let Some(ws) = self
            .workspaces
            .iter()
            .find(|w| w.slug.eq_ignore_ascii_case(slug))
        else {
            return Some(format!("@{slug} is not an existing workspace"));
        };
        if prepared.scope.included_ids().contains(&ws.id) {
            return None;
        }
        let why = privacy::scope(
            &self.workspaces,
            &Context::Workspace(ws.id),
            &prepared.route.spec,
            "",
        )
        .excluded
        .into_iter()
        .find(|(e, _)| e.id == ws.id)
        .map_or_else(
            || "outside the active context".to_owned(),
            |(_, why)| why.label(),
        );
        Some(format!("@{} is {why}", ws.slug))
    }

    /// The `@workspace` the deterministic parser assigns to `text` in the open Quick-add.
    fn parse_target_slug(&self, text: &str) -> Option<String> {
        self.parse_target(text).map(|(slug, _)| slug)
    }

    /// The workspace a quick-add text is aimed at, and whether the user typed it (`@slug`).
    fn parse_target(&self, text: &str) -> Option<(String, bool)> {
        let Overlay::QuickAdd(qa) = &self.overlay else {
            return None;
        };
        let ctx = build_quick_add_context(
            qa.context_workspace.clone(),
            &self.workspaces,
            &self.projects,
            &self.categories,
            &self.tags,
            &self.tasks,
            self.now_timestamp(),
        );
        parse_quick_add(text, &ctx).ok().map(|p| {
            let explicit = p
                .spans
                .iter()
                .any(|s| s.kind == muster_core::TokenKind::Workspace);
            (p.workspace, explicit)
        })
    }

    /// `true` while the shared AI dialog runs an Ask Muster call (the Ask modal shows the
    /// stream itself, so the dialog is hidden in the `Running` / `Done` stages).
    #[must_use]
    pub fn ask_owns_ai_dialog(&self) -> bool {
        match (&self.interactive.pending, &self.ai.dialog) {
            (Some((job, Purpose::Ask { .. })), Some(d)) => {
                d.job == *job && matches!(d.stage, AiStage::Running { .. } | AiStage::Done { .. })
            }
            _ => false,
        }
    }

    /// The streamed text of the running Ask call, if any.
    #[must_use]
    pub fn ask_streaming_text(&self) -> Option<&str> {
        if !self.ask_owns_ai_dialog() {
            return None;
        }
        match &self.ai.dialog.as_ref()?.stage {
            AiStage::Running { text } => Some(text),
            _ => None,
        }
    }

    fn interactive_busy(&self) -> bool {
        // A summary stream owns the AI worker without a dialog (as `ai_open_request`).
        self.ai.dialog.is_some()
            || self.ai_summary.running.is_some()
            || self.ai.pending.is_some()
            || self.interactive.loading.is_some()
            || self.interactive.pending.is_some()
    }

    fn start_load(
        &mut self,
        purpose: Purpose,
        window: Option<EventWindow>,
        fts: Option<String>,
    ) -> Vec<EffectCmd> {
        self.interactive.next_seq += 1;
        let seq = self.interactive.next_seq;
        self.interactive.loading = Some((seq, purpose));
        self.dirty = true;
        vec![EffectCmd::Db(DbRequest::AiInteractive(
            InteractiveDbOp::Load { seq, window, fts },
        ))]
    }

    // ------------------------------------------------------------------ triggers

    /// `ctrl-a` in Quick-add: parse the current text with AI (never on plain `enter`).
    pub fn ai_parse_quick_add(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Overlay::QuickAdd(qa) = &self.overlay else {
            return Vec::new();
        };
        let input = qa.input.clone();
        if input.trim().is_empty() {
            self.push_toast(ToastLevel::Info, "Type something to parse with AI", now);
            return Vec::new();
        }
        // `ai = false` blocks whatever the provider; a pin is compared with the provider Parse
        // routes to now. `prepare_parse` re-checks the target against the prepared scope.
        let provider = self.resolve_parse_provider();
        if let Some(reason) = self.quick_add_block_for(qa, provider.as_deref()) {
            self.interactive.quick_add_note = Some(QuickAddNote::Notice {
                input: input.clone(),
                text: format!("ctrl-a: {reason}; nothing sent (Settings > Workspaces)"),
            });
            self.push_toast(
                ToastLevel::Warn,
                format!("Parse with AI declined: {reason}"),
                now,
            );
            return Vec::new();
        }
        if self.interactive_busy() {
            return Vec::new();
        }
        self.start_load(Purpose::Parse { text: input }, None, None)
    }

    /// `r` in Proposal mode: AI re-roll of the current proposal.
    pub fn ai_plan_reroll(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(state) = self.planner.proposal.as_ref() else {
            return Vec::new();
        };
        if state.proposal.blocks.is_empty() && state.proposal.unplaced.is_empty() {
            self.push_toast(ToastLevel::Info, "Nothing to re-roll", now);
            return Vec::new();
        }
        if self.interactive_busy() {
            return Vec::new();
        }
        let span = state.span;
        let tz = self.calendar.tz.clone();
        let window = muster_core::day_bounds(span.start, &tz)
            .ok()
            .zip(muster_core::day_bounds(span.end(), &tz).ok())
            .map(|(a, b)| EventWindow {
                from: a.start,
                to: b.end,
            });
        self.start_load(Purpose::Plan { span }, window, None)
    }

    /// `B` on a task (list or detail): AI breakdown into subtasks.
    pub fn ai_breakdown_task(&mut self, task_id: TaskId, now: Instant) -> Vec<EffectCmd> {
        let Some(task) = self.task_by_id(task_id).filter(|t| !t.is_deleted()) else {
            return Vec::new();
        };
        if !self.ws_ai_enabled(task.workspace_id) {
            let slug = self
                .workspaces
                .iter()
                .find(|w| w.id == task.workspace_id)
                .map_or_else(String::new, |w| w.slug.clone());
            self.push_toast(
                ToastLevel::Warn,
                format!(
                    "Breakdown declined: AI off for @{slug}; nothing sent (Settings > Workspaces)"
                ),
                now,
            );
            return Vec::new();
        }
        if self.interactive_busy() {
            return Vec::new();
        }
        self.start_load(Purpose::Breakdown { task_id }, None, None)
    }

    /// Open Ask Muster (and ask `question` when it is not empty).
    pub fn ask_open(&mut self, question: &str, now: Instant) -> Vec<EffectCmd> {
        if self.interactive.ask.is_none() {
            self.interactive.ask = Some(AskModal::default());
        }
        self.dirty = true;
        let q = question.trim();
        if q.is_empty() {
            return Vec::new();
        }
        self.ask_submit(q.to_owned(), now)
    }

    fn ask_submit(&mut self, question: String, now: Instant) -> Vec<EffectCmd> {
        if self.interactive_busy() {
            self.push_toast(ToastLevel::Info, "Ask Muster is still answering", now);
            return Vec::new();
        }
        let Some(modal) = self.interactive.ask.as_mut() else {
            return Vec::new();
        };
        modal.turns.push(AskTurn {
            question: question.clone(),
            answer: String::new(),
            state: TurnState::Waiting,
        });
        modal.input.clear();
        modal.selected_ref = None;
        let turn = modal.turns.len() - 1;
        let now_ts = self.now_timestamp();
        let span = SignedDuration::from_hours(24 * ASK_WINDOW_DAYS);
        let window = now_ts
            .checked_sub(span)
            .ok()
            .zip(now_ts.checked_add(span).ok())
            .map(|(from, to)| EventWindow { from, to });
        self.start_load(Purpose::Ask { turn }, window, ask::fts_query(&question))
    }

    // ------------------------------------------------------------------ data → dialog

    /// DB worker result: prepare the call on exactly the loaded data.
    pub(crate) fn ai_interactive_loaded(
        &mut self,
        res: InteractiveLoaded,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let Some((seq, purpose)) = self.interactive.loading.take() else {
            return Vec::new();
        };
        if seq != res.seq {
            self.interactive.loading = Some((seq, purpose));
            return Vec::new();
        }
        self.dirty = true;
        let data = match res.data {
            Ok(d) => d,
            Err(e) => {
                self.interactive_failed(&purpose, format!("AI data: {e}"), now);
                return Vec::new();
            }
        };
        self.ai.data = data.ai.clone();
        // Another AI request (a summary) started while this one loaded: never
        // replace its dialog or stream.
        if self.ai.dialog.is_some()
            || self.ai_summary.running.is_some()
            || self.ai.pending.is_some()
        {
            self.interactive_failed(
                &purpose,
                "Another AI request is running; nothing sent".to_owned(),
                now,
            );
            return Vec::new();
        }
        let built = match &purpose {
            Purpose::Parse { text } => self.prepare_parse(text),
            Purpose::Plan { span } => self.prepare_plan(*span, &data),
            Purpose::Breakdown { task_id } => self.prepare_breakdown(*task_id),
            Purpose::Ask { turn } => self.prepare_ask(*turn, &data),
        };
        let (prepared, title) = match built {
            Ok(v) => v,
            Err(msg) => {
                self.interactive_failed(&purpose, msg, now);
                return Vec::new();
            }
        };
        if let (Purpose::Ask { .. }, Some(m)) = (&purpose, self.interactive.ask.as_mut()) {
            m.pill = Some(prepared.pill_with(self.glyphs.sep_dot()));
        }
        let job = self.ai.next_job;
        self.ai.next_job += 1;
        let mut dialog = AiDialog {
            job,
            title,
            consent_pending: prepared.consent.clone(),
            prepared: Box::new(prepared),
            stage: AiStage::Failed(String::new()),
            allow_once: false,
            previewed: false,
            cancel: CancelToken::new(),
            summary: None,
            preview_max_scroll: std::cell::Cell::new(u16::MAX),
            workspaces_gen: self.home.settings.config_watch.generation,
        };
        let cmds = self.ai_advance(&mut dialog);
        self.ai.dialog = Some(dialog);
        self.interactive.pending = Some((job, purpose));
        cmds
    }

    fn prepare_with(
        &self,
        feature: Feature,
        prompt: Prompt,
        tasks: &[Task],
        events: &[Event],
    ) -> Result<Prepared, String> {
        let label = self.active_context_label();
        let input = PrepareInput {
            cfg: &self.config.config.ai,
            feature,
            overrides: &Overrides::default(),
            env: self.ai.env.as_ref(),
            secrets: self.ai.secrets.as_ref(),
            workspaces: &self.workspaces,
            context: &self.active_context,
            context_label: &label,
            tasks,
            events,
            grants: &self.ai.data.grants,
            month_usage: &self.ai.data.month_usage,
            trigger: Trigger::OnDemand,
            allow_once: false,
            limits: Limits::default(),
        };
        session::prepare(&input, prompt).map_err(|e| e.to_string())
    }

    fn prepare_parse(&self, text: &str) -> Result<(Prepared, String), String> {
        let mut prepared = self.prepare_with(Feature::Parse, parse::prompt(), &[], &[])?;
        // Fail closed (SPEC §10.2): the workspace the text is aimed at must be eligible for this
        // call's provider and inside the active context, otherwise nothing is sent.
        let slug = self.parse_target_slug(text).ok_or_else(|| {
            "Parse with AI declined: no task title to parse; nothing sent".to_owned()
        })?;
        if let Some(why) = self.parse_target_block(&slug, &prepared) {
            return Err(format!("Parse with AI declined: {why}; nothing sent"));
        }
        let catalog = self.parse_catalog(&prepared.scope);
        let zoned = self
            .now_timestamp()
            .to_zoned_datetime(self.calendar.tz.clone());
        features::set_question(&mut prepared, &parse::question(text, &zoned, &catalog));
        Ok((prepared, "Parse with AI".to_owned()))
    }

    fn parse_catalog(&self, scope: &Scope) -> parse::Catalog {
        let ids = scope.included_ids();
        let slug = |id: WorkspaceId| {
            self.workspaces
                .iter()
                .find(|w| w.id == id)
                .map(|w| w.slug.clone())
        };
        let mut tags: Vec<String> = Vec::new();
        for t in self.tasks.iter().filter(|t| ids.contains(&t.workspace_id)) {
            for tag in &t.tags {
                if let Some(tg) = self.tags.iter().find(|x| x.id == *tag)
                    && !tags.contains(&tg.name)
                {
                    tags.push(tg.name.clone());
                }
            }
        }
        tags.sort();
        tags.truncate(100);
        parse::Catalog {
            workspaces: scope.included.iter().filter_map(|e| slug(e.id)).collect(),
            projects: self
                .projects
                .iter()
                .filter(|p| ids.contains(&p.workspace_id))
                .filter_map(|p| slug(p.workspace_id).map(|s| (s, p.name.clone())))
                .take(100)
                .collect(),
            tags,
        }
    }

    fn prepare_plan(
        &self,
        span: PlanSpan,
        data: &LoadedData,
    ) -> Result<(Prepared, String), String> {
        let state = self
            .planner
            .proposal
            .as_ref()
            .filter(|s| s.span == span)
            .ok_or_else(|| "Proposal closed; AI re-roll cancelled".to_owned())?;
        let tasks = plan::proposal_tasks(&state.proposal, &self.tasks);
        let mut prepared = self
            .prepare_with(Feature::Plan, plan::prompt(), &tasks, &data.events)
            .map_err(|e| format!("{e}; keeping the deterministic proposal"))?;
        let proposal = state.proposal.clone();
        let rejected = state.rejected.clone();
        let question = self.plan_with(&rejected, |input| {
            let ctx = plan::PlanContext {
                input,
                span,
                proposal: &proposal,
                scope: &prepared.scope,
            };
            (!ctx.payload_tasks().is_empty()).then(|| plan::question(&ctx))
        });
        let Some(question) = question else {
            return Err(
                "No task in an AI-enabled workspace to re-roll; keeping the deterministic proposal"
                    .to_owned(),
            );
        };
        features::set_question(&mut prepared, &question);
        Ok((prepared, "AI re-roll".to_owned()))
    }

    fn prepare_breakdown(&self, task_id: TaskId) -> Result<(Prepared, String), String> {
        let task = self
            .task_by_id(task_id)
            .filter(|t| !t.is_deleted())
            .cloned()
            .ok_or_else(|| "Task not found".to_owned())?;
        let mut prepared = self.prepare_with(
            Feature::Breakdown,
            breakdown::prompt(),
            std::slice::from_ref(&task),
            &[],
        )?;
        if !prepared.scope.included_ids().contains(&task.workspace_id) {
            return Err(
                "Breakdown declined: this task's workspace is excluded from AI; nothing sent"
                    .to_owned(),
            );
        }
        features::set_question(&mut prepared, &breakdown::question(task.display_id.get()));
        Ok((prepared, format!("Breakdown #{}", task.display_id.get())))
    }

    fn prepare_ask(&self, turn: usize, data: &LoadedData) -> Result<(Prepared, String), String> {
        let modal = self
            .interactive
            .ask
            .as_ref()
            .ok_or_else(|| "Ask Muster closed".to_owned())?;
        let q = modal
            .turns
            .get(turn)
            .map(|t| t.question.clone())
            .ok_or_else(|| "Ask Muster closed".to_owned())?;
        let history: Vec<(String, String)> = modal.turns[..turn]
            .iter()
            .filter(|t| t.state == TurnState::Done)
            .map(|t| (t.question.clone(), t.answer.clone()))
            .collect();
        let in_ctx = self.context_workspace_ids();
        // FTS5 hits only from workspaces eligible for the routed provider (SPEC §10.2): an
        // excluded item that matches the question must not reach `prepare()`, not even as a
        // Busy slot. The scope comes from the same inputs as the call below.
        let eligible = self
            .prepare_with(Feature::Ask, ask::prompt(), &[], &[])?
            .scope
            .included_ids();
        let (mut tasks, event_hits) = eligible_fts_hits(&data.tasks, &data.event_hits, &eligible);
        // Context filter: recent completions and the most urgent open tasks of the context.
        let since = self
            .now_timestamp()
            .checked_sub(SignedDuration::from_hours(24 * ASK_WINDOW_DAYS))
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let mut recent: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| !t.is_deleted() && in_ctx.contains(&t.workspace_id))
            .filter(|t| t.status.is_open() || t.completed_at.is_some_and(|c| c >= since))
            .collect();
        recent.sort_by(|a, b| {
            b.completed_at
                .cmp(&a.completed_at)
                .then(b.urgency.total_cmp(&a.urgency))
        });
        for t in recent.into_iter().take(ASK_CONTEXT_TASKS) {
            if !tasks.iter().any(|x| x.id == t.id) {
                tasks.push(t.clone());
            }
        }
        // Window events of the context (excluded ones are masked as Busy by the guard) plus the
        // eligible FTS5 event hits. Hidden calendars' events are dropped, as in the Daily Brief.
        let mut events: Vec<Event> = data
            .events
            .iter()
            .filter(|e| e.visible && in_ctx.contains(&e.workspace_id))
            .cloned()
            .collect();
        for e in event_hits {
            if !events.iter().any(|x| x.id == e.id) {
                events.push(e);
            }
        }
        events.sort_by_key(|e| e.start);
        let mut prepared = self.prepare_with(Feature::Ask, ask::prompt(), &tasks, &events)?;
        features::set_question(&mut prepared, &ask::question(&q, &history));
        Ok((prepared, "Ask Muster".to_owned()))
    }

    // ------------------------------------------------------------------ results

    fn interactive_failed(&mut self, purpose: &Purpose, msg: String, now: Instant) {
        self.dirty = true;
        match purpose {
            Purpose::Parse { text } => {
                self.interactive.quick_add_note = Some(QuickAddNote::Notice {
                    input: text.clone(),
                    text: msg.clone(),
                });
                self.push_toast(ToastLevel::Warn, msg, now);
            }
            Purpose::Plan { .. } => {
                let text = if msg.contains("deterministic") {
                    msg
                } else {
                    format!("AI re-roll failed ({msg}); keeping the deterministic proposal")
                };
                self.push_toast(ToastLevel::Error, text, now);
            }
            Purpose::Breakdown { .. } => self.push_toast(ToastLevel::Warn, msg, now),
            Purpose::Ask { turn } => {
                if let Some(t) = self
                    .interactive
                    .ask
                    .as_mut()
                    .and_then(|m| m.turns.get_mut(*turn))
                {
                    t.state = TurnState::Failed(msg);
                } else {
                    self.push_toast(ToastLevel::Warn, msg, now);
                }
            }
        }
    }

    /// Drop a pending job whose dialog was closed (cancel / esc) without a result.
    fn interactive_sync(&mut self, now: Instant) {
        let Some((job, _)) = &self.interactive.pending else {
            return;
        };
        if self.ai.dialog.as_ref().is_some_and(|d| d.job == *job) {
            return;
        }
        if let Some((_, purpose)) = self.interactive.pending.take() {
            self.interactive_failed(&purpose, "Cancelled; nothing was sent or saved".into(), now);
        }
    }

    /// After every AI worker event: route a finished call of ours back to its feature.
    pub(crate) fn ai_interactive_after_event(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some((job, _)) = &self.interactive.pending else {
            return Vec::new();
        };
        let Some(d) = self.ai.dialog.as_ref().filter(|d| d.job == *job) else {
            self.interactive_sync(now);
            return Vec::new();
        };
        let outcome = match &d.stage {
            AiStage::Done {
                text,
                finish,
                usage,
            } => Ok(ChatResponse {
                text: text.clone(),
                finish: *finish,
                usage: *usage,
            }),
            AiStage::Failed(msg) => Err(msg.clone()),
            _ => return Vec::new(),
        };
        let scope = d.prepared.scope.clone();
        let pill = d.prepared.pill_with(self.glyphs.sep_dot());
        self.ai.dialog = None;
        let Some((_, purpose)) = self.interactive.pending.take() else {
            return Vec::new();
        };
        self.dirty = true;
        match outcome {
            Err(msg) => {
                let msg = if msg.is_empty() {
                    "AI request failed".into()
                } else {
                    msg
                };
                self.interactive_failed(&purpose, msg, now);
                Vec::new()
            }
            Ok(resp) => self.interactive_finish(purpose, &resp, &scope, pill, now),
        }
    }

    fn interactive_finish(
        &mut self,
        purpose: Purpose,
        resp: &ChatResponse,
        scope: &Scope,
        pill: String,
        now: Instant,
    ) -> Vec<EffectCmd> {
        match purpose {
            Purpose::Parse { text } => {
                match parse::decode(resp) {
                    Ok(mut task) => {
                        // Only names that were offered: an unknown workspace falls back to the
                        // checked target, an unknown project is dropped.
                        // An explicit `@workspace` is kept over the reply's.
                        let (target, explicit) = self.parse_target(&text).unzip();
                        task.restrict_to(
                            &self.parse_catalog(scope),
                            target.as_deref(),
                            explicit.unwrap_or(false),
                        );
                        let rewritten = parse::to_quick_add(&task);
                        let (ws, pr, cats, tags, tasks, ts) = (
                            self.workspaces.clone(),
                            self.projects.clone(),
                            self.categories.clone(),
                            self.tags.clone(),
                            self.tasks.clone(),
                            self.now_timestamp(),
                        );
                        if let Overlay::QuickAdd(qa) = &mut self.overlay {
                            qa.input.clone_from(&rewritten);
                            qa.cursor = qa.input.len();
                            qa.pending_confirm = None;
                            qa.reparse(&ws, &pr, &cats, &tags, &tasks, ts);
                            self.interactive.quick_add_note = Some(QuickAddNote::Parsed {
                                input: rewritten,
                                pill,
                            });
                            self.push_toast(
                                ToastLevel::Success,
                                "Parsed with AI: review the chips, enter saves",
                                now,
                            );
                        }
                    }
                    Err(e) => self.interactive_failed(
                        &Purpose::Parse { text },
                        format!("AI parse failed ({e}); your text is unchanged"),
                        now,
                    ),
                }
                Vec::new()
            }
            Purpose::Plan { span } => {
                self.finish_plan(span, resp, scope, now);
                Vec::new()
            }
            Purpose::Breakdown { task_id } => {
                match breakdown::decode(resp) {
                    Ok(subtasks) => {
                        if let Some(task) = self.task_by_id(task_id) {
                            self.interactive.breakdown = Some(BreakdownModal {
                                task_id,
                                display_id: task.display_id.get(),
                                title: task.title.clone(),
                                items: subtasks
                                    .into_iter()
                                    .map(|subtask| BreakdownItem {
                                        subtask,
                                        accepted: false,
                                    })
                                    .collect(),
                                selected: 0,
                                pill,
                            });
                        }
                    }
                    Err(e) => self.push_toast(
                        ToastLevel::Warn,
                        format!("Breakdown failed ({e}); nothing was created"),
                        now,
                    ),
                }
                Vec::new()
            }
            Purpose::Ask { turn } => {
                if let Some(t) = self
                    .interactive
                    .ask
                    .as_mut()
                    .and_then(|m| m.turns.get_mut(turn))
                {
                    t.answer = resp.text.trim().to_owned();
                    t.state = match resp.finish {
                        FinishReason::Stop => TurnState::Done,
                        FinishReason::MaxTokens if !t.answer.is_empty() => TurnState::Done,
                        f => TurnState::Failed(format!(
                            "The answer ended early ({}); nothing was saved",
                            f.as_str()
                        )),
                    };
                }
                Vec::new()
            }
        }
    }

    fn finish_plan(&mut self, span: PlanSpan, resp: &ChatResponse, scope: &Scope, now: Instant) {
        let Some(state) = self.planner.proposal.as_ref().filter(|s| s.span == span) else {
            self.push_toast(
                ToastLevel::Info,
                "Proposal closed before the AI re-roll finished",
                now,
            );
            return;
        };
        let proposal = state.proposal.clone();
        let rejected = state.rejected.clone();
        let result = self.plan_with(&rejected, |input| {
            plan::decode(
                &plan::PlanContext {
                    input,
                    span,
                    proposal: &proposal,
                    scope,
                },
                resp,
            )
        });
        match result {
            Ok(revised) => {
                let n = revised.proposal.blocks.len();
                if let Some(state) = self.planner.proposal.as_mut() {
                    state.proposal = revised.proposal;
                    state.selected = 0;
                    state.ai_rerolled = true;
                }
                let why = if revised.rationale.is_empty() {
                    String::new()
                } else {
                    format!(": {}", revised.rationale)
                };
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "AI re-roll validated ({n} block{}){why} - enter accepts",
                        if n == 1 { "" } else { "s" }
                    ),
                    now,
                );
            }
            Err(rej) => self.push_toast(
                ToastLevel::Error,
                format!("AI plan rejected ({rej}); keeping the deterministic proposal"),
                now,
            ),
        }
    }

    // ------------------------------------------------------------------ keys

    /// Modal keys for Breakdown / Ask, `ctrl-a` in Quick-add and `?` in the palette
    /// (`Some` = consumed). Runs right after the AI dialog's own key hook.
    pub(crate) fn ai_interactive_pre_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        self.interactive_sync(now);
        self.refresh_parse_route();
        if self.interactive.breakdown.is_some() {
            return Some(self.breakdown_key(key, now));
        }
        if self.interactive.ask.is_some() {
            return Some(self.ask_key(key, now));
        }
        match &self.overlay {
            Overlay::QuickAdd(_) if is_ctrl(&key, 'a') => Some(self.ai_parse_quick_add(now)),
            Overlay::CommandPalette(p)
                if key.code == KeyCode::Enter && p.query.starts_with('?') =>
            {
                let q = p.query[1..].to_owned();
                self.overlay = Overlay::None;
                Some(self.ask_open(&q, now))
            }
            _ => None,
        }
    }

    /// Resolve the Parse route once per Quick-add session, only when the indicator needs it;
    /// forget it when Quick-add is closed.
    fn refresh_parse_route(&mut self) {
        let Overlay::QuickAdd(qa) = &self.overlay else {
            self.interactive.parse_route = None;
            return;
        };
        if self.interactive.parse_route.is_none() && self.quick_add_needs_route(qa) {
            self.interactive.parse_route = Some(self.resolve_parse_provider());
        }
    }

    fn breakdown_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Some(m) = self.interactive.breakdown.as_mut() else {
            return Vec::new();
        };
        self.dirty = true;
        let n = m.items.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down if n > 0 => m.selected = (m.selected + 1).min(n - 1),
            KeyCode::Char('k') | KeyCode::Up => m.selected = m.selected.saturating_sub(1),
            KeyCode::Char(' ' | 'x') => {
                if let Some(it) = m.items.get_mut(m.selected) {
                    it.accepted = !it.accepted;
                }
            }
            KeyCode::Char('a') => {
                let all = m.items.iter().all(|i| i.accepted);
                for it in &mut m.items {
                    it.accepted = !all;
                }
            }
            KeyCode::Enter => {
                let accepted: Vec<breakdown::Subtask> = m
                    .items
                    .iter()
                    .filter(|i| i.accepted)
                    .map(|i| i.subtask.clone())
                    .collect();
                if accepted.is_empty() {
                    self.push_toast(
                        ToastLevel::Info,
                        "Tick subtasks with space first (esc cancels)",
                        now,
                    );
                    return Vec::new();
                }
                let task_id = m.task_id;
                let display = m.display_id;
                self.interactive.breakdown = None;
                let Some(parent) = self.task_by_id(task_id).cloned() else {
                    self.push_toast(ToastLevel::Warn, "Task no longer exists", now);
                    return Vec::new();
                };
                let count = accepted.len();
                return vec![EffectCmd::Db(DbRequest::AiInteractive(
                    InteractiveDbOp::CreateSubtasks {
                        parent_id: task_id,
                        workspace_id: parent.workspace_id,
                        project_id: parent.project_id,
                        subtasks: accepted,
                        summary: format!(
                            "Added {count} subtask{} to #{display}{UNDO_HINT}",
                            if count == 1 { "" } else { "s" }
                        ),
                        urgency_config: self.config.config.urgency.clone(),
                    },
                ))];
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                self.interactive.breakdown = None;
                self.push_toast(
                    ToastLevel::Info,
                    "Breakdown discarded (nothing created)",
                    now,
                );
            }
            _ => {}
        }
        Vec::new()
    }

    fn ask_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        self.dirty = true;
        let refs = self
            .interactive
            .ask
            .as_ref()
            .map(|m| m.refs(&self.tasks))
            .unwrap_or_default();
        let Some(m) = self.interactive.ask.as_mut() else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                // History is dropped with the modal: never persisted.
                self.interactive.ask = None;
                self.interactive.loading = None;
            }
            KeyCode::Tab | KeyCode::BackTab if !refs.is_empty() => {
                let n = refs.len();
                m.selected_ref = Some(match (m.selected_ref, key.code) {
                    (None, KeyCode::BackTab) => n - 1,
                    (None, _) => 0,
                    (Some(i), KeyCode::BackTab) => (i + n - 1) % n,
                    (Some(i), _) => (i + 1) % n,
                });
            }
            KeyCode::Enter => {
                let q = m.input.trim().to_owned();
                if !q.is_empty() {
                    return self.ask_submit(q, now);
                }
                if let Some(n) = m.selected_ref.and_then(|i| refs.get(i)).copied() {
                    return self.ask_jump(n, now);
                }
            }
            KeyCode::Backspace => {
                m.input.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                m.input.clear();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                m.input.push(c);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Jump to `#n` from an answer: closes Ask Muster (dropping its history) and opens the task.
    fn ask_jump(&mut self, display: u64, now: Instant) -> Vec<EffectCmd> {
        let Some(task) = self
            .tasks
            .iter()
            .find(|t| t.display_id.get() == display && !t.is_deleted())
        else {
            return Vec::new();
        };
        let hit = SearchHit {
            kind: SearchKind::Task,
            id: task.id.to_string(),
            title: format!("#{display} {}", task.title),
            detail: String::new(),
            url: None,
        };
        self.interactive.ask = None;
        self.open_search_hit(&hit, now)
    }
}
