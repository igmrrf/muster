//! Ticket 17 `insta` snapshots: Settings → Sync with Google / ICS calendar rows (enabled, opt-in,
//! hidden, read-only) and a Google time-block conflict, plus the Today timeline honouring
//! `visible = false` (hidden calendars still block the planner but are not drawn), at `80x24`,
//! `120x40`, `200x60` x Dark (`dusk`) / Light on the default `rail` preset.

use std::time::Instant;

use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::config::{IconSet, UiPreset};
use muster_core::recurrence::local_timestamp as local_ts;
use muster_core::{
    DisplayId, Event, EventId, EventStatus, EventTransparency, MusterConfig, Task, TaskStatus,
    Workspace, WorkspaceKind,
};
use muster_store::{
    AuthState, CalendarRow, OutboxOp, OutboxStatus, SyncAccount, SyncConflict, SyncHealth,
};
use muster_tui::calendar_state::CalendarData;
use muster_tui::home::settings::SettingsTab;
use muster_tui::{ColorCapability, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const DAY: Date = date(2026, 12, 15);

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(h: i8, m: i8) -> Timestamp {
    local_ts(DAY, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

fn ago(secs: i64) -> Timestamp {
    at(12, 5)
        .checked_sub(SignedDuration::from_secs(secs))
        .unwrap()
}

fn account(provider: &str, id: &str) -> SyncAccount {
    SyncAccount {
        provider: provider.into(),
        account_id: id.into(),
        label: None,
        enabled: true,
        push_status: false,
        push_worklogs: false,
        auth_state: AuthState::Ok,
        last_pull_at: Some(ago(60)),
        last_full_at: Some(ago(3600)),
        last_push_at: Some(ago(30)),
        last_success_at: Some(ago(60)),
        rate_limited_until: None,
        last_error: None,
        updated_at: ago(30),
    }
}

fn cal(ws: &Workspace, provider: &str, account: &str, name: &str, flags: [bool; 4]) -> CalendarRow {
    let [enabled, visible, blocks, read_only] = flags;
    CalendarRow {
        id: format!("{provider}:{account}:{name}"),
        workspace_id: ws.id,
        provider: provider.into(),
        account_id: Some(account.into()),
        external_id: name.to_lowercase(),
        name: name.into(),
        color: None,
        is_primary: name == "me@example.com",
        read_only,
        enabled,
        visible,
        blocks_planner: blocks,
        access_role: Some(if read_only { "reader" } else { "owner" }.into()),
        sync_token: None,
    }
}

fn event(ws: &Workspace, title: &str, start: Timestamp, end: Timestamp, visible: bool) -> Event {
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
        visible,
    }
}

fn fixture(theme: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(at(12, 5));
    model.calendar.tz = tz();
    model.clock_label = "Tue 15 Dec 12:05".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());
    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, at(8, 0)).unwrap();
    let mut block = Task::new(DisplayId::new(1).unwrap(), "Write report", ws.id, at(8, 0)).unwrap();
    block.status = TaskStatus::Todo;
    block.start_at = Some(at(13, 0));
    block.end_at = Some(at(14, 0));
    block.scheduled_for = Some(DAY);

    let mut health = SyncHealth {
        accounts: vec![account("google", "work"), account("ics", "holidays")],
        pending: 0,
        failed: 1,
        ..SyncHealth::default()
    };
    health.calendars = vec![
        cal(
            &ws,
            "google",
            "work",
            "me@example.com",
            [true, true, true, false],
        ),
        cal(&ws, "google", "work", "Muster", [true, true, true, false]),
        cal(&ws, "google", "work", "Team", [true, false, true, true]),
        cal(
            &ws,
            "google",
            "work",
            "Birthdays",
            [false, true, true, true],
        ),
        cal(
            &ws,
            "ics",
            "holidays",
            "Public holidays",
            [true, true, false, true],
        ),
    ];
    health.ops = vec![OutboxOp {
        id: "01OPCONFLICT00000000000001".into(),
        provider: "google".into(),
        account_id: Some("work".into()),
        entity_type: "task".into(),
        entity_id: block.id.to_string(),
        operation: "upsert_time_block".into(),
        payload_json: format!(r#"{{"task_id":"{}"}}"#, block.id),
        status: OutboxStatus::Failed,
        attempts: 1,
        retries: 0,
        next_retry_at: None,
        last_error: Some("conflict: HTTP 412: Precondition Failed".into()),
        created_at: ago(120),
        updated_at: ago(60),
    }];
    health.conflicts = vec![SyncConflict {
        id: "01CONFLICT0000000000000001".into(),
        provider: "google".into(),
        account_id: Some("work".into()),
        outbox_id: Some("01OPCONFLICT00000000000001".into()),
        entity_type: "task".into(),
        entity_id: block.id.to_string(),
        summary: "task changed remotely while a local upsert_time_block was pending".into(),
        local_json: "{}".into(),
        remote_json: r#"{"error":"HTTP 412: Precondition Failed"}"#.into(),
        detected_at: ago(60),
    }];
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws.clone()],
        tasks: vec![block],
        calendar: CalendarData {
            events: vec![
                event(&ws, "Standup", at(9, 0), at(9, 30), true),
                event(&ws, "Team review (hidden)", at(10, 0), at(11, 0), false),
            ],
            time_entries: Vec::new(),
            ..CalendarData::default()
        },
        sync: health,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.toasts.clear();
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

macro_rules! sync_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme);
            m.screen = Screen::Settings;
            m.home.settings.tab = SettingsTab::Sync;
            let out = render_buf(&m, $w, $h);
            if $h >= 40 {
                assert!(out.contains("Calendars (5)"), "{out}");
            } else {
                assert!(out.contains("Calendars: 4 on"), "{out}");
                assert!(out.contains("Outbox: 0 pending"), "{out}");
            }
            assert!(out.contains("google/work"), "{out}");
            assert!(out.contains("conflict"), "{out}");
            if $h >= 40 {
                assert!(out.contains("off (opt-in)"), "{out}");
                assert!(out.contains("hidden"), "{out}");
            }
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

sync_snap!(calendars_sync_80x24_dusk, "dusk", 80, 24);
sync_snap!(calendars_sync_80x24_light, "light", 80, 24);
sync_snap!(calendars_sync_120x40_dusk, "dusk", 120, 40);
sync_snap!(calendars_sync_120x40_light, "light", 120, 40);
sync_snap!(calendars_sync_200x60_dusk, "dusk", 200, 60);
sync_snap!(calendars_sync_200x60_light, "light", 200, 60);

macro_rules! today_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme);
            m.screen = Screen::Today;
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("Standup"), "{out}");
            assert!(
                !out.contains("Team review"),
                "hidden calendar drawn:\n{out}"
            );
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

today_snap!(today_hidden_calendar_80x24_dusk, "dusk", 80, 24);
today_snap!(today_hidden_calendar_80x24_light, "light", 80, 24);
today_snap!(today_hidden_calendar_120x40_dusk, "dusk", 120, 40);
today_snap!(today_hidden_calendar_120x40_light, "light", 120, 40);
today_snap!(today_hidden_calendar_200x60_dusk, "dusk", 200, 60);
today_snap!(today_hidden_calendar_200x60_light, "light", 200, 60);

#[test]
fn hidden_events_still_block_the_planner() {
    let m = fixture("dusk");
    let busy: Vec<&Event> = m
        .calendar
        .data
        .events
        .iter()
        .filter(|e| e.blocks_planner)
        .collect();
    assert_eq!(busy.len(), 2, "planner input keeps hidden busy events");
}
