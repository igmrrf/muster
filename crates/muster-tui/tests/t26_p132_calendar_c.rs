//! Ticket 26 P-132: in the Calendar Month and Year views `c` (cycle overlapping blocks, which
//! only applies to the 3-day / Week time grids) shows a hint instead of the generic
//! "Action `CycleOverlap` registered for upcoming screen" toast, and changes nothing.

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
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot};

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

fn fixture(view: CalendarView) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(at(8, 5));
    model.calendar.tz = tz();
    model.last_rollover_date = Some(model.today_date());
    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, at(8, 0)).unwrap();
    let events = vec![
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

fn toasts(m: &Model) -> Vec<String> {
    m.toasts.iter().map(|t| t.message.clone()).collect()
}

#[test]
fn p132_c_in_month_and_year_shows_a_hint_not_the_upcoming_screen_toast() {
    for view in [CalendarView::Month, CalendarView::Year] {
        let mut m = fixture(view);
        let pick = m.calendar.pick;
        m.update(
            Message::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
            Instant::now(),
        );
        let all = toasts(&m);
        assert!(
            all.iter()
                .all(|t| !t.contains("registered for upcoming screen")),
            "{view:?}: {all:?}"
        );
        assert_eq!(
            all,
            vec!["c cycles overlapping blocks in the 3-day and Week views".to_owned()],
            "{view:?}"
        );
        // Nothing else changed.
        assert_eq!(m.calendar.view, view);
        assert_eq!(m.calendar.pick, pick);
        assert_eq!(m.calendar.cal_date, Some(DAY));
        assert!(m.calendar.moving.is_none());
    }
}

#[test]
fn p132_c_in_3_day_and_week_still_cycles_without_a_toast() {
    for view in [CalendarView::ThreeDay, CalendarView::Week] {
        let mut m = fixture(view);
        m.update(
            Message::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
            Instant::now(),
        );
        assert_eq!(m.calendar.pick, 1, "{view:?}");
        assert!(toasts(&m).is_empty(), "{view:?}: {:?}", toasts(&m));
    }
}
