//! Ticket 26 P-134: the TUI's scheduler link closes an in-flight background AI run as
//! interrupted when the lease leaves the TUI, through both `abandon_background_ai` calls in
//! `daemon_link.rs`:
//!
//! - the link shuts down (the TUI quits) while the request is in flight;
//! - a daemon starts and the TUI yields the lease to it.
//!
//! Without the call the claimed run stays `running` until the 15-minute stale rule. A local
//! wiremock provider (`auth = "none"`, slow reply) and a temp SQLite only: no live network.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use muster_core::config::AiProviderConfig;
use muster_core::{FeedsConfig, MusterConfig, MusterPaths};
use muster_daemon::RecordingNotifier;
use muster_daemon::ai_jobs::DIGEST_JOB;
use muster_daemon::daemon::{self, DaemonOptions};
use muster_daemon::scheduler::NoIntegrations;
use muster_store::{AiRepo, FeedsRepo, NewFeedItem, Store, WorkspacesRepo};
use muster_tui::daemon_link::DaemonLink;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// No feed source the scheduler could fetch: `hn:top` stays registered (it holds the digest's
/// item) but points at the discard port.
fn feeds() -> FeedsConfig {
    let mut cfg = FeedsConfig::default();
    cfg.endpoints.hn_algolia = Some("http://127.0.0.1:9".to_owned());
    cfg.endpoints.hn_firebase = Some("http://127.0.0.1:9".to_owned());
    cfg.aggregators = vec!["hn:top".into()];
    cfg.github_trending.enabled = false;
    cfg.oss_news.clear();
    cfg
}

/// `ai.digest_auto` on a keyless (`auth = "none"`) provider served by `server`.
fn config(server: &MockServer) -> MusterConfig {
    let mut c = MusterConfig::default();
    c.config.ai.provider = "fixture".into();
    c.config.ai.digest_auto = true;
    c.config.ai.providers.insert(
        "fixture".into(),
        AiProviderConfig {
            kind: Some("openai_compat".into()),
            base_url: Some(format!("{}/v1", server.uri())),
            auth: Some("none".into()),
            default_model: Some("fx-model".into()),
            ..AiProviderConfig::default()
        },
    );
    c.config.notifications.enabled = false;
    c.feeds = feeds();
    c
}

fn slow_provider(rt: &tokio::runtime::Runtime) -> MockServer {
    let server = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Digest.\"},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n",
                        "text/event-stream",
                    )
                    .set_delay(Duration::from_secs(20)),
            )
            .mount(&server),
    );
    server
}

/// Database with one unread feed item (so the digest sends) and AI consent for Personal.
fn seed(paths: &MusterPaths) {
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let mut store = Store::open(paths.db_file()).unwrap();
    let now = Timestamp::now();
    muster_feeds::sync_config(store.connection_mut(), &feeds(), now).unwrap();
    let hn = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
        .unwrap()
        .unwrap()
        .id;
    FeedsRepo::upsert_items(
        store.connection_mut(),
        &hn,
        &[NewFeedItem {
            canonical_url: "https://example.test/terminal-ui".to_owned(),
            title: "A fast terminal UI toolkit".to_owned(),
            published_at: Some(now),
            external_id: Some("41000001".to_owned()),
            score: Some(120),
            position: Some(0),
            ..NewFeedItem::default()
        }],
        now,
    )
    .unwrap();
    let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    AiRepo::grant_consent(store.connection(), "fixture", &[personal.id], now).unwrap();
}

fn digest_run(paths: &MusterPaths) -> Option<(Option<String>, Option<String>)> {
    let store = Store::open(paths.db_file()).unwrap();
    store
        .connection()
        .query_row(
            "SELECT outcome, detail FROM scheduler_runs WHERE job = ?1 ORDER BY id LIMIT 1",
            [DIGEST_JOB],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

fn requests(rt: &tokio::runtime::Runtime, server: &MockServer) -> usize {
    rt.block_on(server.received_requests())
        .unwrap_or_default()
        .len()
}

fn wait_for(mut f: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    f()
}

fn interrupted() -> Option<(Option<String>, Option<String>)> {
    Some((
        Some("error".to_owned()),
        Some(muster_store::INTERRUPTED_DETAIL.to_owned()),
    ))
}

/// The link (holding the lease, no daemon) has the digest request in flight.
fn link_with_request_in_flight(
    rt: &tokio::runtime::Runtime,
    server: &MockServer,
    paths: &MusterPaths,
) -> DaemonLink {
    seed(paths);
    let link = DaemonLink::spawn(paths.clone(), config(server));
    assert!(
        wait_for(|| requests(rt, server) == 1, Duration::from_secs(15)),
        "digest request in flight"
    );
    assert_eq!(
        digest_run(paths).map(|r| r.0),
        Some(Some("running".to_owned()))
    );
    link
}

#[test]
fn p134_link_shutdown_with_a_slow_ai_reply_closes_the_run_as_interrupted() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = slow_provider(&rt);
    let dir = tempfile::tempdir().unwrap();
    let paths = MusterPaths::from_roots(
        dir.path().join("c"),
        dir.path().join("d"),
        dir.path().join("s"),
    );
    let link = link_with_request_in_flight(&rt, &server, &paths);

    let started = Instant::now();
    link.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "quit does not wait"
    );
    assert_eq!(digest_run(&paths), interrupted());
}

#[test]
fn p134_yielding_the_lease_to_a_daemon_closes_the_run_as_interrupted() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = slow_provider(&rt);
    let dir = tempfile::tempdir().unwrap();
    let paths = MusterPaths::from_roots(
        dir.path().join("c"),
        dir.path().join("d"),
        dir.path().join("s"),
    );
    let link = link_with_request_in_flight(&rt, &server, &paths);

    // A daemon (AI off, nothing to fetch) starts; the TUI yields the lease to it.
    let daemon_cfg = MusterConfig {
        feeds: feeds(),
        ..MusterConfig::default()
    };
    let mut opts = DaemonOptions::production(paths.clone(), daemon_cfg);
    opts.notifier = Box::new(RecordingNotifier::new());
    opts.sync = Box::new(NoIntegrations);
    opts.tick = Duration::from_millis(100);
    opts.lease_retry = Duration::from_millis(50);
    opts.handle_signals = false;
    let shutdown = Arc::clone(&opts.shutdown);
    let handle = std::thread::spawn(move || daemon::run(opts));

    let closed = wait_for(
        || digest_run(&paths) == interrupted(),
        Duration::from_secs(10),
    );
    let at_yield = digest_run(&paths);
    shutdown.store(true, Ordering::SeqCst);
    let _ = handle.join();
    link.shutdown();
    assert!(
        closed,
        "the yield closes the run long before the 20 s reply: {at_yield:?}"
    );
}
