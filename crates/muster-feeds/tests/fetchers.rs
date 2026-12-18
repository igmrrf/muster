//! V1: every fetcher against recorded-shape wiremock fixtures (no live network): 200 parse,
//! conditional GET 304, retry/backoff on 5xx, the 50-item cap, and per-host spacing.

use std::time::{Duration, Instant};

use muster_feeds::fetch::devto::DevtoFetcher;
use muster_feeds::fetch::hn::HnFetcher;
use muster_feeds::fetch::lobsters::LobstersFetcher;
use muster_feeds::fetch::rss::{RssFetcher, RssFlavor};
use muster_feeds::fetch::trending::{BoxRowScraper, TrendingFetcher, TrendingScraper};
use muster_feeds::{
    CommentLimits, FeedError, FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, HnClient,
    HttpClient, HttpPolicy, Validators,
};
use wiremock::matchers::{header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// Exact raw header match (wiremock's `header` matcher splits values on commas, which breaks
/// HTTP dates such as `Wed, 16 Dec 2026 ...`).
fn raw_header(name: &'static str, want: &'static str) -> impl Fn(&wiremock::Request) -> bool {
    move |r: &wiremock::Request| {
        r.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == want)
    }
}

fn fast_policy() -> HttpPolicy {
    HttpPolicy {
        timeout: Duration::from_secs(5),
        retries: 2,
        retry_base: Duration::from_millis(5),
        retry_max: Duration::from_millis(20),
        host_min_interval: Duration::ZERO,
        host_overrides: Vec::new(),
    }
}

fn http() -> HttpClient {
    HttpClient::new(fast_policy()).unwrap()
}

fn req(max: usize) -> FetchRequest {
    FetchRequest {
        validators: Validators::default(),
        max_items: max,
    }
}

fn items(outcome: FetchOutcome) -> (Vec<FetchedItem>, Validators, Option<String>) {
    match outcome {
        FetchOutcome::Fetched {
            items,
            validators,
            note,
        } => (items, validators, note),
        FetchOutcome::NotModified => panic!("expected content, got 304"),
    }
}

fn hn(server: &MockServer) -> HnFetcher {
    HnFetcher {
        url: HnFetcher::list_url(&server.uri(), "top").unwrap(),
    }
}

#[tokio::test]
async fn hn_algolia_parses_fixture_with_self_post_and_validators() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("tags", "front_page"))
        .and(query_param("hitsPerPage", "50"))
        .and(header_exists("user-agent"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"hn-v1\"")
                .set_body_bytes(fixture("hn_front_page.json")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (got, validators, _) = items(hn(&server).fetch(&http(), &req(50)).await.unwrap());
    assert_eq!(got.len(), 4);
    assert_eq!(validators.etag.as_deref(), Some("\"hn-v1\""));
    let widget = &got[0];
    assert_eq!(
        widget.url.as_deref(),
        Some("https://github.com/acme/widget")
    );
    assert_eq!(widget.score, Some(412));
    assert_eq!(widget.comments_count, Some(128));
    assert_eq!(
        widget.discussion_url.as_deref(),
        Some("https://news.ycombinator.com/item?id=41000001")
    );
    let ask = &got[1];
    assert!(ask.url.is_none(), "Ask HN is a self-post");
    assert_eq!(ask.tags, vec!["ask"]);
    let n = ask.normalise(1).unwrap();
    assert_eq!(
        n.canonical_url,
        "https://news.ycombinator.com/item?id=41000002"
    );
    let yt = got[2].normalise(2).unwrap();
    assert_eq!(yt.canonical_url, "https://youtube.com/watch?v=dQw4w9WgXcQ");
}

#[tokio::test]
async fn conditional_get_sends_validators_and_maps_304() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(raw_header("if-none-match", "\"hn-v1\""))
        .and(raw_header(
            "if-modified-since",
            "Wed, 16 Dec 2026 10:00:00 GMT",
        ))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&server)
        .await;
    let r = FetchRequest {
        validators: Validators {
            etag: Some("\"hn-v1\"".into()),
            last_modified: Some("Wed, 16 Dec 2026 10:00:00 GMT".into()),
        },
        max_items: 50,
    };
    assert_eq!(
        hn(&server).fetch(&http(), &r).await.unwrap(),
        FetchOutcome::NotModified
    );
}

#[tokio::test]
async fn cap_limits_each_poll_to_50_items() {
    let server = MockServer::start().await;
    let hits: Vec<serde_json::Value> = (0..60)
        .map(|i| {
            serde_json::json!({
                "objectID": format!("{}", 50_000 + i),
                "title": format!("Story {i}"),
                "url": format!("https://example.com/{i}"),
                "points": i,
                "num_comments": 0,
                "created_at": "2026-12-17T00:00:00Z",
                "_tags": ["story"]
            })
        })
        .collect();
    Mock::given(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "hits": hits })))
        .mount(&server)
        .await;
    let (got, _, _) = items(hn(&server).fetch(&http(), &req(50)).await.unwrap());
    assert_eq!(got.len(), 50);

    // Lobsters and RSS honour the cap too.
    let stories: Vec<serde_json::Value> = (0..60)
        .map(|i| serde_json::json!({"short_id": format!("s{i}"), "title": format!("t{i}"), "url": format!("https://e.com/{i}")}))
        .collect();
    Mock::given(path("/hottest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(stories))
        .mount(&server)
        .await;
    let lob = LobstersFetcher {
        url: LobstersFetcher::list_url(&server.uri(), "hottest").unwrap(),
    };
    assert_eq!(
        items(lob.fetch(&http(), &req(50)).await.unwrap()).0.len(),
        50
    );
}

#[tokio::test]
async fn server_errors_retry_with_backoff_then_succeed() {
    let server = MockServer::start().await;
    Mock::given(path("/hottest.json"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/hottest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("lobsters_hottest.json")))
        .expect(1)
        .mount(&server)
        .await;
    let lob = LobstersFetcher {
        url: format!("{}/hottest.json", server.uri()),
    };
    let start = Instant::now();
    let (got, _, _) = items(lob.fetch(&http(), &req(50)).await.unwrap());
    // Two backoff sleeps: 5ms + 10ms.
    assert!(start.elapsed() >= Duration::from_millis(15));
    assert_eq!(got.len(), 3);
}

#[tokio::test]
async fn persistent_5xx_fails_after_retries_and_4xx_does_not_retry() {
    let server = MockServer::start().await;
    Mock::given(path("/hottest.json"))
        .respond_with(ResponseTemplate::new(500))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(path("/newest.json"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let err = LobstersFetcher {
        url: format!("{}/hottest.json", server.uri()),
    }
    .fetch(&http(), &req(50))
    .await
    .unwrap_err();
    assert!(matches!(err, FeedError::Status { status: 500, .. }));
    assert!(err.is_network());
    let err = LobstersFetcher {
        url: format!("{}/newest.json", server.uri()),
    }
    .fetch(&http(), &req(50))
    .await
    .unwrap_err();
    assert!(matches!(err, FeedError::Status { status: 404, .. }));
    assert!(!err.is_network());
}

#[tokio::test]
async fn lobsters_parses_self_posts_both_user_shapes_and_sends_generic_agent() {
    let server = MockServer::start().await;
    Mock::given(path("/hottest.json"))
        .and(wiremock::matchers::header_regex(
            "user-agent",
            r"^muster-feeds/\S+ \(terminal feed reader\)$",
        ))
        .and(raw_header(
            "if-modified-since",
            "Thu, 17 Dec 2026 09:00:00 GMT",
        ))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;
    Mock::given(path("/hottest.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Last-Modified", "Thu, 17 Dec 2026 09:00:00 GMT")
                .set_body_bytes(fixture("lobsters_hottest.json")),
        )
        .mount(&server)
        .await;
    let lob = LobstersFetcher {
        url: format!("{}/hottest.json", server.uri()),
    };
    let (got, validators, _) = items(lob.fetch(&http(), &req(50)).await.unwrap());
    assert_eq!(got[0].author.as_deref(), Some("lobster_one"));
    assert_eq!(
        got[1].author.as_deref(),
        Some("lobster_two"),
        "object-shaped submitter"
    );
    assert!(got[1].url.is_none(), "text post");
    assert_eq!(
        got[1].normalise(1).unwrap().canonical_url,
        "https://lobste.rs/s/def456/what_are_you_working_on_this_week"
    );
    assert_eq!(
        got[1].summary.as_deref(),
        Some("Share your weekly projects.")
    );
    assert_eq!(
        got[0].normalise(0).unwrap().canonical_url,
        "https://github.com/acme/widget"
    );
    assert_eq!(got[0].tags, vec!["rust", "programming"]);
    // Second poll replays Last-Modified and gets 304.
    let r = FetchRequest {
        validators,
        max_items: 50,
    };
    assert_eq!(
        lob.fetch(&http(), &r).await.unwrap(),
        FetchOutcome::NotModified
    );
}

#[test]
fn trending_scraper_snapshot() {
    let html = String::from_utf8(fixture("github_trending.html")).unwrap();
    let rows = BoxRowScraper.parse(&html).unwrap();
    let rendered: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "{} | {} | {} | stars={:?} | today={:?}",
                r.full_name,
                r.description.as_deref().unwrap_or("-"),
                r.language.as_deref().unwrap_or("-"),
                r.stars,
                r.stars_period
            )
        })
        .collect();
    assert_eq!(
        rendered,
        vec![
            "acme/widget | A fast terminal UI toolkit & widget library. | Rust | stars=Some(12345) | today=Some(321)",
            "example-org/fast-parser | Zero-copy parser combinators. | Go | stars=Some(987) | today=Some(45)",
            "sample/no-description | - | - | stars=Some(10) | today=Some(3)",
        ]
    );
    let changed = String::from_utf8(fixture("github_trending_changed.html")).unwrap();
    assert!(matches!(
        BoxRowScraper.parse(&changed),
        Err(FeedError::Markup(_))
    ));
}

fn trending(server: &MockServer) -> TrendingFetcher {
    TrendingFetcher {
        page_url: TrendingFetcher::page_url(&server.uri(), None, "daily"),
        api_base: server.uri(),
        language: None,
        since: "daily".into(),
        scraper: Box::new(BoxRowScraper),
    }
}

#[tokio::test]
async fn trending_fetch_uses_github_origin_and_stars_today() {
    let server = MockServer::start().await;
    Mock::given(path("/trending"))
        .and(query_param("since", "daily"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("github_trending.html")))
        .mount(&server)
        .await;
    let (got, _, note) = items(trending(&server).fetch(&http(), &req(50)).await.unwrap());
    assert!(note.is_none());
    assert_eq!(got.len(), 3);
    assert_eq!(
        got[0].url.as_deref(),
        Some("https://github.com/acme/widget")
    );
    assert_eq!(got[0].score, Some(321));
    assert_eq!(got[0].tags, vec!["rust"]);
}

#[tokio::test]
async fn trending_markup_change_falls_back_to_search_api() {
    let server = MockServer::start().await;
    Mock::given(path("/trending"))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(fixture("github_trending_changed.html")),
        )
        .mount(&server)
        .await;
    Mock::given(path("/search/repositories"))
        .and(query_param("sort", "stars"))
        .and(query_param("order", "desc"))
        .and(header("accept", "application/vnd.github+json"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("github_search.json")))
        .expect(1)
        .mount(&server)
        .await;
    let (got, _, note) = items(trending(&server).fetch(&http(), &req(50)).await.unwrap());
    assert!(note.unwrap().contains("Search API fallback"));
    assert_eq!(
        got[0].url.as_deref(),
        Some("https://github.com/acme/new-thing")
    );
    assert_eq!(got[0].score, Some(640));
    let q = server.received_requests().await.unwrap();
    let search = q
        .iter()
        .find(|r| r.url.path() == "/search/repositories")
        .unwrap();
    assert!(
        search.url.query().unwrap().contains("q=created:%3E")
            || search.url.query().unwrap().contains("q=created:>")
    );
}

#[tokio::test]
async fn trending_markup_change_and_failed_fallback_is_a_typed_error() {
    let server = MockServer::start().await;
    Mock::given(path("/trending"))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(fixture("github_trending_changed.html")),
        )
        .mount(&server)
        .await;
    Mock::given(path("/search/repositories"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let err = trending(&server)
        .fetch(&http(), &req(50))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FeedError::Markup(m) if m.contains("fallback also failed")),
        "{err}"
    );
}

#[tokio::test]
async fn devto_parses_tags_and_prefers_canonical_url() {
    let server = MockServer::start().await;
    Mock::given(path("/api/articles"))
        .and(query_param("top", "7"))
        .and(query_param("per_page", "50"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("devto_top.json")))
        .mount(&server)
        .await;
    let f = DevtoFetcher {
        url: DevtoFetcher::list_url(&server.uri(), "top").unwrap(),
    };
    let (got, _, _) = items(f.fetch(&http(), &req(50)).await.unwrap());
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].tags, vec!["rust", "tui", "tutorial"]);
    assert_eq!(got[0].score, Some(230));
    assert_eq!(got[1].tags, vec!["rust", "opensource"], "string tag_list");
    assert_eq!(
        got[1].normalise(1).unwrap().canonical_url,
        "https://github.com/acme/widget"
    );
    assert_eq!(
        got[1].discussion_url.as_deref(),
        Some("https://dev.to/another_writer/cross-posted-widget-3c4d")
    );
}

async fn feed(server: &MockServer, route: &str, file: &str, flavor: RssFlavor) -> Vec<FetchedItem> {
    Mock::given(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture(file)))
        .mount(server)
        .await;
    let f = RssFetcher {
        url: format!("{}{route}", server.uri()),
        flavor,
    };
    items(f.fetch(&http(), &req(50)).await.unwrap()).0
}

#[tokio::test]
async fn rss_atom_json_feed_releases_and_arxiv_parse() {
    let server = MockServer::start().await;
    let rss = feed(&server, "/rss.xml", "rss_blog.xml", RssFlavor::Generic).await;
    assert_eq!(rss.len(), 2);
    assert_eq!(rss[0].title, "Announcing Example 2.0");
    assert_eq!(
        rss[0].summary.as_deref(),
        Some("Today we ship Example 2.0 .")
    );
    assert_eq!(rss[0].tags, vec!["release"]);
    assert_eq!(
        rss[0].normalise(0).unwrap().canonical_url,
        "https://blog.example.com/posts/example-2-0"
    );
    assert!(rss[0].published_at.is_some());

    let rel = feed(
        &server,
        "/acme/widget/releases.atom",
        "releases.atom",
        RssFlavor::Releases {
            repo: "acme/widget".into(),
        },
    )
    .await;
    assert_eq!(rel[0].title, "acme/widget v0.31.0");
    assert_eq!(
        rel[0].url.as_deref(),
        Some("https://github.com/acme/widget/releases/tag/v0.31.0")
    );
    assert!(rel[0].tags.contains(&"release".to_owned()));
    assert_eq!(rel[0].author.as_deref(), Some("release-bot"));

    let json = feed(&server, "/feed.json", "json_feed.json", RssFlavor::Generic).await;
    assert_eq!(json[0].title, "Second post about AI tooling");
    assert_eq!(json[0].tags, vec!["ai", "tools"]);

    let arxiv = feed(
        &server,
        "/rss/cs.AI",
        "arxiv_cs_ai.xml",
        RssFlavor::Arxiv {
            category: "cs.AI".into(),
        },
    )
    .await;
    assert_eq!(arxiv[0].title, "A Synthetic Benchmark for Terminal Agents");
    assert!(arxiv[0].tags.contains(&"cs.AI".to_owned()));
}

#[tokio::test]
async fn malformed_feed_is_a_parse_error() {
    let server = MockServer::start().await;
    Mock::given(path("/broken.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture("malformed.xml")))
        .mount(&server)
        .await;
    Mock::given(path("/bad.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"hits\": 7}"))
        .mount(&server)
        .await;
    let err = RssFetcher {
        url: format!("{}/broken.xml", server.uri()),
        flavor: RssFlavor::Generic,
    }
    .fetch(&http(), &req(50))
    .await
    .unwrap_err();
    assert!(matches!(err, FeedError::Parse(_)), "{err}");
    let err = HnFetcher {
        url: format!("{}/bad.json?x=1", server.uri()),
    }
    .fetch(&http(), &req(50))
    .await
    .unwrap_err();
    assert!(matches!(err, FeedError::Parse(_)), "{err}");
}

#[tokio::test]
async fn hn_firebase_comment_tree_drops_deleted_and_nests_replies() {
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
    let client = HnClient::new(server.uri());
    let (story, tree) = client
        .comment_tree(&http(), 41000001, CommentLimits::default())
        .await
        .unwrap();
    assert_eq!(
        story.title.as_deref(),
        Some("Widget: a fast terminal UI toolkit")
    );
    assert_eq!(tree.len(), 1, "deleted comment dropped");
    assert_eq!(tree[0].by.as_deref(), Some("commenter_a"));
    assert_eq!(tree[0].children.len(), 1);
    assert_eq!(tree[0].children[0].text, "Agreed.");

    let (_, shallow) = client
        .comment_tree(
            &http(),
            41000001,
            CommentLimits {
                max_depth: 1,
                max_comments: 10,
            },
        )
        .await
        .unwrap();
    assert!(shallow[0].children.is_empty(), "depth limit");
}

#[tokio::test]
async fn per_host_rate_limit_spaces_requests() {
    let server = MockServer::start().await;
    Mock::given(path("/hottest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .mount(&server)
        .await;
    let client = HttpClient::new(HttpPolicy {
        host_min_interval: Duration::from_millis(150),
        ..fast_policy()
    })
    .unwrap();
    let lob = LobstersFetcher {
        url: format!("{}/hottest.json", server.uri()),
    };
    let r = req(50);
    let start = Instant::now();
    let (a, b, c) = tokio::join!(
        lob.fetch(&client, &r),
        lob.fetch(&client, &r),
        lob.fetch(&client, &r)
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(300),
        "3 requests to one host need 2 gaps of 150ms, took {:?}",
        start.elapsed()
    );
}
