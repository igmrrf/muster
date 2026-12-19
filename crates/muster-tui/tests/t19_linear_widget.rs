//! Ticket 19: Home `linear` widget (my issues by state for the current cycle).
//!
//! The widget renders only from the SQLite Linear cache: a DB-worker test loads a seeded cache
//! through the real snapshot path, and `insta` snapshots cover a populated page at
//! 80×24 / 120×40 / 200×60 in `dusk` and `light` (rail preset), plus the not-connected, empty
//! and no-active-cycle states and ASCII glyphs. No network.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::civil::date;
use muster_core::config::{HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::{AccountConfig, HomeConfig, MusterConfig, ProviderIntegration};
use muster_store::{LinearCache, LinearCycle, LinearIssue, LinearRepo, Store};
use muster_tui::{ColorCapability, DbRequest, DbWorker, Message, Model, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];

fn render(model: &Model, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::render(f, model)).unwrap();
    let buf = term.backend().buffer();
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

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn cycle(team: &str, number: i64, active: bool) -> LinearCycle {
    let (starts, ends) = if active {
        ("2025-12-08T00:00:00Z", "2025-12-22T00:00:00Z")
    } else {
        ("2025-11-24T00:00:00Z", "2025-12-08T00:00:00Z")
    };
    LinearCycle {
        id: format!("cycle-{team}-{number}"),
        number: Some(number),
        name: None,
        starts_at: Some(ts(starts)),
        ends_at: Some(ts(ends)),
        active,
    }
}

#[allow(clippy::too_many_arguments)]
fn issue(
    id: &str,
    ident: &str,
    title: &str,
    state: (&str, &str, f64),
    priority: u8,
    due: Option<jiff::civil::Date>,
    cycle: Option<LinearCycle>,
) -> LinearIssue {
    let team = ident.split('-').next().unwrap().to_owned();
    LinearIssue {
        account_id: "work".into(),
        issue_id: id.into(),
        identifier: ident.into(),
        title: title.into(),
        url: None,
        team_id: format!("team-{}", team.to_lowercase()),
        team_key: team,
        state_id: format!("st-{}", state.0),
        state_name: state.0.into(),
        state_type: state.1.into(),
        state_position: state.2,
        priority,
        due_date: due,
        cycle,
        labels: Vec::new(),
        assigned_to_me: true,
        archived: false,
        updated_at: ts("2025-12-15T08:00:00Z"),
    }
}

const IN_PROGRESS: (&str, &str, f64) = ("In Progress", "started", 3.0);
const IN_REVIEW: (&str, &str, f64) = ("In Review", "started", 4.0);
const TODO: (&str, &str, f64) = ("Todo", "unstarted", 2.0);
const BACKLOG: (&str, &str, f64) = ("Backlog", "backlog", 1.0);

fn cache() -> LinearCache {
    let c = || Some(cycle("ENG", 12, true));
    LinearCache {
        issues: vec![
            issue(
                "u1",
                "ENG-101",
                "Stream parser for large payloads",
                IN_PROGRESS,
                2,
                Some(date(2025, 12, 17)),
                c(),
            ),
            issue(
                "u2",
                "ENG-97",
                "Retry budget for the sync outbox",
                IN_REVIEW,
                1,
                Some(date(2025, 12, 12)),
                c(),
            ),
            issue("u3", "ENG-110", "Document status_map", TODO, 3, None, c()),
            issue(
                "u4",
                "ENG-111",
                "Flaky cycle widget test on slow runners",
                TODO,
                0,
                Some(date(2025, 12, 15)),
                c(),
            ),
            issue("u5", "ENG-90", "Old backlog idea", BACKLOG, 4, None, c()),
            // Not in the running cycle: hidden while a cycle is active.
            issue(
                "u6",
                "OPS-9",
                "Rotate staging certificates",
                TODO,
                2,
                None,
                Some(cycle("OPS", 4, false)),
            ),
            issue("u7", "WEB-3", "Landing page copy", TODO, 0, None, None),
        ],
    }
}

fn page() -> HomePageConfig {
    HomePageConfig {
        name: "Work".to_owned(),
        context: None,
        widget: vec![
            WidgetConfig::new("linear", 0, 0, 7, 10),
            WidgetConfig::new("inbox", 7, 0, 5, 4),
        ],
    }
}

fn model(theme: &str, connected: bool, data: LinearCache) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    if connected {
        let mut lin = ProviderIntegration::default();
        lin.accounts.insert("work".into(), AccountConfig::default());
        cfg.config.integrations.insert("linear".into(), lin);
    }
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    m.clock_label = "Mon 15 Dec 12:00".to_owned();
    m.sync_status = "2m ago".to_owned();
    m.reference_now = Some(ts("2025-12-15T12:00:00Z"));
    m.config.home = HomeConfig { page: vec![page()] };
    m.home_page_idx = 0;
    m.home.focused = 0;
    m.home.runtime.linear = data;
    m
}

#[test]
fn widget_loads_from_the_sqlite_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        store.seed_defaults(Timestamp::now()).unwrap();
        let mut issues = cache().issues;
        let mut closed = issue(
            "u9",
            "ENG-1",
            "Shipped",
            ("Done", "completed", 5.0),
            1,
            None,
            None,
        );
        closed.cycle = Some(cycle("ENG", 12, true));
        issues.push(closed);
        let mut theirs = issue("u10", "ENG-2", "Not mine", TODO, 1, None, None);
        theirs.assigned_to_me = false;
        issues.push(theirs);
        LinearRepo::persist(store.connection(), "work", &issues, true, Timestamp::now()).unwrap();
    }
    let mut m = model("dusk", true, LinearCache::default());
    let db = DbWorker::spawn_path(path).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    db.send(DbRequest::Shutdown);
    assert_eq!(
        m.home.runtime.linear.issues.len(),
        7,
        "closed and others' issues are not loaded"
    );
    let text = render(&m, 200, 60);
    assert!(text.contains("ENG Cycle 12 · 5 issues · 7d left"), "{text}");
    assert!(text.contains("In Progress (1)"), "{text}");
    assert!(text.contains("In Review (1)"));
    assert!(text.contains("ENG-97"));
    assert!(
        !text.contains("OPS-9"),
        "issues outside the running cycle are hidden"
    );
    assert!(!text.contains("Shipped") && !text.contains("Not mine"));
}

#[test]
fn snapshot_linear_widget_rail() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let m = model(theme, true, cache());
            insta::assert_snapshot!(
                format!("linear_widget_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}

#[test]
fn snapshot_linear_widget_states() {
    let m = model("dusk", false, LinearCache::default());
    insta::assert_snapshot!(
        "linear_widget_not_connected_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let m = model("dusk", true, LinearCache::default());
    insta::assert_snapshot!(
        "linear_widget_empty_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    // No running cycle: every open issue, grouped by state.
    let mut no_cycle = cache();
    for i in &mut no_cycle.issues {
        i.cycle = None;
    }
    let m = model("light", true, no_cycle);
    insta::assert_snapshot!(
        "linear_widget_no_cycle_120x40_light",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let mut m = model("light", true, cache());
    m.glyphs.icon_set = IconSet::Ascii;
    insta::assert_snapshot!(
        "linear_widget_ascii_120x40_light",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
}

#[test]
fn short_tiles_cut_rows_with_a_more_line() {
    let m = model("dusk", true, cache());
    let w = WidgetConfig::new("linear", 0, 0, 4, 4);
    let text = |lines: Vec<ratatui::text::Line<'static>>| -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    };
    for height in [2u16, 3, 5, 6] {
        let rows = text(view::linear_widget::lines(&m, &w, 40, height));
        assert_eq!(rows.len(), usize::from(height), "{rows:?}");
        assert!(rows.last().unwrap().starts_with('+'), "{rows:?}");
        assert!(rows.iter().all(|r| r.chars().count() <= 40), "{rows:?}");
    }
    let rows = text(view::linear_widget::lines(&m, &w, 40, 20));
    assert!(!rows.iter().any(|r| r.starts_with('+')), "{rows:?}");
    assert!(view::linear_widget::summary(&m).ends_with("2 started"));
}

#[test]
fn issues_of_disabled_or_removed_accounts_are_hidden() {
    let mut data = cache();
    let mut old = issue(
        "u20",
        "ENG-120",
        "From a removed account",
        TODO,
        1,
        None,
        None,
    );
    old.account_id = "gone".into();
    old.cycle = Some(cycle("ENG", 12, true));
    data.issues.push(old);
    let mut side = issue(
        "u21",
        "ENG-121",
        "From a disabled account",
        TODO,
        1,
        None,
        None,
    );
    side.account_id = "side".into();
    side.cycle = Some(cycle("ENG", 12, true));
    data.issues.push(side);
    let mut m = model("dusk", true, data);
    let lin = m.config.config.integrations.get_mut("linear").unwrap();
    lin.accounts.insert(
        "side".into(),
        AccountConfig {
            enabled: false,
            ..AccountConfig::default()
        },
    );
    let text = render(&m, 200, 60);
    assert!(text.contains("ENG Cycle 12 · 5 issues · 7d left"), "{text}");
    assert!(
        !text.contains("ENG-120") && !text.contains("ENG-121"),
        "{text}"
    );
    // Disabling the last account empties the widget instead of showing stale rows.
    m.config
        .config
        .integrations
        .get_mut("linear")
        .unwrap()
        .accounts
        .get_mut("work")
        .unwrap()
        .enabled = false;
    let text = render(&m, 200, 60);
    assert!(!text.contains("ENG-101"), "{text}");
}
