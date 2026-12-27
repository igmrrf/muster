//! Today / Calendar interactions: navigation, view cycling, Month/Year drill-down, `a` new block,
//! `m` move mode (`hjkl` 15-min steps), `+`/`-` resize, `S` next free slot, `o` meeting link,
//! `gd` jump to date, and mouse click / scroll / drag (SPEC §6.3, §8.1, §12.3, §12.4).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use jiff::civil::{Date, Time};
use muster_core::timeblock::{
    BLOCK_STEP_MIN, DEFAULT_NEW_BLOCK_MIN, add_minutes, format_duration_min, local_minute_of_day,
    local_ts,
};
use muster_core::{
    Context, Interval, TaskStatus, WorkspaceId, resize_block, shift_block, shift_block_days,
};

use crate::calendar_state::{
    BlockRef, CalendarView, DAY_MINUTES, DragState, EVENT_VIEW_MARGIN_DAYS, EVENT_WINDOW_DAYS,
    MoveState, ROW_MINUTES, TimelineBlock, add_days, add_months, add_years, contains, floor_row,
    ts_local_parts,
};
use crate::db::{DbRequest, NewBlockKind};
use crate::detail::DetailState;
use crate::key_labels::with_hint;
use crate::keymap::{Action, KeyScope};
use crate::model::{EffectCmd, FocusPane, Model, Overlay, Screen, ToastLevel};
use crate::motion::MotionEvent;
use crate::opener::validate_open_url;
use crate::tasks_state::{InlinePromptKind, InlinePromptState, parse_date_input};

/// Last cursor row start (23:30).
const LAST_ROW: i64 = DAY_MINUTES - ROW_MINUTES;

impl Model {
    fn set_cursor(&mut self, date: Date, minute: i64) {
        let minute = floor_row(minute.clamp(0, LAST_ROW));
        if self.screen == Screen::Today {
            self.calendar.today_date = (date != self.cal_today()).then_some(date);
            self.calendar.today_minute = Some(minute);
        } else {
            self.pin_three_day_window();
            self.calendar.cal_date = Some(date);
            self.calendar.cal_minute = Some(minute);
            self.keep_three_day_window(date);
        }
        self.calendar.pick = 0;
        self.dirty = true;
    }

    fn set_cursor_date(&mut self, date: Date) {
        let (_, minute) = self.timeline_cursor();
        self.set_cursor(date, minute);
    }

    /// Pin the implicit 3-day window (which starts at the cursor) before the cursor moves, so
    /// `h`/`l` move across the visible columns instead of sliding the whole window.
    fn pin_three_day_window(&mut self) {
        if self.calendar.three_day_start.is_none() {
            self.calendar.three_day_start = Some(self.three_day_start());
        }
    }

    fn keep_three_day_window(&mut self, date: Date) {
        let start = self.three_day_start();
        if date < start || date >= add_days(start, 3) {
            self.calendar.three_day_start = Some(if date < start {
                date
            } else {
                add_days(date, -2)
            });
        }
    }

    /// First day of the 3-day window (defaults to today).
    #[must_use]
    pub fn three_day_start(&self) -> Date {
        self.calendar
            .three_day_start
            .unwrap_or_else(|| self.calendar_cursor_date())
    }

    /// Dates rendered by the active Calendar time-grid view.
    #[must_use]
    pub fn calendar_grid_dates(&self) -> Vec<Date> {
        match self.calendar.view {
            CalendarView::ThreeDay => {
                let start = self.three_day_start();
                (0..3).map(|i| add_days(start, i)).collect()
            }
            _ => {
                let start = crate::calendar_state::week_start(self.calendar_cursor_date());
                (0..7).map(|i| add_days(start, i)).collect()
            }
        }
    }

    /// Workspace for new blocks: the active context workspace, else the first (Personal) one.
    fn new_block_workspace(&self) -> Option<WorkspaceId> {
        match self.active_context {
            Context::Workspace(id) => Some(id),
            Context::All => self
                .workspaces
                .iter()
                .find(|w| w.slug == muster_store::DEFAULT_WORKSPACE_SLUG)
                .or_else(|| self.workspaces.first())
                .map(|w| w.id),
        }
    }

    fn block_label(&self, block: Interval) -> String {
        let (date, start) = ts_local_parts(block.start, &self.calendar.tz);
        let end = local_minute_of_day(block.end, &self.calendar.tz);
        format!(
            "{} {:02}:{:02}-{:02}:{:02}",
            date.strftime("%a %d %b"),
            start / 60,
            start % 60,
            end / 60,
            end % 60
        )
    }

    fn set_block_cmd(&self, target: BlockRef, block: Interval, summary: String) -> EffectCmd {
        let scheduled_for = match target {
            BlockRef::Task(_) => Some(ts_local_parts(block.start, &self.calendar.tz).0),
            BlockRef::Event(_) => None,
        };
        EffectCmd::Db(DbRequest::SetTimeBlock {
            target,
            block,
            scheduled_for,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })
    }

    /// Pre-dispatch key handling for move mode and timeline cursor movement.
    /// Returns `Some` when the key was consumed.
    pub(crate) fn calendar_pre_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        if self.pending_prefix.is_some() {
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        // A key press means no mouse drag is in progress (its release may have been lost
        // outside the terminal); drop it so the grid follows the cursor again.
        if self.calendar.drag.is_some() {
            self.calendar.clear_drag();
            self.dirty = true;
        }
        if self.calendar.moving.is_some() {
            return Some(self.move_mode_key(key, now));
        }
        if !self.timeline_active() {
            return None;
        }
        let view = if self.screen == Screen::Today {
            None
        } else {
            Some(self.calendar.view)
        };
        let (date, minute) = self.timeline_cursor();
        match (view, key.code) {
            // Time grids: j/k = 30-min rows.
            (
                None | Some(CalendarView::ThreeDay | CalendarView::Week),
                KeyCode::Char('j') | KeyCode::Down,
            ) => {
                self.set_cursor(date, minute + ROW_MINUTES);
            }
            (
                None | Some(CalendarView::ThreeDay | CalendarView::Week),
                KeyCode::Char('k') | KeyCode::Up,
            ) => {
                self.set_cursor(date, minute - ROW_MINUTES);
            }
            // Today: h/l cycle overlapping blocks under the cursor.
            (None, KeyCode::Char('h') | KeyCode::Left) => {
                let n = self.blocks_at_cursor().len().max(1);
                self.calendar.pick = (self.calendar.pick + n - 1) % n;
                self.dirty = true;
            }
            (None, KeyCode::Char('l') | KeyCode::Right) => {
                self.calendar.pick = self.calendar.pick.wrapping_add(1);
                self.dirty = true;
            }
            (
                Some(CalendarView::ThreeDay | CalendarView::Week),
                KeyCode::Char('h') | KeyCode::Left,
            ) => {
                self.set_cursor(add_days(date, -1), minute);
            }
            (
                Some(CalendarView::ThreeDay | CalendarView::Week),
                KeyCode::Char('l') | KeyCode::Right,
            ) => {
                self.set_cursor(add_days(date, 1), minute);
            }
            // Month grid: j/k = week, h/l = day.
            (Some(CalendarView::Month), KeyCode::Char('j') | KeyCode::Down) => {
                self.set_cursor_date(add_days(date, 7));
            }
            (Some(CalendarView::Month), KeyCode::Char('k') | KeyCode::Up) => {
                self.set_cursor_date(add_days(date, -7));
            }
            (Some(CalendarView::Month), KeyCode::Char('h') | KeyCode::Left) => {
                self.set_cursor_date(add_days(date, -1));
            }
            (Some(CalendarView::Month), KeyCode::Char('l') | KeyCode::Right) => {
                self.set_cursor_date(add_days(date, 1));
            }
            // Year heatmap: rows are weekdays, columns are weeks.
            (Some(CalendarView::Year), KeyCode::Char('j') | KeyCode::Down) => {
                self.set_cursor_date(add_days(date, 1));
            }
            (Some(CalendarView::Year), KeyCode::Char('k') | KeyCode::Up) => {
                self.set_cursor_date(add_days(date, -1));
            }
            (Some(CalendarView::Year), KeyCode::Char('h') | KeyCode::Left) => {
                self.set_cursor_date(add_days(date, -7));
            }
            (Some(CalendarView::Year), KeyCode::Char('l') | KeyCode::Right) => {
                self.set_cursor_date(add_days(date, 7));
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    fn move_mode_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Some(mut mv) = self.calendar.moving else {
            return Vec::new();
        };
        let tz = self.calendar.tz.clone();
        let next = match key.code {
            KeyCode::Char('j') | KeyCode::Down => shift_block(mv.current, BLOCK_STEP_MIN),
            KeyCode::Char('k') | KeyCode::Up => shift_block(mv.current, -BLOCK_STEP_MIN),
            KeyCode::Char('h') | KeyCode::Left => shift_block_days(mv.current, -1, &tz),
            KeyCode::Char('l') | KeyCode::Right => shift_block_days(mv.current, 1, &tz),
            KeyCode::Char('+' | '=') => resize_block(mv.current, BLOCK_STEP_MIN),
            KeyCode::Char('-') => resize_block(mv.current, -BLOCK_STEP_MIN),
            KeyCode::Esc => {
                self.calendar.moving = None;
                // Return the cursor to the block's original slot.
                let (date, minute) = ts_local_parts(mv.original.start, &tz);
                self.follow_cursor(date, minute);
                self.push_toast(ToastLevel::Info, "Move cancelled", now);
                return Vec::new();
            }
            KeyCode::Enter | KeyCode::Char('m') => {
                self.calendar.moving = None;
                self.dirty = true;
                if mv.current == mv.original {
                    self.push_toast(ToastLevel::Info, "Block unchanged", now);
                    return Vec::new();
                }
                let summary = format!("Moved block to {} - u undo", self.block_label(mv.current));
                return vec![self.set_block_cmd(mv.target, mv.current, summary)];
            }
            _ => return Vec::new(),
        };
        match next {
            Ok(iv) => {
                mv.current = iv;
                self.calendar.moving = Some(mv);
                // Keep the cursor on the moving block.
                let (date, minute) = ts_local_parts(iv.start, &tz);
                self.follow_cursor(date, minute);
            }
            Err(err) => self.push_toast(ToastLevel::Warn, format!("{err}"), now),
        }
        self.dirty = true;
        Vec::new()
    }

    fn follow_cursor(&mut self, date: Date, minute: i64) {
        let minute = floor_row(minute.clamp(0, LAST_ROW));
        if self.screen == Screen::Today {
            self.calendar.today_date = (date != self.cal_today()).then_some(date);
            self.calendar.today_minute = Some(minute);
        } else {
            self.pin_three_day_window();
            self.calendar.cal_date = Some(date);
            self.calendar.cal_minute = Some(minute);
            self.keep_three_day_window(date);
        }
    }

    /// Local dates `[from, to)` the Today / Calendar screen shows (with a week of slack around
    /// a month grid); `None` on other screens.
    #[must_use]
    pub fn calendar_viewed_range(&self) -> Option<(Date, Date)> {
        match self.screen {
            Screen::Today => {
                let d = self.today_view_date();
                Some((d, add_days(d, 1)))
            }
            Screen::Calendar if self.calendar.view == CalendarView::Year => {
                let start = self.calendar_cursor_date().first_of_year();
                Some((start, add_years(start, 1)))
            }
            Screen::Calendar => {
                let month = self.calendar_cursor_date().first_of_month();
                Some((add_days(month, -7), add_days(add_months(month, 1), 7)))
            }
            _ => None,
        }
    }

    /// After navigation: when the viewed range leaves both the snapshot's window around now
    /// and the extra range loaded last, ask the DB worker for the viewed range plus
    /// [`EVENT_VIEW_MARGIN_DAYS`] either side.
    pub(crate) fn calendar_event_view_cmds(&mut self) -> Vec<EffectCmd> {
        let Some((from, to)) = self.calendar_viewed_range() else {
            return Vec::new();
        };
        let today = self.cal_today();
        let near = add_days(today, -(EVENT_WINDOW_DAYS - 1));
        let far = add_days(today, EVENT_WINDOW_DAYS - 1);
        let covered = |lo: Date, hi: Date| from >= lo && to <= hi;
        if covered(near, far)
            || self
                .calendar
                .event_view
                .is_some_and(|(lo, hi)| covered(lo, hi))
        {
            return Vec::new();
        }
        let lo = add_days(from, -EVENT_VIEW_MARGIN_DAYS);
        let hi = add_days(to, EVENT_VIEW_MARGIN_DAYS);
        let ts = |d: Date| local_ts(d, Time::midnight(), &self.calendar.tz).ok();
        let (Some(from_ts), Some(to_ts)) = (ts(lo), ts(hi)) else {
            return Vec::new();
        };
        self.calendar.event_view = Some((lo, hi));
        vec![EffectCmd::Db(DbRequest::SetEventView {
            from: from_ts,
            to: to_ts,
        })]
    }

    /// Handle Today / Calendar actions; `None` falls through to the generic handler.
    pub(crate) fn calendar_action(
        &mut self,
        action: Action,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        let on_today = self.screen == Screen::Today;
        let on_cal = self.screen == Screen::Calendar;
        if !on_today && !on_cal {
            return match action {
                Action::GoDate => Some(self.open_jump_prompt()),
                _ => None,
            };
        }
        let cmds = match action {
            Action::PrevDay if on_today => {
                self.set_cursor_date(add_days(self.today_view_date(), -1));
                Vec::new()
            }
            Action::NextDay if on_today => {
                self.set_cursor_date(add_days(self.today_view_date(), 1));
                Vec::new()
            }
            Action::JumpToday => {
                if on_today {
                    self.calendar.today_date = None;
                    self.calendar.today_minute = None;
                } else {
                    self.calendar.cal_date = None;
                    self.calendar.cal_minute = None;
                    self.calendar.three_day_start = None;
                }
                self.calendar.pick = 0;
                self.dirty = true;
                Vec::new()
            }
            Action::GoDate => self.open_jump_prompt(),
            Action::PrevPeriod | Action::NextPeriod if on_cal => {
                let dir = if action == Action::NextPeriod { 1 } else { -1 };
                let date = self.calendar_cursor_date();
                let next = match self.calendar.view {
                    CalendarView::ThreeDay => add_days(date, 3 * dir),
                    CalendarView::Week => add_days(date, 7 * dir),
                    CalendarView::Month => add_months(date, dir),
                    CalendarView::Year => add_years(date, dir),
                };
                if self.calendar.view == CalendarView::ThreeDay {
                    self.calendar.three_day_start = Some(add_days(self.three_day_start(), 3 * dir));
                }
                self.set_cursor_date(next);
                Vec::new()
            }
            Action::CycleCalendarView if on_cal => {
                self.calendar.view = self.calendar.view.next();
                self.calendar.moving = None;
                self.calendar.pick = 0;
                self.push_toast(
                    ToastLevel::Info,
                    format!("Calendar view: {}", self.calendar.view.label()),
                    now,
                );
                Vec::new()
            }
            Action::OpenDetail if on_cal || self.timeline_active() => self.open_at_cursor(now),
            Action::NewCalendarItem => self.open_new_block_prompt(now),
            Action::QuickAdd if self.timeline_active() => self.open_new_block_prompt(now),
            Action::MoveBlock if self.timeline_active() => self.start_move(now),
            Action::ResizeBlockGrow | Action::ResizeBlockShrink => {
                if !self.timeline_active() {
                    let msg = self.global_key(Action::CyclePaneNext).map_or_else(
                        || "Focus the timeline to resize blocks".to_owned(),
                        |k| format!("{k} to the timeline to resize blocks"),
                    );
                    self.push_toast(ToastLevel::Info, msg, now);
                    return Some(Vec::new());
                }
                let delta = if action == Action::ResizeBlockGrow {
                    BLOCK_STEP_MIN
                } else {
                    -BLOCK_STEP_MIN
                };
                self.resize_selected(delta, now)
            }
            // `h` / `l` move by day on the 3-day / Week grids, so `c` cycles the
            // overlapping blocks under the cursor slot (Today's timeline uses `h` / `l`).
            Action::CycleOverlap
                if on_cal
                    && matches!(
                        self.calendar.view,
                        CalendarView::ThreeDay | CalendarView::Week
                    ) =>
            {
                let n = self.blocks_at_cursor().len();
                if n > 1 {
                    self.calendar.pick = (self.calendar.pick % n + 1) % n;
                    self.dirty = true;
                }
                Vec::new()
            }
            // Month / Year have no time slots to cycle; say where `c` works instead of
            // falling through to the generic "registered for upcoming screen" toast.
            Action::CycleOverlap if on_cal => {
                let msg = self
                    .scoped_key(KeyScope::Calendar, Action::CycleOverlap)
                    .map_or_else(
                        || "Overlapping blocks cycle in the 3-day and Week views".to_owned(),
                        |k| format!("{k} cycles overlapping blocks in the 3-day and Week views"),
                    );
                self.push_toast(ToastLevel::Info, msg, now);
                Vec::new()
            }
            Action::OpenExternalUrl if self.timeline_active() => self.open_selected_link(now),
            Action::ScheduleNextSlot if on_today => self.schedule_selected_next_slot(now),
            Action::RunPlanner => self.run_planner(now),
            _ => return None,
        };
        Some(cmds)
    }

    fn open_jump_prompt(&mut self) -> Vec<EffectCmd> {
        if self.screen != Screen::Today && self.screen != Screen::Calendar {
            let mut cmds = self.navigate_to(Screen::Calendar);
            cmds.extend(self.open_jump_prompt());
            return cmds;
        }
        self.open_inline_prompt(InlinePromptState {
            kind: InlinePromptKind::JumpToDate,
            target_ids: Vec::new(),
            input: String::new(),
            hint: format!("Currently {}", self.timeline_cursor().0),
        });
        self.dirty = true;
        Vec::new()
    }

    pub(crate) fn submit_jump_date(&mut self, raw: &str, now: Instant) -> Vec<EffectCmd> {
        let today = self.cal_today();
        let parsed = parse_date_input(raw, today).or_else(|| raw.trim().parse::<Date>().ok());
        match parsed {
            Some(date) => {
                self.set_cursor_date(date);
                if self.screen == Screen::Calendar && self.calendar.view == CalendarView::ThreeDay {
                    self.calendar.three_day_start = Some(date);
                }
                self.push_toast(ToastLevel::Info, format!("Jumped to {date}"), now);
            }
            None => self.push_toast(ToastLevel::Warn, format!("Unrecognised date `{raw}`"), now),
        }
        Vec::new()
    }

    fn open_new_block_prompt(&mut self, now: Instant) -> Vec<EffectCmd> {
        let (date, minute) = self.timeline_cursor();
        let minute = if self.screen == Screen::Calendar && !self.calendar.view.is_time_grid() {
            9 * 60
        } else {
            minute
        };
        let Some(time) = Time::new((minute / 60) as i8, (minute % 60) as i8, 0, 0).ok() else {
            return Vec::new();
        };
        let block = muster_core::timeblock::local_ts(date, time, &self.calendar.tz)
            .and_then(|s| Interval::new(s, add_minutes(s, DEFAULT_NEW_BLOCK_MIN)?));
        let Ok(block) = block else {
            self.push_toast(ToastLevel::Warn, "Cannot create a block at this slot", now);
            return Vec::new();
        };
        self.calendar.pending_new = Some((block, date));
        self.open_inline_prompt(InlinePromptState {
            kind: InlinePromptKind::NewTimeBlock,
            target_ids: Vec::new(),
            input: String::new(),
            hint: format!("{} ({}m)", self.block_label(block), DEFAULT_NEW_BLOCK_MIN),
        });
        self.dirty = true;
        Vec::new()
    }

    pub(crate) fn submit_new_block(&mut self, raw: &str, now: Instant) -> Vec<EffectCmd> {
        let Some((block, date)) = self.calendar.pending_new.take() else {
            return Vec::new();
        };
        let Some(workspace_id) = self.new_block_workspace() else {
            self.push_toast(
                ToastLevel::Error,
                "No workspace available for new block",
                now,
            );
            return Vec::new();
        };
        let (is_task, rest) = match raw.strip_prefix("t:") {
            Some(rest) => (true, rest.trim()),
            None => (false, raw.trim()),
        };
        let mut meet_url = None;
        let mut words = Vec::new();
        for w in rest.split_whitespace() {
            if meet_url.is_none() && validate_open_url(w).is_ok() {
                meet_url = Some(w.to_owned());
            } else {
                words.push(w);
            }
        }
        let title = words.join(" ");
        if title.is_empty() {
            self.push_toast(ToastLevel::Warn, "Block title cannot be empty", now);
            return Vec::new();
        }
        let label = self.block_label(block);
        let (kind, summary) = if is_task {
            (
                NewBlockKind::Task {
                    title: title.clone(),
                },
                format!("Time-blocked task `{title}` {label} - u undo"),
            )
        } else {
            (
                NewBlockKind::Event {
                    title: title.clone(),
                    meet_url,
                },
                format!("Created event `{title}` {label} - u undo"),
            )
        };
        vec![EffectCmd::Db(DbRequest::CreateTimeBlock {
            kind,
            workspace_id,
            block,
            date,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// Key bound to `action` in the scope of the timeline on screen (Today or Calendar).
    pub(crate) fn timeline_key(&self, action: Action) -> Option<String> {
        let scope = if self.screen == Screen::Calendar {
            KeyScope::Calendar
        } else {
            KeyScope::Today
        };
        self.scoped_key(scope, action)
    }

    /// Key that adds a block at the cursor: Calendar has its own, Today's timeline uses
    /// quick-add.
    pub(crate) fn new_block_key(&self) -> Option<String> {
        if self.screen == Screen::Calendar {
            self.scoped_key(KeyScope::Calendar, Action::NewCalendarItem)
        } else {
            self.global_key(Action::QuickAdd)
        }
    }

    fn start_move(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(block) = self.selected_block() else {
            self.push_toast(
                ToastLevel::Info,
                "No block at cursor - j/k to a block first",
                now,
            );
            return Vec::new();
        };
        if block.read_only {
            self.refuse_read_only(now);
            return Vec::new();
        }
        self.calendar.moving = Some(MoveState {
            target: block.block_ref,
            original: block.interval,
            current: block.interval,
        });
        self.push_toast(
            ToastLevel::Info,
            "Move: hjkl 15m / day steps, +/- resize, enter save, esc cancel",
            now,
        );
        Vec::new()
    }

    /// `m` / `+` / `-` on an event the user cannot edit (ICS, read-only calendar, someone
    /// else's invite): refused at once with the store's Read-only wording.
    fn refuse_read_only(&mut self, now: Instant) {
        self.push_toast(
            ToastLevel::Warn,
            "Read-only: this event cannot be moved or resized",
            now,
        );
    }

    fn resize_selected(&mut self, delta: i64, now: Instant) -> Vec<EffectCmd> {
        let Some(block) = self.selected_block() else {
            self.push_toast(ToastLevel::Info, "No block at cursor", now);
            return Vec::new();
        };
        if block.read_only {
            self.refuse_read_only(now);
            return Vec::new();
        }
        match resize_block(block.interval, delta) {
            Ok(next) => {
                let summary = format!(
                    "Resized `{}` to {} - u undo",
                    block.title,
                    format_duration_min(next.duration_min())
                );
                vec![self.set_block_cmd(block.block_ref, next, summary)]
            }
            Err(err) => {
                self.push_toast(ToastLevel::Warn, format!("{err}"), now);
                Vec::new()
            }
        }
    }

    fn open_selected_link(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(block) = self.selected_block() else {
            self.push_toast(ToastLevel::Info, "No block at cursor", now);
            return Vec::new();
        };
        let url = match block.block_ref {
            BlockRef::Event(_) => block.meet_url.clone(),
            BlockRef::Task(id) => self
                .task_by_id(id)
                .and_then(|t| t.external_ref.as_ref())
                .and_then(|r| r.url.clone()),
        };
        let Some(url) = url else {
            self.push_toast(ToastLevel::Info, "No meeting link on this block", now);
            return Vec::new();
        };
        match validate_open_url(&url) {
            Ok(valid) => {
                self.push_toast(ToastLevel::Info, format!("Opening {valid}"), now);
                vec![
                    EffectCmd::OpenUrl(valid),
                    EffectCmd::TriggerMotion(MotionEvent::ToastAppear),
                ]
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warn,
                    format!("Refused to open link: {err}"),
                    now,
                );
                Vec::new()
            }
        }
    }

    fn open_at_cursor(&mut self, now: Instant) -> Vec<EffectCmd> {
        if self.screen == Screen::Calendar {
            match self.calendar.view {
                CalendarView::Month => {
                    // Drill into the Day view (Today timeline) for the cursor date.
                    let date = self.calendar_cursor_date();
                    let mut cmds = self.navigate_to(Screen::Today);
                    self.calendar.today_date = (date != self.cal_today()).then_some(date);
                    self.calendar.today_minute = None;
                    self.focus = FocusPane::Secondary;
                    self.push_toast(
                        ToastLevel::Info,
                        with_hint(
                            &format!("Day view {}", date.strftime("%a %d %b")),
                            self.global_key(Action::HistoryBack)
                                .map(|k| format!("{k} back")),
                        ),
                        now,
                    );
                    cmds.push(EffectCmd::TriggerMotion(MotionEvent::ToastAppear));
                    return cmds;
                }
                CalendarView::Year => {
                    self.calendar.view = CalendarView::Month;
                    self.dirty = true;
                    return Vec::new();
                }
                CalendarView::ThreeDay | CalendarView::Week => {}
            }
        }
        let Some(block) = self.selected_block() else {
            let add = self.new_block_key().map(|k| format!("{k} to add one"));
            self.push_toast(ToastLevel::Info, with_hint("No block at cursor", add), now);
            return Vec::new();
        };
        match block.block_ref {
            BlockRef::Task(id) => {
                if let Some(task) = self.task_by_id(id).cloned() {
                    self.detail_return_focus = Some(self.focus);
                    self.detail = Some(DetailState::for_task(&task));
                    self.focus = FocusPane::Secondary;
                    self.dirty = true;
                    return vec![EffectCmd::Db(DbRequest::LoadTaskAudit(id))];
                }
                Vec::new()
            }
            BlockRef::Event(_) => {
                let link = block
                    .meet_url
                    .as_ref()
                    .and_then(|_| self.timeline_key(Action::OpenExternalUrl))
                    .map_or_else(String::new, |k| format!(" - {k} join"));
                let ws = self.workspace_name(block.workspace_id);
                self.push_toast(
                    ToastLevel::Info,
                    format!(
                        "{} {sep} {} {sep} {ws}{link}",
                        self.display_text(&block.title),
                        self.block_label(block.interval),
                        sep = self.glyphs.sep_dot(),
                    ),
                    now,
                );
                Vec::new()
            }
        }
    }

    fn schedule_selected_next_slot(&mut self, now: Instant) -> Vec<EffectCmd> {
        let date = self.today_view_date();
        let Some(task) = self.selected_task().cloned() else {
            self.push_toast(
                ToastLevel::Info,
                "Select a task in the list to schedule",
                now,
            );
            return Vec::new();
        };
        if !task.status.is_open() || task.status == TaskStatus::Waiting {
            self.push_toast(ToastLevel::Info, "Only open tasks can be scheduled", now);
            return Vec::new();
        }
        if date < self.cal_today() {
            self.push_toast(ToastLevel::Warn, "Cannot schedule into a past day", now);
            return Vec::new();
        }
        // Planner-backed placement (§6.6 `S`): work hours, buffers, existing blocks, `now`
        // cutoff and the no-splitting / quick-win sizing rules; bypasses the daily focus cap.
        match self.planner_next_slot(task.id, date) {
            Ok(block) => {
                let slot = block.interval;
                // An open prerequisite without a block cannot order this one; say so in
                // the result toast (a separate toast would be replaced by it at once).
                let unscheduled: Vec<String> = task
                    .depends_on
                    .iter()
                    .filter_map(|d| self.task_by_id(*d))
                    .filter(|p| p.status.is_open() && !p.is_deleted() && p.start_at.is_none())
                    .map(|p| format!("#{}", p.display_id.get()))
                    .collect();
                let warning = if unscheduled.is_empty() {
                    String::new()
                } else {
                    // Short enough that `u undo` survives an 80-column toast.
                    format!(" - needs {} first", unscheduled.join(", "))
                };
                let summary = format!(
                    "Scheduled #{} {}{warning} - u undo",
                    task.display_id.get(),
                    self.block_label(slot)
                );
                vec![self.set_block_cmd(BlockRef::Task(task.id), slot, summary)]
            }
            Err(reason) => {
                self.push_toast(
                    ToastLevel::Warn,
                    format!(
                        "No free slot for #{} ({}) in work hours on {date}: {}",
                        task.display_id.get(),
                        format_duration_min(i64::from(
                            task.estimate_min
                                .unwrap_or(self.config.config.planner.default_estimate_min)
                        )),
                        self.unplaced_reason(&reason)
                    ),
                    now,
                );
                Vec::new()
            }
        }
    }

    /// Mouse click / scroll / drag on Today and Calendar (never panics on any coordinates).
    /// Routed here from [`Model::handle_mouse`] for those screens; other screens use the
    /// Board / list mouse handling in `task_views`.
    pub(crate) fn calendar_mouse(&mut self, ev: MouseEvent, now: Instant) -> Vec<EffectCmd> {
        if !matches!(self.overlay, Overlay::None) || self.proposal_active() {
            return Vec::new();
        }
        let (x, y) = (ev.column, ev.row);
        match self.screen {
            Screen::Today | Screen::Calendar => {}
            screen if screen.has_list_pane() => {
                let action = match ev.kind {
                    MouseEventKind::ScrollDown => Some(Action::MoveDown),
                    MouseEventKind::ScrollUp => Some(Action::MoveUp),
                    _ => None,
                };
                return action.map_or_else(Vec::new, |a| self.dispatch_mouse_action(a, now));
            }
            _ => return Vec::new(),
        }
        let hit = self.calendar.hit.borrow().clone();
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // A new press ends any drag whose release was lost.
                self.calendar.clear_drag();
                if let Some((_, idx)) = hit.list_rows.iter().find(|(r, _)| contains(*r, x, y)) {
                    self.focus = FocusPane::Primary;
                    self.selected_index = *idx;
                    self.dirty = true;
                    return Vec::new();
                }
                if let Some((_, date)) = hit.cells.iter().find(|(r, _)| contains(*r, x, y)) {
                    let date = *date;
                    let same = self.calendar_cursor_date() == date;
                    self.set_cursor_date(date);
                    if same {
                        // Second click on the selected cell drills in.
                        return self.open_at_cursor(now);
                    }
                    return Vec::new();
                }
                let block = hit
                    .blocks
                    .iter()
                    .rev()
                    .find(|(r, _)| contains(*r, x, y))
                    .map(|(r, b)| (*r, *b));
                let Some(col) = hit.columns.iter().find(|c| contains(c.area, x, y)).copied() else {
                    return Vec::new();
                };
                let Some(minute) = col.minute_at(x, y) else {
                    return Vec::new();
                };
                if self.screen == Screen::Today {
                    self.focus = FocusPane::Secondary;
                }
                self.set_cursor(col.date, minute);
                if let Some((rect, block_ref)) = block
                    && let Some(interval) = self.block_interval(block_ref)
                {
                    // Select the clicked block among overlaps.
                    let hits = self.blocks_at_cursor();
                    if let Some(i) = hits.iter().position(|b| b.block_ref == block_ref) {
                        self.calendar.pick = i;
                    }
                    let last_row = if col.horizontal {
                        x + 1 == rect.x + rect.width
                    } else {
                        y + 1 == rect.y + rect.height
                    };
                    let tall = if col.horizontal {
                        rect.width > 1
                    } else {
                        rect.height > 1
                    };
                    self.calendar.drag = Some(DragState {
                        target: block_ref,
                        original: interval,
                        current: interval,
                        grab_date: col.date,
                        grab_minute: minute,
                        resize: last_row && tall,
                    });
                    // Freeze the geometry the grab was measured against (see `drag_columns`).
                    self.calendar.drag_columns = hit.columns.clone();
                }
                Vec::new()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(mut drag) = self.calendar.drag else {
                    return Vec::new();
                };
                // Map the pointer with the geometry captured at mouse-down, never a grid that
                // re-scrolled after the grab, so the delta is scroll-invariant.
                let columns = if self.calendar.drag_columns.is_empty() {
                    &hit.columns
                } else {
                    &self.calendar.drag_columns
                };
                let Some(col) = columns.iter().find(|c| contains(c.area, x, y)).copied() else {
                    return Vec::new();
                };
                let Some(minute) = col.minute_at(x, y) else {
                    return Vec::new();
                };
                let step = |m: i64| (m / BLOCK_STEP_MIN) * BLOCK_STEP_MIN;
                let delta_min = step(minute - drag.grab_minute);
                let delta_days = col
                    .date
                    .since(drag.grab_date)
                    .map_or(0, |s| i64::from(s.get_days()));
                let next = if drag.resize {
                    resize_block(drag.original, delta_min)
                } else {
                    shift_block_days(drag.original, delta_days, &self.calendar.tz)
                        .and_then(|iv| shift_block(iv, delta_min))
                };
                if let Ok(iv) = next {
                    drag.current = iv;
                    self.calendar.drag = Some(drag);
                    self.dirty = true;
                }
                Vec::new()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(drag) = self.calendar.drag.take() else {
                    return Vec::new();
                };
                self.calendar.drag_columns.clear();
                self.dirty = true;
                if drag.current == drag.original {
                    return Vec::new();
                }
                let verb = if drag.resize { "Resized" } else { "Moved" };
                let summary = format!(
                    "{verb} block to {} - u undo",
                    self.block_label(drag.current)
                );
                let (date, minute) = ts_local_parts(drag.current.start, &self.calendar.tz);
                self.follow_cursor(date, minute);
                vec![self.set_block_cmd(drag.target, drag.current, summary)]
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let dir = if ev.kind == MouseEventKind::ScrollDown {
                    1
                } else {
                    -1
                };
                if hit.list_rows.iter().any(|(r, _)| contains(*r, x, y)) {
                    let a = if dir > 0 {
                        Action::MoveDown
                    } else {
                        Action::MoveUp
                    };
                    return self.dispatch_mouse_action(a, now);
                }
                let (date, minute) = self.timeline_cursor();
                if self.screen == Screen::Calendar && !self.calendar.view.is_time_grid() {
                    let days = if self.calendar.view == CalendarView::Month {
                        7
                    } else {
                        1
                    };
                    self.set_cursor_date(add_days(date, days * dir));
                } else {
                    self.set_cursor(date, minute + ROW_MINUTES * dir);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn dispatch_mouse_action(&mut self, action: Action, now: Instant) -> Vec<EffectCmd> {
        let prev_focus = self.focus;
        if self.screen.has_list_pane() {
            self.focus = FocusPane::Primary;
        }
        let cmds = self.execute_action(action, now);
        if self.screen != Screen::Today {
            self.focus = prev_focus;
        }
        cmds
    }

    /// Selected block summary used by the view's status line.
    #[must_use]
    pub fn selected_block_summary(&self) -> Option<(TimelineBlock, String)> {
        let b = self.selected_block()?;
        let label = self.block_label(b.interval);
        Some((b, label))
    }
}
