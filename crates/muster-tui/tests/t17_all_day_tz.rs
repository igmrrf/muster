//! Ticket 17 fix R1-1: provider all-day events (Google `start.date`, ICS `VALUE=DATE`) are stored
//! at UTC midnight. Every display path (Calendar, Today, Home agenda, proposal) treats them as
//! date-only with the planner's rule, so a Dec 19 holiday shows on Sat 19 only, whatever the
//! zone. Zones are injected through `model.calendar.tz` (New York, Tokyo, UTC). Snapshots: the
//! Calendar 3-day view in New York at `80x24`, `120x40`, `200x60` x `dusk` / `light`, plus
//! Tokyo and UTC at `120x40` `dusk`.

use std::time::Instant;

use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::recurrence::local_timestamp;
use muster_core::{
    Event, EventId, EventStatus, EventTransparency, MusterConfig, Workspace, WorkspaceKind,
};
use muster_tui::calendar_state::{CalendarData, CalendarView};
use muster_tui::home::data::agenda;
use muster_tui::{ColorCapability, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const FRI: Date = date(2026, 12, 18);
const HOLIDAY: Date = date(2026, 12, 19);
const SUN: Date = date(2026, 12, 20);
const ZONES: [&str; 3] = ["America/New_York", "Asia/Tokyo", "UTC"];

fn utc_midnight(d: Date) -> Timestamp {
    local_timestamp(d, Time::midnight(), &TimeZone::UTC).unwrap()
}

fn event(ws: &Workspace, title: &str, start: Timestamp, end: Timestamp, all_day: bool) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws.id,
        calendar_id: "ics:holidays".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start,
        end,
        all_day,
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

fn fixture(zone: &str, theme: &str) -> Model {
    let tz = TimeZone::get(zone).unwrap();
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    let now = local_timestamp(FRI, Time::constant(12, 5, 0, 0), &tz).unwrap();
    model.reference_now = Some(now);
    model.calendar.tz = tz.clone();
    model.clock_label = "Fri 18 Dec 12:05".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());
    let ws = Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
    // Provider shape: [UTC midnight, next UTC midnight).
    let holiday = event(
        &ws,
        "Founders Day",
        utc_midnight(HOLIDAY),
        utc_midnight(SUN),
        true,
    );
    // Local shape (ticket 09): [local midnight, next local midnight) on Sun 20.
    let local = event(
        &ws,
        "Local offsite",
        local_timestamp(SUN, Time::midnight(), &tz).unwrap(),
        local_timestamp(date(2026, 12, 21), Time::midnight(), &tz).unwrap(),
        true,
    );
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        calendar: CalendarData {
            events: vec![holiday, local],
            time_entries: Vec::new(),
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.toasts.clear();
    model
}

fn all_day_titles(m: &Model, d: Date) -> Vec<String> {
    m.blocks_for_day(d).1.into_iter().map(|a| a.title).collect()
}

#[test]
fn calendar_lists_utc_midnight_all_day_event_on_its_own_day_in_every_zone() {
    for zone in ZONES {
        let m = fixture(zone, "dusk");
        assert!(all_day_titles(&m, FRI).is_empty(), "{zone}: Fri 18");
        assert_eq!(
            all_day_titles(&m, HOLIDAY),
            ["Founders Day"],
            "{zone}: Sat 19"
        );
        assert_eq!(all_day_titles(&m, SUN), ["Local offsite"], "{zone}: Sun 20");
        assert!(
            all_day_titles(&m, date(2026, 12, 21)).is_empty(),
            "{zone}: Mon 21"
        );
    }
}

#[test]
fn busy_intervals_follow_the_same_civil_day() {
    for zone in ZONES {
        let m = fixture(zone, "dusk");
        assert!(m.busy_event_intervals(FRI, 0).is_empty(), "{zone}: Fri 18");
        assert_eq!(m.busy_event_intervals(HOLIDAY, 0).len(), 1, "{zone}");
        assert_eq!(m.busy_event_intervals(SUN, 0).len(), 1, "{zone}");
    }
}

#[test]
fn home_agenda_lists_the_holiday_once_on_its_day() {
    for zone in ZONES {
        let m = fixture(zone, "dusk");
        let a = agenda(&m, 3);
        let days: Vec<Date> = a
            .items
            .iter()
            .filter(|i| i.title == "Founders Day")
            .map(|i| i.date)
            .collect();
        assert_eq!(days, [HOLIDAY], "{zone}");
    }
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
fn today_screen_shows_the_holiday_only_on_its_day() {
    for zone in ZONES {
        for (d, expect) in [(FRI, false), (HOLIDAY, true), (SUN, false)] {
            let mut m = fixture(zone, "dusk");
            m.screen = Screen::Today;
            m.calendar.today_date = Some(d);
            let out = render_buf(&m, 120, 40);
            assert_eq!(out.contains("Founders Day"), expect, "{zone} {d}:\n{out}");
        }
    }
}

fn three_day(zone: &str, theme: &str) -> Model {
    let mut m = fixture(zone, theme);
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::ThreeDay;
    m.calendar.cal_date = Some(FRI);
    m.calendar.cal_minute = Some(9 * 60);
    m
}

/// The 3-day view (Fri 18, Sat 19, Sun 20) draws "Founders Day" exactly once.
fn assert_once(out: &str, zone: &str) {
    assert_eq!(
        out.matches("Founders").count(),
        1,
        "{zone}: holiday must show once:\n{out}"
    );
}

macro_rules! tz_snap {
    ($name:ident, $zone:literal, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let m = three_day($zone, $theme);
            let out = render_buf(&m, $w, $h);
            assert_once(&out, $zone);
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

tz_snap!(all_day_ny_80x24_dusk, "America/New_York", "dusk", 80, 24);
tz_snap!(all_day_ny_80x24_light, "America/New_York", "light", 80, 24);
tz_snap!(all_day_ny_120x40_dusk, "America/New_York", "dusk", 120, 40);
tz_snap!(
    all_day_ny_120x40_light,
    "America/New_York",
    "light",
    120,
    40
);
tz_snap!(all_day_ny_200x60_dusk, "America/New_York", "dusk", 200, 60);
tz_snap!(
    all_day_ny_200x60_light,
    "America/New_York",
    "light",
    200,
    60
);
tz_snap!(all_day_tokyo_120x40_dusk, "Asia/Tokyo", "dusk", 120, 40);
tz_snap!(all_day_utc_120x40_dusk, "UTC", "dusk", 120, 40);

#[test]
fn read_only_refusal_toast_shows_the_plain_reason() {
    // R1-9: the store refuses an edit of a read-only event; the toast drops the error chain.
    let mut m = fixture("UTC", "dusk");
    let _ = m.update(
        muster_tui::Message::Db(muster_tui::DbResponse::Error(
            "domain error: invalid time block: events from ICS subscriptions are read-only".into(),
        )),
        Instant::now(),
    );
    let last = &m.toasts.last().unwrap().message;
    assert_eq!(
        last,
        "Read-only: events from ICS subscriptions are read-only"
    );
    let _ = m.update(
        muster_tui::Message::Db(muster_tui::DbResponse::Error("disk I/O error".into())),
        Instant::now(),
    );
    assert_eq!(m.toasts.last().unwrap().message, "DB error: disk I/O error");
}
