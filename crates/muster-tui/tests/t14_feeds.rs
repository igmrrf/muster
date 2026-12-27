//! Feeds reader screen (`6`), Home news widgets, readability cache, comment trees.
//!
//! Headless `Model::update` tests (reader panes, lazy article loads, comment picker, `s` / `a` /
//! `m` / `o` / `t`), worker tests against a temp SQLite and wiremock (cache hit without network,
//! non-blocking background refresh, mutes + `feeds.toml` save-back, read-later), and `insta`
//! snapshots of the Feeds screen and the News Home page. No live network: every endpoint is a
//! local wiremock server or a closed localhost port.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{FeedsConfig, MusterConfig};
use muster_feeds::{CommentNode, CommentThread, DiscussionKind, MuteKind, sync_config};
use muster_store::{FeedsRepo, NewFeedItem, Store, TasksRepo};
use muster_tui::feeds::worker::{
    FeedRequest, FeedResponse, FeedWorker, FeedWorkerConfig, LoadedArticle, NewsCache,
    RefreshSummary, StoreTarget,
};
use muster_tui::feeds::{ArticleState, CommentsLoad, ReaderPane, widget_key};
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, Message, Model, MotionEvent,
    Screen, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Offline message with the default keys.
const OFFLINE_HINT: &str = "Offline - press R to refresh when connected";

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

const NOW: &str = "2025-12-15T09:12:00Z";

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

/// Feeds config whose endpoints all point at `base` (a wiremock server or a closed port).
fn feeds_cfg(base: &str) -> FeedsConfig {
    let mut cfg = FeedsConfig::default();
    cfg.endpoints.hn_algolia = Some(base.to_owned());
    cfg.endpoints.hn_firebase = Some(base.to_owned());
    cfg.endpoints.lobsters = Some(base.to_owned());
    cfg.endpoints.devto = Some(base.to_owned());
    cfg.endpoints.github_web = Some(base.to_owned());
    cfg.endpoints.github_api = Some(base.to_owned());
    cfg.endpoints.arxiv = Some(base.to_owned());
    for f in &mut cfg.oss_news {
        f.url = f.url.replace("https://", &format!("{base}/oss/"));
    }
    cfg
}

const DEAD: &str = "http://127.0.0.1:9";

fn item(url: &str, title: &str, ext: &str, score: i64, pos: i64, hours_ago: i64) -> NewFeedItem {
    NewFeedItem {
        canonical_url: url.to_owned(),
        title: title.to_owned(),
        published_at: Some(
            ts(NOW)
                .checked_sub(jiff::SignedDuration::from_hours(hours_ago))
                .unwrap(),
        ),
        external_id: Some(ext.to_owned()),
        score: Some(score),
        comments_count: Some(score / 10),
        discussion_url: Some(format!("https://discuss.example/{ext}")),
        position: Some(pos),
        ..NewFeedItem::default()
    }
}

/// Seed a store with synthetic items: one item on HN + Lobsters (dedupe), an interest match,
/// a dev.to post, two trending repos and two OSS news posts.
fn seed(store: &mut Store, cfg: &FeedsConfig) {
    let now = ts(NOW);
    sync_config(store.connection_mut(), cfg, now).unwrap();
    let src = |store: &Store, key: &str| {
        FeedsRepo::get_source_by_key(store.connection(), key)
            .unwrap()
            .unwrap()
            .id
    };
    let hn = src(store, "hn:top");
    let lob = src(store, "lobsters:hottest");
    let dev = src(store, "devto:top");
    let gh = src(store, "github_trending:daily");
    let rss = FeedsRepo::list_sources(store.connection())
        .unwrap()
        .into_iter()
        .find(|s| s.fetcher == "rss")
        .unwrap()
        .id;
    let c = store.connection_mut();
    FeedsRepo::upsert_items(
        c,
        &hn,
        &[
            item(
                "https://github.com/acme/widget",
                "Widget: a fast terminal UI toolkit",
                "41000001",
                412,
                0,
                3,
            ),
            item(
                "https://blog.example/on-device-ai",
                "On-device AI inference on a laptop",
                "41000002",
                180,
                1,
                5,
            ),
            item(
                "https://spam.example/crypto",
                "Crypto moonshot weekly",
                "41000003",
                20,
                2,
                1,
            ),
        ],
        now,
    )
    .unwrap();
    FeedsRepo::upsert_items(
        c,
        &lob,
        &[
            item(
                "https://github.com/acme/widget",
                "Widget: a fast terminal UI toolkit",
                "wdg2aa",
                45,
                0,
                4,
            ),
            item(
                "https://notes.example/rails-email",
                "Rails email delivery in practice",
                "rls9bb",
                12,
                1,
                8,
            ),
        ],
        now,
    )
    .unwrap();
    FeedsRepo::upsert_items(
        c,
        &dev,
        &[item(
            "https://dev.example/tui-layouts",
            "Building TUI layouts with constraints",
            "77",
            33,
            0,
            20,
        )],
        now,
    )
    .unwrap();
    FeedsRepo::upsert_items(
        c,
        &gh,
        &[
            item(
                "https://github.com/acme/widget",
                "acme/widget",
                "acme/widget",
                120,
                0,
                0,
            ),
            item(
                "https://github.com/sample/termdraw",
                "sample/termdraw",
                "sample/termdraw",
                80,
                1,
                0,
            ),
        ],
        now,
    )
    .unwrap();
    FeedsRepo::upsert_items(
        c,
        &rss,
        &[
            NewFeedItem {
                score: None,
                comments_count: None,
                discussion_url: None,
                ..item(
                    "https://news.example/rust-1-99",
                    "Rust 1.99 is out",
                    "r199",
                    0,
                    0,
                    30,
                )
            },
            NewFeedItem {
                score: None,
                comments_count: None,
                discussion_url: None,
                ..item(
                    "https://news.example/async-closures",
                    "Async closures in depth",
                    "ac1",
                    0,
                    1,
                    50,
                )
            },
        ],
        now,
    )
    .unwrap();
}

fn load_cache(store: &Store) -> NewsCache {
    let c = store.connection();
    NewsCache {
        items: FeedsRepo::list_items(c, None).unwrap(),
        sources: FeedsRepo::list_sources(c).unwrap(),
        mutes: FeedsRepo::list_mutes(c).unwrap(),
    }
}

fn base_model(preset: UiPreset, theme: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    cfg.feeds = feeds_cfg(DEAD);
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();
    model.reference_now = Some(ts(NOW));
    model.calendar.tz = jiff::tz::TimeZone::UTC;
    model
}

/// Model with the seeded cache applied (as the worker's `LoadCache` would deliver it).
fn fixture(preset: UiPreset, theme: &str) -> Model {
    let mut model = base_model(preset, theme);
    let mut store = Store::open_in_memory().unwrap();
    seed(&mut store, &model.config.feeds.clone());
    let cache = load_cache(&store);
    // One item read, one saved, for the dot / saved markers.
    let mut cache = cache;
    for i in &mut cache.items {
        if i.title.starts_with("Rails") {
            i.read = true;
        }
        if i.title.starts_with("Async closures") {
            i.saved = true;
        }
    }
    model.apply_feed_response(FeedResponse::Cache(Ok(Box::new(cache))), Instant::now());
    model.dirty = false;
    model
}

fn feed_cmds(cmds: &[EffectCmd]) -> Vec<FeedRequest> {
    cmds.iter()
        .filter_map(|c| match c {
            EffectCmd::Feed(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn press(m: &mut Model, ev: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(ev), Instant::now())
}

// ---------------------------------------------------------------------------
// Home news widgets from the cache
// ---------------------------------------------------------------------------

#[test]
fn ac4_merged_feed_widget_dedupes_with_combined_and_interest_badges() {
    let m = fixture(UiPreset::Rail, "dusk");
    let feed_w = m.config.home.page[1].widget[1].clone();
    assert_eq!(feed_w.kind, "feed");
    let rows = &m.feeds.widget_views[&widget_key(&feed_w)];
    let widget_rows: Vec<&str> = rows.iter().map(|r| r.item.title.as_str()).collect();
    assert_eq!(
        widget_rows
            .iter()
            .filter(|t| t.starts_with("Widget:"))
            .count(),
        1,
        "the HN + Lobsters item is one row: {widget_rows:?}"
    );
    let widget = rows
        .iter()
        .find(|r| r.item.title.starts_with("Widget:"))
        .unwrap();
    assert_eq!(
        widget.badge_line(),
        "HN 412 · Lobsters 45 · GH Trending 120"
    );
    let ai = rows.iter().find(|r| r.item.title.contains("AI")).unwrap();
    assert_eq!(ai.interests, vec!["ai".to_owned()]);
    let rails = rows
        .iter()
        .find(|r| r.item.title.starts_with("Rails"))
        .unwrap();
    assert!(rails.interests.is_empty(), "ai must not match rails/email");
    // Ranked: interest and multi-source boosts lead; plain single-source items follow.
    assert_eq!(
        rows[0].item.title, "On-device AI inference on a laptop",
        "{widget_rows:?}"
    );
    assert!(rows[1].item.title.starts_with("Widget:"), "{widget_rows:?}");

    let oss = m.config.home.page[1].widget[2].clone();
    let oss_rows = &m.feeds.widget_views[&widget_key(&oss)];
    assert_eq!(
        oss_rows
            .iter()
            .map(|r| r.item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Rust 1.99 is out", "Async closures in depth"],
        "oss_news is newest first"
    );
    let trending = m.config.home.page[1].widget[3].clone();
    assert_eq!(m.feeds.widget_views[&widget_key(&trending)].len(), 2);
}

#[test]
fn ac1_news_page_renders_cached_rows_with_unread_dot_and_badges() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key(']'));
    let screen = render(&m, 200, 60);
    assert!(
        screen.contains("● Widget: a fast terminal UI toolkit"),
        "{screen}"
    );
    assert!(screen.contains("HN 412 · Lobsters 45"), "{screen}");
    assert!(screen.contains("✦ ai"), "{screen}");
    assert!(
        screen.contains("  Rails email delivery"),
        "read item has no dot: {screen}"
    );
    assert!(!screen.contains("Loading cached items"), "{screen}");
    assert!(!screen.to_lowercase().contains("error"), "{screen}");
}

#[test]
fn ac1_offline_shows_hint_and_keeps_cached_items_never_an_error() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_feeds(None);
    press(&mut m, key(']'));
    m.update(
        Message::Feed(FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 4,
            failed: 4,
            offline: true,
            errors: vec![(
                "Hacker News".into(),
                "network error: connection refused".into(),
            )],
            ..RefreshSummary::default()
        }))),
        Instant::now(),
    );
    let screen = render(&m, 120, 40);
    assert!(screen.contains(OFFLINE_HINT), "{screen}");
    assert!(
        screen.contains("Widget: a fast terminal UI toolkit"),
        "cached rows kept: {screen}"
    );
    assert!(
        !screen.contains("connection refused"),
        "no error banner: {screen}"
    );
    assert!(m.toasts.is_empty(), "silent for a background refresh");

    // Empty cache (sources configured, no items yet) + offline: hint only. (A cache without any
    // source is the "no sources in feeds.toml" case instead: see r1_4_*.)
    let mut empty = base_model(UiPreset::Rail, "dusk");
    let mut store = Store::open_in_memory().unwrap();
    sync_config(store.connection_mut(), &empty.config.feeds.clone(), ts(NOW)).unwrap();
    empty.apply_feed_response(
        FeedResponse::Cache(Ok(Box::new(load_cache(&store)))),
        Instant::now(),
    );
    empty.apply_feed_response(
        FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 3,
            failed: 3,
            offline: true,
            ..RefreshSummary::default()
        })),
        Instant::now(),
    );
    press(&mut empty, key(']'));
    let screen = render(&empty, 120, 40);
    assert!(screen.contains(OFFLINE_HINT), "{screen}");
}

#[test]
fn ac1_first_home_visit_schedules_one_background_refresh() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    let t0 = Instant::now();
    assert!(
        feed_cmds(&m.update(Message::Tick(t0), t0)).is_empty(),
        "no worker attached: nothing scheduled"
    );
    m.init_feeds(None);
    let cmds = feed_cmds(&m.update(Message::Tick(t0), t0));
    assert!(
        matches!(
            cmds.as_slice(),
            [FeedRequest::Refresh {
                mode: muster_feeds::RefreshMode::Due,
                source_ids: None
            }]
        ),
        "{cmds:?}"
    );
    assert!(m.feeds.refreshing);
    let again = feed_cmds(&m.update(Message::Tick(t0), t0 + Duration::from_millis(60)));
    assert!(again.is_empty(), "one refresh in flight at a time");
    let manual = feed_cmds(&press(&mut m, key('R')));
    assert!(
        manual.is_empty(),
        "R while refreshing does not start a second poll"
    );
    assert!(
        m.feeds.manual_refresh,
        "the running refresh's outcome is reported"
    );

    // New items fade in on Home (the motion engine honours `animations`).
    let cmds = m.update(
        Message::Feed(FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 1,
            inserted: 2,
            new_item_ids: vec![m.feeds.list[0].item.id.clone()],
            ..RefreshSummary::default()
        }))),
        Instant::now(),
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::TriggerMotion(MotionEvent::NewsRefresh))),
        "{cmds:?}"
    );
    assert!(!m.feeds.refreshing);
}

#[test]
fn ac1_home_news_widget_keys_act_on_the_selected_row() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key(']'));
    // Focus the merged feed widget (reading order: digest, feed, ...).
    press(&mut m, code(KeyCode::Tab));
    assert_eq!(m.focused_widget().unwrap().kind, "feed");
    press(&mut m, key('j'));
    assert_eq!(m.feeds.widget_cursor, 1);
    let target = m.feed_target().unwrap();
    let cmds = press(&mut m, key('o'));
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::OpenUrl(u) if *u == target.item.canonical_url)),
        "{cmds:?}"
    );
    let cmds = press(&mut m, key('s'));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::SetSaved { saved: true, .. }]
    ));
    // `enter` opens the item in the reader and lazily loads it.
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Feeds);
    assert_eq!(m.feeds.selected().unwrap().item.id, target.item.id);
    assert!(feed_cmds(&cmds).iter().any(
        |r| matches!(r, FeedRequest::OpenArticle { item_id, .. } if *item_id == target.item.id)
    ));
}

// ---------------------------------------------------------------------------
// Reader screen
// ---------------------------------------------------------------------------

#[test]
fn ac2_reader_panes_lazy_article_and_inline_failures() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    assert_eq!(m.screen, Screen::Feeds);
    assert_eq!(m.feeds.pane, ReaderPane::Items);
    assert_eq!(
        m.feeds.sort(),
        muster_feeds::view::FeedSort::Ranked,
        "merged = Ranked"
    );
    // Moving the selection never fetches.
    let cmds = press(&mut m, key('j'));
    assert!(feed_cmds(&cmds).is_empty());
    let id = m.feeds.selected().unwrap().item.id.clone();
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert_eq!(
        feed_cmds(&cmds)
            .into_iter()
            .filter(|r| matches!(r, FeedRequest::OpenArticle { .. }))
            .count(),
        1
    );
    assert_eq!(m.feeds.articles[&id], ArticleState::Loading);
    assert_eq!(m.feeds.pane, ReaderPane::Preview);
    let screen = render(&m, 160, 40);
    assert!(screen.contains("Loading article"), "{screen}");

    m.update(
        Message::Feed(FeedResponse::Article {
            item_id: id.clone(),
            result: Err("http 404 from https://blog.example/on-device-ai".into()),
        }),
        Instant::now(),
    );
    let screen = render(&m, 160, 40);
    assert!(
        screen.contains("Couldn't load the article: http 404"),
        "{screen}"
    );
    assert!(screen.contains("Link: https://"), "{screen}");

    // Retry after a failure, then a success is cached in memory: no third request.
    press(&mut m, code(KeyCode::Esc));
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert_eq!(
        feed_cmds(&cmds)
            .iter()
            .filter(|r| matches!(r, FeedRequest::OpenArticle { .. }))
            .count(),
        1
    );
    m.update(
        Message::Feed(FeedResponse::Article {
            item_id: id.clone(),
            result: Ok(LoadedArticle {
                markdown: "# On-device AI\n\nRunning **models** locally.\n\n- fast\n- private"
                    .into(),
                from_cache: false,
            }),
        }),
        Instant::now(),
    );
    press(&mut m, code(KeyCode::Esc));
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(
        !feed_cmds(&cmds)
            .iter()
            .any(|r| matches!(r, FeedRequest::OpenArticle { .. })),
        "already loaded"
    );
    let screen = render(&m, 160, 40);
    assert!(screen.contains("Running models locally."), "{screen}");
    assert!(screen.contains("• fast"), "{screen}");
}

#[test]
fn ac2_comments_picker_for_two_discussions_and_contained_failure() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    // Select the HN + Lobsters item.
    m.feeds.item_idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Widget:"))
        .unwrap();
    let cmds = press(&mut m, key('c'));
    assert!(feed_cmds(&cmds).is_empty());
    let picker = m.feeds.picker.clone().unwrap();
    assert_eq!(
        picker.options.iter().map(|d| d.kind).collect::<Vec<_>>(),
        vec![DiscussionKind::Hn, DiscussionKind::Lobsters]
    );
    let screen = render(&m, 120, 40);
    assert!(screen.contains("Open discussion"), "{screen}");
    assert!(screen.contains("HN · 41 comments"), "{screen}");
    press(&mut m, key('j'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    let reqs = feed_cmds(&cmds);
    assert!(
        matches!(reqs.as_slice(), [FeedRequest::LoadComments { discussion, .. }] if discussion.kind == DiscussionKind::Lobsters && discussion.id == "wdg2aa"),
        "{reqs:?}"
    );
    let id = m.feeds.selected().unwrap().item.id.clone();
    m.update(
        Message::Feed(FeedResponse::Comments {
            item_id: id.clone(),
            result: Err("http 500 from lobsters".into()),
        }),
        Instant::now(),
    );
    let screen = render(&m, 160, 40);
    assert!(
        screen.contains("Couldn't load comments: http 500"),
        "{screen}"
    );
    assert!(
        screen.contains("Widget: a fast terminal UI toolkit"),
        "items pane intact: {screen}"
    );

    // Single-discussion item opens directly; a ready thread renders as a tree.
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, code(KeyCode::Esc));
    m.feeds.item_idx = 0; // the AI item: HN only
    let cmds = press(&mut m, key('c'));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::LoadComments { discussion, .. }] if discussion.kind == DiscussionKind::Hn
    ));
    let id = m.feeds.selected().unwrap().item.id.clone();
    m.update(
        Message::Feed(FeedResponse::Comments {
            item_id: id,
            result: Ok(Box::new(thread())),
        }),
        Instant::now(),
    );
    assert!(matches!(
        m.feeds.comments.as_ref().unwrap().load,
        CommentsLoad::Ready(_)
    ));
    let screen = render(&m, 160, 40);
    assert!(screen.contains("quiet_otter"), "{screen}");
    assert!(
        screen.contains("│ amber_finch"),
        "nested reply is indented: {screen}"
    );
}

fn thread() -> CommentThread {
    CommentThread {
        kind: DiscussionKind::Hn,
        title: "On-device AI inference on a laptop".into(),
        url: Some("https://discuss.example/41000002".into()),
        comments: vec![
            CommentNode {
                author: Some("quiet_otter".into()),
                text: "Quantised models run fine on 16 GB.\n\nTried three of them.".into(),
                depth: 0,
                score: None,
                time: Some(ts("2025-12-15T07:00:00Z")),
            },
            CommentNode {
                author: Some("amber_finch".into()),
                text: "Which runtime did you use?".into(),
                depth: 1,
                score: None,
                time: Some(ts("2025-12-15T08:30:00Z")),
            },
            CommentNode {
                author: Some("grey_lark".into()),
                text: "Battery life is the real limit.".into(),
                depth: 0,
                score: None,
                time: Some(ts("2025-12-15T09:00:00Z")),
            },
        ],
    }
}

#[test]
fn ac3_sources_sort_toggle_save_task_and_mute_picker() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    // `t` toggles Ranked ↔ Newest.
    press(&mut m, key('t'));
    assert_eq!(m.feeds.sort(), muster_feeds::view::FeedSort::Newest);
    // Sources pane: Saved queue, then a single source defaults to Newest.
    press(&mut m, key('h'));
    assert_eq!(m.feeds.pane, ReaderPane::Sources);
    press(&mut m, key('j'));
    assert_eq!(m.feeds.current_source().label(), "Read later");
    assert_eq!(
        m.feeds
            .list
            .iter()
            .map(|v| v.item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Async closures in depth"]
    );
    press(&mut m, key('j'));
    assert_eq!(m.feeds.current_source().label(), "HN top");
    assert_eq!(
        m.feeds.sort(),
        muster_feeds::view::FeedSort::Newest,
        "single source = Newest"
    );
    assert_eq!(m.feeds.list[0].item.title, "Crypto moonshot weekly");
    press(&mut m, key('l'));

    // `s` → read-later (optimistic + worker request).
    let cmds = press(&mut m, key('s'));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::SetSaved { saved: true, .. }]
    ));
    assert!(m.feeds.list[0].item.saved);

    // `a` → reading task through the DB worker.
    let cmds = press(&mut m, key('a'));
    assert!(
        cmds.iter().any(|c| matches!(c, EffectCmd::Db(DbRequest::CreateReadingTask(r)) if r.title == "Crypto moonshot weekly" && r.url == "https://spam.example/crypto")),
        "{cmds:?}"
    );

    // `m` → picker pre-filled with the selected source, the domain and an editable keyword.
    press(&mut m, key('k')); // back to the HN row selection list (items pane: k is move up)
    m.feeds.item_idx = 0;
    press(&mut m, key('m'));
    let p = m.feeds.mute.clone().unwrap();
    assert_eq!(p.source.as_ref().unwrap().0, "hn:top");
    assert_eq!(p.domain.as_deref(), Some("spam.example"));
    assert_eq!(p.cursor, 1, "domain row preselected");
    let screen = render(&m, 120, 40);
    assert!(screen.contains("spam.example"), "{screen}");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::AddMute { kind: MuteKind::Domain, pattern }] if pattern == "spam.example"
    ));
    // Saved items are exempt; this one was saved above, so unsave first to check hiding.
    assert!(
        m.feeds
            .list
            .iter()
            .any(|v| v.item.title == "Crypto moonshot weekly"),
        "saved item stays visible despite the mute"
    );
    m.apply_feed_response(
        FeedResponse::MuteAdded {
            rule: "domain spam.example".into(),
            result: Ok(true),
        },
        Instant::now(),
    );
    let screen = render(&m, 120, 40);
    assert!(screen.contains("Save this rule to feeds.toml?"), "{screen}");
    let cmds = press(&mut m, key('y'));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::ExportConfig]
    ));
    assert!(m.feeds.mute.is_none());
}

#[test]
fn ac3_mute_hides_unsaved_item_immediately_keyword_editable() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    let idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Crypto"))
        .unwrap();
    m.feeds.item_idx = idx;
    press(&mut m, key('m'));
    press(&mut m, code(KeyCode::Down));
    for _ in 0..10 {
        press(&mut m, code(KeyCode::Backspace));
    }
    for c in "moonshot".chars() {
        press(&mut m, key(c));
    }
    assert_eq!(m.feeds.mute.as_ref().unwrap().keyword, "moonshot");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(matches!(
        feed_cmds(&cmds).as_slice(),
        [FeedRequest::AddMute { kind: MuteKind::Keyword, pattern }] if pattern == "moonshot"
    ));
    assert!(
        !m.feeds
            .list
            .iter()
            .any(|v| v.item.title.starts_with("Crypto")),
        "muted at once"
    );
    assert!(
        m.feeds
            .list
            .iter()
            .any(|v| v.item.title == "Async closures in depth"),
        "saved items untouched"
    );
    // `n` keeps the rule in SQLite only.
    m.apply_feed_response(
        FeedResponse::MuteAdded {
            rule: "keyword moonshot".into(),
            result: Ok(true),
        },
        Instant::now(),
    );
    let cmds = press(&mut m, key('n'));
    assert!(feed_cmds(&cmds).is_empty());
}

// ---------------------------------------------------------------------------
// Worker: temp SQLite + wiremock
// ---------------------------------------------------------------------------

fn worker_for(db: &Path, cfg: FeedsConfig, feeds_file: Option<&Path>) -> FeedWorker {
    let mut wc = FeedWorkerConfig::new(db.to_path_buf(), cfg, feeds_file.map(Path::to_path_buf));
    wc.refresh_policy.retries = 0;
    wc.refresh_policy.host_min_interval = Duration::ZERO;
    wc.reader_policy.retries = 0;
    wc.reader_policy.host_min_interval = Duration::ZERO;
    wc.store = StoreTarget::Path(db.to_path_buf());
    FeedWorker::spawn(wc)
}

fn wait_for(
    w: &FeedWorker,
    timeout: Duration,
    mut pred: impl FnMut(&FeedResponse) -> bool,
) -> (FeedResponse, Vec<FeedResponse>) {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = w
            .recv_timeout(left)
            .unwrap_or_else(|| panic!("timed out; saw {seen:?}"));
        if pred(&r) {
            return (r, seen);
        }
        seen.push(r);
    }
}

#[test]
fn v2_seeded_sqlite_maps_to_widgets_through_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let cfg = feeds_cfg(DEAD);
    {
        let mut store = Store::open(&db).unwrap();
        seed(&mut store, &cfg);
    }
    let w = worker_for(&db, cfg.clone(), None);
    let started = Instant::now();
    w.send(FeedRequest::LoadCache);
    let (resp, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::Cache(_))
    });
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "cache load is local"
    );
    let mut m = base_model(UiPreset::Rail, "dusk");
    m.config.feeds = cfg;
    m.apply_feed_response(resp, Instant::now());
    let feed_w = m.config.home.page[1].widget[1].clone();
    let rows = &m.feeds.widget_views[&widget_key(&feed_w)];
    let widget = rows
        .iter()
        .find(|r| r.item.title.starts_with("Widget:"))
        .unwrap();
    assert_eq!(
        widget.badge_line(),
        "HN 412 · Lobsters 45 · GH Trending 120"
    );
    assert!(
        rows.iter().all(|r| !r.item.read),
        "fresh rows are unread (dot)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_background_refresh_never_blocks_render_or_cache_reads() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"hits":[{"objectID":"51000001","title":"Slow but steady","url":"https://slow.example/post","points":7,"num_comments":1,"created_at":"2025-12-15T08:00:00Z","author":"sample_dev"}]}"#)
                .set_delay(Duration::from_millis(1500)),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let mut cfg = feeds_cfg(&server.uri());
    cfg.aggregators = vec!["hn:top".into()];
    cfg.github_trending.enabled = false;
    cfg.oss_news.clear();
    let w = worker_for(&db, cfg.clone(), None);

    let mut m = base_model(UiPreset::Rail, "dusk");
    m.config.feeds = cfg;
    m.init_feeds(None);
    w.send(FeedRequest::LoadCache);
    let now = Instant::now();
    let cmds = m.update(Message::Tick(now), now);
    let reqs = feed_cmds(&cmds);
    assert_eq!(reqs.len(), 1);
    let sent = Instant::now();
    for r in reqs {
        w.send(r);
    }
    // The UI keeps rendering while the fetch is in flight.
    press(&mut m, key(']'));
    let t = Instant::now();
    let screen = render(&m, 120, 40);
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "render is not blocked"
    );
    assert!(screen.contains("Feed"), "{screen}");
    // A cache read queued after the refresh is answered before the slow fetch finishes.
    w.send(FeedRequest::LoadCache);
    let (first, _) = tokio::task::block_in_place(|| {
        wait_for(&w, Duration::from_secs(5), |r| {
            matches!(r, FeedResponse::Cache(_) | FeedResponse::Refreshed(_))
        })
    });
    assert!(matches!(first, FeedResponse::Cache(Ok(_))));
    assert!(
        sent.elapsed() < Duration::from_millis(1400),
        "cache answered while fetch pending"
    );
    m.apply_feed_response(first, Instant::now());
    let (refreshed, _) = tokio::task::block_in_place(|| {
        wait_for(&w, Duration::from_secs(10), |r| {
            matches!(r, FeedResponse::Refreshed(_))
        })
    });
    assert!(sent.elapsed() >= Duration::from_millis(1400));
    match &refreshed {
        FeedResponse::Refreshed(Ok(s)) => {
            assert_eq!(s.inserted, 1);
            assert_eq!(s.new_item_ids.len(), 1);
            assert!(!s.offline);
        }
        other => panic!("{other:?}"),
    }
    let cmds = m.apply_feed_response(refreshed, Instant::now());
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::TriggerMotion(MotionEvent::NewsRefresh)))
    );
    let (cache, _) = tokio::task::block_in_place(|| {
        wait_for(&w, Duration::from_secs(5), |r| {
            matches!(r, FeedResponse::Cache(_))
        })
    });
    m.apply_feed_response(cache, Instant::now());
    let screen = render(&m, 120, 40);
    assert!(screen.contains("● Slow but steady"), "{screen}");
}

#[test]
fn v2_offline_refresh_reports_offline_and_keeps_cache() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let mut cfg = feeds_cfg(DEAD);
    cfg.github_trending.enabled = false;
    cfg.oss_news.clear();
    {
        let mut store = Store::open(&db).unwrap();
        sync_config(store.connection_mut(), &cfg, ts(NOW)).unwrap();
        let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
            .unwrap()
            .unwrap()
            .id;
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item(
                "https://blog.example/kept",
                "Kept while offline",
                "1",
                5,
                0,
                1,
            )],
            ts(NOW),
        )
        .unwrap();
    }
    let w = worker_for(&db, cfg, None);
    w.send(FeedRequest::Refresh {
        mode: muster_feeds::RefreshMode::Manual,
        source_ids: None,
    });
    let (r, _) = wait_for(&w, Duration::from_secs(20), |r| {
        matches!(r, FeedResponse::Refreshed(_))
    });
    match r {
        FeedResponse::Refreshed(Ok(s)) => {
            assert!(s.offline, "{s:?}");
            assert_eq!(s.failed, s.attempted);
        }
        other => panic!("{other:?}"),
    }
    let (c, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::Cache(_))
    });
    match c {
        FeedResponse::Cache(Ok(cache)) => assert_eq!(cache.items.len(), 1),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_article_cached_on_first_open_and_served_without_network() {
    let server = MockServer::start().await;
    Mock::given(path("/post"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("<html><head><title>T</title></head><body><article><h1>Cached post</h1><p>Body text that is long enough to count as an article body here.</p></article></body></html>", "text/html"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let cfg = feeds_cfg(DEAD);
    let id = {
        let mut store = Store::open(&db).unwrap();
        sync_config(store.connection_mut(), &cfg, ts(NOW)).unwrap();
        let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
            .unwrap()
            .unwrap()
            .id;
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item(
                &format!("{}/post", server.uri()),
                "Cached post",
                "9",
                1,
                0,
                1,
            )],
            Timestamp::now(),
        )
        .unwrap();
        FeedsRepo::list_items(store.connection(), None).unwrap()[0]
            .id
            .clone()
    };
    let w = worker_for(&db, cfg, None);
    for expect_cache in [false, true] {
        w.send(FeedRequest::OpenArticle {
            item_id: id.clone(),
            url: format!("{}/post", server.uri()),
        });
        let (r, _) = tokio::task::block_in_place(|| {
            wait_for(&w, Duration::from_secs(5), |r| {
                matches!(r, FeedResponse::Article { .. })
            })
        });
        match r {
            FeedResponse::Article { result: Ok(a), .. } => {
                assert_eq!(a.from_cache, expect_cache);
                assert!(a.markdown.contains("Body text"), "{}", a.markdown);
            }
            other => panic!("{other:?}"),
        }
    }
    server.verify().await;
    let store = Store::open(&db).unwrap();
    assert!(FeedsRepo::has_readability_row(store.connection(), &id).unwrap());
}

#[test]
fn v1_worker_save_mute_and_feeds_toml_save_back_keeps_comments() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let feeds_file = dir.path().join("feeds.toml");
    let text = "# My feeds\ninterests = [\"ai\", \"tui\"] # what I care about\n\n# Aggregators I read\naggregators = [\"hn:top\"]\n\n[github_trending]\nenabled = false\n\n[endpoints]\nhn_algolia = \"http://127.0.0.1:9\"\n";
    std::fs::write(&feeds_file, text).unwrap();
    let mut cfg = FeedsConfig::parse_toml(text, "feeds.toml").unwrap();
    cfg.oss_news.clear();
    let id = {
        let mut store = Store::open(&db).unwrap();
        sync_config(store.connection_mut(), &cfg, ts(NOW)).unwrap();
        let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
            .unwrap()
            .unwrap()
            .id;
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[
                item("https://spam.example/a", "Spammy story", "1", 5, 0, 1),
                item("https://spam.example/b", "Saved spammy story", "2", 5, 1, 1),
            ],
            ts(NOW),
        )
        .unwrap();
        FeedsRepo::list_items(store.connection(), None)
            .unwrap()
            .into_iter()
            .find(|i| i.title.starts_with("Saved"))
            .unwrap()
            .id
    };
    let w = worker_for(&db, cfg, Some(&feeds_file));
    w.send(FeedRequest::SetSaved {
        item_id: id.clone(),
        saved: true,
    });
    let (r, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::Saved { .. })
    });
    assert!(matches!(
        r,
        FeedResponse::Saved {
            result: Ok(()),
            saved: true,
            ..
        }
    ));
    w.send(FeedRequest::AddMute {
        kind: MuteKind::Domain,
        pattern: "https://www.spam.example/x".into(),
    });
    let (r, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::MuteAdded { .. })
    });
    assert!(
        matches!(&r, FeedResponse::MuteAdded { rule, result: Ok(true) } if rule == "domain spam.example"),
        "{r:?}"
    );
    let (c, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::Cache(_))
    });
    let mut m = base_model(UiPreset::Rail, "dusk");
    m.apply_feed_response(c, Instant::now());
    press(&mut m, key('6'));
    assert_eq!(
        m.feeds
            .list
            .iter()
            .map(|v| v.item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Saved spammy story"],
        "muted domain hides the unsaved item, saved one stays"
    );
    w.send(FeedRequest::ExportConfig);
    let (r, _) = wait_for(&w, Duration::from_secs(5), |r| {
        matches!(r, FeedResponse::ConfigExported(_))
    });
    assert!(matches!(r, FeedResponse::ConfigExported(Ok(_))), "{r:?}");
    let after = std::fs::read_to_string(&feeds_file).unwrap();
    for comment in ["# My feeds", "# what I care about", "# Aggregators I read"] {
        assert!(after.contains(comment), "{comment} kept:\n{after}");
    }
    assert!(after.contains("spam.example"), "{after}");
    let parsed = FeedsConfig::parse_toml(&after, "feeds.toml").unwrap();
    assert!(
        parsed
            .mute
            .iter()
            .any(|r| r.kind == "domain" && r.value == "spam.example")
    );

    let store = Store::open(&db).unwrap();
    let saved = FeedsRepo::get_item(store.connection(), &id).unwrap();
    assert!(saved.saved);
}

#[test]
fn v1_reading_task_has_title_link_and_reading_tag() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    let db = DbWorker::spawn_path(db_path.clone()).unwrap();
    db.send(DbRequest::CreateReadingTask(
        muster_tui::feeds::task_db::ReadingTaskRequest {
            title: "Widget: a fast terminal UI toolkit".into(),
            url: "https://github.com/acme/widget".into(),
            context: muster_core::Context::All,
            urgency_config: muster_core::UrgencyConfig::default(),
        },
    ));
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        matches!(&resp, DbResponse::MutationApplied { summary, .. } if summary.contains("Read: Widget")),
        "{resp:?}"
    );
    db.send(DbRequest::Shutdown);
    let store = Store::open(&db_path).unwrap();
    let tasks = TasksRepo::list(store.connection(), &muster_store::TaskFilter::default()).unwrap();
    let t = tasks
        .iter()
        .find(|t| t.title == "Read: Widget: a fast terminal UI toolkit")
        .unwrap();
    assert_eq!(t.description, "https://github.com/acme/widget");
    assert_eq!(
        t.external_ref.as_ref().and_then(|r| r.url.as_deref()),
        Some("https://github.com/acme/widget")
    );
    let tags = muster_store::TagsRepo::list(store.connection()).unwrap();
    let reading = tags.iter().find(|tg| tg.name == "reading").unwrap();
    assert!(t.tags.contains(&reading.id));
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];

fn with_article(mut m: Model) -> Model {
    press(&mut m, key('6'));
    m.feeds.item_idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Widget:"))
        .unwrap();
    let id = m.feeds.selected().unwrap().item.id.clone();
    m.feeds.articles.insert(
        id,
        ArticleState::Ready(LoadedArticle {
            markdown: "# Widget: a fast terminal UI toolkit\n\nWidget is a **ground-up rewrite** of the toolkit with a [layout guide](https://blog.example/docs).\n\n## What changed\n\n- Constraint-based layout\n- Faster diffing\n\n> Small, fast, boring.\n\n```\nwidget::run(app)?;\n```\n\n![Widget demo](https://blog.example/demo.png)".into(),
            from_cache: true,
        }),
    );
    m.dirty = false;
    m
}

#[test]
fn snapshot_feeds_screen() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let m = with_article(fixture(UiPreset::Rail, theme));
            insta::assert_snapshot!(
                format!("feeds_items_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
            let mut m = m;
            press(&mut m, code(KeyCode::Enter));
            insta::assert_snapshot!(
                format!("feeds_article_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}

#[test]
fn snapshot_feeds_states() {
    // Empty cache, offline.
    let mut m = base_model(UiPreset::Rail, "dusk");
    m.apply_feed_response(FeedResponse::Cache(Ok(Box::default())), Instant::now());
    m.apply_feed_response(
        FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 3,
            failed: 3,
            offline: true,
            ..RefreshSummary::default()
        })),
        Instant::now(),
    );
    press(&mut m, key('6'));
    insta::assert_snapshot!(
        "feeds_empty_offline_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    // Comments tree, picker and mute picker.
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    // The HN + Lobsters item, so `c` opens the picker (not a single thread).
    m.feeds.item_idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Widget:"))
        .unwrap();
    press(&mut m, key('c'));
    let picker = render(&m, 120, 40);
    assert!(m.feeds.picker.is_some(), "picker open");
    assert!(picker.contains("Open discussion"), "{picker}");
    assert!(!picker.contains("Loading HN comments"), "{picker}");
    insta::assert_snapshot!(
        "feeds_discussion_picker_120x40_dusk",
        muster_tui::snapshot::styled(picker)
    );
    press(&mut m, code(KeyCode::Enter));
    let id = m.feeds.selected().unwrap().item.id.clone();
    m.apply_feed_response(
        FeedResponse::Comments {
            item_id: id,
            result: Ok(Box::new(thread())),
        },
        Instant::now(),
    );
    insta::assert_snapshot!(
        "feeds_comments_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    insta::assert_snapshot!(
        "feeds_comments_80x24_light",
        muster_tui::snapshot::styled({
            let mut l = m.clone();
            l.theme = muster_tui::Theme::load("light", None, ColorCapability::TrueColor);
            render(&l, 80, 24)
        })
    );
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, key('m'));
    insta::assert_snapshot!(
        "feeds_mute_picker_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
}

#[test]
fn snapshot_home_news_page() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let mut m = fixture(UiPreset::Rail, theme);
            press(&mut m, key(']'));
            insta::assert_snapshot!(
                format!("home_news_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key(']'));
    m.apply_feed_response(
        FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 3,
            failed: 3,
            offline: true,
            ..RefreshSummary::default()
        })),
        Instant::now(),
    );
    insta::assert_snapshot!(
        "home_news_offline_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let mut m = base_model(UiPreset::Rail, "dusk");
    m.apply_feed_response(FeedResponse::Cache(Ok(Box::default())), Instant::now());
    press(&mut m, key(']'));
    insta::assert_snapshot!(
        "home_news_empty_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let mut m = fixture(UiPreset::Bento, "dusk");
    press(&mut m, key(']'));
    insta::assert_snapshot!(
        "home_news_bento_200x60_dusk",
        muster_tui::snapshot::styled(render(&m, 200, 60))
    );
}

// ---------------------------------------------------------------------------
// Inline images, mute-aware counts, unconfigured widgets offline
// ---------------------------------------------------------------------------

const DEMO_PNG: &str = "https://blog.example/demo.png";

/// Synthetic gradient PNG (no fixture file, no network).
fn gradient_png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 160])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// Open the Widget article (with one `![Widget demo](…)` image) through the real key path.
fn open_widget_article(m: &mut Model) -> (String, Vec<FeedRequest>) {
    press(m, key('6'));
    m.feeds.item_idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Widget:"))
        .unwrap();
    let id = m.feeds.selected().unwrap().item.id.clone();
    let open = feed_cmds(&press(m, code(KeyCode::Enter)));
    assert!(
        matches!(open.as_slice(), [.., FeedRequest::OpenArticle { .. }]),
        "{open:?}"
    );
    let cmds = m.update(
        Message::Feed(FeedResponse::Article {
            item_id: id.clone(),
            result: Ok(LoadedArticle {
                markdown: format!(
                    "# Widget: a fast terminal UI toolkit\n\nIntro paragraph.\n\n![Widget demo]({DEMO_PNG})\n\nAfter the image."
                ),
                from_cache: true,
            }),
        }),
        Instant::now(),
    );
    (id, feed_cmds(&cmds))
}

/// Halfblock cells drawn in the preview (the test stand-in for a graphics protocol: the
/// production picker only accepts Kitty / Sixel / iTerm2, which a `TestBackend` can't show).
fn image_cells(screen: &str) -> usize {
    screen.chars().filter(|c| matches!(c, '▀' | '▄')).count()
}

#[test]
fn r1_1_inline_images_load_lazily_and_draw_only_with_graphics_support() {
    // Text fallback (no graphics protocol, e.g. tmux / TestBackend): no image request, caption.
    let mut m = fixture(UiPreset::Rail, "dusk");
    let (_, reqs) = open_widget_article(&mut m);
    assert!(
        !reqs
            .iter()
            .any(|r| matches!(r, FeedRequest::LoadImage { .. })),
        "no image fetch without graphics support: {reqs:?}"
    );
    let screen = render(&m, 120, 40);
    assert!(screen.contains("[image: Widget demo]"), "{screen}");
    assert_eq!(image_cells(&screen), 0, "{screen}");

    // Graphics-capable terminal: exactly the opened article's image is requested.
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.set_image_picker(Some(ratatui_image::picker::Picker::halfblocks()));
    let (id, reqs) = open_widget_article(&mut m);
    let loads: Vec<_> = reqs
        .iter()
        .filter_map(|r| match r {
            FeedRequest::LoadImage { item_id, url } => Some((item_id.clone(), url.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(loads, vec![(id.clone(), DEMO_PNG.to_owned())]);
    // Still loading: caption only, nothing reserved.
    let loading = render(&m, 120, 40);
    assert!(loading.contains("[image: Widget demo]"), "{loading}");
    assert_eq!(image_cells(&loading), 0);

    let decoded = muster_tui::feeds::images::decode_image(&gradient_png(160, 80)).unwrap();
    m.update(
        Message::Feed(FeedResponse::Image {
            item_id: id.clone(),
            url: DEMO_PNG.to_owned(),
            result: Ok(std::sync::Arc::new(decoded.clone())),
        }),
        Instant::now(),
    );
    let screen = render(&m, 120, 40);
    assert!(
        screen.contains("[image: Widget demo]"),
        "caption kept: {screen}"
    );
    assert!(
        image_cells(&screen) > 20,
        "image drawn under the caption: {screen}"
    );
    let lines: Vec<&str> = screen.lines().collect();
    let cap = lines
        .iter()
        .position(|l| l.contains("[image: Widget demo]"))
        .unwrap();
    let after = lines
        .iter()
        .position(|l| l.contains("After the image."))
        .unwrap();
    assert!(
        image_cells(lines[cap + 1]) > 0,
        "image starts right under the caption"
    );
    assert!(after > cap + 2, "text after the image is pushed below it");

    // Re-opening the same article does not refetch; a stale response is ignored.
    press(&mut m, code(KeyCode::Esc));
    let reqs = feed_cmds(&press(&mut m, code(KeyCode::Enter)));
    assert!(
        !reqs
            .iter()
            .any(|r| matches!(r, FeedRequest::LoadImage { .. })),
        "{reqs:?}"
    );
    m.update(
        Message::Feed(FeedResponse::Image {
            item_id: "some-other-item".into(),
            url: DEMO_PNG.to_owned(),
            result: Err("late".into()),
        }),
        Instant::now(),
    );
    assert!(image_cells(&render(&m, 120, 40)) > 20);

    // A failed image keeps the clean text fallback.
    let mut f = fixture(UiPreset::Rail, "dusk");
    f.set_image_picker(Some(ratatui_image::picker::Picker::halfblocks()));
    let (fid, _) = open_widget_article(&mut f);
    f.update(
        Message::Feed(FeedResponse::Image {
            item_id: fid,
            url: DEMO_PNG.to_owned(),
            result: Err("not an image (text/html)".into()),
        }),
        Instant::now(),
    );
    let failed = render(&f, 120, 40);
    assert!(failed.contains("[image: Widget demo]"), "{failed}");
    assert_eq!(image_cells(&failed), 0, "{failed}");

    // Opening another article drops the previous article's images (bounded memory).
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, key('k'));
    let other = m.feeds.selected().unwrap().item.id.clone();
    assert_ne!(other, id);
    press(&mut m, code(KeyCode::Enter));
    m.update(
        Message::Feed(FeedResponse::Article {
            item_id: other.clone(),
            result: Ok(LoadedArticle {
                markdown: "# Other\n\n![one](https://img.example/1.png)\n![two](https://img.example/2.png)\n![dup](https://img.example/1.png)\n![local](data:image/png;base64,AAAA)".into(),
                from_cache: false,
            }),
        }),
        Instant::now(),
    );
    assert_eq!(m.feeds.images.item_id.as_deref(), Some(other.as_str()));
    let mut urls: Vec<_> = m.feeds.images.entries.keys().cloned().collect();
    urls.sort();
    assert_eq!(
        urls,
        vec!["https://img.example/1.png", "https://img.example/2.png"],
        "only http(s), deduplicated, previous article dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_1_worker_fetches_and_decodes_inline_images_with_limits() {
    let server = MockServer::start().await;
    Mock::given(path("/img/demo.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(gradient_png(2400, 600)),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/img/page"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("<html></html>", "text/html"))
        .mount(&server)
        .await;
    Mock::given(path("/img/corrupt.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(b"\x89PNG\r\n\x1a\nbroken".to_vec()),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let w = worker_for(&dir.path().join("muster.db"), feeds_cfg(DEAD), None);
    let base = server.uri();
    let load = |url: String| {
        w.send(FeedRequest::LoadImage {
            item_id: "item".into(),
            url,
        });
        let (r, _) = tokio::task::block_in_place(|| {
            wait_for(&w, Duration::from_secs(10), |r| {
                matches!(r, FeedResponse::Image { .. })
            })
        });
        match r {
            FeedResponse::Image { result, .. } => result,
            other => panic!("{other:?}"),
        }
    };
    let img = load(format!("{base}/img/demo.png")).unwrap();
    assert_eq!(
        (img.width(), img.height()),
        (muster_tui::feeds::images::MAX_DECODED_SIDE, 256),
        "downscaled to the memory bound"
    );
    let err = load(format!("{base}/img/page")).unwrap_err();
    assert!(err.contains("not an image"), "{err}");
    let err = load(format!("{base}/img/corrupt.png")).unwrap_err();
    assert!(err.contains("image"), "{err}");
    let err = load(format!("{base}/img/missing.png")).unwrap_err();
    assert!(err.contains("404"), "{err}");
    let err = load(format!("{DEAD}/img.png")).unwrap_err();
    assert!(!err.is_empty());
    server.verify().await;
}

#[test]
fn r1_1_snapshot_article_with_inline_image() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.set_image_picker(Some(ratatui_image::picker::Picker::halfblocks()));
    let (id, _) = open_widget_article(&mut m);
    m.update(
        Message::Feed(FeedResponse::Image {
            item_id: id,
            url: DEMO_PNG.to_owned(),
            result: Ok(std::sync::Arc::new(
                muster_tui::feeds::images::decode_image(&gradient_png(160, 80)).unwrap(),
            )),
        }),
        Instant::now(),
    );
    insta::assert_snapshot!(
        "feeds_article_inline_image_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
}

#[test]
fn r1_2_source_counts_and_item_header_follow_mutes() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    press(&mut m, key('6'));
    let before = m.feeds.list.len();
    m.feeds.item_idx = m
        .feeds
        .list
        .iter()
        .position(|v| v.item.title.starts_with("Crypto"))
        .unwrap();
    press(&mut m, key('m'));
    press(&mut m, code(KeyCode::Down));
    press(&mut m, code(KeyCode::Down));
    for _ in 0..40 {
        press(&mut m, code(KeyCode::Backspace));
    }
    for c in "moonshot".chars() {
        press(&mut m, key(c));
    }
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(
        matches!(feed_cmds(&cmds).as_slice(), [FeedRequest::AddMute { .. }]),
        "{cmds:?}"
    );
    press(&mut m, code(KeyCode::Esc));
    let after = m.feeds.list.len();
    assert!(after < before, "mute hid a row ({before} -> {after})");
    let total = m.feeds.cache.as_ref().unwrap().items.len();
    assert_ne!(
        after, total,
        "fixture: raw cache count differs from the visible rows"
    );

    let narrow = render(&m, 80, 24);
    assert!(narrow.contains(&format!(" {after} items ")), "{narrow}");
    assert!(!narrow.contains(&format!(" {total} items ")), "{narrow}");

    let wide = render(&m, 120, 40);
    // The sources-pane row (not the list title `All sources · Ranked`).
    let all_count: usize = wide
        .lines()
        .filter_map(|l| l.split("All sources").nth(1))
        .find_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap();
    assert_eq!(all_count, after, "{wide}");
    // Per-source counts equal the rows listed when that source is selected.
    for i in 0..m.feeds.sources.len() {
        let mut s = m.clone();
        s.feeds.pane = ReaderPane::Sources;
        s.feeds.source_idx = 0;
        for _ in 0..i {
            press(&mut s, key('j'));
        }
        assert_eq!(s.feeds.source_idx, i);
        assert_eq!(
            m.feeds.source_counts[i],
            s.feeds.list.len(),
            "source {:?}",
            m.feeds.sources[i]
        );
    }
}

#[test]
fn r1_4_unconfigured_widgets_say_so_even_offline() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    // No OSS feeds configured any more: that widget has no sources.
    m.config.feeds.oss_news.clear();
    m.refresh_feed_views();
    press(&mut m, key(']'));
    m.apply_feed_response(
        FeedResponse::Refreshed(Ok(RefreshSummary {
            attempted: 3,
            failed: 3,
            offline: true,
            ..RefreshSummary::default()
        })),
        Instant::now(),
    );
    let screen = render(&m, 120, 40);
    assert!(
        screen.contains("No sources for this widget in feeds.toml"),
        "{screen}"
    );
    assert_eq!(
        screen.matches(OFFLINE_HINT).count(),
        2,
        "offline hint only on the configured feed and trending tiles: {screen}"
    );
    let oss = m
        .config
        .home
        .page
        .iter()
        .flat_map(|p| p.widget.iter())
        .find(|w| w.kind == "oss_news")
        .unwrap()
        .clone();
    assert_eq!(
        muster_tui::view::feeds::news_summary(&m, &oss),
        "no sources in feeds.toml"
    );
}
