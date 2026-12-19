//! Today timeline + local Calendar state and pure derivations (SPEC §6.3, §8.1).
//!
//! Holds the calendar slice of the store snapshot (events, recent time entries), the view /
//! cursor / move-mode state for Today (`2`) and Calendar (`5`), and the hit map the view records
//! for mouse click / scroll / drag. All display math uses [`CalendarUi::tz`] (the configured /
//! local zone — `TZ` aware, never hard-coded UTC).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use muster_core::timeblock::{
    EVENT_BUFFER_MIN, all_day_covers, local_date, local_minute_of_day, merge_intervals,
    pad_interval, total_minutes,
};
use muster_core::{
    Capacity, Event, EventId, EventStatus, EventTransparency, Interval, LaneSlot, Task, TaskId,
    TaskStatus, TimeEntry, WorkspaceId, day_bounds, layout_overlap_columns, next_free_slot,
    subtract_busy, work_windows_for_day,
};
use ratatui::layout::Rect;

use crate::model::{FocusPane, Model, Screen};

/// Minutes represented by one timeline row (Week view: 30-min rows, §8.1).
pub const ROW_MINUTES: i64 = 30;

/// Minutes in a wall-clock day.
pub const DAY_MINUTES: i64 = 24 * 60;

/// How far back time entries are loaded for focus totals and the Year heatmap.
pub const TIME_ENTRY_LOOKBACK_DAYS: i64 = 400;

/// Events are loaded into the snapshot for this many days either side of now (P-10). It
/// covers the Google sync window (−30 to +180 days) and the Year view with room to spare.
pub const EVENT_WINDOW_DAYS: i64 = 400;

/// Calendar slice of the store snapshot.
#[derive(Debug, Clone, Default)]
pub struct CalendarData {
    pub events: Vec<Event>,
    pub time_entries: Vec<TimeEntry>,
}

/// Calendar screen views cycled with `v` (Day lives on the Today screen, §8.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CalendarView {
    #[default]
    ThreeDay,
    Week,
    Month,
    Year,
}

impl CalendarView {
    /// Next view in the `v` cycle: 3-day -> Week -> Month -> Year -> 3-day.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::ThreeDay => Self::Week,
            Self::Week => Self::Month,
            Self::Month => Self::Year,
            Self::Year => Self::ThreeDay,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ThreeDay => "3-day",
            Self::Week => "Week",
            Self::Month => "Month",
            Self::Year => "Year",
        }
    }

    /// Whether the view is a time grid (cursor slot, blocks, move / resize).
    #[must_use]
    pub const fn is_time_grid(self) -> bool {
        matches!(self, Self::ThreeDay | Self::Week)
    }
}

/// Reference to a movable time block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockRef {
    Event(EventId),
    Task(TaskId),
}

/// One renderable block on a day timeline (already clipped to the day).
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineBlock {
    pub block_ref: BlockRef,
    pub title: String,
    /// Full (unclipped) interval.
    pub interval: Interval,
    /// Interval clipped to the rendered day.
    pub clipped: Interval,
    pub workspace_id: WorkspaceId,
    /// Event from a workspace outside the active context (rendered dimmed).
    pub dimmed: bool,
    pub meet_url: Option<String>,
    pub status: Option<TaskStatus>,
    pub lane: LaneSlot,
    /// Block is currently being moved / resized (ghost).
    pub ghost: bool,
}

impl TimelineBlock {
    #[must_use]
    pub const fn is_event(&self) -> bool {
        matches!(self.block_ref, BlockRef::Event(_))
    }
}

/// All-day event shown in the all-day lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllDayItem {
    pub title: String,
    pub workspace_id: WorkspaceId,
    pub dimmed: bool,
}

/// Keyboard move mode (`m`, then `hjkl` in 15-min steps, `enter` commit, `esc` cancel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveState {
    pub target: BlockRef,
    pub original: Interval,
    pub current: Interval,
}

/// Mouse drag in progress (move, or resize when grabbed on the block's last row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragState {
    pub target: BlockRef,
    pub original: Interval,
    pub current: Interval,
    pub grab_date: Date,
    pub grab_minute: i64,
    pub resize: bool,
}

/// Today right-pane buckets (§6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TodayBucket {
    Overdue,
    DueToday,
    Scheduled,
    UnscheduledNext,
}

impl TodayBucket {
    pub const ALL: [Self; 4] = [
        Self::Overdue,
        Self::DueToday,
        Self::Scheduled,
        Self::UnscheduledNext,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overdue => "OVERDUE",
            Self::DueToday => "DUE TODAY",
            Self::Scheduled => "SCHEDULED",
            Self::UnscheduledNext => "UNSCHEDULED NEXT",
        }
    }
}

/// One time-grid day column recorded by the view for mouse hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitColumn {
    pub date: Date,
    pub area: Rect,
    /// Wall-clock minute of the first visible row.
    pub first_minute: i64,
    pub minutes_per_row: i64,
    /// `true` when time runs left-to-right (cockpit horizontal Today timeline).
    pub horizontal: bool,
}

impl HitColumn {
    /// Wall-clock minute under a screen cell, if inside this column.
    #[must_use]
    pub fn minute_at(&self, x: u16, y: u16) -> Option<i64> {
        if !contains(self.area, x, y) {
            return None;
        }
        let offset = if self.horizontal {
            i64::from(x - self.area.x)
        } else {
            i64::from(y - self.area.y)
        };
        Some((self.first_minute + offset * self.minutes_per_row).clamp(0, DAY_MINUTES - 1))
    }
}

/// Screen regions recorded during render for mouse click / scroll / drag.
#[derive(Debug, Clone, Default)]
pub struct HitMap {
    pub columns: Vec<HitColumn>,
    pub blocks: Vec<(Rect, BlockRef)>,
    pub cells: Vec<(Rect, Date)>,
    pub list_rows: Vec<(Rect, usize)>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.columns.clear();
        self.blocks.clear();
        self.cells.clear();
        self.list_rows.clear();
    }
}

/// Whether `(x, y)` lies inside `r`.
#[must_use]
pub fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

/// Today + Calendar UI state (one field on [`Model`]).
#[derive(Debug, Clone)]
pub struct CalendarUi {
    pub data: CalendarData,
    /// Display time zone (configured / local via `TZ`; tests inject a fixed zone).
    pub tz: TimeZone,
    pub view: CalendarView,
    /// Calendar cursor date (`None` = follow today).
    pub cal_date: Option<Date>,
    /// First day of the 3-day window.
    pub three_day_start: Option<Date>,
    /// Calendar cursor wall-clock minute (`None` = default slot).
    pub cal_minute: Option<i64>,
    /// Today screen viewed date (`None` = today).
    pub today_date: Option<Date>,
    /// Today timeline cursor minute (`None` = default slot).
    pub today_minute: Option<i64>,
    /// Index among overlapping blocks under the cursor slot.
    pub pick: usize,
    pub moving: Option<MoveState>,
    pub drag: Option<DragState>,
    /// Time-grid geometry captured at mouse-down. Drag deltas are measured against it, and the
    /// view keeps this scroll position while the drag is active, so selecting the grabbed block
    /// (which moves the cursor) cannot re-scroll the grid under the pointer.
    pub drag_columns: Vec<HitColumn>,
    /// Pending `a` block awaiting its title prompt.
    pub pending_new: Option<(Interval, Date)>,
    pub hit: RefCell<HitMap>,
}

impl Default for CalendarUi {
    fn default() -> Self {
        Self {
            data: CalendarData::default(),
            tz: TimeZone::system(),
            view: CalendarView::default(),
            cal_date: None,
            three_day_start: None,
            cal_minute: None,
            today_date: None,
            today_minute: None,
            pick: 0,
            moving: None,
            drag: None,
            drag_columns: Vec::new(),
            pending_new: None,
            hit: RefCell::new(HitMap::default()),
        }
    }
}

impl CalendarUi {
    /// First visible minute frozen at mouse-down while a drag is active (`horizontal` selects
    /// the cockpit timeline vs the vertical time grid).
    #[must_use]
    pub fn drag_first_minute(&self, horizontal: bool) -> Option<i64> {
        self.drag?;
        self.drag_columns
            .iter()
            .find(|c| c.horizontal == horizontal)
            .map(|c| c.first_minute)
    }

    /// Drop any in-progress mouse drag (and its frozen grid geometry).
    pub fn clear_drag(&mut self) {
        self.drag = None;
        self.drag_columns.clear();
    }
}

/// Add whole days to a date (saturating at the jiff range bounds).
#[must_use]
pub fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(days.days()).unwrap_or(date)
}

/// Monday of the ISO week containing `date`.
#[must_use]
pub fn week_start(date: Date) -> Date {
    let offset = i64::from(date.weekday().to_monday_zero_offset());
    add_days(date, -offset)
}

/// Shift a date by whole months, clamping the day (e.g. 31 Jan + 1 month = 28/29 Feb).
#[must_use]
pub fn add_months(date: Date, months: i64) -> Date {
    date.checked_add(months.months()).unwrap_or(date)
}

/// Shift a date by whole years, clamping 29 Feb.
#[must_use]
pub fn add_years(date: Date, years: i64) -> Date {
    date.checked_add(years.years()).unwrap_or(date)
}

/// Round a minute down to the row grid.
#[must_use]
pub const fn floor_row(minute: i64) -> i64 {
    minute - minute.rem_euclid(ROW_MINUTES)
}

impl Model {
    /// Local "today" in the calendar display zone.
    #[must_use]
    pub fn cal_today(&self) -> Date {
        local_date(self.now_timestamp(), &self.calendar.tz)
    }

    /// Date shown on the Today screen.
    #[must_use]
    pub fn today_view_date(&self) -> Date {
        self.calendar.today_date.unwrap_or_else(|| self.cal_today())
    }

    /// Calendar cursor date.
    #[must_use]
    pub fn calendar_cursor_date(&self) -> Date {
        self.calendar.cal_date.unwrap_or_else(|| self.cal_today())
    }

    /// Default timeline cursor minute for `date`: the current half hour today, else 09:00.
    #[must_use]
    pub fn default_cursor_minute(&self, date: Date) -> i64 {
        if date == self.cal_today() {
            floor_row(local_minute_of_day(self.now_timestamp(), &self.calendar.tz))
        } else {
            9 * 60
        }
    }

    /// Whether keys / mouse act on a time-grid timeline (Calendar grid or focused Today timeline).
    #[must_use]
    pub fn timeline_active(&self) -> bool {
        match self.screen {
            Screen::Calendar => true,
            Screen::Today => self.focus == FocusPane::Secondary && self.detail.is_none(),
            _ => false,
        }
    }

    /// Cursor `(date, minute)` of the active timeline.
    #[must_use]
    pub fn timeline_cursor(&self) -> (Date, i64) {
        if self.screen == Screen::Today {
            let date = self.today_view_date();
            let minute = self
                .calendar
                .today_minute
                .unwrap_or_else(|| self.default_cursor_minute(date));
            (date, minute)
        } else {
            let date = self.calendar_cursor_date();
            let minute = self
                .calendar
                .cal_minute
                .unwrap_or_else(|| self.default_cursor_minute(date));
            (date, minute)
        }
    }

    /// Workspace IDs included by the active context.
    #[must_use]
    pub fn context_workspace_ids(&self) -> HashSet<WorkspaceId> {
        self.active_context.included_workspace_ids(&self.workspaces)
    }

    fn event_in_context(&self, ev: &Event) -> bool {
        self.active_context
            .matches(ev.workspace_id, &self.workspaces)
    }

    /// Interval occupied by a task block (`start_at` .. `end_at`, else estimate / 30 min).
    #[must_use]
    pub fn task_block_interval(task: &Task) -> Option<Interval> {
        let start = task.start_at?;
        let end = task.end_at.or_else(|| {
            let mins = i64::from(task.estimate_min.unwrap_or(30).max(15));
            muster_core::timeblock::add_minutes(start, mins).ok()
        })?;
        Interval::new(start, end).ok()
    }

    fn task_has_block(task: &Task) -> bool {
        !task.is_deleted()
            && task.status != TaskStatus::Cancelled
            && Self::task_block_interval(task).is_some()
    }

    /// Current interval of a block (honouring an active move / drag ghost).
    #[must_use]
    pub fn block_interval(&self, block: BlockRef) -> Option<Interval> {
        if let Some(mv) = self.calendar.moving
            && mv.target == block
        {
            return Some(mv.current);
        }
        if let Some(dr) = self.calendar.drag
            && dr.target == block
        {
            return Some(dr.current);
        }
        match block {
            BlockRef::Event(id) => self
                .calendar
                .data
                .events
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| Interval::new(e.start, e.end).ok()),
            BlockRef::Task(id) => self.task_by_id(id).and_then(Self::task_block_interval),
        }
    }

    /// Timed blocks (events + time-blocked tasks) and all-day events on `date`.
    #[must_use]
    pub fn blocks_for_day(&self, date: Date) -> (Vec<TimelineBlock>, Vec<AllDayItem>) {
        let Ok(day) = day_bounds(date, &self.calendar.tz) else {
            return (Vec::new(), Vec::new());
        };
        let ghost = self
            .calendar
            .moving
            .map(|m| m.target)
            .or_else(|| self.calendar.drag.map(|d| d.target));

        let mut blocks = Vec::new();
        let mut all_day = Vec::new();
        for ev in &self.calendar.data.events {
            // Hidden calendars (`visible = false`) still block the planner but are not drawn.
            if ev.status == EventStatus::Cancelled || !ev.visible {
                continue;
            }
            let dimmed = !self.event_in_context(ev);
            if ev.all_day {
                // All-day events are date-only: [local midnight, next midnight) for local
                // events, UTC dates for provider date-only values (same rule as the planner).
                if all_day_covers(ev.start, ev.end, &self.calendar.tz, date) {
                    all_day.push(AllDayItem {
                        title: ev.title.clone(),
                        workspace_id: ev.workspace_id,
                        dimmed,
                    });
                }
                continue;
            }
            let block_ref = BlockRef::Event(ev.id);
            let Some(interval) = self.block_interval(block_ref) else {
                continue;
            };
            let Some(clipped) = interval.intersect(&day) else {
                continue;
            };
            blocks.push(TimelineBlock {
                block_ref,
                title: ev.title.clone(),
                interval,
                clipped,
                workspace_id: ev.workspace_id,
                dimmed,
                meet_url: ev.meet_url.clone(),
                status: None,
                lane: LaneSlot {
                    column: 0,
                    columns: 1,
                },
                ghost: ghost == Some(block_ref),
            });
        }
        for task in &self.tasks {
            if !Self::task_has_block(task)
                || !self
                    .active_context
                    .matches(task.workspace_id, &self.workspaces)
            {
                continue;
            }
            let block_ref = BlockRef::Task(task.id);
            let Some(interval) = self.block_interval(block_ref) else {
                continue;
            };
            let Some(clipped) = interval.intersect(&day) else {
                continue;
            };
            blocks.push(TimelineBlock {
                block_ref,
                title: task.title.clone(),
                interval,
                clipped,
                workspace_id: task.workspace_id,
                dimmed: false,
                meet_url: None,
                status: Some(task.status),
                lane: LaneSlot {
                    column: 0,
                    columns: 1,
                },
                ghost: ghost == Some(block_ref),
            });
        }
        blocks.sort_by(|a, b| {
            a.clipped
                .start
                .cmp(&b.clipped.start)
                .then_with(|| b.clipped.end.cmp(&a.clipped.end))
                .then_with(|| a.is_event().cmp(&b.is_event()).reverse())
                .then_with(|| a.title.cmp(&b.title))
        });
        let intervals: Vec<Interval> = blocks.iter().map(|b| b.clipped).collect();
        for (b, lane) in blocks.iter_mut().zip(layout_overlap_columns(&intervals)) {
            b.lane = lane;
        }
        (blocks, all_day)
    }

    /// Wall-clock `[start, end)` minutes of a block clipped to `date` (end may be 1440).
    #[must_use]
    pub fn block_minutes(&self, block: &TimelineBlock, date: Date) -> (i64, i64) {
        let tz = &self.calendar.tz;
        let start = if local_date(block.clipped.start, tz) == date {
            local_minute_of_day(block.clipped.start, tz)
        } else {
            0
        };
        let end = if local_date(block.clipped.end, tz) == date {
            local_minute_of_day(block.clipped.end, tz)
        } else {
            DAY_MINUTES
        };
        (start, end.max(start + 1))
    }

    /// Blocks under the cursor slot, ordered by start then lane.
    #[must_use]
    pub fn blocks_at_cursor(&self) -> Vec<TimelineBlock> {
        let (date, minute) = self.timeline_cursor();
        let (blocks, _) = self.blocks_for_day(date);
        let mut hits: Vec<TimelineBlock> = blocks
            .into_iter()
            .filter(|b| {
                let (s, e) = self.block_minutes(b, date);
                s < minute + ROW_MINUTES && minute < e
            })
            .collect();
        hits.sort_by_key(|b| (b.clipped.start, b.lane.column));
        hits
    }

    /// Block selected by the cursor (cycling overlaps with `pick`), or the moving block.
    #[must_use]
    pub fn selected_block(&self) -> Option<TimelineBlock> {
        let target = self
            .calendar
            .moving
            .map(|m| m.target)
            .or_else(|| self.calendar.drag.map(|d| d.target));
        if let Some(target) = target {
            let (date, _) = self.timeline_cursor();
            let (blocks, _) = self.blocks_for_day(date);
            if let Some(b) = blocks.into_iter().find(|b| b.block_ref == target) {
                return Some(b);
            }
        }
        let hits = self.blocks_at_cursor();
        if hits.is_empty() {
            return None;
        }
        let idx = self.calendar.pick % hits.len();
        hits.into_iter().nth(idx)
    }

    /// Today right-pane buckets for `date` (§6.3).
    #[must_use]
    pub fn today_buckets(&self, date: Date) -> Vec<(TodayBucket, Vec<&Task>)> {
        let Ok(day) = day_bounds(date, &self.calendar.tz) else {
            return Vec::new();
        };
        let mut buckets: HashMap<TodayBucket, Vec<&Task>> = HashMap::new();
        for task in self.visible_tasks() {
            if !task.status.is_open() {
                continue;
            }
            let bucket = if task.due_at.is_some_and(|d| d < day.start) {
                Some(TodayBucket::Overdue)
            } else if task.due_at.is_some_and(|d| d >= day.start && d < day.end) {
                Some(TodayBucket::DueToday)
            } else if task.scheduled_for == Some(date)
                || task.start_at.is_some_and(|s| s >= day.start && s < day.end)
            {
                Some(TodayBucket::Scheduled)
            } else if matches!(task.status, TaskStatus::Next | TaskStatus::InProgress)
                && task.scheduled_for.is_none()
                && task.start_at.is_none()
            {
                Some(TodayBucket::UnscheduledNext)
            } else {
                None
            };
            if let Some(b) = bucket {
                buckets.entry(b).or_default().push(task);
            }
        }
        let mut out = Vec::new();
        for b in TodayBucket::ALL {
            let mut list = buckets.remove(&b).unwrap_or_default();
            list.sort_by(|x, y| {
                let kx = x.start_at.or(x.due_at);
                let ky = y.start_at.or(y.due_at);
                match (kx, ky) {
                    (Some(a), Some(c)) => a.cmp(&c),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
                .then_with(|| y.urgency.total_cmp(&x.urgency))
                .then_with(|| x.display_id.cmp(&y.display_id))
            });
            out.push((b, list));
        }
        out
    }

    /// Flattened Today list order (drives `selected_index` on the Today screen).
    #[must_use]
    pub fn today_flat_tasks(&self) -> Vec<&Task> {
        self.today_buckets(self.today_view_date())
            .into_iter()
            .flat_map(|(_, list)| list)
            .collect()
    }

    /// Union of work-hour windows of the in-context workspaces on `date`.
    #[must_use]
    pub fn context_work_windows(&self, date: Date) -> Vec<Interval> {
        let ids = self.context_workspace_ids();
        let mut windows = Vec::new();
        for ws in self.workspaces.iter().filter(|w| ids.contains(&w.id)) {
            let hours = ws
                .resolve_settings_in(&self.workspaces)
                .map(|s| s.work_hours)
                .unwrap_or_else(|_| ws.kind.default_work_hours());
            windows.extend(work_windows_for_day(&hours, date, &self.calendar.tz));
        }
        merge_intervals(windows)
    }

    /// Busy intervals that block the planner / free time on `date` (all workspaces, §6.6).
    #[must_use]
    pub fn busy_event_intervals(&self, date: Date, buffer_min: i64) -> Vec<Interval> {
        let Ok(day) = day_bounds(date, &self.calendar.tz) else {
            return Vec::new();
        };
        let mut busy = Vec::new();
        for ev in &self.calendar.data.events {
            if ev.status == EventStatus::Cancelled
                || !ev.blocks_planner
                || ev.transparency == EventTransparency::Transparent
            {
                continue;
            }
            if ev.all_day {
                if all_day_covers(ev.start, ev.end, &self.calendar.tz, date) {
                    busy.push(day);
                }
                continue;
            }
            if let Ok(iv) = Interval::new(ev.start, ev.end)
                && iv.overlaps(&day)
            {
                busy.push(pad_interval(iv, buffer_min, buffer_min));
            }
        }
        busy
    }

    /// Capacity bar figures for `date` (§6.3).
    #[must_use]
    pub fn capacity_for_day(&self, date: Date) -> Capacity {
        let Ok(day) = day_bounds(date, &self.calendar.tz) else {
            return Capacity::default();
        };
        let windows = self.context_work_windows(date);
        let busy = self.busy_event_intervals(date, 0);
        let available_min = total_minutes(&subtract_busy(&windows, &busy));

        let planned_min = self
            .today_buckets(date)
            .into_iter()
            .filter(|(b, _)| matches!(b, TodayBucket::DueToday | TodayBucket::Scheduled))
            .flat_map(|(_, list)| list)
            .map(|t| {
                t.estimate_min.map_or_else(
                    || Self::task_block_interval(t).map_or(0, |iv| iv.duration_min()),
                    i64::from,
                )
            })
            .sum();

        let meetings = self
            .calendar
            .data
            .events
            .iter()
            .filter(|e| {
                !e.all_day
                    && e.visible
                    && e.status != EventStatus::Cancelled
                    && self.event_in_context(e)
                    && Interval::new(e.start, e.end).is_ok_and(|iv| iv.overlaps(&day))
            })
            .count();

        let now = self.now_timestamp();
        let focus_min = self
            .calendar
            .data
            .time_entries
            .iter()
            .filter(|te| {
                self.task_by_id(te.task_id).is_none_or(|t| {
                    self.active_context
                        .matches(t.workspace_id, &self.workspaces)
                })
            })
            .filter_map(|te| Interval::new(te.start, te.end.unwrap_or(now)).ok())
            .filter_map(|iv| iv.intersect(&day))
            .map(|iv| iv.duration_min())
            .sum();

        Capacity {
            planned_min,
            available_min,
            meetings,
            focus_min,
        }
    }

    /// Earliest free slot on `date` for `task` (§6.6 `S`): its workspace's work hours minus
    /// padded `blocks_planner` events and other time blocks, never before `now` today.
    #[must_use]
    pub fn next_free_slot_for(&self, task: &Task, date: Date) -> Option<Interval> {
        let ws = self.workspaces.iter().find(|w| w.id == task.workspace_id)?;
        let hours = ws
            .resolve_settings_in(&self.workspaces)
            .map(|s| s.work_hours)
            .unwrap_or_else(|_| ws.kind.default_work_hours());
        let windows = work_windows_for_day(&hours, date, &self.calendar.tz);
        let mut busy = self.busy_event_intervals(date, EVENT_BUFFER_MIN);
        busy.extend(
            self.tasks
                .iter()
                .filter(|t| t.id != task.id && t.status.is_open() && Self::task_has_block(t))
                .filter_map(Self::task_block_interval),
        );
        let free = subtract_busy(&windows, &busy);
        let duration = i64::from(task.estimate_min.unwrap_or(30).max(5));
        let not_before = (date == self.cal_today()).then(|| self.now_timestamp());
        next_free_slot(&free, duration, not_before)
    }

    /// Open tasks with only a due date (no time block) due on `date` — Week header flags.
    #[must_use]
    pub fn due_only_tasks_on(&self, date: Date) -> Vec<&Task> {
        let Ok(day) = day_bounds(date, &self.calendar.tz) else {
            return Vec::new();
        };
        self.tasks
            .iter()
            .filter(|t| {
                !t.is_deleted()
                    && t.status.is_open()
                    && t.start_at.is_none()
                    && t.due_at.is_some_and(|d| d >= day.start && d < day.end)
                    && self
                        .active_context
                        .matches(t.workspace_id, &self.workspaces)
            })
            .collect()
    }

    /// `(events, tasks)` counts on `date` for Month view dots.
    #[must_use]
    pub fn day_counts(&self, date: Date) -> (usize, usize) {
        let (blocks, all_day) = self.blocks_for_day(date);
        let events = blocks.iter().filter(|b| b.is_event() && !b.dimmed).count()
            + all_day.iter().filter(|a| !a.dimmed).count();
        let blocked: HashSet<TaskId> = blocks
            .iter()
            .filter_map(|b| match b.block_ref {
                BlockRef::Task(id) => Some(id),
                BlockRef::Event(_) => None,
            })
            .collect();
        let mut ids: HashSet<TaskId> = self
            .due_only_tasks_on(date)
            .into_iter()
            .map(|t| t.id)
            .collect();
        ids.extend(
            self.tasks
                .iter()
                .filter(|t| {
                    !t.is_deleted()
                        && t.status.is_open()
                        && t.scheduled_for == Some(date)
                        && self
                            .active_context
                            .matches(t.workspace_id, &self.workspaces)
                })
                .map(|t| t.id),
        );
        ids.extend(blocked);
        (events, ids.len())
    }

    /// Year heatmap: `date -> (completed tasks, focus minutes)` for `year`.
    #[must_use]
    pub fn year_heat(&self, year: i16) -> HashMap<Date, (u32, i64)> {
        let tz = &self.calendar.tz;
        let mut out: HashMap<Date, (u32, i64)> = HashMap::new();
        for t in &self.tasks {
            if t.is_deleted() || t.status != TaskStatus::Done {
                continue;
            }
            if let Some(done) = t.completed_at {
                let d = local_date(done, tz);
                if d.year() == year
                    && self
                        .active_context
                        .matches(t.workspace_id, &self.workspaces)
                {
                    out.entry(d).or_default().0 += 1;
                }
            }
        }
        let now = self.now_timestamp();
        for te in &self.calendar.data.time_entries {
            let d = local_date(te.start, tz);
            if d.year() != year {
                continue;
            }
            if let Ok(iv) = Interval::new(te.start, te.end.unwrap_or(now)) {
                out.entry(d).or_default().1 += iv.duration_min();
            }
        }
        out
    }
}

/// Heatmap intensity level `0..=4` from completed tasks + focus minutes.
#[must_use]
pub fn heat_level(completed: u32, focus_min: i64) -> u8 {
    let score = i64::from(completed) + focus_min / 30;
    match score {
        0 => 0,
        1..=2 => 1,
        3..=4 => 2,
        5..=7 => 3,
        _ => 4,
    }
}

/// Convert a stored timestamp to `(local date, wall minute)`.
#[must_use]
pub fn ts_local_parts(ts: Timestamp, tz: &TimeZone) -> (Date, i64) {
    (local_date(ts, tz), local_minute_of_day(ts, tz))
}
