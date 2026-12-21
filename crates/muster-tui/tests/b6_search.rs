//! Regression tests for B6 (Search: help, panes, Home).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::{MusterConfig, Workspace, WorkspaceId, WorkspaceKind};
use muster_feeds::FeedItemView;
use muster_store::FeedItemRecord;
use muster_tui::feeds::ReaderPane;
use muster_tui::feeds::widgets::ReaderSource;
use muster_tui::home::editor::catalog;
use muster_tui::home::settings::SettingsTab;
use muster_tui::{
    ColorCapability, InlinePromptKind, Message, Model, Overlay, Screen, StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn shift_key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)
}

fn type_str(model: &mut Model, s: &str, now: Instant) {
    for c in s.chars() {
        model.update(Message::Key(key(KeyCode::Char(c))), now);
    }
}

fn render_text(model: &Model, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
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

fn base_model() -> (Model, Instant) {
    let now = Instant::now();
    let ts = Timestamp::from_second(1_797_325_920).unwrap();
    let mut model = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::TrueColor,
        now,
    );
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![
            Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap(),
        ],
        ..StoreSnapshot::default()
    });
    (model, now)
}

fn make_feed_item(id: &str, title: &str, _source_id: &str) -> FeedItemView {
    let ts = Timestamp::from_second(1_797_325_920).unwrap();
    FeedItemView {
        item: FeedItemRecord {
            id: id.to_owned(),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            author: None,
            published_at: Some(ts),
            fetched_at: ts,
            summary: None,
            tags: Vec::new(),
            read: false,
            saved: false,
            sources: Vec::new(),
        },
        domain: Some("example.com".to_owned()),
        interests: Vec::new(),
        muted_by: None,
        rank: 1.0,
        badges: Vec::new(),
    }
}

#[test]
fn b6_help_overlay_search_n_prev_and_esc() {
    let (mut model, now) = base_model();
    model.screen = Screen::Tasks;
    model.update(Message::Key(key(KeyCode::Char('?'))), now);
    assert!(matches!(model.overlay, Overlay::Help(_)));

    // `/` starts incremental search in help; searching "task" matches multiple entries.
    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    type_str(&mut model, "task", now);
    model.update(Message::Key(key(KeyCode::Enter)), now);

    let rendered = render_text(&model, 120, 40);
    assert!(
        rendered.contains("/task"),
        "help overlay should display active search `/task`, got:\n{rendered}"
    );

    let Overlay::Help(ref h1) = model.overlay else {
        panic!("expected help overlay");
    };
    let first_scroll = h1.scroll;

    // `n` jumps to next match, `N` jumps back.
    model.update(Message::Key(key(KeyCode::Char('n'))), now);
    let Overlay::Help(ref h2) = model.overlay else {
        panic!("expected help overlay");
    };
    let second_scroll = h2.scroll;
    assert_ne!(
        first_scroll, second_scroll,
        "`n` should jump to a different match in help"
    );

    model.update(Message::Key(shift_key('N')), now);
    let Overlay::Help(ref h3) = model.overlay else {
        panic!("expected help overlay");
    };
    assert_eq!(h3.scroll, first_scroll, "`N` should jump back");

    // First Esc clears search without closing help; second Esc closes help.
    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(
        matches!(model.overlay, Overlay::Help(_)),
        "first Esc should clear search before closing help"
    );
    let rendered_cleared = render_text(&model, 120, 40);
    assert!(
        !rendered_cleared.contains("/task"),
        "search bar should be cleared after first Esc"
    );

    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(
        matches!(model.overlay, Overlay::None),
        "second Esc should close help"
    );
}

#[test]
fn b6_feeds_items_and_sources_in_pane_search() {
    let (mut model, now) = base_model();
    model.screen = Screen::Feeds;
    model.feeds.pane = ReaderPane::Items;

    // > 10 sources and > 10 items
    model.feeds.sources = (0..12)
        .map(|i| ReaderSource::Source {
            id: format!("src-{i:02}"),
            key: format!("src-{i:02}"),
            label: format!("Feed Source {i:02}"),
        })
        .collect();
    model.feeds.source_counts = vec![1; 12];
    model.feeds.list = (0..15)
        .map(|i| {
            let title = if i == 11 || i == 13 {
                format!("Rust async deep dive #{i}")
            } else {
                format!("General article #{i}")
            };
            make_feed_item(&format!("id-{i:02}"), &title, "src-00")
        })
        .collect();

    // Search in Items pane
    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    type_str(&mut model, "rust async", now);
    model.update(Message::Key(key(KeyCode::Enter)), now);
    assert_eq!(model.feeds.item_idx, 11);

    model.update(Message::Key(key(KeyCode::Char('n'))), now);
    assert_eq!(model.feeds.item_idx, 13);

    model.update(Message::Key(shift_key('N')), now);
    assert_eq!(model.feeds.item_idx, 11);

    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(matches!(model.overlay, Overlay::None));

    // Search in Sources pane
    model.feeds.pane = ReaderPane::Sources;
    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    type_str(&mut model, "10", now);
    model.update(Message::Key(key(KeyCode::Enter)), now);
    assert_eq!(model.feeds.source_idx, 10);

    model.update(Message::Key(key(KeyCode::Esc)), now);
}

#[test]
fn b6_layout_editor_catalog_in_pane_search() {
    let (mut model, now) = base_model();
    model.screen = Screen::Home;
    model.update(Message::Key(key(KeyCode::Char('e'))), now);
    model.update(Message::Key(key(KeyCode::Char('a'))), now);

    let cat = catalog();
    let jira_idx = cat.iter().position(|e| e.kind == "jira").unwrap();

    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    type_str(&mut model, "jira", now);
    model.update(Message::Key(key(KeyCode::Enter)), now);

    let ed = model.home.editor.as_ref().expect("editor open");
    assert_eq!(ed.catalog, Some(jira_idx));

    // Esc clears search while keeping catalog open; second Esc closes catalog.
    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(model.home.editor.as_ref().unwrap().catalog.is_some());
    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(model.home.editor.as_ref().unwrap().catalog.is_none());
}

#[test]
fn b6_settings_workspaces_in_pane_search() {
    let (mut model, now) = base_model();
    let ts = Timestamp::from_second(1_797_325_920).unwrap();
    let mut workspaces = Vec::new();
    for i in 0..14 {
        let mut ws = Workspace::new(
            format!("ws-{i:02}"),
            format!("ws-{i:02}"),
            WorkspaceKind::Company,
            None,
            ts,
        )
        .unwrap();
        ws.id = WorkspaceId::new();
        workspaces.push(ws);
    }
    model.apply_snapshot(StoreSnapshot {
        workspaces,
        ..StoreSnapshot::default()
    });

    model.screen = Screen::Settings;
    model.home.settings.tab = SettingsTab::Workspaces;

    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    type_str(&mut model, "ws-11", now);
    model.update(Message::Key(key(KeyCode::Enter)), now);

    assert_eq!(model.home.settings.ws_row, 11);

    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert_eq!(model.screen, Screen::Settings);
}

#[test]
fn b6_home_slash_opens_global_fts_search_and_tasks_keeps_filter() {
    let (mut model, now) = base_model();
    model.screen = Screen::Home;

    let rendered = render_text(&model, 120, 40);
    assert!(
        rendered.contains("/ search"),
        "Home page strip should show `/ search` hint, got:\n{rendered}"
    );

    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    match &model.overlay {
        Overlay::CommandPalette(state) => {
            assert!(
                state.in_search_mode(),
                "Home `/` should open CommandPalette in global search mode"
            );
            assert_eq!(state.query, "/");
        }
        other => panic!("expected CommandPalette in search mode, got {other:?}"),
    }

    // Task list `/` still opens FilterTasks inline prompt.
    model.overlay = Overlay::None;
    model.screen = Screen::Tasks;
    model.update(Message::Key(key(KeyCode::Char('/'))), now);
    match &model.overlay {
        Overlay::InlinePrompt(p) => {
            assert_eq!(p.kind, InlinePromptKind::FilterTasks);
        }
        other => panic!("expected InlinePrompt(FilterTasks), got {other:?}"),
    }
}
