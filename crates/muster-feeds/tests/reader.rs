//! Ticket 14 V1: reader-side library code against wiremock fixtures (no live network): lazy
//! readability extraction (HTML article, non-HTML, 404, timeout, unparsable), the SQLite
//! readability cache (7-day TTL vs saved-forever, injected clock), the Lobsters comment-tree
//! client, and HN comment-tree reuse through the shared discussion API.

use std::time::Duration;

use jiff::Timestamp;
use muster_core::FeedsConfig;
use muster_feeds::sources::Endpoints;
use muster_feeds::view::{FeedItemView, SourceBadge};
use muster_feeds::{
    Discussion, DiscussionKind, FeedError, HttpClient, HttpPolicy, LobstersClient, cached_article,
    discussions, fetch_article, fetch_thread, store_article,
};
use muster_store::{FeedItemRecord, FeedSourceKind, FeedSourceSpec, FeedsRepo, NewFeedItem, Store};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn http_with_timeout(timeout: Duration) -> HttpClient {
    HttpClient::new(HttpPolicy {
        timeout,
        retries: 0,
        retry_base: Duration::from_millis(5),
        retry_max: Duration::from_millis(10),
        host_min_interval: Duration::ZERO,
        host_overrides: Vec::new(),
    })
    .unwrap()
}

fn http() -> HttpClient {
    http_with_timeout(Duration::from_secs(5))
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[tokio::test]
async fn html_article_is_extracted_to_markdown() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/widget-2"))
        .and(|r: &wiremock::Request| {
            r.headers
                .get("accept")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == muster_feeds::readability::ARTICLE_ACCEPT)
        })
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html; charset=utf-8")
                .set_body_bytes(fixture("article.html")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let a = fetch_article(&http(), &format!("{}/widget-2", server.uri()))
        .await
        .unwrap();
    assert_eq!(a.title.as_deref(), Some("Widget 2.0 released"));
    let md = &a.markdown;
    assert!(md.starts_with("# Widget 2.0 released\n\n"), "{md}");
    assert!(md.contains("**ground-up rewrite**"), "{md}");
    assert!(
        md.contains(&format!("[layout docs]({}/docs/layout)", server.uri())),
        "relative links resolve against the page: {md}"
    );
    assert!(
        md.contains("## What changed\n\n- Constraint-based layout\n- Faster diffing"),
        "{md}"
    );
    assert!(md.contains("> Small, fast, boring."), "{md}");
    assert!(md.contains("```\nwidget::run(app)?;\n```"), "{md}");
    assert!(md.contains("`cargo update -p widget`"), "{md}");
    assert!(md.contains("![Widget 2.0 demo]("), "{md}");
    assert!(md.contains("The new demo app."), "{md}");
    assert_eq!(a.images.len(), 1);
    for junk in [
        "analytics",
        "Archive",
        "Popular posts",
        "Share on",
        "All rights",
    ] {
        assert!(!md.contains(junk), "`{junk}` leaked: {md}");
    }
}

#[tokio::test]
async fn non_html_404_timeout_and_unparsable_are_typed_errors() {
    let server = MockServer::start().await;
    Mock::given(path("/paper.pdf"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/pdf")
                .set_body_bytes(b"%PDF-1.7 not html".to_vec()),
        )
        .mount(&server)
        .await;
    Mock::given(path("/gone"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(path("/slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<p>late</p>")
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    Mock::given(path("/empty"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<html><body><nav>Home</nav><script>x()</script></body></html>"),
        )
        .mount(&server)
        .await;

    let base = server.uri();
    let err = fetch_article(&http(), &format!("{base}/paper.pdf"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FeedError::Unreadable(m) if m.contains("application/pdf")),
        "{err}"
    );
    let err = fetch_article(&http(), &format!("{base}/gone"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, FeedError::Status { status: 404, .. }),
        "{err}"
    );

    let started = std::time::Instant::now();
    let err = fetch_article(
        &http_with_timeout(Duration::from_millis(300)),
        &format!("{base}/slow"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FeedError::Http(_)), "{err}");
    assert!(err.is_network());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout honoured"
    );

    let err = fetch_article(&http(), &format!("{base}/empty"))
        .await
        .unwrap_err();
    assert!(matches!(err, FeedError::Unreadable(_)), "{err}");

    let err = fetch_article(&http(), "ftp://files.example/x")
        .await
        .unwrap_err();
    assert!(matches!(err, FeedError::InvalidUrl(_)), "{err}");
}

fn seeded_store() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    FeedsRepo::reconcile_sources(
        store.connection_mut(),
        &[FeedSourceSpec {
            key: "rss:https://blog.example/feed.xml".to_owned(),
            name: "Example Blog".to_owned(),
            kind: FeedSourceKind::Rss,
            fetcher: "rss".to_owned(),
            url: "https://blog.example/feed.xml".to_owned(),
            enabled: true,
            refresh_interval_sec: None,
        }],
    )
    .unwrap();
    let source = FeedsRepo::list_sources(store.connection()).unwrap()[0]
        .id
        .clone();
    FeedsRepo::upsert_items(
        store.connection_mut(),
        &source,
        &[NewFeedItem {
            canonical_url: "https://blog.example/widget-2".to_owned(),
            title: "Widget 2.0 released".to_owned(),
            ..NewFeedItem::default()
        }],
        ts("2025-12-15T08:00:00Z"),
    )
    .unwrap();
    let id = FeedsRepo::list_items(store.connection(), None).unwrap()[0]
        .id
        .clone();
    (store, id)
}

#[tokio::test]
async fn cache_hit_avoids_network_and_ttl_vs_saved_forever() {
    let server = MockServer::start().await;
    Mock::given(path("/widget-2"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_bytes(fixture("article.html")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (store, id) = seeded_store();
    let conn = store.connection();
    let t0 = ts("2025-12-15T09:00:00Z");
    let cfg = FeedsConfig::default();

    // First open: miss → fetch → store.
    assert!(cached_article(conn, &id, t0).unwrap().is_none());
    let article = fetch_article(&http(), &format!("{}/widget-2", server.uri()))
        .await
        .unwrap();
    store_article(
        conn,
        &id,
        &article.markdown,
        t0,
        cfg.refresh.readability_cache_days,
    )
    .unwrap();

    // Reopen within 7 days: served from SQLite (the mock's expect(1) proves no second request).
    let day6 = ts("2025-12-21T09:00:00Z");
    let hit = cached_article(conn, &id, day6).unwrap().unwrap();
    assert_eq!(hit.markdown, article.markdown);

    // Day 7: expired for an unsaved item.
    let day7 = ts("2025-12-22T09:00:00Z");
    assert!(cached_article(conn, &id, day7).unwrap().is_none());

    // Saved items keep the article forever (offline reading).
    FeedsRepo::set_saved(conn, &id, true).unwrap();
    let year_later = ts("2026-12-22T09:00:00Z");
    assert!(cached_article(conn, &id, year_later).unwrap().is_some());
    server.verify().await;
}

fn view_with_badges(badges: Vec<SourceBadge>) -> FeedItemView {
    FeedItemView {
        item: FeedItemRecord {
            id: "i".into(),
            canonical_url: "https://github.com/acme/widget".into(),
            title: "Widget".into(),
            author: None,
            published_at: None,
            fetched_at: ts("2025-12-15T08:00:00Z"),
            summary: None,
            tags: Vec::new(),
            read: false,
            saved: false,
            sources: Vec::new(),
        },
        domain: Some("github.com".into()),
        interests: Vec::new(),
        muted_by: None,
        rank: 0.0,
        badges,
    }
}

fn badge(key: &str, label: &str, ext: Option<&str>, comments: Option<i64>) -> SourceBadge {
    SourceBadge {
        source_key: key.into(),
        source_name: key.into(),
        label: label.into(),
        score: Some(1),
        comments_count: comments,
        discussion_url: ext.map(|e| format!("https://discuss.example/{e}")),
        external_id: ext.map(str::to_owned),
    }
}

#[test]
fn discussions_are_listed_per_kind_for_the_picker() {
    let v = view_with_badges(vec![
        badge("hn:top", "HN", Some("41000001"), Some(3)),
        badge("hn:show", "HN", Some("41000001"), Some(3)),
        badge("lobsters:hottest", "Lobsters", Some("wdg2aa"), Some(3)),
        badge("devto:top", "dev.to", Some("99"), None),
        badge("github_trending:daily", "GH Trending", None, None),
    ]);
    let d = discussions(&v);
    assert_eq!(
        d.iter().map(|d| d.kind).collect::<Vec<_>>(),
        vec![DiscussionKind::Hn, DiscussionKind::Lobsters]
    );
    assert_eq!(d[0].label(), "HN · 3 comments");
    assert!(discussions(&view_with_badges(vec![badge("rss:x", "Blog", None, None)])).is_empty());
}

#[tokio::test]
async fn lobsters_comment_tree_client_parses_fixture() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/s/wdg2aa.json"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("lobsters_story.json")))
        .expect(1)
        .mount(&server)
        .await;
    let thread = LobstersClient::new(server.uri())
        .comment_tree(&http(), "wdg2aa")
        .await
        .unwrap();
    assert_eq!(thread.kind, DiscussionKind::Lobsters);
    assert_eq!(thread.title, "Widget 2.0 released");
    let shape: Vec<(usize, &str)> = thread
        .comments
        .iter()
        .map(|c| (c.depth, c.author.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        shape,
        vec![(0, "quiet_otter"), (1, "amber_finch"), (0, "grey_lark")]
    );
    assert_eq!(
        thread.comments[0].text,
        "The new layout engine is great.\n\nSecond paragraph."
    );
    assert_eq!(thread.comments[0].score, Some(12));
    // Path traversal / odd ids are refused before any request.
    assert!(
        LobstersClient::new(server.uri())
            .comment_tree(&http(), "../admin")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn hn_tree_reused_through_fetch_thread_and_failures_are_contained() {
    let server = MockServer::start().await;
    for (id, file) in [
        ("41000001", "hn_item_story.json"),
        ("41000010", "hn_item_41000010.json"),
        ("41000011", "hn_item_41000011.json"),
        ("41000012", "hn_item_41000012.json"),
    ] {
        Mock::given(path(format!("/v0/item/{id}.json")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture(file)))
            .mount(&server)
            .await;
    }
    Mock::given(path("/s/broken.json"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let endpoints = Endpoints {
        hn_firebase: server.uri(),
        lobsters: server.uri(),
        ..Endpoints::default()
    };
    let hn = Discussion {
        kind: DiscussionKind::Hn,
        id: "41000001".into(),
        url: Some("https://news.example/item?id=41000001".into()),
        comments_count: Some(3),
    };
    let thread = fetch_thread(&http(), &endpoints, &hn).await.unwrap();
    assert_eq!(thread.title, "Widget: a fast terminal UI toolkit");
    assert_eq!(
        thread.url.as_deref(),
        Some("https://news.example/item?id=41000001")
    );
    assert_eq!(thread.comments.len(), 2, "deleted comment dropped");
    assert_eq!(thread.comments[0].depth, 0);
    assert_eq!(thread.comments[0].text, "Looks great & fast.");
    assert_eq!(thread.comments[1].depth, 1);

    let broken = Discussion {
        kind: DiscussionKind::Lobsters,
        id: "broken".into(),
        url: None,
        comments_count: None,
    };
    let err = fetch_thread(&http(), &endpoints, &broken)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FeedError::Status { status: 500, .. }),
        "{err}"
    );
}

#[tokio::test]
async fn inline_images_are_fetched_with_type_and_size_limits() {
    use muster_feeds::{MAX_IMAGE_BYTES, fetch_image};
    let server = MockServer::start().await;
    let png = b"\x89PNG\r\n\x1a\nfixture".to_vec();
    Mock::given(method("GET"))
        .and(path("/img/ok.png"))
        .and(|r: &wiremock::Request| {
            r.headers
                .get("accept")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("image/"))
        })
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(png.clone()),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/page.html"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("<html></html>", "text/html"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/huge.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(vec![0u8; MAX_IMAGE_BYTES + 10]),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/at-cap.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(vec![1u8; MAX_IMAGE_BYTES]),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/slow.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(png.clone())
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let base = server.uri();
    let http = http();

    assert_eq!(
        fetch_image(&http, &format!("{base}/img/ok.png"))
            .await
            .unwrap(),
        png
    );
    let err = fetch_image(&http, &format!("{base}/img/page.html"))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("not an image (text/html)"),
        "{err}"
    );
    let err = fetch_image(&http, &format!("{base}/img/huge.png"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("image larger than"), "{err}");
    assert_eq!(
        fetch_image(&http, &format!("{base}/img/at-cap.png"))
            .await
            .unwrap()
            .len(),
        MAX_IMAGE_BYTES
    );
    let err = fetch_image(&http, &format!("{base}/img/missing.png"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, FeedError::Status { status: 404, .. }),
        "{err}"
    );
    let err = fetch_image(
        &http_with_timeout(Duration::from_millis(300)),
        &format!("{base}/img/slow.png"),
    )
    .await
    .unwrap_err();
    assert!(err.is_network(), "timeout is a network error: {err}");
    assert!(
        fetch_image(&http, "file:///etc/hosts").await.is_err(),
        "only http(s) images are fetched"
    );
}
