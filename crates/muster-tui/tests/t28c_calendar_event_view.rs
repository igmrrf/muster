//! Ticket 28 batch c fix-1 (t28a R1-5): the snapshot holds events of ±400 days around now
//! (P-10). Navigating the Calendar or Today screen beyond that loads the viewed range too.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::timeblock::{local_date, local_ts};
use muster_core::{AuditActor, Interval, MusterConfig};
use muster_store::{NewLocalEvent, Store, TimeBlocksRepo, WorkspacesRepo};
use muster_tui::calendar_state::{CalendarView, EVENT_VIEW_MARGIN_DAYS, EVENT_WINDOW_DAYS};
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, Message, Model, Screen, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn tz() -> TimeZone {
    TimeZone::UTC
}

fn today() -> Date {
    local_date(Timestamp::now(), &tz())
}

fn noon(d: Date) -> Timestamp {
    local_ts(d, Time::constant(12, 0, 0, 0), &tz()).unwrap()
}

fn day(offset: i64) -> Date {
    today().checked_add(jiff::Span::new().days(offset)).unwrap()
}

/// A file DB with a near event, events just past the window either side, and one far out.
fn seeded_db(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "muster-t28c-r15-{tag}-{}-{}",
        std::process::id(),
        Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muster.db");
    let mut store = Store::open(&path).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    for (title, d) in [
        ("NEAR", day(3)),
        ("FAR-FUTURE", day(EVENT_WINDOW_DAYS + 30)),
        ("FAR-PAST", day(-(EVENT_WINDOW_DAYS + 30))),
        ("VERY-FAR", day(EVENT_WINDOW_DAYS * 3)),
    ] {
        let at = noon(d);
        store
            .batch(AuditActor::User, Timestamp::now(), |b| {
                TimeBlocksRepo::create_local_event(
                    b,
                    &NewLocalEvent {
                        workspace_id: ws,
                        title: title.to_owned(),
                        block: Interval::new(at, at + SignedDuration::from_hours(1)).unwrap(),
                        meet_url: None,
                    },
                )
            })
            .unwrap();
    }
    (dir, path)
}

fn titles(events: &[muster_core::Event]) -> Vec<String> {
    let mut t: Vec<String> = events.iter().map(|e| e.title.clone()).collect();
    t.sort_unstable();
    t
}

fn snapshot(db: &DbWorker, req: DbRequest) -> muster_tui::StoreSnapshot {
    db.send(req);
    match db.recv_timeout(Duration::from_secs(5)) {
        Some(DbResponse::SnapshotLoaded(snap)) => snap,
        other => panic!("snapshot expected, got {other:?}"),
    }
}

/// The worker adds the requested range to this and every later snapshot, each event once.
#[test]
fn r1_5_worker_loads_the_requested_view_range_into_every_snapshot() {
    let (dir, path) = seeded_db("worker");
    let db = DbWorker::spawn_path(path).unwrap();
    let base = snapshot(&db, DbRequest::LoadSnapshot);
    assert_eq!(titles(&base.calendar.events), ["NEAR"]);

    let far = day(EVENT_WINDOW_DAYS + 30);
    // The range overlaps the window around now, so NEAR would be found twice.
    let snap = snapshot(
        &db,
        DbRequest::SetEventView {
            from: noon(day(-10)),
            to: noon(far) + SignedDuration::from_hours(48),
        },
    );
    assert_eq!(titles(&snap.calendar.events), ["FAR-FUTURE", "NEAR"]);
    let starts: Vec<Timestamp> = snap.calendar.events.iter().map(|e| e.start).collect();
    assert!(
        starts.windows(2).all(|w| w[0] <= w[1]),
        "sorted: {starts:?}"
    );

    // A later reload (data-version change, mutation result) keeps the range.
    let again = snapshot(&db, DbRequest::LoadSnapshot);
    assert_eq!(titles(&again.calendar.events), ["FAR-FUTURE", "NEAR"]);
    db.send(DbRequest::Shutdown);
    let _ = std::fs::remove_dir_all(dir);
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn press(m: &mut Model, k: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(k), Instant::now())
}

fn jump(m: &mut Model, date: Date) -> Vec<EffectCmd> {
    press(m, key('g'));
    press(m, key('d'));
    for c in date.to_string().chars() {
        press(m, key(c));
    }
    press(m, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

fn event_views(cmds: &[EffectCmd]) -> Vec<(Timestamp, Timestamp)> {
    cmds.iter()
        .filter_map(|c| match c {
            EffectCmd::Db(DbRequest::SetEventView { from, to }) => Some((*from, *to)),
            _ => None,
        })
        .collect()
}

fn drain(m: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req);
            if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                let follow = m.update(Message::Db(resp), Instant::now());
                drain(m, db, follow);
            }
        }
    }
}

fn render(m: &Model, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::render(f, m)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

/// Calendar navigation past ±400 days asks for the viewed range once, the reply brings its
/// events into view, and moving within the loaded margin asks for nothing more.
#[test]
fn r1_5_calendar_navigation_far_out_loads_and_shows_the_viewed_range() {
    let (dir, path) = seeded_db("model");
    let db = DbWorker::spawn_path(path).unwrap();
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
    assert_eq!(titles(&m.calendar.data.events), ["NEAR"]);

    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Month;

    // Within the window around now: no extra load.
    let cmds = jump(&mut m, day(EVENT_WINDOW_DAYS - 60));
    assert!(event_views(&cmds).is_empty(), "{cmds:?}");

    // Past it: one request covering the viewed month plus the margin.
    let far = day(EVENT_WINDOW_DAYS + 30);
    let cmds = jump(&mut m, far);
    let views = event_views(&cmds);
    assert_eq!(views.len(), 1, "{cmds:?}");
    let (from, to) = views[0];
    assert!(from <= noon(far) - SignedDuration::from_hours(24 * EVENT_VIEW_MARGIN_DAYS));
    assert!(to >= noon(far) + SignedDuration::from_hours(24 * EVENT_VIEW_MARGIN_DAYS));
    let before = render(&m, 200, 60);
    assert!(!before.contains("FAR-FUTURE"), "not loaded yet:\n{before}");
    drain(&mut m, &db, cmds);
    assert_eq!(titles(&m.calendar.data.events), ["FAR-FUTURE", "NEAR"]);
    let shown = render(&m, 200, 60);
    assert!(shown.contains("FAR-FUTURE"), "{shown}");

    // Next / previous month inside the loaded margin: no new request.
    for k in [']', ']', '[', '['] {
        let cmds = press(&mut m, key(k));
        assert!(event_views(&cmds).is_empty(), "{k}: {cmds:?}");
    }

    // Year view steps far beyond: a new range; the earlier far event leaves, the new one shows.
    m.calendar.view = CalendarView::Year;
    let cmds = jump(&mut m, day(EVENT_WINDOW_DAYS * 3));
    assert_eq!(event_views(&cmds).len(), 1, "{cmds:?}");
    drain(&mut m, &db, cmds);
    assert_eq!(titles(&m.calendar.data.events), ["NEAR", "VERY-FAR"]);

    // Back to today: the window around now covers it.
    let cmds = press(&mut m, key('T'));
    assert!(event_views(&cmds).is_empty(), "{cmds:?}");
    db.send(DbRequest::Shutdown);
    let _ = std::fs::remove_dir_all(dir);
}

/// The Today screen's `gd` far into the past loads that day's range as well.
#[test]
fn r1_5_today_screen_jump_far_back_requests_the_range() {
    let mut m = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::NoColor,
        Instant::now(),
    );
    m.calendar.tz = tz();
    m.screen = Screen::Today;
    let target = day(-(EVENT_WINDOW_DAYS + 30));
    let cmds = jump(&mut m, target);
    let views = event_views(&cmds);
    assert_eq!(views.len(), 1, "{cmds:?}");
    assert!(views[0].0 < noon(target) && views[0].1 > noon(target));
}
