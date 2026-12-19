//! Ticket 20: the Home `jira` widget (my open issues + sprint progress) rendered from the
//! cache each Jira sync writes to SQLite. Cache loading from a real temp store, the empty
//! state, `sources` filtering, the one-line summary, and `insta` snapshots at 80x24 / 120x40 /
//! 200x60 in the `dusk` and `light` themes on the default `rail` preset.

use std::time::Instant;

use jiff::Timestamp;
use jiff::civil::{Time, date};
use jiff::tz::TimeZone;
use muster_core::HomeConfig;
use muster_core::MusterConfig;
use muster_core::config::{HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::timeblock::local_ts;
use muster_store::{AtlassianRepo, Store};
use muster_tui::home::jira::{self, JiraCache};
use muster_tui::{ColorCapability, Model, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];

fn now() -> Timestamp {
    local_ts(
        date(2025, 12, 15),
        Time::constant(9, 12, 0, 0),
        &TimeZone::UTC,
    )
    .unwrap()
}

fn payload() -> serde_json::Value {
    json!({
        "account": "work",
        "label": "Work",
        "sites": ["acme"],
        "jql": "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC",
        "issues": [
            {"key": "ENG-142", "summary": "Fix login redirect loop on expired sessions", "status": "In Progress", "category": "indeterminate", "priority": "High", "project": "ENG", "site": "acme", "url": "https://acme.atlassian.net/browse/ENG-142"},
            {"key": "ENG-150", "summary": "Rotate webhook signing keys", "status": "In Review", "category": "indeterminate", "priority": "Medium", "project": "ENG", "site": "acme", "url": "https://acme.atlassian.net/browse/ENG-150"},
            {"key": "OPS-7", "summary": "Upgrade the staging database", "status": "To Do", "category": "new", "priority": "Low", "project": "OPS", "site": "acme", "url": "https://acme.atlassian.net/browse/OPS-7"},
            {"key": "ENG-161", "summary": "Document the retry policy", "status": "To Do", "category": "new", "priority": null, "project": "ENG", "site": "acme", "url": "https://acme.atlassian.net/browse/ENG-161"},
            {"key": "WEB-23", "summary": "Ship the pricing page", "status": "Selected for Development", "category": "new", "priority": "High", "project": "WEB", "site": "acme", "url": "https://acme.atlassian.net/browse/WEB-23"}
        ],
        "sprint": {"name": "Sprint 42", "end": "2025-12-19T17:00:00.000Z", "todo": 3, "in_progress": 2, "done": 5, "total": 10},
        "fetched_at": "2025-12-15T09:08:00Z",
    })
}

/// Load the widget cache the way the TUI does: from SQLite.
fn cache_from_store() -> JiraCache {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("muster.db")).unwrap();
    AtlassianRepo::put_widget_cache(store.connection(), "work", &payload(), now()).unwrap();
    jira::load(&store).unwrap()
}

fn model(theme: &str, icons: IconSet, cache: JiraCache) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    m.clock_label = "Mon 15 Dec 09:12".to_owned();
    m.sync_status = "2m ago".to_owned();
    m.reference_now = Some(now());
    m.apply_snapshot(StoreSnapshot {
        jira: cache,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    let mut empty = WidgetConfig::new("jira", 6, 0, 6, 4);
    empty.title = Some("Jira (other)".to_owned());
    empty.sources = vec!["elsewhere".to_owned()];
    m.config.home = HomeConfig {
        page: vec![HomePageConfig {
            name: "Work".to_owned(),
            context: None,
            widget: vec![WidgetConfig::new("jira", 0, 0, 6, 8), empty],
        }],
    };
    m.home_page_idx = 0;
    m.home.focused = 0;
    m.dirty = false;
    m
}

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

#[test]
fn cache_loads_from_sqlite() {
    let cache = cache_from_store();
    assert_eq!(cache.accounts.len(), 1);
    let a = &cache.accounts[0];
    assert_eq!(a.account, "work");
    assert_eq!(a.sites, vec!["acme".to_owned()]);
    assert_eq!(a.issues.len(), 5);
    assert_eq!(a.issues[0].key, "ENG-142");
    assert_eq!(a.issues[0].category, "indeterminate");
    let s = a.sprint.as_ref().unwrap();
    assert_eq!((s.name.as_str(), s.done, s.total()), ("Sprint 42", 5, 10));
    assert_eq!(s.end.as_deref(), Some("2025-12-19"));
    assert_eq!(a.fetched_at, Some("2025-12-15T09:08:00Z".parse().unwrap()));
}

#[test]
fn widget_summary_lines_and_empty_state() {
    let m = model("dusk", IconSet::Unicode, cache_from_store());
    let w = WidgetConfig::new("jira", 0, 0, 6, 8);
    assert_eq!(view::home::default_title("jira"), "Jira");
    let summary = view::home::widget_summary(&m, &w);
    assert!(summary.contains("5 open issue(s)"), "{summary}");
    assert!(summary.contains("Sprint 42 5/10 done"), "{summary}");
    let mut other = w.clone();
    other.sources = vec!["elsewhere".to_owned()];
    assert!(view::home::widget_summary(&m, &other).contains("no Jira data yet"));
    let text = render(&m, 120, 40);
    assert!(text.contains("ENG-142"), "{text}");
    assert!(text.contains("Sprint 42"), "{text}");
    assert!(text.contains("5/10 done"), "{text}");
    assert!(text.contains("synced 4m ago"), "{text}");
    assert!(text.contains("No Jira issues cached yet."), "{text}");
    // Narrow tiles drop the status column but keep keys and titles.
    let narrow = render(&m, 80, 24);
    assert!(narrow.contains("ENG-142"), "{narrow}");
    // ASCII icon set: no block characters in the sprint bar.
    let ascii = model("dusk", IconSet::Ascii, cache_from_store());
    let text = render(&ascii, 120, 40);
    assert!(!text.contains('█') && !text.contains('░'), "{text}");
    assert!(text.contains("#####"), "{text}");
}

#[test]
fn snapshot_jira_widget() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let m = model(theme, IconSet::Unicode, cache_from_store());
            insta::assert_snapshot!(
                format!("jira_widget_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}
