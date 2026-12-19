//! Ticket 28 P-53 (review R1-4): the TUI feed worker marks a scheduled (`Due`) refresh in
//! `scheduler_runs` while it runs and finishes the row afterwards, so a daemon that takes the
//! scheduler lease meanwhile waits for it; a manual refresh (`r` / `R`) writes no row. Worker
//! against a temp SQLite and a local wiremock server (no live network).

use std::path::Path;
use std::time::{Duration, Instant};

use muster_core::FeedsConfig;
use muster_feeds::RefreshMode;
use muster_store::{SchedulerRunsRepo, Store};
use muster_tui::feeds::worker::{FeedRequest, FeedResponse, FeedWorker, FeedWorkerConfig};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// One aggregator (`hn:top`) served by `base`; everything else off.
fn feeds_cfg(base: &str) -> FeedsConfig {
    let mut cfg = FeedsConfig::default();
    cfg.endpoints.hn_algolia = Some(base.to_owned());
    cfg.endpoints.hn_firebase = Some(base.to_owned());
    cfg.aggregators = vec!["hn:top".into()];
    cfg.github_trending.enabled = false;
    cfg.oss_news.clear();
    cfg
}

fn worker_for(db: &Path, cfg: FeedsConfig) -> FeedWorker {
    let mut wc = FeedWorkerConfig::new(db.to_path_buf(), cfg, None);
    wc.refresh_policy.retries = 0;
    wc.refresh_policy.host_min_interval = Duration::ZERO;
    FeedWorker::spawn(wc)
}

fn refresh(w: &FeedWorker, mode: RefreshMode) {
    w.send(FeedRequest::Refresh {
        mode,
        source_ids: None,
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match w.recv_timeout(left) {
            Some(FeedResponse::Refreshed(r)) => {
                let s = r.expect("refresh ok");
                assert_eq!((s.attempted, s.failed), (1, 0), "{s:?}");
                return;
            }
            Some(_) => {}
            None => panic!("refresh timed out"),
        }
    }
}

async fn hn_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"hits":[{"objectID":"52000001","title":"Fixture post","url":"https://post.example/a","points":3,"num_comments":0,"created_at":"2025-12-15T08:00:00Z","author":"sample_dev"}]}"#,
        ))
        .mount(&server)
        .await;
    server
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p53_due_refresh_leaves_one_finished_feeds_run() {
    let server = hn_server().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let w = worker_for(&db, feeds_cfg(&server.uri()));
    tokio::task::block_in_place(|| refresh(&w, RefreshMode::Due));
    let store = Store::open(&db).unwrap();
    let conn = store.connection();
    assert_eq!(SchedulerRunsRepo::count(conn, "feeds").unwrap(), 1);
    let run = SchedulerRunsRepo::last(conn, "feeds").unwrap().unwrap();
    assert_eq!(run.outcome, "ok", "{run:?}");
    assert!(
        run.finished_at.is_some(),
        "finished, not left running: {run:?}"
    );
    assert!(run.holder.starts_with("tui pid "), "{run:?}");
    assert!(
        !SchedulerRunsRepo::running_since(conn, "feeds", run.started_at).unwrap(),
        "no open feeds run holds the daemon's feed job"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p53_manual_refresh_writes_no_scheduler_run() {
    let server = hn_server().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("muster.db");
    let w = worker_for(&db, feeds_cfg(&server.uri()));
    tokio::task::block_in_place(|| refresh(&w, RefreshMode::Manual));
    let store = Store::open(&db).unwrap();
    assert_eq!(
        SchedulerRunsRepo::count(store.connection(), "feeds").unwrap(),
        0
    );
}
