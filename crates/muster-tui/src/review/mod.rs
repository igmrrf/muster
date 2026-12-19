//! Ticket 25: the Review screen (`7` / `gr`) with the **Shutdown** and **Weekly** review
//! wizards (SPEC §3.2, §6.7, §11 #4, §12.4).
//!
//! `gr` (and the screen with no wizard open) shows a picker: `s` starts the Shutdown review,
//! `w` the Weekly review, so `grs` / `grw` open them directly. The palette has "Shutdown
//! review" and "Weekly review" entries. Each wizard has five steps (`n` / `]` next,
//! `N` / `[` previous, `esc` back to the picker). Its data is loaded read-only on the DB
//! worker ([`db::ReviewDbOp`]) and reloaded after every snapshot, so a mutation or an `u` /
//! `ctrl-r` shows at once. Every mutation goes through the existing task / time-entry
//! requests, so each is one audited batch on the session undo stack.
//!
//! The summary steps call [`Model::summary_open`] (ticket 23) with
//! [`SummaryKind::Daily`] / [`SummaryKind::Weekly`]: cache, template fallback, consent,
//! privacy guard and the period-scoped events all come from there. The last overlay text is
//! kept on the step so `y` copies it after the overlay closes.

pub mod db;
mod shutdown;
mod weekly;

use std::collections::HashSet;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_ai::features::summary::SummaryKind;
use muster_core::{Task, TaskId, TaskStatus};

use self::db::{ReviewData, ReviewDbOp, ReviewDbResult};
use crate::db::DbRequest;
use crate::keymap::Action;
use crate::model::{EffectCmd, Model, Screen, ToastLevel};
use crate::motion::MotionEvent;
use crate::tasks_state::{
    InlinePromptKind, InlinePromptState, date_time_to_timestamp, date_to_eod_timestamp, shift_days,
    ts_to_local_zoned,
};

/// Which wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewKind {
    Shutdown,
    Weekly,
}

impl ReviewKind {
    /// Both wizards, in picker order.
    pub const ALL: [Self; 2] = [Self::Shutdown, Self::Weekly];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Shutdown => "Shutdown review",
            Self::Weekly => "Weekly review",
        }
    }

    /// Picker key (`s` / `w`, so `grs` / `grw` work).
    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Self::Shutdown => 's',
            Self::Weekly => 'w',
        }
    }

    #[must_use]
    pub const fn blurb(self) -> &'static str {
        match self {
            Self::Shutdown => "Unfinished today, stale rolled, time, day summary, tomorrow",
            Self::Weekly => "Inbox, waiting & someday, projects, stats, summary",
        }
    }

    /// Step titles (five each).
    #[must_use]
    pub const fn steps(self) -> [&'static str; 5] {
        match self {
            Self::Shutdown => [
                "Incomplete today",
                "Stale rolled tasks",
                "Time & focus",
                "Daily summary",
                "Tomorrow",
            ],
            Self::Weekly => [
                "Inbox sweep",
                "Waiting & someday",
                "Project health",
                "Weekly stats",
                "Weekly summary",
            ],
        }
    }

    /// Index of the summary step and its kind.
    #[must_use]
    pub const fn summary_step(self) -> (usize, SummaryKind) {
        match self {
            // The day being shut down: completions and time from today 00:00 to now, the
            // same day as step 3 (`Standup` would describe yesterday).
            Self::Shutdown => (3, SummaryKind::Daily),
            Self::Weekly => (4, SummaryKind::Weekly),
        }
    }
}

/// Number of steps in each wizard.
pub const STEP_COUNT: usize = 5;

/// A summary captured from the ticket 23 overlay (kept after it closes, for `y`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSummary {
    pub label: String,
    pub text: String,
}

/// An open wizard.
#[derive(Debug, Clone, PartialEq)]
pub struct Wizard {
    pub kind: ReviewKind,
    pub step: usize,
    pub selected: usize,
    pub data: Option<ReviewData>,
    pub loading: bool,
    /// Reload on the next tick (a snapshot arrived).
    pub stale: bool,
    pub seq: u64,
    /// Context the data was loaded for (a context switch reloads).
    pub context: Option<muster_core::Context>,
    /// Stale rolled tasks dismissed with "Keep" for this review (`rollover_count` unchanged).
    pub kept: HashSet<TaskId>,
    /// Wizard-local prefix (`z` defer, `s` status) waiting for its second key.
    pub pending: Option<char>,
    /// `#` pressed: `y` confirms deleting this task.
    pub confirm_delete: Option<TaskId>,
    pub summary: Option<CapturedSummary>,
    /// Data changed after the summary was captured (a mutation, undo / redo or another
    /// process): the next visit to the summary step regenerates it instead of serving the
    /// cached text (P-112).
    pub summary_stale: bool,
}

impl Wizard {
    fn new(kind: ReviewKind) -> Self {
        Self {
            kind,
            step: 0,
            selected: 0,
            data: None,
            loading: false,
            stale: true,
            seq: 0,
            context: None,
            kept: HashSet::new(),
            pending: None,
            confirm_delete: None,
            summary: None,
            summary_stale: false,
        }
    }

    /// Shutdown data, when loaded.
    #[must_use]
    pub fn shutdown(&self) -> Option<&muster_store::ShutdownReview> {
        match &self.data {
            Some(ReviewData::Shutdown(d)) => Some(d),
            _ => None,
        }
    }

    /// Weekly data, when loaded.
    #[must_use]
    pub fn weekly(&self) -> Option<&muster_store::WeeklyReview> {
        match &self.data {
            Some(ReviewData::Weekly(d)) => Some(d),
            _ => None,
        }
    }

    /// Stale rolled tasks still shown (not kept).
    #[must_use]
    pub fn stale_rows(&self) -> Vec<&Task> {
        self.shutdown()
            .map(|d| {
                d.stale
                    .iter()
                    .filter(|t| !self.kept.contains(&t.id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Selectable rows on the current step.
    #[must_use]
    pub fn row_count(&self) -> usize {
        match (self.kind, self.step) {
            (ReviewKind::Shutdown, 0) => self.shutdown().map_or(0, |d| d.incomplete.len()),
            (ReviewKind::Shutdown, 1) => self.stale_rows().len(),
            (ReviewKind::Shutdown, 2) => self
                .shutdown()
                .map_or(0, |d| d.entries.len() + d.untracked.len()),
            (ReviewKind::Shutdown, 4) => self
                .shutdown()
                .map_or(0, |d| d.tomorrow_events.len() + d.tomorrow_tasks.len()),
            (ReviewKind::Weekly, 1) => self
                .weekly()
                .map_or(0, |d| d.waiting.len() + d.stale_someday.len()),
            (ReviewKind::Weekly, 2) => self.weekly().map_or(0, |d| d.projects.len()),
            _ => 0,
        }
    }

    /// Selected row index clamped to the rows on this step.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.selected.min(self.row_count().saturating_sub(1))
    }
}

/// Review screen state on the model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReviewUi {
    /// Picker row (Shutdown / Weekly).
    pub picker: usize,
    pub wizard: Option<Wizard>,
    next_seq: u64,
}

fn plain(key: &KeyEvent) -> bool {
    key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT
}

impl Model {
    /// Start `kind` on the Review screen (picker `s` / `w`, palette entries).
    pub fn review_start(&mut self, kind: ReviewKind) -> Vec<EffectCmd> {
        let mut cmds = if self.screen == Screen::Review {
            Vec::new()
        } else {
            self.navigate_to(Screen::Review)
        };
        self.review.wizard = Some(Wizard::new(kind));
        self.review.picker = ReviewKind::ALL.iter().position(|k| *k == kind).unwrap_or(0);
        self.dirty = true;
        cmds.extend(self.review_load());
        cmds
    }

    /// `gr`: the Review screen with the picker (an open wizard is closed).
    pub(crate) fn review_action(&mut self, action: Action) -> Option<Vec<EffectCmd>> {
        // `gg` / `G` inside a wizard move its cursor, not the global list cursor (P-116).
        if matches!(action, Action::GoTop | Action::MoveBottom)
            && self.screen == Screen::Review
            && let Some(w) = self.review.wizard.as_mut()
        {
            w.selected = if action == Action::GoTop {
                0
            } else {
                w.row_count().saturating_sub(1)
            };
            self.dirty = true;
            return Some(Vec::new());
        }
        if action != Action::GoReview {
            return None;
        }
        self.review.wizard = None;
        self.dirty = true;
        Some(self.navigate_to(Screen::Review))
    }

    fn review_load(&mut self) -> Vec<EffectCmd> {
        let Some(w) = self.review.wizard.as_mut() else {
            return Vec::new();
        };
        self.review.next_seq += 1;
        w.seq = self.review.next_seq;
        w.loading = true;
        w.stale = false;
        w.context = Some(self.active_context);
        vec![EffectCmd::Db(DbRequest::Review(ReviewDbOp {
            seq: w.seq,
            kind: w.kind,
            context: self.active_context,
            now: self.now_timestamp(),
            tz: self.calendar.tz.clone(),
        }))]
    }

    /// After a snapshot (mutation, undo / redo, another process): reload on the next tick.
    pub(crate) fn review_after_snapshot(&mut self) {
        if let Some(w) = self.review.wizard.as_mut() {
            w.stale = true;
            // P-112: a summary captured before this change no longer describes the data.
            if w.summary.is_some() {
                w.summary_stale = true;
            }
        }
    }

    /// Open the summary overlay for the wizard's summary step: a stale captured summary is
    /// dropped and regenerated (P-112), otherwise `regenerate` decides.
    fn review_open_summary(&mut self, regenerate: bool) -> Vec<EffectCmd> {
        let Some(w) = self.review.wizard.as_mut() else {
            return Vec::new();
        };
        let (_, kind) = w.kind.summary_step();
        let regenerate = regenerate || std::mem::take(&mut w.summary_stale);
        if regenerate {
            w.summary = None;
        }
        // The summary period uses the review's zone (t28 P-113 batch b).
        self.summary_open_in(kind, regenerate, self.calendar.tz.clone())
    }

    /// Per-tick: reload stale data and keep the last summary text.
    pub(crate) fn review_tick(&mut self) -> Vec<EffectCmd> {
        self.review_observe_summary();
        let context = self.active_context;
        let reload = self
            .review
            .wizard
            .as_ref()
            .is_some_and(|w| (w.stale || w.context != Some(context)) && !w.loading);
        if reload {
            return self.review_load();
        }
        Vec::new()
    }

    /// The DB worker answered a [`ReviewDbOp`].
    pub(crate) fn review_db_result(&mut self, res: ReviewDbResult, now: Instant) -> Vec<EffectCmd> {
        let Some(w) = self.review.wizard.as_mut() else {
            return Vec::new();
        };
        if res.seq != w.seq {
            return Vec::new();
        }
        w.loading = false;
        self.dirty = true;
        match res.data {
            Ok(data) => {
                w.data = Some(data);
                w.selected = w.cursor();
                if w.stale {
                    return self.review_load();
                }
            }
            Err(e) => self.push_toast(ToastLevel::Error, format!("Review data: {e}"), now),
        }
        Vec::new()
    }

    /// Keep the summary overlay's text on the wizard's summary step (for `y` later).
    pub(crate) fn review_observe_summary(&mut self) {
        let Some(w) = self.review.wizard.as_mut() else {
            return;
        };
        let (_, kind) = w.kind.summary_step();
        let Some(overlay) = self.ai_summary.overlay.as_ref() else {
            return;
        };
        if overlay.kind != kind {
            return;
        }
        if let Some(text) = overlay.copy_text() {
            let captured = CapturedSummary {
                label: overlay.label.clone(),
                text,
            };
            if w.summary.as_ref() != Some(&captured) {
                w.summary = Some(captured);
                self.dirty = true;
            }
        }
    }

    /// Review screen keys (`None` = not consumed: global keys such as `u`, `ctrl-r`, `g…`,
    /// `1`–`7`, `?`, `ctrl-k`, `q` keep working inside the wizard).
    pub(crate) fn review_pre_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        if self.screen != Screen::Review || self.pending_prefix.is_some() {
            return None;
        }
        self.review_observe_summary();
        let Some(w) = self.review.wizard.as_mut() else {
            return self.review_picker_key(key);
        };
        // `#` confirmation: `y` deletes, any other key cancels.
        if let Some(id) = w.confirm_delete.take() {
            self.dirty = true;
            if key.code == KeyCode::Char('y') && plain(&key) {
                return Some(vec![EffectCmd::Db(DbRequest::SoftDeleteTasks {
                    task_ids: vec![id],
                    urgency_config: self.config.config.urgency.clone(),
                })]);
            }
            self.push_toast(ToastLevel::Info, "Delete cancelled", now);
            return Some(Vec::new());
        }
        if !plain(&key) {
            return None;
        }
        let kind = w.kind;
        if w.pending.is_some() {
            return Some(match kind {
                ReviewKind::Shutdown => self.shutdown_key(key, now).unwrap_or_default(),
                ReviewKind::Weekly => Vec::new(),
            });
        }
        match key.code {
            KeyCode::Esc => {
                self.review.wizard = None;
                self.dirty = true;
                return Some(Vec::new());
            }
            KeyCode::Char('n' | ']') => return Some(self.review_step(1, now)),
            KeyCode::Char('N' | '[') => return Some(self.review_step(-1, now)),
            KeyCode::Char('j') | KeyCode::Down => {
                let w = self.review.wizard.as_mut()?;
                w.selected = (w.cursor() + 1).min(w.row_count().saturating_sub(1));
                self.dirty = true;
                return Some(Vec::new());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let w = self.review.wizard.as_mut()?;
                w.selected = w.cursor().saturating_sub(1);
                self.dirty = true;
                return Some(Vec::new());
            }
            KeyCode::Char('G') => {
                // Last row of the step (P-116; `gg` arrives as `Action::GoTop`).
                return self.review_action(Action::MoveBottom);
            }
            _ => {}
        }
        let step = self.review.wizard.as_ref()?.step;
        if step == kind.summary_step().0 {
            return self.review_summary_key(key, now);
        }
        // Unhandled keys (`None`) fall through to the global layer.
        match kind {
            ReviewKind::Shutdown => self.shutdown_key(key, now),
            ReviewKind::Weekly => self.weekly_key(key, now),
        }
    }

    fn review_picker_key(&mut self, key: KeyEvent) -> Option<Vec<EffectCmd>> {
        if !plain(&key) {
            return None;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.review.picker = (self.review.picker + 1).min(ReviewKind::ALL.len() - 1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.review.picker = self.review.picker.saturating_sub(1);
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                let kind = ReviewKind::ALL[self.review.picker.min(ReviewKind::ALL.len() - 1)];
                return Some(self.review_start(kind));
            }
            KeyCode::Char(c) => {
                let kind = ReviewKind::ALL.into_iter().find(|k| k.key() == c)?;
                return Some(self.review_start(kind));
            }
            _ => return None,
        }
        self.dirty = true;
        Some(Vec::new())
    }

    /// Move `delta` steps; past the last step the wizard finishes. Entering the summary step
    /// opens the ticket 23 summary overlay.
    fn review_step(&mut self, delta: isize, now: Instant) -> Vec<EffectCmd> {
        let Some(w) = self.review.wizard.as_mut() else {
            return Vec::new();
        };
        self.dirty = true;
        let next = w.step as isize + delta;
        if next < 0 {
            return Vec::new();
        }
        if next as usize >= STEP_COUNT {
            let title = w.kind.title();
            self.review.wizard = None;
            self.push_toast(ToastLevel::Success, format!("{title} complete"), now);
            return vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
        }
        w.step = next as usize;
        w.selected = 0;
        w.pending = None;
        let (summary_step, _) = w.kind.summary_step();
        if w.step == summary_step && (w.summary.is_none() || w.summary_stale) {
            return self.review_open_summary(false);
        }
        Vec::new()
    }

    /// Summary step: `enter` / `o` reopen the overlay, `r` regenerates, `y` copies.
    fn review_summary_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        let w = self.review.wizard.as_ref()?;
        match key.code {
            KeyCode::Enter | KeyCode::Char('o') => Some(self.review_open_summary(false)),
            KeyCode::Char('r') => Some(self.review_open_summary(true)),
            KeyCode::Char('y') => {
                let Some(text) = w.summary.as_ref().map(|s| s.text.clone()) else {
                    self.push_toast(ToastLevel::Info, "No summary yet - press enter", now);
                    return Some(Vec::new());
                };
                self.push_toast(ToastLevel::Success, "Copied to clipboard (OSC 52)", now);
                Some(vec![
                    EffectCmd::CopyOsc52(text),
                    EffectCmd::TriggerMotion(MotionEvent::ToastAppear),
                ])
            }
            _ => None,
        }
    }

    // ----------------------------------------------------------------------------------
    // Shared mutation helpers (each is one audited batch, undoable with `u`).
    // ----------------------------------------------------------------------------------

    fn review_status(&mut self, id: TaskId, target: TaskStatus, what: &str) -> Vec<EffectCmd> {
        let label = self.review_task_label(id);
        let mut cmds = vec![EffectCmd::Db(DbRequest::TransitionStatus {
            task_ids: vec![id],
            target,
            summary: format!("{what} {label} - u undo"),
            urgency_config: self.config.config.urgency.clone(),
        })];
        if target == TaskStatus::Done {
            cmds.push(EffectCmd::TriggerMotion(MotionEvent::TaskComplete));
        }
        cmds
    }

    fn review_update<F>(&mut self, id: TaskId, what: &str, f: F) -> Vec<EffectCmd>
    where
        F: FnOnce(&mut Task),
    {
        let Some(mut task) = self.task_by_id(id).cloned() else {
            return Vec::new();
        };
        f(&mut task);
        let label = self.review_task_label(id);
        vec![EffectCmd::Db(DbRequest::UpdateTasks {
            tasks: vec![task],
            summary: format!("{what} {label} - u undo"),
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    fn review_task_label(&self, id: TaskId) -> String {
        self.task_by_id(id)
            .map(|t| format!("#{}", t.display_id.get()))
            .unwrap_or_default()
    }

    /// Defer (`z*` / `d`): hide until `days` from today at 09:00, like `zt` / `zw` / `zm`.
    fn review_defer(&mut self, id: TaskId, days: i64, label: &str) -> Vec<EffectCmd> {
        let today = self.today_date();
        let Some(until) = shift_days(today, days).and_then(|d| date_time_to_timestamp(d, 9, 0))
        else {
            return Vec::new();
        };
        self.review_update(id, &format!("Deferred {label}"), |t| {
            t.defer_until = Some(until);
        })
    }

    /// `zd`: the existing custom snooze prompt, for this task only.
    fn review_defer_custom(&mut self, id: TaskId) -> Vec<EffectCmd> {
        self.overlay = crate::model::Overlay::InlinePrompt(InlinePromptState {
            kind: InlinePromptKind::SnoozeCustom,
            target_ids: vec![id],
            input: String::new(),
            hint: "e.g. tomorrow, +3d, 2026-12-25".to_owned(),
        });
        self.dirty = true;
        Vec::new()
    }

    /// `>`: schedule for tomorrow; a due date on or before today moves to tomorrow too
    /// (same local time, or 17:00 for a date-only due).
    fn review_tomorrow(&mut self, id: TaskId) -> Vec<EffectCmd> {
        let today = self.today_date();
        let Some(tomorrow) = shift_days(today, 1) else {
            return Vec::new();
        };
        self.review_update(id, "Rescheduled to tomorrow", |t| {
            t.scheduled_for = Some(tomorrow);
            if let Some(due) = t.due_at {
                let z = ts_to_local_zoned(due);
                if z.date() <= today {
                    t.due_at = if t.due_has_time {
                        date_time_to_timestamp(tomorrow, z.hour(), z.minute())
                    } else {
                        date_to_eod_timestamp(tomorrow)
                    }
                    .or(Some(due));
                }
            }
        })
    }

    /// `#`: ask for confirmation (`y` deletes; the task goes to Trash, undoable).
    fn review_confirm_delete(&mut self, id: TaskId, now: Instant) -> Vec<EffectCmd> {
        let label = self.review_task_label(id);
        if let Some(w) = self.review.wizard.as_mut() {
            w.confirm_delete = Some(id);
        }
        self.push_toast(
            ToastLevel::Warn,
            format!("Delete {label}? y confirms, any other key cancels"),
            now,
        );
        Vec::new()
    }
}
