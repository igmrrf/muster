//! Today view, local Calendar views & time-block manipulation.
//!
//! - State tests: view cycling, period navigation, Month/Year drill-down, `gd`, `a`/`m`/`+`/`-`,
//!   `S` next free slot, injectable `o` opener (no browser is ever launched), mouse
//!   click/scroll/drag, AuditLog undo through the real DB worker.
//! - Numbers: buckets, overlaps, dimming, capacity bar against seeded data.
//! - Negative cases: empty day, all-day events, events spanning midnight, DST 23 h / 25 h days,
//!   display in the configured zone (America/New_York here), not UTC.
//! - `insta` snapshots: Today + 3-day / Week / Month / Year at 80x24, 120x40, 200x60 x
//!   Dark (`dusk`) / Light on `rail`, plus `bento` / `cockpit` preset variants.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::timeblock::local_ts;
use muster_core::{
    Context, DisplayId, Event, EventId, EventStatus, EventTransparency, Interval, MusterConfig,
    Priority, Task, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, Workspace, WorkspaceKind,
};
use muster_tui::calendar_state::{CalendarData, CalendarView, TodayBucket};
use muster_tui::{
    BlockRef, ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, FocusPane, Message,
    Model, NewBlockKind, Overlay, RecordingOpener, Screen, StoreSnapshot, UrlOpener, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

const DAY: Date = date(2026, 12, 15);

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn event(ws: &Workspace, title: &str, start: Timestamp, end: Timestamp) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws.id,
        calendar_id: "local".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start,
        end,
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: start,
        visible: true,
    }
}

struct Ids {
    personal: Workspace,
    acme: Workspace,
}

fn fixture_with(preset: UiPreset, theme: &str, icons: IconSet) -> (Model, Ids) {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    let now = at(DAY, 12, 5);
    model.reference_now = Some(now);
    model.calendar.tz = tz();
    model.clock_label = "Tue 15 Dec 12:05".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());

    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
    let mut acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, now).unwrap();
    acme.color = Some("#38bdf8".to_owned());

    let mut standup = event(&acme, "Standup", at(DAY, 9, 0), at(DAY, 9, 30));
    standup.meet_url = Some("https://meet.example.test/standup".to_owned());
    let one_on_one = event(&acme, "1:1 check-in", at(DAY, 11, 0), at(DAY, 12, 0));
    let design = event(&personal, "Design sync", at(DAY, 11, 30), at(DAY, 12, 30));
    let deploy = event(
        &acme,
        "Deploy window",
        at(DAY, 23, 0),
        at(date(2026, 12, 16), 1, 0),
    );
    let mut freeze = event(
        &acme,
        "Release freeze",
        at(DAY, 0, 0),
        at(date(2026, 12, 16), 0, 0),
    );
    freeze.all_day = true;
    freeze.transparency = EventTransparency::Transparent;
    let mut offsite = event(
        &personal,
        "Team offsite",
        at(date(2026, 12, 17), 0, 0),
        at(date(2026, 12, 18), 0, 0),
    );
    offsite.all_day = true;
    let workshop = event(
        &acme,
        "Architecture workshop",
        at(date(2026, 12, 16), 10, 0),
        at(date(2026, 12, 16), 12, 0),
    );
    let mut bad_link = event(&acme, "Phishy call", at(DAY, 15, 0), at(DAY, 15, 15));
    bad_link.meet_url = Some("javascript:alert(1)".to_owned());

    let mk = |n: u64, title: &str, ws: &Workspace| {
        let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, now).unwrap();
        t.status = TaskStatus::Todo;
        t.position = n as f64 * 1000.0;
        t
    };
    let mut webhook = mk(1, "Fix webhook retry", &acme);
    webhook.status = TaskStatus::InProgress;
    webhook.priority = Priority::High;
    webhook.start_at = Some(at(DAY, 9, 30));
    webhook.end_at = Some(at(DAY, 10, 15));
    webhook.estimate_min = Some(45);
    webhook.due_at = Some(at(DAY, 14, 0));
    webhook.due_has_time = true;
    let mut review = mk(2, "Review PR 482", &acme);
    review.priority = Priority::High;
    review.start_at = Some(at(DAY, 13, 0));
    review.end_at = Some(at(DAY, 13, 30));
    review.estimate_min = Some(30);
    review.scheduled_for = Some(DAY);
    let mut ssl = mk(3, "Renew SSL cert", &acme);
    ssl.priority = Priority::Urgent;
    ssl.due_at = Some(at(date(2026, 12, 14), 17, 0));
    let mut plan = mk(4, "Write Q1 plan", &personal);
    plan.scheduled_for = Some(DAY);
    plan.estimate_min = Some(120);
    let mut flights = mk(5, "Book flights", &personal);
    flights.status = TaskStatus::Next;
    flights.estimate_min = Some(30);
    let mut roadmap = mk(6, "Draft roadmap", &acme);
    roadmap.due_at = Some(at(date(2026, 12, 17), 17, 0));
    let mut shipped = mk(7, "Ship v1", &acme);
    shipped.status = TaskStatus::Done;
    shipped.completed_at = Some(at(DAY, 10, 30));
    let mut older = mk(8, "Old done", &acme);
    older.status = TaskStatus::Done;
    older.completed_at = Some(at(date(2026, 3, 4), 10, 0));

    let te = |task: &Task, s: Timestamp, e: Timestamp| TimeEntry {
        id: TimeEntryId::new(),
        task_id: task.id,
        start: s,
        end: Some(e),
        source: TimeEntrySource::Focus,
        note: None,
    };
    let entries = vec![
        te(&webhook, at(DAY, 8, 0), at(DAY, 8, 50)),
        te(&review, at(DAY, 10, 20), at(DAY, 10, 50)),
        te(
            &older,
            at(date(2026, 3, 4), 9, 0),
            at(date(2026, 3, 4), 12, 0),
        ),
    ];

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal.clone(), acme.clone()],
        tasks: vec![webhook, review, ssl, plan, flights, roadmap, shipped, older],
        calendar: CalendarData {
            events: vec![
                standup, one_on_one, design, deploy, freeze, offsite, workshop, bad_link,
            ],
            time_entries: entries,
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    (model, Ids { personal, acme })
}

fn fixture() -> Model {
    fixture_with(UiPreset::Rail, "dusk", IconSet::Unicode).0
}

fn render(model: &Model, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| view::render(f, model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < h {
            out.push('\n');
        }
    }
    out
}

fn press(model: &mut Model, k: KeyEvent) -> Vec<EffectCmd> {
    model.update(Message::Key(k), Instant::now())
}

fn type_str(model: &mut Model, s: &str) {
    for c in s.chars() {
        press(model, key(c));
    }
}

fn set_block_cmd(cmds: &[EffectCmd]) -> Option<(BlockRef, Interval, Option<Date>)> {
    cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::SetTimeBlock {
            target,
            block,
            scheduled_for,
            ..
        }) => Some((*target, *block, *scheduled_for)),
        _ => None,
    })
}

fn calendar_at(view: CalendarView, d: Date, minute: i64) -> Model {
    let mut m = fixture();
    m.screen = Screen::Calendar;
    m.calendar.view = view;
    m.calendar.cal_date = Some(d);
    m.calendar.cal_minute = Some(minute);
    m
}

fn event_id(m: &Model, title: &str) -> BlockRef {
    BlockRef::Event(
        m.calendar
            .data
            .events
            .iter()
            .find(|e| e.title == title)
            .unwrap()
            .id,
    )
}

// ---------------------------------------------------------------------------
// Buckets, overlaps, dimming, capacity numbers
// ---------------------------------------------------------------------------

#[test]
fn ac1_today_buckets_and_overlaps() {
    let mut m = fixture();
    m.screen = Screen::Today;
    let buckets = m.today_buckets(DAY);
    let titles = |b: TodayBucket| -> Vec<String> {
        buckets
            .iter()
            .find(|(k, _)| *k == b)
            .unwrap()
            .1
            .iter()
            .map(|t| t.title.clone())
            .collect()
    };
    assert_eq!(titles(TodayBucket::Overdue), vec!["Renew SSL cert"]);
    assert_eq!(titles(TodayBucket::DueToday), vec!["Fix webhook retry"]);
    assert_eq!(
        titles(TodayBucket::Scheduled),
        vec!["Review PR 482", "Write Q1 plan"]
    );
    assert_eq!(titles(TodayBucket::UnscheduledNext), vec!["Book flights"]);
    // Today list order drives selection.
    assert_eq!(m.ordered_visible_tasks().len(), 5);
    assert_eq!(m.selected_task().unwrap().title, "Renew SSL cert");

    let (blocks, all_day) = m.blocks_for_day(DAY);
    assert_eq!(all_day.len(), 1);
    assert_eq!(all_day[0].title, "Release freeze");
    let lane = |t: &str| blocks.iter().find(|b| b.title == t).unwrap().lane;
    assert_eq!(lane("1:1 check-in").columns, 2);
    assert_eq!(lane("Design sync").columns, 2);
    assert_ne!(lane("1:1 check-in").column, lane("Design sync").column);
    assert_eq!(lane("Standup").columns, 1);
    // Events and task blocks share one timeline.
    assert!(
        blocks
            .iter()
            .any(|b| b.title == "Fix webhook retry" && !b.is_event())
    );
    assert!(blocks.iter().all(|b| !b.dimmed));
}

#[test]
fn ac1_capacity_bar_numbers_match_seeded_data() {
    let (mut m, ids) = fixture_with(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Today;
    // @all: work hours = Acme 09:00-18:00 (540) + Personal 18:30-21:30 (180) = 720m;
    // busy = Standup 30 + (1:1 + Design sync merged 11:00-12:30) 90 = 120 -> 600 free.
    // planned = DUE TODAY (45) + SCHEDULED (30 + 120) = 195; meetings = Standup, 1:1,
    // Design sync, Deploy window (all-day + cancelled excluded; 15:00 "Phishy call") = 5.
    let cap = m.capacity_for_day(DAY);
    assert_eq!(cap.planned_min, 195);
    assert_eq!(cap.available_min, 600 - 15);
    assert_eq!(cap.meetings, 5);
    assert_eq!(cap.focus_min, 80);
    let out = render(&m, 120, 40);
    assert!(
        out.contains("Capacity: 3h15m planned / 9h45m available · 5 meetings · focus 1h20m logged"),
        "{out}"
    );

    // @acme: Design sync (personal) is dimmed and leaves the meeting count; free time still
    // subtracts every workspace's busy events (§6.6).
    m.active_context = Context::Workspace(ids.acme.id);
    let cap = m.capacity_for_day(DAY);
    assert_eq!(cap.available_min, 540 - 120 - 15);
    assert_eq!(cap.planned_min, 75);
    assert_eq!(cap.meetings, 4);
    let (blocks, _) = m.blocks_for_day(DAY);
    assert!(
        blocks
            .iter()
            .find(|b| b.title == "Design sync")
            .unwrap()
            .dimmed
    );
    assert!(!blocks.iter().find(|b| b.title == "Standup").unwrap().dimmed);
    // Personal tasks are hidden from the timeline under @acme.
    assert!(
        blocks
            .iter()
            .all(|b| b.workspace_id != ids.personal.id || b.is_event())
    );
}

#[test]
fn now_line_and_midnight_spanning_event() {
    let mut m = fixture();
    m.screen = Screen::Today;
    m.focus = FocusPane::Secondary;
    let out = render(&m, 120, 40);
    assert!(out.contains("── now"), "{out}");
    assert!(out.contains("Standup (Meet)"));
    // Deploy window 23:00-01:00 shows on both days, clipped at midnight.
    let (b15, _) = m.blocks_for_day(DAY);
    let d15 = b15.iter().find(|b| b.title == "Deploy window").unwrap();
    assert_eq!(m.block_minutes(d15, DAY), (23 * 60, 24 * 60));
    let next = date(2026, 12, 16);
    let (b16, _) = m.blocks_for_day(next);
    let d16 = b16.iter().find(|b| b.title == "Deploy window").unwrap();
    assert_eq!(m.block_minutes(d16, next), (0, 60));
}

#[test]
fn display_uses_configured_zone_not_utc() {
    let mut m = fixture();
    m.screen = Screen::Today;
    m.focus = FocusPane::Secondary;
    m.calendar.today_minute = Some(9 * 60);
    let out = render(&m, 120, 40);
    // Standup is 14:00Z but must render on the 09:00 local row.
    let row = out.lines().find(|l| l.contains("Standup")).unwrap();
    assert!(row.contains("09:00"), "{row}");
}

#[test]
fn dst_days_and_empty_day_render_without_panic() {
    for (d, hours) in [(date(2026, 3, 8), 23), (date(2026, 11, 1), 25)] {
        let mut m = fixture();
        m.screen = Screen::Today;
        m.calendar.today_date = Some(d);
        assert_eq!(
            muster_core::day_bounds(d, &tz()).unwrap().duration_min(),
            hours * 60
        );
        // Event across the DST transition.
        let ws = m.workspaces[0].clone();
        m.calendar
            .data
            .events
            .push(event(&ws, "Overnight", at(d, 0, 30), at(d, 4, 0)));
        let (blocks, _) = m.blocks_for_day(d);
        assert_eq!(blocks.len(), 1);
        m.calendar.today_minute = Some(60);
        for (w, h) in [(80, 24), (120, 40), (200, 60)] {
            let out = render(&m, w, h);
            assert!(out.contains("Overnight"), "{out}");
        }
        // Empty day: only the hint.
        m.calendar.data.events.clear();
        m.focus = FocusPane::Secondary;
        let out = render(&m, 120, 40);
        assert!(out.contains("No events"), "{out}");
        assert!(out.contains("Capacity:"));
    }
}

// ---------------------------------------------------------------------------
// View cycling, navigation, drill-down, gd
// ---------------------------------------------------------------------------

#[test]
fn ac2_view_cycles_and_period_navigation() {
    let mut m = fixture();
    press(&mut m, key('5'));
    assert_eq!(m.screen, Screen::Calendar);
    assert_eq!(m.calendar.view, CalendarView::ThreeDay);
    let mut seen = vec![m.calendar.view];
    for _ in 0..4 {
        press(&mut m, key('v'));
        seen.push(m.calendar.view);
    }
    assert_eq!(
        seen,
        vec![
            CalendarView::ThreeDay,
            CalendarView::Week,
            CalendarView::Month,
            CalendarView::Year,
            CalendarView::ThreeDay
        ]
    );

    // 3-day: ] / n +3 days, [ / N -3 days.
    press(&mut m, key(']'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 18));
    assert_eq!(m.calendar_grid_dates()[0], date(2026, 12, 18));
    press(&mut m, key('n'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 21));
    press(&mut m, key('N'));
    press(&mut m, key('['));
    assert_eq!(m.calendar_cursor_date(), DAY);
    // Week: 7 columns Monday..Sunday, +-7 days.
    press(&mut m, key('v'));
    let week = m.calendar_grid_dates();
    assert_eq!(week.len(), 7);
    assert_eq!(week[0], date(2026, 12, 14));
    press(&mut m, key(']'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 22));
    // Month: +-1 month.
    press(&mut m, key('v'));
    press(&mut m, key('n'));
    assert_eq!(m.calendar_cursor_date(), date(2027, 1, 22));
    // Year: +-1 year.
    press(&mut m, key('v'));
    press(&mut m, key('N'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 1, 22));
    // T back to today.
    press(&mut m, key('T'));
    assert_eq!(m.calendar_cursor_date(), DAY);
}

#[test]
fn ac2_month_enter_drills_into_day_and_year_enter_opens_month() {
    let mut m = calendar_at(CalendarView::Month, DAY, 9 * 60);
    press(&mut m, key('l'));
    press(&mut m, key('j'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 23));
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.today_view_date(), date(2026, 12, 23));
    // backspace returns to the calendar.
    press(&mut m, code(KeyCode::Backspace));
    assert_eq!(m.screen, Screen::Calendar);

    let mut y = calendar_at(CalendarView::Year, DAY, 9 * 60);
    press(&mut y, key('h'));
    assert_eq!(y.calendar_cursor_date(), date(2026, 12, 8));
    press(&mut y, code(KeyCode::Enter));
    assert_eq!(y.calendar.view, CalendarView::Month);
}

#[test]
fn ac2_gd_jumps_to_date_and_today_day_navigation() {
    let mut m = fixture();
    press(&mut m, key('2'));
    assert_eq!(m.screen, Screen::Today);
    press(&mut m, key(']'));
    assert_eq!(m.today_view_date(), date(2026, 12, 16));
    press(&mut m, key('['));
    press(&mut m, key('['));
    assert_eq!(m.today_view_date(), date(2026, 12, 14));
    press(&mut m, key('T'));
    assert_eq!(m.today_view_date(), DAY);

    press(&mut m, key('g'));
    press(&mut m, key('d'));
    assert!(matches!(m.overlay, Overlay::InlinePrompt(_)));
    type_str(&mut m, "2027-01-05");
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.today_view_date(), date(2027, 1, 5));

    // gd from Tasks opens the Calendar on that date.
    press(&mut m, key('4'));
    press(&mut m, key('g'));
    press(&mut m, key('d'));
    assert_eq!(m.screen, Screen::Calendar);
    type_str(&mut m, "+3d");
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 18));
}

// ---------------------------------------------------------------------------
// A / m / + / - / S
// ---------------------------------------------------------------------------

#[test]
fn ac3_a_creates_event_or_task_at_cursor_slot() {
    let mut m = calendar_at(CalendarView::Week, DAY, 14 * 60);
    press(&mut m, key('a'));
    assert!(matches!(m.overlay, Overlay::InlinePrompt(_)));
    type_str(&mut m, "Planning https://meet.example.test/p");
    let cmds = press(&mut m, code(KeyCode::Enter));
    let (kind, block) = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Db(DbRequest::CreateTimeBlock { kind, block, .. }) => {
                Some((kind.clone(), *block))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        kind,
        NewBlockKind::Event {
            title: "Planning".to_owned(),
            meet_url: Some("https://meet.example.test/p".to_owned())
        }
    );
    assert_eq!((block.start, block.end), (at(DAY, 14, 0), at(DAY, 14, 30)));

    press(&mut m, key('a'));
    type_str(&mut m, "t:Deep work");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::CreateTimeBlock { kind: NewBlockKind::Task { title }, .. })
            if title == "Deep work"
    )));

    // Empty title is refused.
    press(&mut m, key('a'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(cmds.is_empty());
}

#[test]
fn ac3_move_mode_steps_15_minutes_and_days() {
    let mut m = calendar_at(CalendarView::Week, DAY, 9 * 60);
    let standup = event_id(&m, "Standup");
    assert_eq!(m.selected_block().unwrap().block_ref, standup);
    press(&mut m, key('m'));
    assert!(m.calendar.moving.is_some());
    press(&mut m, key('j'));
    press(&mut m, key('j'));
    press(&mut m, key('k'));
    press(&mut m, key('l'));
    // Ghost moved +15m and +1 day, rendered while moving.
    let out = render(&m, 120, 40);
    assert!(out.contains("MOVE"), "{out}");
    let cmds = press(&mut m, code(KeyCode::Enter));
    let (target, block, sched) = set_block_cmd(&cmds).unwrap();
    assert_eq!(target, standup);
    let d16 = date(2026, 12, 16);
    assert_eq!((block.start, block.end), (at(d16, 9, 15), at(d16, 9, 45)));
    assert_eq!(sched, None);
    assert!(m.calendar.moving.is_none());

    // esc cancels without persisting and returns the cursor to the block's slot.
    m.calendar.cal_date = Some(DAY);
    m.calendar.cal_minute = Some(9 * 60);
    let before = m.timeline_cursor();
    press(&mut m, key('m'));
    press(&mut m, key('j'));
    press(&mut m, key('l'));
    assert!(m.calendar.moving.is_some());
    assert_ne!(m.timeline_cursor(), before);
    let cmds = press(&mut m, code(KeyCode::Esc));
    assert!(set_block_cmd(&cmds).is_none());
    assert!(m.calendar.moving.is_none());
    assert_eq!(m.timeline_cursor(), before);
}

#[test]
fn ac3_resize_grows_shrinks_and_prevents_end_before_start() {
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 9 * 60);
    let cmds = press(&mut m, key('+'));
    let (_, block, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(block.end, at(DAY, 9, 45));
    let cmds = press(&mut m, key('-'));
    let (_, block, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(block.end, at(DAY, 9, 15));
    // "Phishy call" is 15 minutes long: shrinking is refused (no persist, warning toast).
    m.calendar.cal_minute = Some(15 * 60);
    let cmds = press(&mut m, key('-'));
    assert!(set_block_cmd(&cmds).is_none());
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("at least 15 minutes"))
    );
}

#[test]
fn ac3_task_block_move_reschedules_day() {
    let mut m = fixture();
    press(&mut m, key('2'));
    press(&mut m, code(KeyCode::Tab)); // timeline pane
    assert_eq!(m.focus, FocusPane::Secondary);
    m.calendar.today_minute = Some(9 * 60 + 30);
    let sel = m.selected_block().unwrap();
    assert_eq!(sel.title, "Fix webhook retry");
    press(&mut m, key('m'));
    press(&mut m, key('l'));
    let cmds = press(&mut m, key('m'));
    let (target, block, sched) = set_block_cmd(&cmds).unwrap();
    assert!(matches!(target, BlockRef::Task(_)));
    assert_eq!(block.start, at(date(2026, 12, 16), 9, 30));
    assert_eq!(sched, Some(date(2026, 12, 16)));
}

#[test]
fn s_schedules_selected_task_at_next_free_slot() {
    let mut m = fixture();
    press(&mut m, key('2'));
    // Select "Book flights" (UNSCHEDULED NEXT, personal: Tue 18:30-21:30).
    let idx = m
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.title == "Book flights")
        .unwrap();
    m.selected_index = idx;
    let cmds = press(&mut m, key('S'));
    let (target, block, sched) = set_block_cmd(&cmds).unwrap();
    assert!(matches!(target, BlockRef::Task(_)));
    assert_eq!((block.start, block.end), (at(DAY, 18, 30), at(DAY, 19, 0)));
    assert_eq!(sched, Some(DAY));

    // Acme task: after now (12:05) and after the 11:30-12:30 meeting + 10m buffer, before the
    // 13:00 PR block -> no 2h gap until 13:30 -> 13:30-15:30 ... but 15:00 call -> 15:25.
    let ssl = m
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.title == "Renew SSL cert")
        .unwrap();
    m.selected_index = ssl;
    let cmds = press(&mut m, key('S'));
    let (_, block, _) = set_block_cmd(&cmds).unwrap();
    // 30m default estimate; first gap after 12:40 (buffered) fits 12:40-13:00? 20m < 30m ->
    // next gap 13:30-14:50 -> 13:30.
    assert_eq!(block.start, at(DAY, 13, 30));
}

// ---------------------------------------------------------------------------
// `o` opener injection, mouse
// ---------------------------------------------------------------------------

#[test]
fn ac4_o_emits_validated_meeting_url_and_never_launches_in_tests() {
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 9 * 60);
    let cmds = press(&mut m, key('o'));
    let url = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::OpenUrl(u) => Some(u.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(url, "https://meet.example.test/standup");
    // Injected recording opener receives it; no process is spawned.
    let opener = RecordingOpener::default();
    opener.open(&url).unwrap();
    assert_eq!(opener.opened.lock().unwrap().len(), 1);

    // Non-http(s) scheme is refused before any effect is emitted.
    m.calendar.cal_minute = Some(15 * 60);
    let cmds = press(&mut m, key('o'));
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::OpenUrl(_))));
    assert!(m.toasts.iter().any(|t| t.message.contains("Refused")));

    // No link on block.
    m.calendar.cal_minute = Some(11 * 60);
    let cmds = press(&mut m, key('o'));
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::OpenUrl(_))));
}

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Message {
    Message::Mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn ac4_mouse_click_drag_moves_block_and_scroll_moves_cursor() {
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 9 * 60);
    let _ = render(&m, 120, 40);
    let standup = event_id(&m, "Standup");
    let rect = m
        .calendar
        .hit
        .borrow()
        .blocks
        .iter()
        .find(|(_, b)| *b == standup)
        .unwrap()
        .0;
    let now = Instant::now();
    m.update(
        mouse(MouseEventKind::Down(MouseButton::Left), rect.x + 1, rect.y),
        now,
    );
    assert!(m.calendar.drag.is_some());
    // Drag two rows (= 60 min) down.
    m.update(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 1,
            rect.y + 2,
        ),
        now,
    );
    let cmds = m.update(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            rect.x + 1,
            rect.y + 2,
        ),
        now,
    );
    let (target, block, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(target, standup);
    assert_eq!(block.start, at(DAY, 10, 0));

    // Scroll moves the cursor by 30-min rows.
    let _ = render(&m, 120, 40);
    let before = m.timeline_cursor().1;
    m.update(mouse(MouseEventKind::ScrollDown, rect.x, rect.y), now);
    assert_eq!(m.timeline_cursor().1, before + 30);
}

/// Drive Down -> render -> Drag -> render -> Up like the real event loop, starting with the
/// cursor far from the grabbed block so the mouse-down would otherwise re-scroll the grid.
fn drag_block_two_rows_with_renders(m: &mut Model, title: &str) -> Vec<EffectCmd> {
    let _ = render(m, 120, 40);
    let target = event_id(m, title);
    let rect = m
        .calendar
        .hit
        .borrow()
        .blocks
        .iter()
        .find(|(_, b)| *b == target)
        .unwrap()
        .0;
    let now = Instant::now();
    m.update(
        mouse(MouseEventKind::Down(MouseButton::Left), rect.x + 1, rect.y),
        now,
    );
    assert!(m.calendar.drag.is_some());
    let _ = render(m, 120, 40);
    m.update(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 1,
            rect.y + 2,
        ),
        now,
    );
    let _ = render(m, 120, 40);
    // The grid did not re-scroll under the pointer: the ghost sits where it was dropped.
    let ghost = m
        .calendar
        .hit
        .borrow()
        .blocks
        .iter()
        .find(|(_, b)| *b == target)
        .unwrap()
        .0;
    assert_eq!(ghost.y, rect.y + 2);
    let cmds = m.update(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            rect.x + 1,
            rect.y + 2,
        ),
        now,
    );
    assert!(m.calendar.drag_columns.is_empty());
    let (got, _, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(got, target);
    cmds
}

#[test]
fn ac4_mouse_drag_is_measured_against_grid_at_mouse_down_not_rescrolled_grid() {
    // Calendar 3-day: cursor at 02:30 so the grid starts at 00:00; Standup (09:00) is far below.
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 2 * 60 + 30);
    let cmds = drag_block_two_rows_with_renders(&mut m, "Standup");
    let (_, block, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(block.start, at(DAY, 10, 0));
    assert_eq!(block.end, at(DAY, 10, 30));

    // Today timeline (same renderer).
    let mut m = fixture();
    m.screen = Screen::Today;
    m.calendar.today_minute = Some(2 * 60 + 30);
    let cmds = drag_block_two_rows_with_renders(&mut m, "Standup");
    let (_, block, _) = set_block_cmd(&cmds).unwrap();
    assert_eq!(block.start, at(DAY, 10, 0));
    assert_eq!(block.end, at(DAY, 10, 30));
}

#[test]
fn ac4_mouse_anywhere_never_panics_in_any_view() {
    let now = Instant::now();
    for view in [
        CalendarView::ThreeDay,
        CalendarView::Week,
        CalendarView::Month,
        CalendarView::Year,
    ] {
        for (w, h) in [(80u16, 24u16), (120, 40)] {
            let mut m = calendar_at(view, DAY, 9 * 60);
            for y in (0..h).step_by(3) {
                for x in (0..w).step_by(7) {
                    let _ = render(&m, w, h);
                    for kind in [
                        MouseEventKind::Down(MouseButton::Left),
                        MouseEventKind::Drag(MouseButton::Left),
                        MouseEventKind::Up(MouseButton::Left),
                        MouseEventKind::ScrollDown,
                        MouseEventKind::ScrollUp,
                    ] {
                        let _ = m.update(mouse(kind, x, y), now);
                    }
                    if m.screen != Screen::Calendar {
                        m.screen = Screen::Calendar;
                    }
                }
            }
        }
    }
    // Today list rows are clickable.
    let mut m = fixture();
    m.screen = Screen::Today;
    let _ = render(&m, 120, 40);
    let (r, idx) = m.calendar.hit.borrow().list_rows[2];
    m.update(
        mouse(MouseEventKind::Down(MouseButton::Left), r.x + 2, r.y),
        now,
    );
    assert_eq!(m.selected_index, idx);
    assert_eq!(m.focus, FocusPane::Primary);
}

// ---------------------------------------------------------------------------
// Persistence + undo through the real DB worker
// ---------------------------------------------------------------------------

fn drain(model: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req);
            if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                if let DbResponse::Error(e) = &resp {
                    panic!("db error: {e}");
                }
                let follow = model.update(Message::Db(resp), Instant::now());
                drain(model, db, follow);
            }
        }
    }
}

#[test]
fn ac3_create_move_resize_persist_and_undo_via_worker() {
    let db = DbWorker::spawn_in_memory().unwrap();
    let mut m = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::NoColor,
        Instant::now(),
    );
    m.calendar.tz = tz();
    m.last_rollover_date = Some(m.today_date());
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());

    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    m.calendar.cal_date = Some(DAY);
    m.calendar.cal_minute = Some(14 * 60);
    press(&mut m, key('a'));
    type_str(&mut m, "Retro");
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    assert_eq!(m.calendar.data.events.len(), 1);
    let ev = m.calendar.data.events[0].clone();
    assert_eq!(ev.start, at(DAY, 14, 0));

    // Move +15m.
    press(&mut m, key('m'));
    press(&mut m, key('j'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    assert_eq!(m.calendar.data.events[0].start, at(DAY, 14, 15));
    // Resize +15m (cursor follows the block).
    let cmds = press(&mut m, key('+'));
    drain(&mut m, &db, cmds);
    assert_eq!(m.calendar.data.events[0].end, at(DAY, 15, 0));

    // u undoes resize, then move, then create.
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert_eq!(m.calendar.data.events[0].end, at(DAY, 14, 45));
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert_eq!(m.calendar.data.events[0].start, at(DAY, 14, 0));
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert!(m.calendar.data.events.is_empty());
}

// ---------------------------------------------------------------------------
// ASCII fallback across all new screens / presets
// ---------------------------------------------------------------------------

#[test]
fn ascii_icons_render_only_ascii_in_today_and_calendar() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        let (mut m, _) = fixture_with(preset, "dusk", IconSet::Ascii);
        m.screen = Screen::Today;
        m.focus = FocusPane::Secondary;
        for (w, h) in [(80, 24), (120, 40), (200, 60)] {
            let out = render(&m, w, h);
            assert!(out.is_ascii(), "{preset:?} Today {w}x{h}\n{out}");
        }
        m.screen = Screen::Calendar;
        for view in [
            CalendarView::ThreeDay,
            CalendarView::Week,
            CalendarView::Month,
            CalendarView::Year,
        ] {
            m.calendar.view = view;
            for (w, h) in [(80, 24), (200, 60)] {
                let out = render(&m, w, h);
                assert!(out.is_ascii(), "{preset:?} {view:?} {w}x{h}\n{out}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

fn today_view(theme: &str) -> Model {
    let (mut m, _) = fixture_with(UiPreset::Rail, theme, IconSet::Unicode);
    m.screen = Screen::Today;
    m.focus = FocusPane::Secondary;
    m
}

fn cal_view(theme: &str, view: CalendarView) -> Model {
    let (mut m, _) = fixture_with(UiPreset::Rail, theme, IconSet::Unicode);
    m.screen = Screen::Calendar;
    m.calendar.view = view;
    m.calendar.cal_minute = Some(9 * 60);
    m
}

macro_rules! snaps {
    ($($name:ident => $build:expr, $w:literal, $h:literal;)+) => {
        $(
            #[test]
            fn $name() {
                let m = $build;
                insta::assert_snapshot!(muster_tui::snapshot::styled(render(&m, $w, $h)));
            }
        )+
    };
}

snaps! {
    t09_today_80x24_dusk => today_view("dusk"), 80, 24;
    t09_today_80x24_light => today_view("light"), 80, 24;
    t09_today_120x40_dusk => today_view("dusk"), 120, 40;
    t09_today_120x40_light => today_view("light"), 120, 40;
    t09_today_200x60_dusk => today_view("dusk"), 200, 60;
    t09_today_200x60_light => today_view("light"), 200, 60;

    t09_cal_3day_80x24_dusk => cal_view("dusk", CalendarView::ThreeDay), 80, 24;
    t09_cal_3day_80x24_light => cal_view("light", CalendarView::ThreeDay), 80, 24;
    t09_cal_3day_120x40_dusk => cal_view("dusk", CalendarView::ThreeDay), 120, 40;
    t09_cal_3day_120x40_light => cal_view("light", CalendarView::ThreeDay), 120, 40;
    t09_cal_3day_200x60_dusk => cal_view("dusk", CalendarView::ThreeDay), 200, 60;
    t09_cal_3day_200x60_light => cal_view("light", CalendarView::ThreeDay), 200, 60;

    t09_cal_week_80x24_dusk => cal_view("dusk", CalendarView::Week), 80, 24;
    t09_cal_week_80x24_light => cal_view("light", CalendarView::Week), 80, 24;
    t09_cal_week_120x40_dusk => cal_view("dusk", CalendarView::Week), 120, 40;
    t09_cal_week_120x40_light => cal_view("light", CalendarView::Week), 120, 40;
    t09_cal_week_200x60_dusk => cal_view("dusk", CalendarView::Week), 200, 60;
    t09_cal_week_200x60_light => cal_view("light", CalendarView::Week), 200, 60;

    t09_cal_month_80x24_dusk => cal_view("dusk", CalendarView::Month), 80, 24;
    t09_cal_month_80x24_light => cal_view("light", CalendarView::Month), 80, 24;
    t09_cal_month_120x40_dusk => cal_view("dusk", CalendarView::Month), 120, 40;
    t09_cal_month_120x40_light => cal_view("light", CalendarView::Month), 120, 40;
    t09_cal_month_200x60_dusk => cal_view("dusk", CalendarView::Month), 200, 60;
    t09_cal_month_200x60_light => cal_view("light", CalendarView::Month), 200, 60;

    t09_cal_year_80x24_dusk => cal_view("dusk", CalendarView::Year), 80, 24;
    t09_cal_year_80x24_light => cal_view("light", CalendarView::Year), 80, 24;
    t09_cal_year_120x40_dusk => cal_view("dusk", CalendarView::Year), 120, 40;
    t09_cal_year_120x40_light => cal_view("light", CalendarView::Year), 120, 40;
    t09_cal_year_200x60_dusk => cal_view("dusk", CalendarView::Year), 200, 60;
    t09_cal_year_200x60_light => cal_view("light", CalendarView::Year), 200, 60;

    t09_preset_bento_today_120x40 => {
        let (mut m, _) = fixture_with(UiPreset::Bento, "dusk", IconSet::Unicode);
        m.screen = Screen::Today;
        m.focus = FocusPane::Secondary;
        m
    }, 120, 40;
    t09_preset_bento_week_120x40 => {
        let (mut m, _) = fixture_with(UiPreset::Bento, "dusk", IconSet::Unicode);
        m.screen = Screen::Calendar;
        m.calendar.view = CalendarView::Week;
        m.calendar.cal_minute = Some(9 * 60);
        m
    }, 120, 40;
    t09_preset_cockpit_today_120x40 => {
        let (mut m, _) = fixture_with(UiPreset::Cockpit, "dusk", IconSet::Unicode);
        m.screen = Screen::Today;
        m.focus = FocusPane::Secondary;
        m
    }, 120, 40;
    t09_preset_cockpit_today_200x60 => {
        let (mut m, _) = fixture_with(UiPreset::Cockpit, "dusk", IconSet::Unicode);
        m.screen = Screen::Today;
        m.focus = FocusPane::Secondary;
        m
    }, 200, 60;
    t09_today_move_mode_120x40 => {
        let mut m = today_view("dusk");
        m.calendar.today_minute = Some(9 * 60);
        press(&mut m, key('m'));
        press(&mut m, key('j'));
        press(&mut m, key('j'));
        m
    }, 120, 40;
}

#[test]
fn three_day_window_stays_put_while_cursor_moves_across_its_columns() {
    // No explicit window (as after `T` / first open): it starts at the cursor date.
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 9 * 60);
    let window = |m: &Model| m.calendar_grid_dates();
    assert_eq!(window(&m)[0], DAY);
    press(&mut m, key('l'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 16));
    assert_eq!(window(&m)[0], DAY, "l moves the cursor, not the window");
    press(&mut m, key('l'));
    assert_eq!(window(&m)[0], DAY);
    // Leaving the window shifts it just enough to keep the cursor visible.
    press(&mut m, key('l'));
    assert_eq!(m.calendar_cursor_date(), date(2026, 12, 18));
    assert_eq!(window(&m)[0], date(2026, 12, 16));
}

/// A drag whose release was lost must not survive the next mouse-down. Down+Drag on
/// Standup with no Up, then Down+Drag+Up on an empty slot: no `SetTimeBlock`.
#[test]
fn p19_stale_drag_is_cleared_by_a_new_mouse_down() {
    let mut m = calendar_at(CalendarView::ThreeDay, DAY, 9 * 60);
    let _ = render(&m, 120, 40);
    let standup = event_id(&m, "Standup");
    let rect = m
        .calendar
        .hit
        .borrow()
        .blocks
        .iter()
        .find(|(_, b)| *b == standup)
        .unwrap()
        .0;
    let now = Instant::now();
    m.update(
        mouse(MouseEventKind::Down(MouseButton::Left), rect.x + 1, rect.y),
        now,
    );
    m.update(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 1,
            rect.y + 2,
        ),
        now,
    );
    assert!(m.calendar.drag.is_some(), "release lost: drag still held");
    let _ = render(&m, 120, 40);
    // Find an empty grid cell in the same column (no block under the pointer).
    let empty_y = (rect.y + 4..rect.y + 20)
        .find(|y| {
            !m.calendar.hit.borrow().blocks.iter().any(|(r, _)| {
                r.x <= rect.x + 1 && rect.x + 1 < r.x + r.width && r.y <= *y && *y < r.y + r.height
            })
        })
        .unwrap();
    let mut cmds = m.update(
        mouse(MouseEventKind::Down(MouseButton::Left), rect.x + 1, empty_y),
        now,
    );
    cmds.extend(m.update(
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 1,
            empty_y + 2,
        ),
        now,
    ));
    cmds.extend(m.update(
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            rect.x + 1,
            empty_y + 2,
        ),
        now,
    ));
    assert!(
        set_block_cmd(&cmds).is_none(),
        "Standup must not move: {cmds:?}"
    );
}

#[test]
fn b19_screen_today_resets_viewed_date_to_real_today() {
    let mut m = fixture();
    // Drill into a different date from Calendar Month view.
    press(&mut m, key('5'));
    press(&mut m, key('v')); // Week
    press(&mut m, key('v')); // Month
    assert_eq!(m.calendar.view, CalendarView::Month);
    press(&mut m, key('l')); // 2026-12-16
    press(&mut m, KeyEvent::from(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.today_view_date(), date(2026, 12, 16));

    // Pressing `2` while on Today must reset to the real today.
    press(&mut m, key('2'));
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.today_view_date(), DAY);
    assert_eq!(m.calendar.today_date, None);

    // Pressing `2` from another screen after viewing another date must also reset to real today.
    press(&mut m, key('5'));
    press(&mut m, KeyEvent::from(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.today_view_date(), date(2026, 12, 16));
    press(&mut m, key('1')); // Home
    assert_eq!(m.screen, Screen::Home);
    press(&mut m, key('2')); // Today
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.today_view_date(), DAY);
    assert_eq!(m.calendar.today_date, None);
}

#[test]
fn b19_non_today_date_uses_date_aware_labels() {
    let mut m = fixture();
    let other = date(2026, 12, 22);
    let ws = m.workspaces[0].id;
    let mut t = Task::new(
        DisplayId::new(99).unwrap(),
        "Prepare release notes",
        ws,
        at(DAY, 9, 0),
    )
    .unwrap();
    t.due_at = Some(at(other, 0, 0));
    t.due_has_time = false;
    m.tasks.push(t);

    m.screen = Screen::Today;
    m.calendar.today_date = Some(other);
    let out = render(&m, 120, 40);
    assert!(out.contains("Tue 22 Dec"), "missing date header:\n{out}");
    assert!(
        out.contains("DUE TUE 22 DEC"),
        "missing date-aware due bucket:\n{out}"
    );
    assert!(
        !out.contains("Today ·"),
        "stale 'Today' timeline header:\n{out}"
    );
    assert!(
        !out.contains("DUE TODAY"),
        "stale 'DUE TODAY' label:\n{out}"
    );
    assert!(!out.contains(" today"), "stale 'today' meta:\n{out}");

    // Empty list on another date must not say "No tasks today."
    m.tasks.clear();
    let empty_out = render(&m, 120, 40);
    assert!(
        !empty_out.contains("No tasks today."),
        "stale empty-state label:\n{empty_out}"
    );
    assert!(
        empty_out.contains("No tasks on Tue 22 Dec."),
        "missing date-aware empty-state label:\n{empty_out}"
    );
}

#[test]
fn b18_calendar_hints_no_duplicate_and_none_on_month_year() {
    let mut m = fixture();
    m.screen = Screen::Calendar;
    for view in [CalendarView::Week, CalendarView::ThreeDay] {
        m.calendar.view = view;
        let out = render(&m, 120, 40);
        assert!(
            out.matches("m move").count() <= 1,
            "{view:?}: m move duplicated:\n{out}"
        );
        assert!(
            out.matches("+/- resize").count() <= 1,
            "{view:?}: +/- resize duplicated:\n{out}"
        );
    }
    for view in [CalendarView::Month, CalendarView::Year] {
        m.calendar.view = view;
        let out = render(&m, 120, 40);
        assert!(
            !out.contains("m move"),
            "{view:?}: m move should not appear:\n{out}"
        );
        assert!(
            !out.contains("+/- resize"),
            "{view:?}: +/- resize should not appear:\n{out}"
        );
    }
}
