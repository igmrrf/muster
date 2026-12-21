//! Calendar overlap cycling and footer hints:
//!
//! - In the Calendar 3-day and Week views, `c` cycles the overlapping blocks under the
//!   cursor slot (`h` / `l` move by day there), and the footer shows `c next n/m` while more
//!   than one block shares the slot.
//! - The Calendar keys sit in the one bottom hint line, which keeps whole hints only (a hint
//!   that does not fit is left out, never cut mid-word); the period line has no hints.
//!
//! Snapshots at `80x24`, `120x40`, `200x60` x Dark (`dusk`) / Light on the default `rail`
//! preset.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::recurrence::local_timestamp as local_ts;
use muster_core::{
    Event, EventId, EventStatus, EventTransparency, MusterConfig, Workspace, WorkspaceKind,
};
use muster_tui::calendar_state::{CalendarData, CalendarView};
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const DAY: Date = date(2026, 12, 15);

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(h: i8, m: i8) -> Timestamp {
    local_ts(DAY, Time::constant(h, m, 0, 0), &tz()).unwrap()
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

/// Calendar `view` with the cursor at 11:30 on [`DAY`], where `Budget review` (11:00-12:00)
/// and `Design sync` (11:30-12:30) overlap; `Standup` (09:00-09:30) stands alone.
fn fixture(theme: &str, view: CalendarView) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(at(8, 5));
    model.calendar.tz = tz();
    model.clock_label = "Tue 15 Dec 08:05".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());
    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, at(8, 0)).unwrap();
    let events = vec![
        event(&ws, "Standup", at(9, 0), at(9, 30)),
        event(&ws, "Budget review", at(11, 0), at(12, 0)),
        event(&ws, "Design sync", at(11, 30), at(12, 30)),
    ];
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        calendar: CalendarData {
            events,
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.toasts.clear();
    model.screen = Screen::Calendar;
    model.calendar.view = view;
    model.calendar.cal_date = Some(DAY);
    model.calendar.cal_minute = Some(11 * 60 + 30);
    model
}

fn key(c: char) -> Message {
    Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

fn selected_title(m: &Model) -> String {
    m.selected_block_summary()
        .map(|(b, _)| b.title)
        .unwrap_or_default()
}

fn render_buf(model: &Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < height {
            out.push('\n');
        }
    }
    out
}

/// The one bottom hint line (Calendar keys merged with the global keys).
fn hint_line(out: &str) -> String {
    out.lines()
        .rev()
        .find(|l| l.contains("help"))
        .expect("hint line")
        .to_owned()
}

#[test]
fn p126_c_cycles_overlapping_blocks_in_3_day_and_week_views() {
    for view in [CalendarView::ThreeDay, CalendarView::Week] {
        let mut m = fixture("dusk", view);
        assert_eq!(selected_title(&m), "Budget review", "{view:?}");
        m.update(key('c'), Instant::now());
        assert_eq!(selected_title(&m), "Design sync", "{view:?}");
        m.update(key('c'), Instant::now());
        assert_eq!(selected_title(&m), "Budget review", "{view:?}: wraps");
        // The cursor did not move: `c` only changes which overlapping block is selected.
        assert_eq!(m.calendar.cal_date, Some(DAY), "{view:?}");
        assert_eq!(m.calendar.cal_minute, Some(11 * 60 + 30), "{view:?}");
        // The selected (second) block is the one `m` moves.
        m.update(key('c'), Instant::now());
        m.update(key('m'), Instant::now());
        assert!(m.calendar.moving.is_some(), "{view:?}");
        assert_eq!(selected_title(&m), "Design sync", "{view:?}");
    }
}

#[test]
fn p126_footer_shows_the_overlap_position_only_when_blocks_overlap() {
    let mut m = fixture("dusk", CalendarView::Week);
    let out = render_buf(&m, 200, 60);
    assert!(out.contains("c next 1/2"), "{out}");
    m.update(key('c'), Instant::now());
    let out = render_buf(&m, 200, 60);
    assert!(out.contains("c next 2/2"), "{out}");
    // A slot with one block: no cycle hint, and `c` keeps the selection.
    let mut m = fixture("dusk", CalendarView::Week);
    m.calendar.cal_minute = Some(9 * 60);
    m.update(key('c'), Instant::now());
    assert_eq!(selected_title(&m), "Standup");
    assert!(!render_buf(&m, 200, 60).contains("c next"));
}

#[test]
fn p127_hint_line_never_cuts_a_hint_at_80_columns() {
    for view in [CalendarView::ThreeDay, CalendarView::Week] {
        let m = fixture("dusk", view);
        for (w, h) in [(80, 24), (120, 40)] {
            let out = render_buf(&m, w, h);
            let line = hint_line(&out);
            let trimmed = line.trim_end();
            assert!(
                trimmed.ends_with("? help") || trimmed.ends_with("q quit"),
                "{view:?} {w}x{h}: hints end on a whole word: {line:?}"
            );
            // The selected block's keys come first: they are kept over the period keys.
            assert!(trimmed.contains("m move"), "{view:?} {w}x{h}: {line:?}");
            // No hint text in the period line (the row under the panel title).
            assert!(
                !out.lines()
                    .any(|l| l.contains("period") && !l.contains("help")),
                "{view:?} {w}x{h}: period line has hints:\n{out}"
            );
        }
    }
}

macro_rules! overlap_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme, CalendarView::Week);
            m.update(key('c'), Instant::now());
            let out = render_buf(&m, $w, $h);
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

overlap_snap!(calendar_overlap_cycled_80x24_dusk, "dusk", 80, 24);
overlap_snap!(calendar_overlap_cycled_80x24_light, "light", 80, 24);
overlap_snap!(calendar_overlap_cycled_120x40_dusk, "dusk", 120, 40);
overlap_snap!(calendar_overlap_cycled_120x40_light, "light", 120, 40);
overlap_snap!(calendar_overlap_cycled_200x60_dusk, "dusk", 200, 60);
overlap_snap!(calendar_overlap_cycled_200x60_light, "light", 200, 60);
