//! Ticket 17 fix R1-1: provider all-day events (Google `start.date`, ICS `VALUE=DATE`) are
//! stored at UTC midnight and must show on their own civil day in every time zone. `muster cal`
//! and `muster today` read them as date-only (the planner's rule), never via local time.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_cli::output::Clock;
use muster_cli::tasks::cal_at;
use muster_core::recurrence::local_timestamp;
use muster_core::{EventStatus, EventTransparency};
use muster_store::{CalendarRow, CalendarSyncRepo, RemoteEvent, Store, WorkspacesRepo};
use serde_json::Value;
use tempfile::TempDir;

const HOLIDAY: Date = date(2026, 12, 19);

fn utc_midnight(d: Date) -> Timestamp {
    local_timestamp(d, Time::midnight(), &TimeZone::UTC).unwrap()
}

/// Seed a read-only ICS calendar with an all-day event on `day` (stored at UTC midnight, the
/// shape both providers write).
fn seed(path: &Path, day: Date) {
    let now = utc_midnight(day);
    let mut store = Store::open(path).unwrap();
    store.seed_defaults(now).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    let cal = CalendarRow {
        id: "ics:holidays".into(),
        workspace_id: ws,
        provider: "ics".into(),
        account_id: Some("holidays".into()),
        external_id: "holidays".into(),
        name: "Holidays".into(),
        color: None,
        is_primary: false,
        read_only: true,
        enabled: true,
        visible: true,
        blocks_planner: false,
        access_role: Some("reader".into()),
        sync_token: None,
    };
    CalendarSyncRepo::upsert_calendar(store.connection(), &cal, now).unwrap();
    let ev = |id: &str, title: &str, start: Timestamp, end: Timestamp, all_day: bool| RemoteEvent {
        calendar_id: cal.id.clone(),
        workspace_id: ws,
        provider_id: id.into(),
        etag: None,
        title: title.into(),
        start,
        end,
        all_day,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Transparent,
        organizer_self: false,
        visible: true,
        blocks_planner: false,
    };
    let next = utc_midnight(day.tomorrow().unwrap());
    CalendarSyncRepo::upsert_remote_event(
        store.connection(),
        &ev("holiday", "Founders Day", now, next, true),
        now,
    )
    .unwrap();
}

/// Dates (`YYYY-MM-DD`) whose agenda lists `title`.
fn days_with(v: &Value, title: &str) -> Vec<String> {
    v["days"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| {
            d["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["title"] == title)
        })
        .map(|d| d["date"].as_str().unwrap().to_owned())
        .collect()
}

fn clock(tz: &str, today: Date) -> Clock {
    let tz = TimeZone::get(tz).unwrap();
    let now = local_timestamp(today, Time::constant(12, 0, 0, 0), &tz).unwrap();
    Clock { now, tz, today }
}

#[test]
fn cal_week_shows_a_utc_midnight_all_day_event_only_on_its_own_day() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("muster.db");
    seed(&db, HOLIDAY);
    let store = Store::open(&db).unwrap();
    // Fri 18 Dec is "today": the week view covers Mon 14 .. Sun 20.
    for tz in ["America/New_York", "Asia/Tokyo", "UTC", "Pacific/Honolulu"] {
        let out = cal_at(&store, true, &clock(tz, date(2026, 12, 18))).unwrap();
        assert_eq!(
            days_with(&out.json, "Founders Day"),
            ["2026-12-19"],
            "{tz}: {}",
            out.human
        );
        // Human output: the row sits under "Sat 19 Dec", not under "Fri 18 Dec".
        let human = &out.human;
        let sat = human.find("Sat 19 Dec").unwrap();
        let row = human.find("all day      Founders Day").unwrap();
        assert!(row > sat, "{tz}:\n{human}");
        assert_eq!(human.matches("Founders Day").count(), 1, "{tz}:\n{human}");
    }
}

#[test]
fn cal_day_view_lists_the_holiday_only_on_that_day() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("muster.db");
    seed(&db, HOLIDAY);
    let store = Store::open(&db).unwrap();
    for tz in ["America/New_York", "Asia/Tokyo", "UTC"] {
        for (today, expect) in [
            (date(2026, 12, 18), false),
            (HOLIDAY, true),
            (date(2026, 12, 20), false),
        ] {
            let out = cal_at(&store, false, &clock(tz, today)).unwrap();
            assert_eq!(
                out.human.contains("Founders Day"),
                expect,
                "{tz} {today}:\n{}",
                out.human
            );
        }
    }
}

#[test]
fn multi_day_all_day_event_covers_each_day_once() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("muster.db");
    seed(&db, HOLIDAY);
    {
        let store = Store::open(&db).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .id;
        let start = utc_midnight(date(2026, 12, 15));
        let end = start.checked_add(SignedDuration::from_hours(48)).unwrap();
        CalendarSyncRepo::upsert_remote_event(
            store.connection(),
            &RemoteEvent {
                calendar_id: "ics:holidays".into(),
                workspace_id: ws,
                provider_id: "offsite".into(),
                etag: None,
                title: "Offsite".into(),
                start,
                end,
                all_day: true,
                location: None,
                meet_url: None,
                attendees: Vec::new(),
                status: EventStatus::Confirmed,
                transparency: EventTransparency::Opaque,
                organizer_self: false,
                visible: true,
                blocks_planner: false,
            },
            start,
        )
        .unwrap();
    }
    let store = Store::open(&db).unwrap();
    for tz in ["America/New_York", "Asia/Tokyo", "UTC"] {
        let out = cal_at(&store, true, &clock(tz, date(2026, 12, 18))).unwrap();
        assert_eq!(
            days_with(&out.json, "Offsite"),
            ["2026-12-15", "2026-12-16"],
            "{tz}"
        );
    }
}

// ------------------------------------------------------------- real process, injected TZ

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Self { _tmp: tmp, root }
    }

    fn db(&self) -> PathBuf {
        self.root.join("data").join("muster").join("muster.db")
    }

    fn run(&self, tz: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("TZ", tz)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap()
    }
}

#[test]
fn muster_cal_and_today_respect_tz_for_all_day_events() {
    for tz in ["America/New_York", "Asia/Tokyo", "UTC"] {
        let sb = Sandbox::new();
        let first = sb.run(tz, &["today"]);
        assert_eq!(first.status.code(), Some(0), "{first:?}");
        // "Today" in the zone the process runs in; the event is that civil date.
        let today = Timestamp::now()
            .to_zoned_datetime(TimeZone::get(tz).unwrap())
            .date();
        seed(&sb.db(), today);

        let out = sb.run(tz, &["cal", "--json"]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(days_with(&v, "Founders Day"), [today.to_string()], "{tz}");

        let out = sb.run(tz, &["cal", "--week", "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(days_with(&v, "Founders Day"), [today.to_string()], "{tz}");

        let out = sb.run(tz, &["today", "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let titles: Vec<&str> = v["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["title"].as_str())
            .collect();
        assert_eq!(titles, ["Founders Day"], "{tz}");
    }
}
