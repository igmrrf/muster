//! Ticket 26 AC2: the v1 `insta` snapshot matrix.
//!
//! - `rail_matrix_covers_every_v1_screen`: every v1 screen (Home, Today, Inbox, Tasks,
//!   Projects, Feeds, Calendar, Settings, Focus, Proposal, Onboarding, Reviews) keeps its
//!   accepted snapshots at `80x24`, `120x40`, `200x60` x Dark (`dusk`) / Light on the default
//!   `rail` preset. The snapshots live in the ticket test files listed in [`RAIL_MATRIX`]; this
//!   guard fails when one is deleted or renamed.
//! - `no_orphaned_snapshots`: every `.snap` file under `tests/snapshots` still has a producing
//!   test (t26 R1-2), so deleting a test cannot leave its accepted snapshot behind as false
//!   coverage.
//! - `bento` / `cockpit` smoke snapshots of every v1 screen at `120x40` (dusk), rendered from
//!   one shared fixture.

use std::path::Path;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::recurrence::local_timestamp as local_ts;
use muster_core::{
    DEFAULT_STEP, DisplayId, Event, EventId, EventStatus, EventTransparency, MusterConfig, Project,
    ProjectId, Task, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, Workspace, WorkspaceKind,
};
use muster_store::{FeedsRepo, FocusKind, FocusSession, NewFeedItem, Store};
use muster_tui::calendar_state::{CalendarData, CalendarView};
use muster_tui::feeds::worker::{FeedResponse, NewsCache};
use muster_tui::onboarding::{ExistingData, OnboardingEnv, OnboardingState};
use muster_tui::shell_setup::{GhSignal, MrStatus, ShellKind, ShellProbe};
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

// ---------------------------------------------------------------------------
// Rail matrix guard
// ---------------------------------------------------------------------------

/// v1 screen -> the accepted `rail` snapshot set that covers it (`<test file>__<name>`; each
/// has `_<size>_<theme>` variants).
const RAIL_MATRIX: [(&str, &str); 12] = [
    ("Home", "t12_home__home_p1"),
    ("Today", "t09_today_calendar__t09_today"),
    ("Inbox", "t07_snapshots__snapshot_inbox"),
    ("Tasks", "t06_snapshots__snapshot_tasks"),
    ("Projects", "t06_snapshots__snapshot_projects"),
    ("Feeds", "t14_feeds__feeds_items"),
    ("Calendar", "t09_today_calendar__t09_cal_week"),
    ("Settings", "t12_home__settings_appearance"),
    ("Focus", "t10_snapshots__focus_running"),
    ("Proposal", "t21_planner__t21_proposal_day"),
    ("Onboarding", "t11_onboarding_snapshots__step1_appearance"),
    ("Reviews", "t25_reviews__t25_picker"),
];

const SIZES: [&str; 3] = ["80x24", "120x40", "200x60"];
const THEMES: [&str; 2] = ["dusk", "light"];

#[test]
fn rail_matrix_covers_every_v1_screen() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let mut missing = Vec::new();
    for (screen, stem) in RAIL_MATRIX {
        for size in SIZES {
            for theme in THEMES {
                let file = dir.join(format!("{stem}_{size}_{theme}.snap"));
                match std::fs::read_to_string(&file) {
                    // A real render: the header plus at least one full frame of rows.
                    Ok(body) if body.lines().count() > 24 => {}
                    _ => missing.push(format!("{screen}: {}", file.display())),
                }
            }
        }
    }
    assert!(
        missing.is_empty(),
        "rail matrix gaps:\n{}",
        missing.join("\n")
    );
    // Every v1 screen is listed once.
    let mut names: Vec<&str> = RAIL_MATRIX.iter().map(|(s, _)| *s).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 12);
}

/// `needle` occurs in `hay` as a whole Rust identifier (not inside a longer one).
fn has_word(hay: &str, needle: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    hay.match_indices(needle).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + needle.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

/// Whether `src` (the test file named in a snapshot's file name) can still produce the
/// snapshot `name`. Accepted spellings:
/// - the name (without insta's `-N` counter) as a whole identifier: a test fn, or a
///   macro-generated one (`snapshot_board_80x24_dusk => …`);
/// - a `format!` literal that starts with a prefix of the name and then a placeholder
///   (`"snapshot_inbox_{w}x{h}_{theme}"`);
/// - the name without its `_<w>x<h>[_<theme>]` suffix as a string literal, for a table of
///   states rendered by a `"{name}_{w}x{h}_{theme}"` loop.
fn snapshot_is_produced(src: &str, name: &str) -> bool {
    let base = match name.rsplit_once('-') {
        Some((head, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => name,
    };
    if has_word(src, base) {
        return true;
    }
    let placeholder = (1..=name.len())
        .filter(|&i| name.is_char_boundary(i))
        .any(|i| src.contains(&format!("\"{}{{", &name[..i])));
    if placeholder {
        return true;
    }
    let parts: Vec<&str> = name.split('_').collect();
    let is_size = |p: &str| {
        p.split_once('x').is_some_and(|(w, h)| {
            !w.is_empty()
                && !h.is_empty()
                && w.bytes().all(|b| b.is_ascii_digit())
                && h.bytes().all(|b| b.is_ascii_digit())
        })
    };
    (1..parts.len()).any(|i| {
        is_size(parts[i])
            && parts.len() - i <= 2
            && src.contains(&format!("\"{}\"", parts[..i].join("_")))
    })
}

/// t26 R1-2: an accepted `.snap` whose producing test was deleted would still satisfy the
/// matrix guard above; flag it (and snapshots whose test file is gone).
#[test]
fn no_orphaned_snapshots() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut orphans = Vec::new();
    let mut checked = 0;
    for entry in std::fs::read_dir(tests.join("snapshots")).unwrap() {
        let file = entry.unwrap().file_name().to_string_lossy().into_owned();
        let Some(stem) = file.strip_suffix(".snap") else {
            continue;
        };
        checked += 1;
        let Some((module, name)) = stem.split_once("__") else {
            orphans.push(format!("{file}: not `<test file>__<name>.snap`"));
            continue;
        };
        match std::fs::read_to_string(tests.join(format!("{module}.rs"))) {
            Ok(src) if snapshot_is_produced(&src, name) => {}
            Ok(_) => orphans.push(format!("{file}: no test in {module}.rs produces `{name}`")),
            Err(_) => orphans.push(format!("{file}: test file {module}.rs is gone")),
        }
    }
    assert!(checked > 0, "no snapshots found");
    assert!(
        orphans.is_empty(),
        "orphaned snapshots (delete them or restore their tests):\n{}",
        orphans.join("\n")
    );
}

#[test]
fn orphan_check_recognises_each_naming_style() {
    let src = r#"
        fn snapshot_tasks() { insta::assert_snapshot!(out); }
        snapshot_board_80x24_dusk => board, "dusk", 80, 24;
        insta::assert_snapshot!(format!("snapshot_inbox_{w}x{h}_{theme}"), out);
        out.push(("brief_done", m));
    "#;
    for name in [
        "snapshot_tasks",
        "snapshot_tasks-2",
        "snapshot_board_80x24_dusk",
        "snapshot_inbox_120x40_light",
        "brief_done_200x60_dusk",
    ] {
        assert!(snapshot_is_produced(src, name), "{name}");
    }
    for name in [
        "snapshot_task",
        "snapshot_board_80x24_light",
        "brief_streaming_80x24_dusk",
        "deleted_test",
    ] {
        assert!(!snapshot_is_produced(src, name), "{name}");
    }
}

// ---------------------------------------------------------------------------
// bento / cockpit smoke snapshots
// ---------------------------------------------------------------------------

const MON: Date = date(2026, 12, 14);

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(h: i8, m: i8) -> Timestamp {
    local_ts(MON, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

fn key(c: char) -> Message {
    Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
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

fn task(n: u64, title: &str, ws: &Workspace, status: TaskStatus, urgency: f64) -> Task {
    let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, at(7, 0)).unwrap();
    t.status = status;
    t.urgency = urgency;
    t.position = n as f64 * 1000.0;
    t
}

/// Monday 14 Dec 08:30 (New York): an Acme workspace with a project, an inbox item, planned
/// work with estimates, three meetings and nothing running.
fn fixture(preset: UiPreset) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = "dusk".to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    m.reference_now = Some(at(8, 30));
    m.calendar.tz = tz();
    m.clock_label = "Mon 14 Dec 08:30".to_owned();
    m.sync_status = "local".to_owned();
    m.last_rollover_date = Some(m.today_date());

    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, at(7, 0)).unwrap();
    let project = Project {
        id: ProjectId::new(),
        workspace_id: acme.id,
        name: "Payments API".to_owned(),
        slug: "payments-api".to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: at(7, 0),
        updated_at: at(7, 0),
    };
    let mut t1 = task(1, "Fix webhook retry", &acme, TaskStatus::Todo, 20.0);
    t1.due_at = Some(at(14, 0));
    t1.due_has_time = true;
    t1.estimate_min = Some(45);
    t1.project_id = Some(project.id);
    let mut t2 = task(2, "Write Q1 roadmap draft", &acme, TaskStatus::Next, 15.0);
    t2.estimate_min = Some(90);
    let mut t3 = task(3, "Review PR #482", &acme, TaskStatus::Next, 10.0);
    t3.estimate_min = Some(25);
    t3.project_id = Some(project.id);
    let t4 = task(4, "Look into flaky CI job", &acme, TaskStatus::Inbox, 2.0);
    let events = vec![
        event(&acme, "Standup", at(9, 0), at(9, 30)),
        event(&acme, "1:1 with lead", at(11, 0), at(11, 30)),
        event(&acme, "Architecture sync", at(14, 0), at(15, 0)),
    ];
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![acme],
        projects: vec![project],
        tasks: vec![t1, t2, t3, t4],
        calendar: CalendarData {
            events,
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.toasts.clear();
    m
}

/// `fixture` with a 25-minute focus session on #1, 10m30s in.
fn focus_fixture(preset: UiPreset) -> Model {
    let mut m = fixture(preset);
    let tid = m
        .tasks
        .iter()
        .find(|t| t.title == "Fix webhook retry")
        .unwrap()
        .id;
    let started = at(8, 30)
        .checked_sub(jiff::SignedDuration::from_secs(630))
        .unwrap();
    let mut snap = StoreSnapshot {
        workspaces: m.workspaces.clone(),
        projects: m.projects.clone(),
        tasks: m.tasks.clone(),
        calendar: m.calendar.data.clone(),
        data_version: 2,
        ..StoreSnapshot::default()
    };
    snap.running_timer = Some(TimeEntry {
        id: TimeEntryId::new(),
        task_id: tid,
        start: started,
        end: None,
        source: TimeEntrySource::Focus,
        note: None,
    });
    snap.focus_session = Some(FocusSession {
        id: "01JFOCUSSESSION000000000000".to_owned(),
        task_id: tid,
        kind: FocusKind::Work,
        planned_secs: 25 * 60,
        cycle_index: 1,
        started_at: started,
        segment_start: Some(started),
        accumulated_secs: 0,
        ended_at: None,
        completed: false,
    });
    m.apply_snapshot(snap);
    m.screen = Screen::Tasks;
    m.time.focus_mode = true;
    m.toasts.clear();
    m
}

fn onboarding(preset: UiPreset) -> OnboardingState {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = "dusk".to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    OnboardingState::new(
        &cfg,
        OnboardingEnv {
            probe: ShellProbe {
                shell: Some(ShellKind::Zsh),
                rc_path: Some("/home/user/.zshrc".into()),
                mr: MrStatus::Free,
                block_installed: false,
                rc_display: "~/.zshrc".to_owned(),
            },
            ai_keys: Vec::new(),
            gh: GhSignal {
                binary: None,
                hosts_file: false,
            },
            no_shell: false,
            existing_config: false,
            force: false,
            now: Some(at(8, 30)),
            existing: ExistingData::default(),
            opens_home: true,
        },
    )
}

/// Deliver a cached feed with two items, as the feed worker's `LoadCache` would.
fn load_feeds(m: &mut Model) {
    let mut store = Store::open_in_memory().unwrap();
    let now = at(8, 0);
    muster_feeds::sync_config(store.connection_mut(), &m.config.feeds.clone(), now).unwrap();
    let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
        .unwrap()
        .unwrap()
        .id;
    let item = |n: i64, url: &str, title: &str| NewFeedItem {
        canonical_url: url.to_owned(),
        title: title.to_owned(),
        published_at: Some(
            now.checked_sub(jiff::SignedDuration::from_hours(n))
                .unwrap(),
        ),
        external_id: Some(format!("4100000{n}")),
        score: Some(400 / n),
        comments_count: Some(40 / n),
        position: Some(n - 1),
        ..NewFeedItem::default()
    };
    FeedsRepo::upsert_items(
        store.connection_mut(),
        &hn,
        &[
            item(
                1,
                "https://example.test/terminal-ui",
                "A fast terminal UI toolkit",
            ),
            item(
                2,
                "https://example.test/sqlite-wal",
                "Notes on SQLite WAL mode",
            ),
        ],
        now,
    )
    .unwrap();
    let c = store.connection();
    let cache = NewsCache {
        items: FeedsRepo::list_items(c, None).unwrap(),
        sources: FeedsRepo::list_sources(c).unwrap(),
        mutes: FeedsRepo::list_mutes(c).unwrap(),
    };
    m.apply_feed_response(FeedResponse::Cache(Ok(Box::new(cache))), Instant::now());
}

/// The model for `screen` (a v1 screen name from [`RAIL_MATRIX`]).
fn screen_model(preset: UiPreset, screen: &str) -> Model {
    let mut m = match screen {
        "Focus" => return focus_fixture(preset),
        _ => fixture(preset),
    };
    match screen {
        "Home" => {
            load_feeds(&mut m);
            m.screen = Screen::Home;
        }
        "Today" => m.screen = Screen::Today,
        "Inbox" => m.screen = Screen::Inbox,
        "Tasks" => m.screen = Screen::Tasks,
        "Projects" => m.screen = Screen::Projects,
        "Feeds" => {
            load_feeds(&mut m);
            m.screen = Screen::Feeds;
        }
        "Calendar" => {
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::Week;
        }
        "Settings" => m.screen = Screen::Settings,
        "Reviews" => m.screen = Screen::Review,
        "Proposal" => {
            m.screen = Screen::Today;
            m.update(key('P'), Instant::now());
            assert!(m.planner.proposal.is_some(), "proposal mode");
        }
        other => panic!("no model for {other}"),
    }
    m.toasts.clear();
    m
}

fn rows(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> String {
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

fn render(preset: UiPreset, screen: &str) -> String {
    let (w, h) = (120, 40);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    if screen == "Onboarding" {
        let mut s = onboarding(preset);
        terminal
            .draw(|f| muster_tui::view::onboarding::render(f, &mut s))
            .unwrap();
    } else {
        let m = screen_model(preset, screen);
        terminal.draw(|f| view::render(f, &m)).unwrap();
    }
    rows(terminal.backend().buffer(), w, h)
}

macro_rules! preset_smoke {
    ($name:ident, $preset:expr, $screen:literal, $needle:literal) => {
        #[test]
        fn $name() {
            let out = render($preset, $screen);
            assert!(
                out.contains($needle),
                "{}: missing {:?}:\n{out}",
                $screen,
                $needle
            );
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

use UiPreset::{Bento, Cockpit};

preset_smoke!(bento_home_120x40, Bento, "Home", "Home");
preset_smoke!(bento_today_120x40, Bento, "Today", "Fix webhook retry");
preset_smoke!(bento_inbox_120x40, Bento, "Inbox", "Look into flaky CI job");
preset_smoke!(bento_tasks_120x40, Bento, "Tasks", "Write Q1 roadmap draft");
preset_smoke!(bento_projects_120x40, Bento, "Projects", "Payments API");
preset_smoke!(
    bento_feeds_120x40,
    Bento,
    "Feeds",
    "A fast terminal UI toolkit"
);
preset_smoke!(bento_calendar_120x40, Bento, "Calendar", "Standup");
preset_smoke!(bento_settings_120x40, Bento, "Settings", "Settings");
preset_smoke!(bento_focus_120x40, Bento, "Focus", "Fix webhook retry");
preset_smoke!(
    bento_proposal_120x40,
    Bento,
    "Proposal",
    "Write Q1 roadmap draft"
);
preset_smoke!(bento_onboarding_120x40, Bento, "Onboarding", "bento");
preset_smoke!(bento_reviews_120x40, Bento, "Reviews", "Shutdown");

preset_smoke!(cockpit_home_120x40, Cockpit, "Home", "Home");
preset_smoke!(cockpit_today_120x40, Cockpit, "Today", "Fix webhook retry");
preset_smoke!(
    cockpit_inbox_120x40,
    Cockpit,
    "Inbox",
    "Look into flaky CI job"
);
preset_smoke!(
    cockpit_tasks_120x40,
    Cockpit,
    "Tasks",
    "Write Q1 roadmap draft"
);
preset_smoke!(cockpit_projects_120x40, Cockpit, "Projects", "Payments API");
preset_smoke!(
    cockpit_feeds_120x40,
    Cockpit,
    "Feeds",
    "A fast terminal UI toolkit"
);
preset_smoke!(cockpit_calendar_120x40, Cockpit, "Calendar", "Standup");
preset_smoke!(cockpit_settings_120x40, Cockpit, "Settings", "SETTINGS");
preset_smoke!(cockpit_focus_120x40, Cockpit, "Focus", "Fix webhook retry");
preset_smoke!(
    cockpit_proposal_120x40,
    Cockpit,
    "Proposal",
    "Write Q1 roadmap draft"
);
preset_smoke!(cockpit_onboarding_120x40, Cockpit, "Onboarding", "cockpit");
preset_smoke!(cockpit_reviews_120x40, Cockpit, "Reviews", "Shutdown");
