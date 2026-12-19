//! Ticket 28 P-67: the Calendar mode bar and selected-block footer offer `m move` and
//! `+/- resize` only for blocks the user can change. A read-only event (an ICS subscription,
//! a read-only calendar, or another person's invite) shows `read-only` instead. Snapshots at
//! `80x24`, `120x40`, `200x60` x Dark (`dusk`) / Light on the default `rail` preset.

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
        calendar_id: "google:work:x".to_owned(),
        provider_id: id.to_string(),
        etag: Some("\"1\"".into()),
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

/// Calendar week view with the cursor on `minute` of [`DAY`]: `Town hall (ICS)` (read-only)
/// at 10:00 and `Standup` (own event) at 09:00.
fn fixture(theme: &str, minute: i64) -> Model {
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
    let standup = event(&ws, "Standup", at(9, 0), at(9, 30));
    let town_hall = event(&ws, "Town hall (ICS)", at(10, 0), at(11, 0));
    let read_only_events = [town_hall.id].into();
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        calendar: CalendarData {
            events: vec![standup, town_hall],
            read_only_events,
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.toasts.clear();
    model.screen = Screen::Calendar;
    model.calendar.view = CalendarView::Week;
    model.calendar.cal_date = Some(DAY);
    model.calendar.cal_minute = Some(minute);
    model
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

#[test]
fn p67_read_only_event_hides_move_and_resize_hints() {
    let m = fixture("dusk", 10 * 60);
    let (b, _) = m.selected_block_summary().expect("town hall selected");
    assert_eq!(b.title, "Town hall (ICS)");
    assert!(b.read_only);
    let out = render_buf(&m, 200, 60);
    assert!(!out.contains("m move"), "{out}");
    assert!(!out.contains("+/- resize"), "{out}");
    assert!(out.contains("read-only"), "{out}");

    let m = fixture("dusk", 9 * 60);
    let (b, _) = m.selected_block_summary().expect("standup selected");
    assert_eq!(b.title, "Standup");
    assert!(!b.read_only);
    let out = render_buf(&m, 200, 60);
    assert!(out.contains("m move"), "{out}");
    assert!(out.contains("+/- resize"), "{out}");
}

/// t28e R1-4: `m`, `+` and `-` on a read-only event are refused at once with the Read-only
/// toast: no Move mode, no edit sent. On the user's own event `m` still enters Move mode.
#[test]
fn r1_4_move_and_resize_keys_are_refused_on_a_read_only_event() {
    let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    for k in ['m', '+', '-'] {
        let mut m = fixture("dusk", 10 * 60);
        let effects = m.update(Message::Key(key(k)), Instant::now());
        assert!(effects.is_empty(), "{k}: {effects:?}");
        assert!(m.calendar.moving.is_none(), "{k}: no Move mode");
        let toasts: Vec<&str> = m.toasts.iter().map(|t| t.message.as_str()).collect();
        assert_eq!(
            toasts,
            ["Read-only: this event cannot be moved or resized"],
            "{k}"
        );
        let out = render_buf(&m, 80, 24);
        assert!(!out.contains("Move: hjkl"), "{k}: {out}");
    }
    let mut m = fixture("dusk", 9 * 60);
    m.update(Message::Key(key('m')), Instant::now());
    assert!(m.calendar.moving.is_some(), "own event: Move mode");
}

macro_rules! read_only_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let m = fixture($theme, 10 * 60);
            let out = render_buf(&m, $w, $h);
            assert!(!out.contains("m move"), "{out}");
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

read_only_snap!(calendar_read_only_event_80x24_dusk, "dusk", 80, 24);
read_only_snap!(calendar_read_only_event_80x24_light, "light", 80, 24);
read_only_snap!(calendar_read_only_event_120x40_dusk, "dusk", 120, 40);
read_only_snap!(calendar_read_only_event_120x40_light, "light", 120, 40);
read_only_snap!(calendar_read_only_event_200x60_dusk, "dusk", 200, 60);
read_only_snap!(calendar_read_only_event_200x60_light, "light", 200, 60);

macro_rules! refused_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme, 10 * 60);
            m.update(
                Message::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)),
                Instant::now(),
            );
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("Read-only"), "{out}");
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

refused_snap!(calendar_read_only_move_refused_80x24_dusk, "dusk", 80, 24);
refused_snap!(calendar_read_only_move_refused_80x24_light, "light", 80, 24);
refused_snap!(calendar_read_only_move_refused_120x40_dusk, "dusk", 120, 40);
refused_snap!(
    calendar_read_only_move_refused_120x40_light,
    "light",
    120,
    40
);
refused_snap!(calendar_read_only_move_refused_200x60_dusk, "dusk", 200, 60);
refused_snap!(
    calendar_read_only_move_refused_200x60_light,
    "light",
    200,
    60
);
