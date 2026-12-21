//! Regression tests for B27 (Calendar rendering).

use std::collections::HashSet;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::timeblock::local_ts;
use muster_core::{
    DisplayId, Event, EventId, EventStatus, EventTransparency, Interval, MusterConfig, PlanSpan,
    Proposal, ProposedBlock, Task, TaskId, TaskStatus, Workspace, WorkspaceKind,
};
use muster_tui::calendar_state::{CalendarData, CalendarView};
use muster_tui::{
    ColorCapability, FocusPane, Message, Model, ProposalSpanMode, ProposalState, Screen,
    StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const MON: Date = date(2026, 12, 14);

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn press(model: &mut Model, k: KeyEvent) {
    model.update(Message::Key(k), Instant::now());
}

fn event(ws: &Workspace, title: &str, s: Timestamp, e: Timestamp) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws.id,
        calendar_id: "local".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start: s,
        end: e,
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: s,
        visible: true,
    }
}

fn base_model() -> (Model, Workspace) {
    let now = at(MON, 8, 30);
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = "dusk".to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(now);
    model.calendar.tz = tz();
    model.clock_label = "Mon 14 Dec 08:30".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());

    let mut ws = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
    ws.color = Some("#38bdf8".to_owned());
    (model, ws)
}

fn render(model: &Model, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| view::render(f, model)).unwrap();
    let buf = term.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(h));
    for y in 0..h {
        let mut line = String::with_capacity(usize::from(w));
        for x in 0..w {
            line.push_str(buf[(x, y)].symbol());
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[test]
fn b27_month_grid_single_left_border_and_aligned_header() {
    let (mut m, ws) = base_model();
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        ..Default::default()
    });
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Month;
    m.focus = FocusPane::Secondary;

    let out = render(&m, 120, 40);
    assert!(
        !out.contains("││"),
        "Month grid should not have doubled left border:\n{out}"
    );
    let lines: Vec<&str> = out.lines().collect();
    let header = lines
        .iter()
        .find(|l| l.contains("Mon") && l.contains("Tue"))
        .expect("weekday header");
    let first_week = lines
        .iter()
        .find(|l| l.contains("30") && l.contains("│ 1"))
        .expect("first week row");
    let mon_col = header.find("Mon").unwrap();
    let day30_col = first_week.find("30").unwrap();
    assert_eq!(
        mon_col, day30_col,
        "Mon header col ({mon_col}) should align with first day col ({day30_col}):\n{header}\n{first_week}"
    );
}

#[test]
fn b27_proposal_from_calendar_shows_time_grid_not_agenda_list() {
    let (mut m, ws) = base_model();
    let now = at(MON, 8, 30);
    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Fix webhook retry", ws.id, now).unwrap();
    t1.status = TaskStatus::Next;
    t1.due_at = Some(at(MON, 14, 0));
    t1.estimate_min = Some(45);
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws.clone()],
        tasks: vec![t1],
        ..Default::default()
    });
    m.calendar.data = CalendarData {
        events: vec![event(&ws, "Standup", at(MON, 9, 0), at(MON, 9, 30))],
        ..Default::default()
    };
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    m.focus = FocusPane::Secondary;

    press(&mut m, key('P'));
    assert!(m.proposal_active());
    let out = render(&m, 120, 40);
    assert!(
        out.contains("09:00") && out.contains("Mon 14") && out.contains("▒▒"),
        "Proposal Week from Calendar should render a time grid with ghost blocks:\n{out}"
    );
    assert!(
        !out.contains("0 blocks 0m 0 events"),
        "Proposal Week should not render the old text agenda list:\n{out}"
    );
}

#[test]
fn b27_overlapping_proposal_blocks_on_today_lay_out_side_by_side() {
    let (mut m, ws) = base_model();
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws.clone()],
        ..Default::default()
    });
    m.screen = Screen::Today;
    m.focus = FocusPane::Secondary;

    let b1 = ProposedBlock {
        task_id: TaskId::new(),
        display_id: DisplayId::new(1).unwrap(),
        title: "Alpha task".to_owned(),
        workspace_id: ws.id,
        date: MON,
        interval: Interval::new(at(MON, 9, 0), at(MON, 10, 30)).unwrap(),
        energy: None,
        off_peak: false,
        past_due: false,
        estimate_assumed: false,
        effective_urgency: 10.0,
    };
    let b2 = ProposedBlock {
        task_id: TaskId::new(),
        display_id: DisplayId::new(2).unwrap(),
        title: "Beta task".to_owned(),
        workspace_id: ws.id,
        date: MON,
        interval: Interval::new(at(MON, 9, 30), at(MON, 10, 30)).unwrap(),
        energy: None,
        off_peak: false,
        past_due: false,
        estimate_assumed: false,
        effective_urgency: 10.0,
    };
    m.planner.proposal = Some(ProposalState {
        anchor: MON,
        mode: ProposalSpanMode::Day,
        span: PlanSpan::day(MON),
        proposal: Proposal {
            span: PlanSpan::day(MON),
            blocks: vec![b1, b2],
            unplaced: Vec::new(),
            load: Vec::new(),
        },
        rejected: HashSet::new(),
        selected: 0,
        ai_rerolled: false,
    });

    let out = render(&m, 120, 40);
    let row_0930 = out
        .lines()
        .find(|l| l.contains("09:30"))
        .expect("09:30 row");
    let ghost_count = row_0930.matches("▒▒").count();
    assert!(
        ghost_count >= 2 && row_0930.contains("Beta task"),
        "09:30 row should show both Alpha (▒▒) and Beta (▒▒ ... Beta task) side-by-side, got:\n{row_0930}\n\nFull:\n{out}"
    );
}

#[test]
fn b27_google_meet_badge_requires_exact_meet_google_com_host() {
    let (mut m, ws) = base_model();
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws.clone()],
        ..Default::default()
    });
    let mut e_google = event(&ws, "Google Meet", at(MON, 9, 0), at(MON, 9, 30));
    e_google.meet_url = Some("https://meet.google.com/abc-defg-hij".to_owned());

    let mut e_upper = event(&ws, "Upper Meet", at(MON, 10, 0), at(MON, 10, 30));
    e_upper.meet_url = Some("https://MEET.GOOGLE.COM/xyz-uvwx".to_owned());

    let mut e_example = event(&ws, "Example Meet", at(MON, 11, 0), at(MON, 11, 30));
    e_example.meet_url = Some("https://meet.example.test/standup".to_owned());

    let mut e_spoof = event(&ws, "Spoof Meet", at(MON, 12, 0), at(MON, 12, 30));
    e_spoof.meet_url = Some("https://meet.google.com.evil.test/x".to_owned());

    let mut e_js = event(&ws, "Phishy", at(MON, 13, 0), at(MON, 13, 30));
    e_js.meet_url = Some("javascript:alert(1)".to_owned());

    m.calendar.data = CalendarData {
        events: vec![e_google, e_upper, e_example, e_spoof, e_js],
        ..Default::default()
    };
    m.screen = Screen::Today;
    m.focus = FocusPane::Secondary;

    let out = render(&m, 120, 40);
    assert!(out.contains("Google Meet (Meet)"), "{out}");
    assert!(out.contains("Upper Meet (Meet)"), "{out}");
    assert!(!out.contains("Example Meet (Meet)"), "{out}");
    assert!(!out.contains("Spoof Meet (Meet)"), "{out}");
    assert!(!out.contains("Phishy (Meet)"), "{out}");
}
