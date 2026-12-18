//! V2 end-to-end library tests against a temp SQLite DB and a local wiremock server: refresh with
//! cross-source canonical dedupe, conditional GET, per-source failure isolation, mutes, retention,
//! `feeds.toml` sync/export (comment-preserving) and OPML round-trip.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::FeedsConfig;
use muster_core::config::FeedSourceConfig;
use muster_feeds::{
    FeedError, FeedQuery, FeedSort, HttpPolicy, RefreshMode, RefreshOptions, SourceStatus,
    config_outlines, export_config, import_into_config, list_feed, parse_opml, refresh_blocking,
    render_opml, runtime_starts, sync_config,
};
use muster_store::{FeedsRepo, Store};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn fixture_str(name: &str) -> String {
    String::from_utf8(fixture(name)).unwrap()
}

/// A wiremock server on its own runtime so the synchronous `refresh_blocking` can be driven from
/// the test thread.
struct Fixtures {
    rt: tokio::runtime::Runtime,
    server: MockServer,
}

impl Fixtures {
    fn new() -> Self {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(MockServer::start());
        Self { rt, server }
    }

    fn mount(&self, mock: Mock) {
        self.rt.block_on(mock.mount(&self.server));
    }

    fn uri(&self) -> String {
        self.server.uri()
    }

    fn standard(&self) {
        let ok = |p: &str, file: &str| {
            Mock::given(path(p.to_owned())).respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", format!("\"{file}\""))
                    .set_body_bytes(fixture(file)),
            )
        };
        self.mount(ok("/api/v1/search", "hn_front_page.json"));
        self.mount(ok("/hottest.json", "lobsters_hottest.json"));
        self.mount(ok("/trending", "github_trending.html"));
        self.mount(ok("/api/articles", "devto_top.json"));
        // RSS answers 304 when the stored ETag is replayed.
        self.mount(
            Mock::given(path("/blog.xml"))
                .and(|r: &wiremock::Request| {
                    r.headers.get("if-none-match").and_then(|v| v.to_str().ok())
                        == Some("\"blog-v1\"")
                })
                .respond_with(ResponseTemplate::new(304)),
        );
        self.mount(
            Mock::given(path("/blog.xml")).respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "\"blog-v1\"")
                    .set_body_bytes(fixture("rss_blog.xml")),
            ),
        );
    }
}

fn config(uri: &str) -> FeedsConfig {
    let mut cfg = FeedsConfig::default();
    cfg.endpoints.hn_algolia = Some(uri.to_owned());
    cfg.endpoints.lobsters = Some(uri.to_owned());
    cfg.endpoints.devto = Some(uri.to_owned());
    cfg.endpoints.github_web = Some(uri.to_owned());
    cfg.endpoints.github_api = Some(uri.to_owned());
    cfg.oss_news = vec![FeedSourceConfig::new(
        "Example Blog",
        format!("{uri}/blog.xml"),
    )];
    cfg
}

fn opts(now: Timestamp) -> RefreshOptions {
    RefreshOptions {
        mode: RefreshMode::Manual,
        source_ids: None,
        policy: HttpPolicy {
            timeout: Duration::from_secs(5),
            retries: 1,
            retry_base: Duration::from_millis(5),
            retry_max: Duration::from_millis(10),
            host_min_interval: Duration::ZERO,
            host_overrides: Vec::new(),
        },
        now: Some(now),
    }
}

fn t0() -> Timestamp {
    "2026-12-17T12:00:00Z".parse().unwrap()
}

fn status<'a>(report: &'a muster_feeds::RefreshReport, key: &str) -> &'a SourceStatus {
    &report
        .sources
        .iter()
        .find(|s| s.key == key)
        .unwrap_or_else(|| panic!("no {key}"))
        .status
}

#[test]
fn refresh_dedupes_across_sources_and_honours_304_and_floor() {
    let fx = Fixtures::new();
    fx.standard();
    let cfg = config(&fx.uri());
    let mut store = Store::open_in_memory().unwrap();
    let before = runtime_starts();

    let report = refresh_blocking(store.connection_mut(), &cfg, &opts(t0())).unwrap();
    // Other tests in this process may start runtimes concurrently, so only a lower bound holds.
    assert!(runtime_starts() > before);
    assert_eq!(report.failed(), 0, "{report:?}");
    for key in [
        "hn:top",
        "lobsters:hottest",
        "devto:top",
        "github_trending:daily",
    ] {
        assert!(
            matches!(status(&report, key), SourceStatus::Updated { .. }),
            "{key}"
        );
    }

    // acme/widget appears on HN, Lobsters (http/www/utm/trailing slash), Trending and dev.to
    // (canonical_url): one feed_items row with four feed_item_sources rows.
    let conn = store.connection();
    let (rows, sources): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), (SELECT COUNT(*) FROM feed_item_sources s WHERE s.feed_item_id = i.id)
             FROM feed_items i WHERE canonical_url = 'https://github.com/acme/widget'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((rows, sources), (1, 4));
    let canon: Vec<String> = conn
        .prepare("SELECT canonical_url FROM feed_items ORDER BY canonical_url")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        canon.contains(&"https://youtube.com/watch?v=dQw4w9WgXcQ".to_owned()),
        "?v= kept"
    );
    assert!(
        canon.contains(&"https://news.ycombinator.com/item?id=41000002".to_owned()),
        "self-post"
    );
    assert!(
        canon.contains(&"https://blog.example.org/rails-9-email".to_owned()),
        "utm stripped"
    );
    assert!(canon.contains(&"https://blog.example.com/posts/example-2-0".to_owned()));

    // Merged ranked view: the multi-source item carries combined badges.
    let views = list_feed(conn, &cfg, &FeedQuery::default(), t0()).unwrap();
    let widget = views
        .iter()
        .find(|v| v.item.canonical_url == "https://github.com/acme/widget")
        .unwrap();
    assert_eq!(
        widget.badge_line(),
        "HN 412 · Lobsters 45 · dev.to 40 · GH Trending 321"
    );
    assert_eq!(
        views[0].item.canonical_url, "https://github.com/acme/widget",
        "multi-source ranks first"
    );
    // `ai` matches "On-device AI" but not "Rails ... email".
    let ai = views
        .iter()
        .find(|v| v.item.title.starts_with("On-device AI"))
        .unwrap();
    assert_eq!(ai.interests, vec!["ai"]);
    let rails = views
        .iter()
        .find(|v| v.item.title.starts_with("Rails 9"))
        .unwrap();
    assert!(rails.interests.is_empty());

    // Second manual refresh 1 minute later: aggregators skipped by the 5 minute floor, RSS 304.
    let later = t0() + SignedDuration::from_mins(1);
    let report = refresh_blocking(store.connection_mut(), &cfg, &opts(later)).unwrap();
    assert!(
        matches!(status(&report, "hn:top"), SourceStatus::Skipped { reason } if reason.contains("5m floor"))
    );
    let blog_key = format!("rss:{}/blog.xml", fx.uri());
    assert_eq!(status(&report, &blog_key), &SourceStatus::NotModified);
    let after: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM feed_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        after,
        i64::try_from(canon.len()).unwrap(),
        "304 changes nothing"
    );
}

#[test]
fn one_broken_source_does_not_stop_others_and_failures_keep_the_cache() {
    let fx = Fixtures::new();
    fx.standard();
    let mut cfg = config(&fx.uri());
    let mut store = Store::open_in_memory().unwrap();
    refresh_blocking(store.connection_mut(), &cfg, &opts(t0())).unwrap();
    let count = |store: &Store| -> i64 {
        store
            .connection()
            .query_row("SELECT COUNT(*) FROM feed_items", [], |r| r.get(0))
            .unwrap()
    };
    let cached = count(&store);

    // Lobsters now returns garbage, the blog feed is malformed, Trending changed markup and its
    // fallback is down, and a custom feed points at a closed port (network failure).
    fx.rt.block_on(fx.server.reset());
    let fx2 = &fx;
    let ok = |p: &str, file: &str| {
        Mock::given(path(p.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture(file)))
    };
    fx2.mount(ok("/api/v1/search", "hn_front_page.json"));
    fx2.mount(ok("/api/articles", "devto_top.json"));
    fx2.mount(
        Mock::given(path("/hottest.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>oops</html>")),
    );
    fx2.mount(ok("/blog.xml", "malformed.xml"));
    fx2.mount(ok("/trending", "github_trending_changed.html"));
    fx2.mount(Mock::given(path("/search/repositories")).respond_with(ResponseTemplate::new(503)));
    cfg = config(&fx2.uri());
    cfg.custom = vec![FeedSourceConfig::new(
        "Offline",
        "http://127.0.0.1:1/feed.xml",
    )];
    sync_config(store.connection_mut(), &cfg, t0()).unwrap();
    let report = refresh_blocking(
        store.connection_mut(),
        &cfg,
        &opts(t0() + SignedDuration::from_mins(10)),
    )
    .unwrap();

    assert!(matches!(
        status(&report, "hn:top"),
        SourceStatus::Updated { .. }
    ));
    assert!(matches!(
        status(&report, "devto:top"),
        SourceStatus::Updated { .. }
    ));
    assert!(matches!(
        status(&report, "lobsters:hottest"),
        SourceStatus::Failed { network: false, .. }
    ));
    let blog = format!("rss:{}/blog.xml", fx2.uri());
    assert!(
        matches!(status(&report, &blog), SourceStatus::Failed { error, network: false } if error.contains("parse"))
    );
    assert!(matches!(
        status(&report, "github_trending:daily"),
        SourceStatus::Failed { .. }
    ));
    assert!(matches!(
        status(&report, "rss:http://127.0.0.1:1/feed.xml"),
        SourceStatus::Failed { network: true, .. }
    ));
    assert!(
        count(&store) >= cached,
        "failed sources keep their cached items"
    );
    let lob = FeedsRepo::get_source_by_key(store.connection(), "lobsters:hottest")
        .unwrap()
        .unwrap();
    assert_eq!(lob.fail_count, 1);
    assert!(
        lob.next_attempt_at.is_some(),
        "persistent backoff scheduled"
    );
    assert!(lob.last_error.unwrap().contains("parse error"));
    // Lobsters items from the first poll are still listed.
    let views = list_feed(store.connection(), &cfg, &FeedQuery::default(), t0()).unwrap();
    assert!(
        views
            .iter()
            .any(|v| v.badges.iter().any(|b| b.source_key == "lobsters:hottest"))
    );

    // Due mode respects the backoff.
    let mut due = opts(t0() + SignedDuration::from_mins(10));
    due.mode = RefreshMode::Due;
    let report = refresh_blocking(store.connection_mut(), &cfg, &due).unwrap();
    assert!(
        matches!(status(&report, "lobsters:hottest"), SourceStatus::Skipped { reason } if reason.contains("backing off"))
    );
}

#[test]
fn mutes_from_config_hide_pause_and_unmute_restores() {
    let fx = Fixtures::new();
    fx.standard();
    let mut cfg = config(&fx.uri());
    let mut store = Store::open_in_memory().unwrap();
    refresh_blocking(store.connection_mut(), &cfg, &opts(t0())).unwrap();
    let all = list_feed(store.connection(), &cfg, &FeedQuery::default(), t0())
        .unwrap()
        .len();

    cfg.mute = vec![
        muster_core::config::FeedMuteConfig {
            kind: "domain".into(),
            value: "example.org".into(),
        },
        muster_core::config::FeedMuteConfig {
            kind: "keyword".into(),
            value: "crypto".into(),
        },
        muster_core::config::FeedMuteConfig {
            kind: "source".into(),
            value: "devto".into(),
        },
    ];
    let sync = sync_config(store.connection_mut(), &cfg, t0()).unwrap();
    assert_eq!(sync.mutes_added, 3);
    let muted = list_feed(store.connection(), &cfg, &FeedQuery::default(), t0()).unwrap();
    assert!(
        muted
            .iter()
            .all(|v| v.domain.as_deref() != Some("blog.example.org")),
        "subdomain muted"
    );
    assert!(
        muted
            .iter()
            .all(|v| !v.item.title.to_lowercase().contains("crypto"))
    );
    // dev.to-only article hidden; the widget (also on HN etc.) stays.
    assert!(
        muted
            .iter()
            .all(|v| !v.item.title.starts_with("Building a TUI dashboard"))
    );
    assert!(
        muted
            .iter()
            .any(|v| v.item.canonical_url == "https://github.com/acme/widget")
    );
    assert_eq!(muted.len(), all - 3);

    // Saved items are exempt.
    let rails = FeedsRepo::list_items(store.connection(), None)
        .unwrap()
        .into_iter()
        .find(|i| i.title.starts_with("Rails 9"))
        .unwrap();
    FeedsRepo::set_saved(store.connection(), &rails.id, true).unwrap();
    let with_saved = list_feed(store.connection(), &cfg, &FeedQuery::default(), t0()).unwrap();
    assert_eq!(with_saved.len(), all - 2);

    // Source mute pauses polling.
    let report = refresh_blocking(
        store.connection_mut(),
        &cfg,
        &opts(t0() + SignedDuration::from_mins(10)),
    )
    .unwrap();
    assert!(
        matches!(status(&report, "devto:top"), SourceStatus::Skipped { reason } if reason.contains("paused"))
    );

    // Unmute restores.
    cfg.mute.clear();
    let sync = sync_config(store.connection_mut(), &cfg, t0()).unwrap();
    assert_eq!(sync.mutes_removed, 3);
    assert_eq!(
        list_feed(store.connection(), &cfg, &FeedQuery::default(), t0())
            .unwrap()
            .len(),
        all
    );

    // Single-source newest view.
    let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
        .unwrap()
        .unwrap();
    let q = FeedQuery {
        source_ids: Some(vec![hn.id]),
        sort: FeedSort::Newest,
        ..FeedQuery::default()
    };
    let hn_items = list_feed(store.connection(), &cfg, &q, t0()).unwrap();
    assert_eq!(hn_items.len(), 4);
    assert_eq!(hn_items[0].item.title, "Widget: a fast terminal UI toolkit");
}

#[test]
fn retention_prunes_old_unsaved_items_on_refresh() {
    let fx = Fixtures::new();
    fx.standard();
    let cfg = config(&fx.uri());
    let mut store = Store::open_in_memory().unwrap();
    let old = t0() - SignedDuration::from_hours(24 * 40);
    refresh_blocking(store.connection_mut(), &cfg, &opts(old)).unwrap();
    let items = FeedsRepo::list_items(store.connection(), None).unwrap();
    let keep = items
        .iter()
        .find(|i| i.title.starts_with("Why we moved"))
        .unwrap();
    FeedsRepo::set_saved(store.connection(), &keep.id, true).unwrap();

    // 40 days later every source is muted, so nothing is re-polled, and pruning runs.
    let mut cfg2 = cfg.clone();
    cfg2.mute = ["hn", "lobsters", "devto", "github_trending", "rss"]
        .iter()
        .map(|s| muster_core::config::FeedMuteConfig {
            kind: "source".into(),
            value: (*s).into(),
        })
        .collect();
    sync_config(store.connection_mut(), &cfg2, t0()).unwrap();
    let report = refresh_blocking(store.connection_mut(), &cfg2, &opts(t0())).unwrap();
    assert_eq!(report.pruned, items.len() - 1);
    let left = FeedsRepo::list_items(store.connection(), None).unwrap();
    assert_eq!(left.len(), 1);
    assert!(left[0].saved);
}

const COMMENTED: &str = r#"# My feeds — hand-edited, keep these comments!
interests = ["ai", "tui"] # boosted

aggregators = ["hn:top", "lobsters:hottest"]

# Watched releases, e.g.:
# releases = ["ratatui/ratatui"]
releases = []

[github_trending]
enabled = true
since = "daily"

# Curated blogs
[[oss_news]]
name = "The Rust Blog"
url = "https://blog.rust-lang.org/feed.xml"
enabled = true

[[oss_news]]
name = "LWN Headlines" # weekly-ish
url = "https://lwn.net/headlines/rss"

[[mute]]
kind = "keyword"
value = "crypto" # noise
"#;

#[test]
fn export_config_preserves_comments_writes_backup_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.toml");
    std::fs::write(&path, COMMENTED).unwrap();
    let cfg = FeedsConfig::parse_toml(COMMENTED, "feeds.toml").unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let report = sync_config(store.connection_mut(), &cfg, t0()).unwrap();
    assert_eq!(report.sources.added.len(), 5);
    assert_eq!(report.mutes_added, 1);

    // Nothing changed in SQLite: export is a no-op and makes no backup.
    let noop = export_config(store.connection(), &path, false).unwrap();
    assert!(noop.changes.is_empty(), "{:?}", noop.changes);
    assert!(noop.backup.is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), COMMENTED);

    // TUI-style edits in SQLite: mute a domain, unmute the keyword, disable LWN.
    let conn = store.connection();
    FeedsRepo::add_mute(conn, "domain", "example.com", t0()).unwrap();
    FeedsRepo::remove_mute(conn, "keyword", "crypto").unwrap();
    FeedsRepo::set_source_enabled(conn, "rss:https://lwn.net/headlines/rss", false).unwrap();
    FeedsRepo::set_source_enabled(conn, "lobsters:hottest", false).unwrap();

    let dry = export_config(store.connection(), &path, true).unwrap();
    assert!(dry.backup.is_none());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        COMMENTED,
        "dry run writes nothing"
    );

    let done = export_config(store.connection(), &path, false).unwrap();
    let bak = done.backup.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        COMMENTED,
        ".bak holds the old file"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    for comment in [
        "# My feeds — hand-edited",
        "# boosted",
        "# Watched releases, e.g.:",
        "# Curated blogs",
        "# weekly-ish",
    ] {
        assert!(text.contains(comment), "lost comment {comment:?}\n{text}");
    }
    assert!(text.contains("aggregators = [\"hn:top\"]"), "{text}");
    assert!(!text.contains("value = \"crypto\""));
    assert!(
        text.contains("kind = \"domain\"\nvalue = \"example.com\""),
        "{text}"
    );
    let parsed = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
    let lwn = parsed
        .oss_news
        .iter()
        .find(|s| s.name == "LWN Headlines")
        .unwrap();
    assert!(!lwn.enabled);

    // Round trip: syncing the exported file back changes nothing but dropping lobsters.
    let again = sync_config(store.connection_mut(), &parsed, t0()).unwrap();
    assert_eq!(again.mutes_added + again.mutes_removed, 0);
    assert_eq!(again.sources.removed, vec!["lobsters:hottest"]);
    let second = export_config(store.connection(), &path, false).unwrap();
    assert!(second.changes.is_empty(), "{:?}", second.changes);
}

#[test]
fn opml_parse_import_export_round_trip_and_invalid_documents() {
    let outlines = parse_opml(&fixture_str("subscriptions.opml")).unwrap();
    let urls: Vec<&str> = outlines.iter().map(|o| o.xml_url.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://blog.example.com/feed.xml",
            "https://releases.example.org/atom.xml",
            "https://blog.rust-lang.org/feed.xml/",
            "https://amp.example.net/rss?format=xml&lang=en",
        ]
    );
    assert_eq!(
        outlines[1].title, "Fictional Release Notes",
        "title fallback"
    );
    assert_eq!(outlines[3].title, "Ampersand & Co");

    // Import into the default config: the Rust Blog duplicate (trailing slash) is skipped.
    let default_toml = toml::to_string(&FeedsConfig::default()).unwrap();
    let with_comment = format!("# keep me\n{default_toml}");
    let (text, report) = import_into_config(&with_comment, &outlines).unwrap();
    assert_eq!(report.added.len(), 3);
    assert_eq!(report.skipped.len(), 1);
    assert!(text.starts_with("# keep me\n"));
    let cfg = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
    assert_eq!(cfg.custom.len(), 3);
    let (again, report) = import_into_config(&text, &outlines).unwrap();
    assert_eq!(report.added.len(), 0, "idempotent");
    assert_eq!(again, text);

    // Export → parse → import into an empty config reproduces the same feed URLs.
    let exported = render_opml("Muster feeds", &config_outlines(&cfg));
    let reparsed = parse_opml(&exported).unwrap();
    let mut want: Vec<String> = cfg
        .oss_news
        .iter()
        .chain(&cfg.custom)
        .map(|s| s.url.clone())
        .collect();
    let mut got: Vec<String> = reparsed.iter().map(|o| o.xml_url.clone()).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want);
    // An empty feeds.toml means the default config (serde defaults), which already polls the
    // default oss_news feeds: the import adds only the rest, and the effective feed set matches.
    let (fresh, fresh_report) = import_into_config("", &reparsed).unwrap();
    let fresh_cfg = FeedsConfig::parse_toml(&fresh, "feeds.toml").unwrap();
    let mut fresh_urls: Vec<String> = fresh_cfg
        .oss_news
        .iter()
        .chain(&fresh_cfg.custom)
        .map(|s| s.url.clone())
        .collect();
    fresh_urls.sort();
    assert_eq!(fresh_urls, want);
    assert_eq!(fresh_report.added.len(), 3);
    assert_eq!(fresh_cfg.custom.len(), 3);
    let mut store = Store::open_in_memory().unwrap();
    sync_config(store.connection_mut(), &fresh_cfg, t0()).unwrap();

    for bad in [
        "invalid_root.opml",
        "invalid_truncated.opml",
        "malformed.xml",
    ] {
        assert!(
            matches!(parse_opml(&fixture_str(bad)), Err(FeedError::Opml(_))),
            "{bad}"
        );
    }
    assert!(matches!(
        parse_opml("not xml at all <<<"),
        Err(FeedError::Opml(_))
    ));
    assert!(matches!(
        parse_opml(r#"<opml><body><outline xmlUrl="file:///etc/passwd"/></body></opml>"#),
        Err(FeedError::Opml(_))
    ));
}

/// Regression (review R1-1): `feed export` includes watched releases and enabled arXiv URLs, so
/// re-importing our own export must recognise them instead of duplicating them into `[[custom]]`
/// (which made `sync_config` hit `UNIQUE(feed_sources.url)`). A hand-written duplicate is a typed
/// `Config` error and leaves SQLite untouched.
#[test]
fn opml_reimport_of_own_export_with_releases_and_arxiv_is_a_no_op() {
    let mut cfg = config("http://127.0.0.1:9");
    cfg.releases = vec!["acme/widget".into(), "Acme/Gadget".into()];
    cfg.arxiv_enabled = true;
    cfg.arxiv_categories = vec!["cs.AI".into(), "cs.CL".into()];
    let text = format!("# keep me\n{}", toml::to_string(&cfg).unwrap());
    let mut store = Store::open_in_memory().unwrap();
    sync_config(store.connection_mut(), &cfg, t0()).unwrap();
    let before = FeedsRepo::list_sources(store.connection()).unwrap().len();

    let exported = render_opml("Muster feeds", &config_outlines(&cfg));
    let outlines = parse_opml(&exported).unwrap();
    assert_eq!(outlines.len(), 1 + 2 + 2, "blog + 2 releases + 2 arXiv");
    let (again, report) = import_into_config(&text, &outlines).unwrap();
    assert!(report.added.is_empty(), "{:?}", report.added);
    assert_eq!(report.skipped.len(), 5);
    assert_eq!(again, text, "nothing to write");

    // Canonical variants of a configured URL (scheme, trailing slash) are recognised too.
    let variant = outline("https://127.0.0.1:9/acme/widget/releases.atom/");
    let (_, report) = import_into_config(&text, &[variant]).unwrap();
    assert_eq!((report.added.len(), report.skipped.len()), (0, 1));

    let reparsed = FeedsConfig::parse_toml(&again, "feeds.toml").unwrap();
    let r = sync_config(store.connection_mut(), &reparsed, t0()).unwrap();
    assert!(r.sources.added.is_empty() && r.sources.removed.is_empty());
    assert_eq!(
        FeedsRepo::list_sources(store.connection()).unwrap().len(),
        before
    );

    // A hand-written [[custom]] repeating the releases.atom URL: clear typed error, no raw SQL.
    let mut dup = cfg.clone();
    dup.custom.push(FeedSourceConfig::new(
        "dup",
        "http://127.0.0.1:9/acme/widget/releases.atom",
    ));
    let err = sync_config(store.connection_mut(), &dup, t0()).unwrap_err();
    assert!(matches!(err, FeedError::Config(_)), "{err}");
    assert!(err.to_string().contains("configured twice"), "{err}");
    assert!(!err.to_string().contains("UNIQUE"), "{err}");
    assert_eq!(
        FeedsRepo::list_sources(store.connection()).unwrap().len(),
        before
    );
}

fn outline(url: &str) -> muster_feeds::OpmlOutline {
    muster_feeds::OpmlOutline {
        title: "variant".into(),
        xml_url: url.into(),
        html_url: None,
    }
}

/// Regression (review R1-2): a quiet feed that answers `304 Not Modified` for 30+ days keeps its
/// items. Each 304 re-marks what the last `200` saw as seen, so retention (last-seen > 30 days)
/// never prunes items that are still in the feed, and read state survives the next `200`.
#[test]
fn thirty_days_of_304s_do_not_prune_items_still_in_the_feed() {
    let fx = Fixtures::new();
    fx.standard();
    let mut cfg = config(&fx.uri());
    cfg.aggregators.clear();
    cfg.github_trending.enabled = false;
    let mut store = Store::open_in_memory().unwrap();
    let start = t0() - SignedDuration::from_hours(24 * 45);
    let blog = format!("rss:{}/blog.xml", fx.uri());
    let first = refresh_blocking(store.connection_mut(), &cfg, &opts(start)).unwrap();
    assert!(matches!(
        status(&first, &blog),
        SourceStatus::Updated { .. }
    ));
    let items = FeedsRepo::list_items(store.connection(), None).unwrap();
    assert!(!items.is_empty());
    for i in &items {
        FeedsRepo::set_read(store.connection(), &i.id, true).unwrap();
    }

    // Fake clock: one poll a day for 45 days, every one a 304.
    for day in 1..=45 {
        let now = start + SignedDuration::from_hours(24 * day);
        let r = refresh_blocking(store.connection_mut(), &cfg, &opts(now)).unwrap();
        assert!(
            matches!(status(&r, &blog), SourceStatus::NotModified),
            "day {day}"
        );
        assert_eq!(
            r.pruned, 0,
            "day {day}: still in the feed, must not be pruned"
        );
    }
    let left = FeedsRepo::list_items(store.connection(), None).unwrap();
    assert_eq!(left.len(), items.len());
    assert!(left.iter().all(|i| i.read), "read state kept");
}

/// Regression (review R3-3): a refresh where every poll fails (offline) must not prune. Nothing
/// was confirmed as still listed, and the user is about to fall back on the cache, so the CLI's
/// "cached items were kept" is true. The next refresh that reaches a source prunes as usual.
#[test]
fn all_failed_refresh_does_not_prune_the_cache() {
    let fx = Fixtures::new();
    fx.standard();
    let mut cfg = config(&fx.uri());
    cfg.aggregators.clear();
    cfg.github_trending.enabled = false;
    let mut store = Store::open_in_memory().unwrap();
    let start = t0() - SignedDuration::from_hours(24 * 45);
    let first = refresh_blocking(store.connection_mut(), &cfg, &opts(start)).unwrap();
    assert_eq!(first.failed(), 0, "{first:?}");
    let cached = FeedsRepo::list_items(store.connection(), None)
        .unwrap()
        .len();
    assert!(cached > 0);

    // Every poll fails (the server now answers 500), 31 days after the last sighting.
    fx.rt.block_on(fx.server.reset());
    fx.mount(Mock::given(path("/blog.xml")).respond_with(ResponseTemplate::new(500)));
    let later = start + SignedDuration::from_hours(24 * 31);
    let r = refresh_blocking(store.connection_mut(), &cfg, &opts(later)).unwrap();
    assert!(r.attempted() > 0 && r.failed() == r.attempted(), "{r:?}");
    assert_eq!(r.pruned, 0, "an all-failed refresh must not prune");
    assert_eq!(
        FeedsRepo::list_items(store.connection(), None)
            .unwrap()
            .len(),
        cached
    );

    // Back online with a feed that no longer lists those items: retention applies again.
    fx.rt.block_on(fx.server.reset());
    fx.mount(Mock::given(path("/blog.xml")).respond_with(
        ResponseTemplate::new(200).set_body_string(
            "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>b</title></channel></rss>",
        ),
    ));
    let r = refresh_blocking(store.connection_mut(), &cfg, &opts(later)).unwrap();
    assert!(r.failed() < r.attempted(), "{r:?}");
    assert_eq!(r.pruned, cached, "{r:?}");
}
