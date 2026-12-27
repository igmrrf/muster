//! Focus mode (`f`), timer-aware state, manual `TimeEntry` editing, weekly time report and
//! reminder polling for the TUI model (SPEC §6.8, §11 #1–#2, §13.2).
//!
//! Kept separate from `model.rs`: this module adds an `impl Model` block with the focus and
//! time-tracking behaviour, wired into the Elm `update` loop by small hooks.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{TaskId, TimeEntry, TimeEntryId, TimeEntrySource};
use muster_store::{FocusKind, FocusSession, TimeReport};

use crate::db::DbRequest;
use crate::key_labels::with_hint;
use crate::keymap::{Action, DispatchContext, DispatchOutcome, KeyScope};
use crate::model::{EffectCmd, Model, Overlay, ToastLevel};
use crate::motion::MotionEvent;
use crate::tasks_state::{
    InlinePromptKind, InlinePromptState, format_estimate, parse_estimate_input, shift_days,
    ts_to_local_zoned,
};
use crate::time_db::{FocusAction, TimeRequest, TimeResponse};

/// How often the TUI asks the DB worker for due reminders while open.
pub const NOTIFY_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Focus-mode and time-tracking state held by [`Model`].
#[derive(Debug, Clone, Default)]
pub struct TimeUiState {
    /// Full-screen Focus view is showing.
    pub focus_mode: bool,
    /// Active focus session from SQLite (running or paused).
    pub focus_session: Option<FocusSession>,
    /// Most recently ended session (drives the "complete" view and Pomodoro cycle).
    pub focus_last: Option<FocusSession>,
    /// Tracked seconds per task as of the last snapshot.
    pub tracked_secs: HashMap<TaskId, i64>,
    /// Directory receiving CSV exports (`<data>/exports`).
    pub export_dir: Option<PathBuf>,
    /// Last wall-clock second rendered while a timer runs.
    pub last_render_second: i64,
    /// Last reminder poll.
    pub last_notify_poll: Option<Instant>,
    /// Whether the first snapshot after launch has been checked for a running timer.
    pub reattach_checked: bool,
    /// Focus-end key already polled immediately when the countdown hit zero.
    pub focus_end_polled: Option<String>,
    /// A work session is (or was last observed) active, so the optional DND "off" shortcut is
    /// still owed when it ends, whichever path ends it.
    pub dnd_engaged: bool,
    /// A work session start requested by this UI (its DND "on" was already emitted).
    pub focus_start_pending: bool,
    /// Backdrop time-entries list kept visible while an add/edit time-entry prompt is open.
    pub entries_backdrop: Option<TimeEntriesState>,
    /// Effects raised while applying a snapshot (drained after each DB response).
    pub pending_effects: Vec<EffectCmd>,
}

/// Manual time-entry list overlay for one task (`T` in the Detail pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeEntriesState {
    pub task_id: TaskId,
    pub entries: Vec<TimeEntry>,
    pub selected: usize,
    pub loaded: bool,
    /// `/` in-list search (B6).
    pub search: crate::pane_search::PaneSearch,
    /// First key of a two-key undo binding (`gz`), waiting for the second one.
    pub undo_prefix: Option<char>,
}

impl TimeEntriesState {
    #[must_use]
    pub fn new(task_id: TaskId) -> Self {
        Self {
            task_id,
            entries: Vec::new(),
            selected: 0,
            loaded: false,
            search: crate::pane_search::PaneSearch::default(),
            undo_prefix: None,
        }
    }
}

/// Weekly time report overlay state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeReportState {
    /// Monday of the reported week (local).
    pub week_start: Date,
    pub report: Option<TimeReport>,
}

/// Format seconds as `MM:SS` (or `H:MM:SS` past an hour), negative values without sign.
#[must_use]
pub fn format_clock(secs: i64) -> String {
    let s = secs.unsigned_abs();
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m:02}:{sec:02}")
    }
}

/// Format a tracked duration compactly: `0m`, `45m`, `1h05m`, `2h`.
#[must_use]
pub fn format_tracked(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    if mins < 60 {
        format!("{mins}m")
    } else if mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else {
        format!("{}h{:02}m", mins / 60, mins % 60)
    }
}

/// Monday of the week containing `date`.
#[must_use]
pub fn week_start(date: Date) -> Date {
    let offset = i64::from(date.weekday().to_monday_zero_offset());
    shift_days(date, -offset).unwrap_or(date)
}

fn local_midnight(date: Date) -> Option<Timestamp> {
    TimeZone::system()
        .to_ambiguous_zoned_datetime(date.to_datetime(Time::midnight()))
        .compatible()
        .ok()
        .map(|z| z.timestamp())
}

/// Local `[Monday 00:00, next Monday 00:00)` bounds for the week starting `monday`.
#[must_use]
pub fn week_bounds(monday: Date) -> Option<(Timestamp, Timestamp)> {
    let from = local_midnight(monday)?;
    let to = local_midnight(shift_days(monday, 7)?)?;
    Some((from, to))
}

fn parse_hhmm(raw: &str) -> Option<(i8, i8)> {
    let (h, m) = raw.split_once(':')?;
    let h: i8 = h.parse().ok()?;
    let m: i8 = m.parse().ok()?;
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

fn local_ts(date: Date, (h, m): (i8, i8)) -> Option<Timestamp> {
    let time = Time::new(h, m, 0, 0).ok()?;
    TimeZone::system()
        .to_ambiguous_zoned_datetime(date.to_datetime(time))
        .compatible()
        .ok()
        .map(|z| z.timestamp())
}

fn note_from(rest: &[&str]) -> Option<String> {
    let joined = rest.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Parse a manual time-entry prompt into `(start, end, note)`.
///
/// Accepted forms (local time):
/// - `45m [note]` / `1h30m [note]` - ending now
/// - `09:00-10:30 [note]` - today
/// - `09:00 45m [note]` - today
/// - `2026-12-14 09:00-10:30 [note]` / `2026-12-14 09:00 45m [note]`
pub fn parse_time_entry_input(
    raw: &str,
    today: Date,
    now: Timestamp,
) -> Result<(Timestamp, Timestamp, Option<String>), String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    let Some(first) = words.first() else {
        return Err("Enter a duration (45m) or range (09:00-10:30)".to_owned());
    };
    let (date, rest) = match first.parse::<Date>() {
        Ok(d) => (d, &words[1..]),
        Err(_) => (today, &words[..]),
    };
    let Some(head) = rest.first() else {
        return Err("Missing time range or duration after the date".to_owned());
    };

    if let Some((a, b)) = head.split_once('-')
        && let (Some(sa), Some(sb)) = (parse_hhmm(a), parse_hhmm(b))
    {
        let start = local_ts(date, sa).ok_or("Invalid start time")?;
        let mut end = local_ts(date, sb).ok_or("Invalid end time")?;
        if end <= start {
            // Range crossing midnight (e.g. 23:30-00:15).
            end = shift_days(date, 1)
                .and_then(|d| local_ts(d, sb))
                .ok_or("Invalid end time")?;
        }
        return Ok((start, end, note_from(&rest[1..])));
    }

    if let Some(start_hm) = parse_hhmm(head) {
        let dur = rest
            .get(1)
            .and_then(|d| parse_estimate_input(d))
            .ok_or("Expected a duration after the start time (e.g. 09:00 45m)")?;
        let start = local_ts(date, start_hm).ok_or("Invalid start time")?;
        let end = start
            .checked_add(SignedDuration::from_mins(i64::from(dur)))
            .map_err(|e| e.to_string())?;
        return Ok((start, end, note_from(&rest[2..])));
    }

    if date == today
        && let Some(dur) = parse_estimate_input(head)
    {
        let start = now
            .checked_sub(SignedDuration::from_mins(i64::from(dur)))
            .map_err(|e| e.to_string())?;
        return Ok((start, now, note_from(&rest[1..])));
    }

    Err(format!(
        "Could not parse `{raw}` - use 45m, 09:00-10:30, or YYYY-MM-DD 09:00 45m"
    ))
}

/// Render an entry back into the editable prompt form (`YYYY-MM-DD HH:MM-HH:MM note`).
#[must_use]
pub fn time_entry_prompt_text(entry: &TimeEntry, now: Timestamp) -> String {
    let s = ts_to_local_zoned(entry.start);
    let e = ts_to_local_zoned(entry.end.unwrap_or(now));
    let mut out = format!(
        "{} {:02}:{:02}-{:02}:{:02}",
        s.date(),
        s.hour(),
        s.minute(),
        e.hour(),
        e.minute()
    );
    if let Some(note) = &entry.note {
        out.push(' ');
        out.push_str(note);
    }
    out
}

impl Model {
    /// Whether a task timer or focus session is active (drives the timer-aware quit prompt).
    #[must_use]
    pub fn timer_active(&self) -> bool {
        self.running_timer.is_some() || self.time.focus_session.is_some()
    }

    /// Tracked seconds for `task_id`: closed entries plus the live running timer.
    #[must_use]
    pub fn tracked_secs_for(&self, task_id: TaskId) -> i64 {
        let closed = self.time.tracked_secs.get(&task_id).copied().unwrap_or(0);
        let live = match &self.running_timer {
            Some(run) if run.task_id == task_id => self
                .now_timestamp()
                .as_second()
                .saturating_sub(run.start.as_second())
                .max(0),
            _ => 0,
        };
        closed + live
    }

    /// Planned-vs-actual label for task rows: `~45m` (estimate only), `30m/~45m`, or
    /// `30m logged` (no estimate).
    #[must_use]
    pub fn planned_actual_label(&self, task: &muster_core::Task) -> Option<String> {
        let tracked = self.tracked_secs_for(task.id);
        match (tracked > 0 || self.running_for(task.id), task.estimate_min) {
            (false, est) => est.map(format_estimate),
            (true, Some(est)) => Some(format!(
                "{}/{}",
                format_tracked(tracked),
                format_estimate(est)
            )),
            (true, None) => Some(format!("{} logged", format_tracked(tracked))),
        }
    }

    fn running_for(&self, task_id: TaskId) -> bool {
        self.running_timer
            .as_ref()
            .is_some_and(|r| r.task_id == task_id)
    }

    /// Apply focus/time fields from a freshly loaded snapshot.
    pub(crate) fn apply_time_snapshot(
        &mut self,
        focus_session: Option<FocusSession>,
        tracked_secs: HashMap<TaskId, i64>,
    ) {
        if focus_session.is_none() {
            self.time.focus_end_polled = None;
        }
        // DND follows the observed session: any path that ends a work session (Focus-view
        // stop/complete/break, `space` on another task, undo, another process) turns it off.
        let work_active = focus_session
            .as_ref()
            .is_some_and(|s| s.kind == FocusKind::Work);
        if work_active {
            // A work session that reappears without a start from this UI (undo / redo, another
            // process) turns DND back on; launch re-attach keeps the state set before quitting.
            let restored = !self.time.dnd_engaged
                && !self.time.focus_start_pending
                && self.time.reattach_checked;
            self.time.dnd_engaged = true;
            if restored && let Some(cmd) = self.dnd(true) {
                self.time.pending_effects.push(cmd);
            }
        } else if let Some(cmd) = self.release_dnd() {
            self.time.pending_effects.push(cmd);
        }
        self.time.focus_session = focus_session;
        self.time.tracked_secs = tracked_secs;
    }

    /// First snapshot after launch: re-attach to a running timer / focus session.
    pub(crate) fn reattach_after_launch(&mut self, now: Instant) {
        if self.time.reattach_checked {
            return;
        }
        self.time.reattach_checked = true;
        if let Some(session) = self.time.focus_session.clone() {
            self.time.focus_mode = true;
            self.push_glyph_toast(ToastLevel::Info, now, |m| {
                format!(
                    "Re-attached to {} session: {}",
                    session.kind.label(),
                    m.task_label(session.task_id)
                )
            });
        } else if let Some(run) = self.running_timer.clone() {
            self.push_glyph_toast(ToastLevel::Info, now, |m| {
                format!("Timer running: {}", m.task_label(run.task_id))
            });
        }
    }

    fn task_label(&self, task_id: TaskId) -> String {
        self.task_by_id(task_id)
            .map(|t| format!("#{} {}", t.display_id.get(), self.display_text(&t.title)))
            .unwrap_or_else(|| "(task)".to_owned())
    }

    /// Per-tick work: 1 Hz redraw while a timer runs, focus-end detection, reminder polling.
    pub(crate) fn time_tick(&mut self, now: Instant) -> Vec<EffectCmd> {
        let mut cmds = Vec::new();
        if self.timer_active() {
            let sec = self.now_timestamp().as_second();
            if sec != self.time.last_render_second {
                self.time.last_render_second = sec;
                self.dirty = true;
            }
        }

        let notify_cfg = &self.config.config.notifications;
        // Only the scheduler-lease holder polls reminders every 30 s; with a daemon, it notifies.
        // The TUI running a focus session polls once at its end whatever the lease, so the
        // focus-end notification is not up to 30 s late in a second TUI or next to the
        // daemon; `notification_log` claims keep it to one delivery.
        if notify_cfg.enabled {
            let mut poll = self.daemon.lease_held
                && self
                    .time
                    .last_notify_poll
                    .is_none_or(|t| now.saturating_duration_since(t) >= NOTIFY_POLL_INTERVAL);
            if let Some(s) = &self.time.focus_session
                && !s.is_paused()
                && s.remaining_secs(self.now_timestamp()) <= 0
            {
                let key = format!("{}:{}", s.id, s.planned_secs);
                if self.time.focus_end_polled.as_deref() != Some(key.as_str()) {
                    self.time.focus_end_polled = Some(key);
                    poll = true;
                }
            }
            if poll {
                self.time.last_notify_poll = Some(now);
                cmds.push(EffectCmd::Db(DbRequest::Time(
                    TimeRequest::CollectNotifications(Box::new(notify_cfg.clone())),
                )));
            }
        }
        cmds
    }

    fn focus_cmd(req: TimeRequest) -> EffectCmd {
        EffectCmd::Db(DbRequest::Time(req))
    }

    fn dnd(&self, on: bool) -> Option<EffectCmd> {
        let f = &self.config.config.focus;
        let name = if on {
            f.dnd_on_shortcut.as_ref()
        } else {
            f.dnd_off_shortcut.as_ref()
        }?;
        let name = name.trim();
        (!name.is_empty()).then(|| EffectCmd::RunMacShortcut(name.to_owned()))
    }

    /// Take the DND "off" shortcut if a work session was engaged (at most once per session).
    pub(crate) fn release_dnd(&mut self) -> Option<EffectCmd> {
        if !std::mem::take(&mut self.time.dnd_engaged) {
            return None;
        }
        self.dnd(false)
    }

    /// Effects raised outside a key handler (e.g. while applying a snapshot).
    pub(crate) fn take_time_effects(&mut self) -> Vec<EffectCmd> {
        std::mem::take(&mut self.time.pending_effects)
    }

    /// Quit-prompt `[s] Stop timer & quit`: stop the timer / session and turn DND off before
    /// quitting (the snapshot that would otherwise trigger it is never applied).
    pub(crate) fn stop_timer_and_quit(&mut self) -> Vec<EffectCmd> {
        self.time.focus_mode = false;
        let mut cmds: Vec<EffectCmd> = self.release_dnd().into_iter().collect();
        cmds.push(EffectCmd::Db(DbRequest::StopRunningTimer));
        cmds
    }

    fn start_session(
        &mut self,
        task_id: TaskId,
        kind: FocusKind,
        cycle_index: u32,
    ) -> Vec<EffectCmd> {
        let f = &self.config.config.focus;
        let minutes = match kind {
            FocusKind::Work => f.work_min,
            FocusKind::ShortBreak => f.short_break_min,
            FocusKind::LongBreak => f.long_break_min,
        };
        self.time.focus_mode = true;
        self.dirty = true;
        let mut cmds = vec![Self::focus_cmd(TimeRequest::StartFocus {
            task_id,
            kind,
            planned_secs: i64::from(minutes) * 60,
            cycle_index,
        })];
        if kind == FocusKind::Work {
            self.time.focus_start_pending = true;
            // Switching tasks mid-session: DND is already on, so do not run "on" again.
            if !self.time.dnd_engaged {
                cmds.extend(self.dnd(true));
            }
        }
        cmds
    }

    /// `f`: open the Focus view on the selected task. Re-attaches when the active session is
    /// on that task (or no task is selected); otherwise starts a work session on it,
    /// auto-stopping any other running timer or session.
    pub(crate) fn toggle_focus(&mut self, now: Instant) -> Vec<EffectCmd> {
        let target = self
            .detail
            .as_ref()
            .map(|d| d.task_id)
            .or_else(|| self.selected_task().map(|t| t.id));
        if let Some(session) = &self.time.focus_session
            && target.is_none_or(|t| t == session.task_id)
        {
            self.time.focus_mode = true;
            self.dirty = true;
            return vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)];
        }
        let Some(task_id) = target else {
            self.push_toast(
                ToastLevel::Info,
                "Select a task to start a focus session",
                now,
            );
            return Vec::new();
        };
        self.start_focus_on(task_id)
    }

    /// Detail-pane `f`: re-attach when the active session is on `task_id`, else start one.
    pub(crate) fn focus_task(&mut self, task_id: TaskId) -> Vec<EffectCmd> {
        if self
            .time
            .focus_session
            .as_ref()
            .is_some_and(|s| s.task_id == task_id)
        {
            self.time.focus_mode = true;
            self.dirty = true;
            return Vec::new();
        }
        self.start_focus_on(task_id)
    }

    /// Start a new work session on `task_id` (cycle restarts).
    pub(crate) fn start_focus_on(&mut self, task_id: TaskId) -> Vec<EffectCmd> {
        self.time.focus_last = None;
        let mut cmds = self.start_session(task_id, FocusKind::Work, 0);
        cmds.push(EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch));
        cmds
    }

    /// Key handling while the full-screen Focus view is shown.
    pub(crate) fn handle_focus_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => {
                    self.overlay = Overlay::QuitPrompt;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('z') => vec![EffectCmd::Suspend],
                _ => Vec::new(),
            };
        }
        let session = self.time.focus_session.clone();
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') => {
                self.time.focus_mode = false;
                self.dirty = true;
                if session.is_some() {
                    let back = self
                        .global_key(Action::ToggleFocusTimer)
                        .map(|k| format!("{k} to return"));
                    self.push_toast(
                        ToastLevel::Info,
                        with_hint("Focus continues in background", back),
                        now,
                    );
                }
                vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
            }
            KeyCode::Char('q') => {
                self.overlay = Overlay::QuitPrompt;
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('Q') => {
                self.should_quit = true;
                vec![EffectCmd::Quit]
            }
            KeyCode::Char(' ') | KeyCode::Char('p') => match session {
                Some(s) if s.is_paused() => vec![Self::focus_cmd(TimeRequest::ResumeFocus)],
                Some(_) => vec![Self::focus_cmd(TimeRequest::PauseFocus)],
                None => Vec::new(),
            },
            KeyCode::Char('+') | KeyCode::Char('=') => {
                if session.is_none() {
                    return Vec::new();
                }
                let secs = i64::from(self.config.config.focus.extend_min) * 60;
                vec![Self::focus_cmd(TimeRequest::ExtendFocus { secs })]
            }
            KeyCode::Enter | KeyCode::Char('c') => match session {
                Some(_) => vec![Self::focus_cmd(TimeRequest::FinishFocus {
                    completed: true,
                })],
                None => self.start_next(),
            },
            KeyCode::Char('s') => match session {
                Some(_) => {
                    self.time.focus_mode = false;
                    self.dirty = true;
                    vec![Self::focus_cmd(TimeRequest::FinishFocus {
                        completed: false,
                    })]
                }
                None => Vec::new(),
            },
            KeyCode::Char('b') => self.start_break(),
            KeyCode::Char('n') => {
                let Some(task_id) = session
                    .as_ref()
                    .or(self.time.focus_last.as_ref())
                    .map(|s| s.task_id)
                else {
                    return Vec::new();
                };
                let cycle = self.next_work_cycle();
                self.start_session(task_id, FocusKind::Work, cycle)
            }
            _ => Vec::new(),
        }
    }

    /// Completed work sessions in the current cycle, counting the last finished session.
    fn completed_in_cycle(&self) -> u32 {
        match &self.time.focus_last {
            Some(s) if s.kind == FocusKind::Work && s.completed => s.cycle_index + 1,
            Some(s) if s.kind == FocusKind::LongBreak => 0,
            Some(s) => s.cycle_index,
            None => 0,
        }
    }

    fn next_work_cycle(&self) -> u32 {
        self.completed_in_cycle()
    }

    fn start_break(&mut self) -> Vec<EffectCmd> {
        let Some(task_id) = self
            .time
            .focus_session
            .as_ref()
            .or(self.time.focus_last.as_ref())
            .map(|s| s.task_id)
        else {
            return Vec::new();
        };
        let done = self.completed_in_cycle().max(1);
        let every = self.config.config.focus.long_break_every.max(1);
        let kind = if done.is_multiple_of(every) {
            FocusKind::LongBreak
        } else {
            FocusKind::ShortBreak
        };
        // Ending the work session for a break turns DND off via the snapshot it produces.
        self.start_session(task_id, kind, done)
    }

    /// `enter` on the "complete" view: break after work, work after a break.
    fn start_next(&mut self) -> Vec<EffectCmd> {
        match self.time.focus_last.as_ref().map(|s| s.kind) {
            Some(FocusKind::Work) => self.start_break(),
            Some(_) => {
                let Some(task_id) = self.time.focus_last.as_ref().map(|s| s.task_id) else {
                    return Vec::new();
                };
                let cycle = self.next_work_cycle();
                self.start_session(task_id, FocusKind::Work, cycle)
            }
            None => Vec::new(),
        }
    }

    /// Handle a [`TimeResponse`] from the DB worker.
    pub(crate) fn handle_time_response(
        &mut self,
        resp: TimeResponse,
        now: Instant,
    ) -> Vec<EffectCmd> {
        match resp {
            TimeResponse::FocusUpdated {
                snapshot,
                session,
                action,
            } => {
                self.apply_snapshot(*snapshot);
                if matches!(action, FocusAction::Started(_)) {
                    self.time.focus_start_pending = false;
                }
                let label = session
                    .as_ref()
                    .map(|s| self.task_label(s.task_id))
                    .unwrap_or_default();
                let msg = match (action, &session) {
                    (FocusAction::Started(kind), _) => {
                        self.time.focus_mode = true;
                        format!("{} started: {label}", kind.label())
                    }
                    (FocusAction::Paused, _) => "Paused - space to resume".to_owned(),
                    (FocusAction::Resumed, _) => "Resumed".to_owned(),
                    (FocusAction::Extended(secs), _) => {
                        format!("Extended by {}", format_tracked(secs))
                    }
                    (FocusAction::Finished { completed }, Some(s)) => {
                        self.time.focus_last = Some(s.clone());
                        let worked = format_tracked(s.accumulated_secs);
                        match (completed, s.kind) {
                            (true, FocusKind::Work) => {
                                format!("Session complete - logged {worked}")
                            }
                            (false, FocusKind::Work) => format!("Focus stopped - logged {worked}"),
                            (_, k) => format!("{} ended", k.label()),
                        }
                    }
                    (FocusAction::Finished { .. }, None) => "No active focus session".to_owned(),
                };
                self.push_toast(ToastLevel::Success, msg, now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            TimeResponse::TaskEntriesLoaded { task_id, entries } => {
                if let Overlay::TimeEntries(state) = &mut self.overlay
                    && state.task_id == task_id
                {
                    state.entries = entries;
                    state.loaded = true;
                    state.selected = state.selected.min(state.entries.len().saturating_sub(1));
                    self.dirty = true;
                }
                Vec::new()
            }
            TimeResponse::ReportLoaded(report) => {
                if let Overlay::TimeReport(state) = &mut self.overlay
                    && Some((report.from, report.to)) == week_bounds(state.week_start)
                {
                    state.report = Some(*report);
                    self.dirty = true;
                }
                Vec::new()
            }
            TimeResponse::CsvExported { path, rows } => {
                self.push_toast(
                    ToastLevel::Success,
                    format!("Exported {rows} entries to {}", path.display()),
                    now,
                );
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            TimeResponse::NotificationsDue(list) => {
                if list.is_empty() {
                    return Vec::new();
                }
                for n in &list {
                    self.push_toast(ToastLevel::Info, n.title.clone(), now);
                }
                vec![EffectCmd::Notify(list)]
            }
        }
    }

    /// After an undoable mutation, refresh open time overlays.
    pub(crate) fn refresh_time_overlays(&self) -> Vec<EffectCmd> {
        match &self.overlay {
            Overlay::TimeEntries(state) => {
                vec![Self::focus_cmd(TimeRequest::LoadTaskEntries(state.task_id))]
            }
            Overlay::TimeReport(state) => self.report_request(state.week_start),
            _ => Vec::new(),
        }
    }

    /// Forget the time-entry list kept behind an add/edit prompt once that prompt is gone
    /// (cancelled with `esc`, submitted, or replaced), so a stale list never resurfaces.
    pub(crate) fn drop_stale_entries_backdrop(&mut self) {
        let prompt_open = matches!(
            &self.overlay,
            Overlay::InlinePrompt(p) if matches!(
                p.kind,
                InlinePromptKind::AddTimeEntry | InlinePromptKind::EditTimeEntry(_)
            )
        );
        if !prompt_open {
            self.time.entries_backdrop = None;
        }
    }

    /// Open the time-entry list for `task_id` (`T` in the Detail pane).
    pub(crate) fn open_time_entries(&mut self, task_id: TaskId) -> Vec<EffectCmd> {
        self.time.entries_backdrop = None;
        self.overlay = Overlay::TimeEntries(TimeEntriesState::new(task_id));
        self.dirty = true;
        vec![Self::focus_cmd(TimeRequest::LoadTaskEntries(task_id))]
    }

    fn report_request(&self, monday: Date) -> Vec<EffectCmd> {
        week_bounds(monday)
            .map(|(from, to)| vec![Self::focus_cmd(TimeRequest::LoadReport { from, to })])
            .unwrap_or_default()
    }

    /// Open the weekly time report for the current week.
    pub(crate) fn open_time_report(&mut self) -> Vec<EffectCmd> {
        let monday = week_start(self.today_date());
        self.overlay = Overlay::TimeReport(Box::new(TimeReportState {
            week_start: monday,
            report: None,
        }));
        self.dirty = true;
        self.report_request(monday)
    }

    /// Export the given week (default: current week) as CSV into the exports directory.
    pub(crate) fn export_week_csv(&mut self, monday: Option<Date>, now: Instant) -> Vec<EffectCmd> {
        let monday = monday.unwrap_or_else(|| week_start(self.today_date()));
        let Some(dir) = self.time.export_dir.clone() else {
            self.push_toast(ToastLevel::Warn, "Export directory unavailable", now);
            return Vec::new();
        };
        let Some((from, to)) = week_bounds(monday) else {
            return Vec::new();
        };
        let path = dir.join(format!("time-week-{monday}.csv"));
        vec![Self::focus_cmd(TimeRequest::ExportCsv { from, to, path })]
    }

    /// Keys for the time-entry list and weekly report overlays.
    pub(crate) fn handle_time_overlay_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let today = self.today_date();
        let now_ts = self.now_timestamp();
        if let Overlay::TimeEntries(state) = &mut self.overlay {
            // The key bound to undo in `keys.toml` is read before the list's own letters, so
            // `alt-d` undoes instead of deleting and a two-key binding (`gz`) works here too.
            let global = DispatchContext {
                modal: None,
                focused_pane: None,
                screen: None,
            };
            let prefix = state.undo_prefix.take();
            match self.keymap.dispatch(global, prefix, key) {
                DispatchOutcome::Action(Action::Undo, _) => {
                    return self.execute_action(Action::Undo, now);
                }
                DispatchOutcome::Prefix(p)
                    if self
                        .keymap
                        .has_prefix_binding(KeyScope::Global, Action::Undo, p) =>
                {
                    state.undo_prefix = Some(p);
                    return Vec::new();
                }
                _ => {}
            }
            // The second key of an unfinished sequence, or a modified key the list does not
            // read (`alt-d` is not `d`): do nothing.
            if prefix.is_some()
                || key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                return Vec::new();
            }
        }
        match &mut self.overlay {
            Overlay::TimeEntries(state) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('T') => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    state.selected =
                        (state.selected + 1).min(state.entries.len().saturating_sub(1));
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.selected = state.selected.saturating_sub(1);
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('u') => self.execute_action(Action::Undo, now),
                KeyCode::Char('a') => {
                    let tid = state.task_id;
                    self.time.entries_backdrop = Some(state.clone());
                    self.open_inline_prompt(InlinePromptState {
                        kind: InlinePromptKind::AddTimeEntry,
                        target_ids: vec![tid],
                        input: String::new(),
                        hint: "45m note | 09:00-10:30 note | 2026-12-14 09:00 45m".to_owned(),
                    });
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('e') | KeyCode::Enter => {
                    let Some(entry) = state.entries.get(state.selected).cloned() else {
                        return Vec::new();
                    };
                    if entry.end.is_none() {
                        self.push_toast(
                            ToastLevel::Warn,
                            "Stop the running timer before editing it",
                            now,
                        );
                        return Vec::new();
                    }
                    self.time.entries_backdrop = Some(state.clone());
                    self.open_inline_prompt(InlinePromptState {
                        kind: InlinePromptKind::EditTimeEntry(entry.id),
                        target_ids: vec![entry.task_id],
                        input: time_entry_prompt_text(&entry, now_ts),
                        hint: "YYYY-MM-DD HH:MM-HH:MM note".to_owned(),
                    });
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('#') | KeyCode::Char('d') | KeyCode::Delete => {
                    let Some(entry) = state.entries.get(state.selected) else {
                        return Vec::new();
                    };
                    if entry.end.is_none() {
                        self.push_toast(
                            ToastLevel::Warn,
                            "Stop the running timer before deleting it",
                            now,
                        );
                        return Vec::new();
                    }
                    vec![Self::focus_cmd(TimeRequest::DeleteEntry(entry.id))]
                }
                _ => Vec::new(),
            },
            Overlay::TimeReport(state) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('[') | KeyCode::Char('h') | KeyCode::Left => {
                    state.week_start = shift_days(state.week_start, -7).unwrap_or(state.week_start);
                    state.report = None;
                    let monday = state.week_start;
                    self.dirty = true;
                    self.report_request(monday)
                }
                KeyCode::Char(']') | KeyCode::Char('l') | KeyCode::Right => {
                    state.week_start = shift_days(state.week_start, 7).unwrap_or(state.week_start);
                    state.report = None;
                    let monday = state.week_start;
                    self.dirty = true;
                    self.report_request(monday)
                }
                KeyCode::Char('T') => {
                    state.week_start = week_start(today);
                    state.report = None;
                    let monday = state.week_start;
                    self.dirty = true;
                    self.report_request(monday)
                }
                KeyCode::Char('e') => {
                    let monday = state.week_start;
                    self.export_week_csv(Some(monday), now)
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Submit an add/edit time-entry inline prompt.
    pub(crate) fn submit_time_entry_prompt(
        &mut self,
        prompt: InlinePromptState,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let Some(task_id) = prompt.target_ids.first().copied() else {
            return Vec::new();
        };
        let backdrop_entries = self.time.entries_backdrop.take();
        // The list behind the prompt holds the edited entry; the prompt itself replaced the
        // list overlay, so `self.overlay` cannot be used to look up the entry's source.
        let edited_source = match prompt.kind {
            InlinePromptKind::EditTimeEntry(id) => backdrop_entries
                .as_ref()
                .and_then(|s| s.entries.iter().find(|e| e.id == id))
                .map(|e| e.source),
            _ => None,
        };
        let reopen = |m: &mut Self| {
            m.overlay = Overlay::TimeEntries(
                backdrop_entries
                    .filter(|s| s.task_id == task_id)
                    .unwrap_or_else(|| TimeEntriesState::new(task_id)),
            );
            m.dirty = true;
        };
        let parsed = parse_time_entry_input(&prompt.input, self.today_date(), self.now_timestamp());
        let (start, end, note) = match parsed {
            Ok(v) => v,
            Err(msg) => {
                self.push_toast(ToastLevel::Warn, msg, now);
                reopen(self);
                return vec![Self::focus_cmd(TimeRequest::LoadTaskEntries(task_id))];
            }
        };
        let req = match prompt.kind {
            InlinePromptKind::EditTimeEntry(id) => TimeRequest::UpdateEntry(TimeEntry {
                id,
                task_id,
                start,
                end: Some(end),
                source: edited_source.unwrap_or(TimeEntrySource::Manual),
                note,
            }),
            _ => TimeRequest::CreateEntry(TimeEntry {
                id: TimeEntryId::new(),
                task_id,
                start,
                end: Some(end),
                source: TimeEntrySource::Manual,
                note,
            }),
        };
        reopen(self);
        vec![Self::focus_cmd(req)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn clock_and_tracked_formatting() {
        assert_eq!(format_clock(25 * 60), "25:00");
        assert_eq!(format_clock(61), "01:01");
        assert_eq!(format_clock(-75), "01:15");
        assert_eq!(format_clock(3_725), "1:02:05");
        assert_eq!(format_tracked(0), "0m");
        assert_eq!(format_tracked(45 * 60 + 30), "45m");
        assert_eq!(format_tracked(65 * 60), "1h05m");
        assert_eq!(format_tracked(120 * 60), "2h");
    }

    #[test]
    fn week_start_is_monday() {
        assert_eq!(week_start(date(2026, 12, 16)), date(2026, 12, 14));
        assert_eq!(week_start(date(2026, 12, 14)), date(2026, 12, 14));
        assert_eq!(week_start(date(2026, 12, 20)), date(2026, 12, 14));
        let (from, to) = week_bounds(date(2026, 12, 14)).unwrap();
        assert!(to > from);
    }

    #[test]
    fn parses_manual_entry_forms() {
        let today = date(2026, 12, 16);
        let now = local_ts(today, (12, 0)).unwrap();

        let (s, e, n) = parse_time_entry_input("45m deep work", today, now).unwrap();
        assert_eq!(e, now);
        assert_eq!(e.as_second() - s.as_second(), 45 * 60);
        assert_eq!(n.as_deref(), Some("deep work"));

        let (s, e, n) = parse_time_entry_input("09:00-10:30", today, now).unwrap();
        assert_eq!(s, local_ts(today, (9, 0)).unwrap());
        assert_eq!(e.as_second() - s.as_second(), 90 * 60);
        assert!(n.is_none());

        let (s, e, _) =
            parse_time_entry_input("2026-12-14 09:00 1h30m review, \"x\"", today, now).unwrap();
        assert_eq!(s, local_ts(date(2026, 12, 14), (9, 0)).unwrap());
        assert_eq!(e.as_second() - s.as_second(), 90 * 60);

        let (s, e, _) = parse_time_entry_input("23:30-00:15", today, now).unwrap();
        assert_eq!(e.as_second() - s.as_second(), 45 * 60, "crosses midnight");

        assert!(parse_time_entry_input("", today, now).is_err());
        assert!(parse_time_entry_input("banana", today, now).is_err());
        assert!(parse_time_entry_input("2026-12-14", today, now).is_err());
        assert!(parse_time_entry_input("09:00", today, now).is_err());
    }

    #[test]
    fn prompt_text_round_trips() {
        let today = date(2026, 12, 16);
        let now = local_ts(today, (12, 0)).unwrap();
        let entry = TimeEntry {
            id: TimeEntryId::new(),
            task_id: TaskId::new(),
            start: local_ts(today, (9, 5)).unwrap(),
            end: Some(local_ts(today, (10, 0)).unwrap()),
            source: TimeEntrySource::Manual,
            note: Some("pairing".to_owned()),
        };
        let text = time_entry_prompt_text(&entry, now);
        assert_eq!(text, "2026-12-16 09:05-10:00 pairing");
        let (s, e, n) = parse_time_entry_input(&text, today, now).unwrap();
        assert_eq!((s, Some(e), n), (entry.start, entry.end, entry.note));
    }

    /// The TUI that runs a focus session asks for the focus-end notification as soon as the
    /// countdown reaches zero, even without the scheduler lease (a second TUI, or any TUI
    /// while the daemon runs); `notification_log` claims keep it to one delivery. Periodic
    /// reminder polling stays with the lease holder.
    #[test]
    fn p50_focus_end_polls_once_without_the_lease() {
        let mut m = Model::new(
            muster_core::MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            Instant::now(),
        );
        m.config.config.notifications.enabled = true;
        m.daemon.lease_held = false;
        let is_collect = |c: &EffectCmd| {
            matches!(
                c,
                EffectCmd::Db(DbRequest::Time(TimeRequest::CollectNotifications(_)))
            )
        };
        assert!(
            !m.time_tick(Instant::now()).iter().any(is_collect),
            "no periodic poll without the lease"
        );
        let start = Timestamp::now()
            .checked_sub(SignedDuration::from_mins(30))
            .unwrap();
        m.time.focus_session = Some(FocusSession {
            id: "s1".to_owned(),
            task_id: TaskId::new(),
            kind: FocusKind::Work,
            planned_secs: 25 * 60,
            cycle_index: 0,
            started_at: start,
            segment_start: Some(start),
            accumulated_secs: 0,
            ended_at: None,
            completed: false,
        });
        assert!(
            m.time_tick(Instant::now()).iter().any(is_collect),
            "focus end polls at once"
        );
        assert!(
            !m.time_tick(Instant::now()).iter().any(is_collect),
            "once per session end"
        );
    }
}
