//! Background worker for the Feeds reader and the Home news widgets.
//!
//! The UI thread only sends [`FeedRequest`]s and drains [`FeedResponse`]s. Network work runs on a
//! private Tokio runtime; SQLite work runs on blocking threads against one shared [`Store`]
//! (never held across a network await), so a slow refresh never delays loading the cache, opening
//! a cached article, or saving an item.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use muster_core::FeedsConfig;
use muster_feeds::engine::skip_reason;
use muster_feeds::{
    CommentThread, Discussion, FeedEngine, FeedError, HttpClient, HttpPolicy, MuteKind, MuteRule,
    MuteSet, RefreshMode, SourceStatus, apply_fetches, cached_article, export_config,
    fetch_article, fetch_image, fetch_thread, reader_policy, store_article, sync_config,
};
use muster_store::{
    FeedItemRecord, FeedMuteRecord, FeedSource, FeedsRepo, RunOutcome, SchedulerRunsRepo, Store,
};

use crate::feeds::images::{IMAGE_LOAD_TIMEOUT, decode_image};

/// Everything the news widgets and the reader list render from (one SQLite read).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewsCache {
    pub items: Vec<FeedItemRecord>,
    pub sources: Vec<FeedSource>,
    pub mutes: Vec<FeedMuteRecord>,
}

/// Result of a background refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshSummary {
    /// Sources polled (not skipped).
    pub attempted: usize,
    pub failed: usize,
    /// New items stored.
    pub inserted: usize,
    /// Every polled source failed with a network error (offline).
    pub offline: bool,
    /// `(source name, error)` for failed sources.
    pub errors: Vec<(String, String)>,
    /// Ids of items that were new in this refresh (for the fade-in / new dot).
    pub new_item_ids: Vec<String>,
}

/// An article ready for the preview pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedArticle {
    pub markdown: String,
    /// Served from `feed_readability_cache` (no network request).
    pub from_cache: bool,
}

/// Work requested by the model.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedRequest {
    /// Read the cached items / sources / mutes from SQLite (no network).
    LoadCache,
    /// Poll sources (`Due` on first Home entry, `Manual` for `r` / `R`).
    Refresh {
        mode: RefreshMode,
        source_ids: Option<Vec<String>>,
    },
    /// Lazy readability load for the preview pane (cache first, then network).
    OpenArticle {
        item_id: String,
        url: String,
    },
    /// Fetch and decode one inline image of the opened article (only when the terminal
    /// supports graphics; never prefetched).
    LoadImage {
        item_id: String,
        url: String,
    },
    /// Fetch a discussion thread (`c`).
    LoadComments {
        item_id: String,
        discussion: Discussion,
    },
    SetSaved {
        item_id: String,
        saved: bool,
    },
    MarkRead {
        item_id: String,
    },
    /// Add a mute rule (applied immediately in SQLite).
    AddMute {
        kind: MuteKind,
        pattern: String,
    },
    /// Write SQLite sources / mutes back to `feeds.toml` (comment-preserving).
    ExportConfig,
}

/// Results delivered back to the model.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedResponse {
    Cache(Result<Box<NewsCache>, String>),
    Refreshed(Result<RefreshSummary, String>),
    Article {
        item_id: String,
        result: Result<LoadedArticle, String>,
    },
    Comments {
        item_id: String,
        result: Result<Box<CommentThread>, String>,
    },
    Image {
        item_id: String,
        url: String,
        result: Result<Arc<image::DynamicImage>, String>,
    },
    Saved {
        item_id: String,
        saved: bool,
        result: Result<(), String>,
    },
    MuteAdded {
        rule: String,
        result: Result<bool, String>,
    },
    ConfigExported(Result<String, String>),
}

/// How the worker reaches SQLite.
#[derive(Debug, Clone)]
pub enum StoreTarget {
    Path(PathBuf),
    /// Shared in-memory store (tests).
    Memory,
}

/// Worker configuration.
#[derive(Debug, Clone)]
pub struct FeedWorkerConfig {
    pub store: StoreTarget,
    pub feeds: FeedsConfig,
    pub feeds_file: Option<PathBuf>,
    /// Policy for source polling.
    pub refresh_policy: HttpPolicy,
    /// Policy for article / comment loads.
    pub reader_policy: HttpPolicy,
    /// Clock override (tests).
    pub now: Option<Timestamp>,
}

impl FeedWorkerConfig {
    /// Production defaults for `db_path` / `feeds_file`.
    #[must_use]
    pub fn new(db_path: PathBuf, feeds: FeedsConfig, feeds_file: Option<PathBuf>) -> Self {
        Self {
            store: StoreTarget::Path(db_path),
            feeds,
            feeds_file,
            refresh_policy: HttpPolicy::default(),
            reader_policy: reader_policy(),
            now: None,
        }
    }
}

/// Handle to the background feed worker thread.
pub struct FeedWorker {
    tx: Sender<FeedRequest>,
    rx: Receiver<FeedResponse>,
}

impl std::fmt::Debug for FeedWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedWorker").finish_non_exhaustive()
    }
}

type SharedStore = Arc<Mutex<Option<Store>>>;

struct Ctx {
    store: SharedStore,
    target: StoreTarget,
    feeds: FeedsConfig,
    feeds_file: Option<PathBuf>,
    refresh_http: Result<HttpClient, String>,
    reader_http: Result<HttpClient, String>,
    now: Option<Timestamp>,
    tx: Sender<FeedResponse>,
}

impl Ctx {
    fn now(&self) -> Timestamp {
        self.now.unwrap_or_else(Timestamp::now)
    }
}

/// Run `f` against the shared store (opened lazily) on the current (blocking) thread.
fn with_store<T>(
    store: &SharedStore,
    target: &StoreTarget,
    f: impl FnOnce(&mut Store) -> Result<T, FeedError>,
) -> Result<T, String> {
    let mut guard = store
        .lock()
        .map_err(|_| "feed store lock poisoned".to_owned())?;
    if guard.is_none() {
        let opened = match target {
            StoreTarget::Path(p) => {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                Store::open(p)
            }
            StoreTarget::Memory => Store::open_in_memory(),
        };
        *guard = Some(opened.map_err(|e| format!("database open failed: {e}"))?);
    }
    let s = guard
        .as_mut()
        .ok_or_else(|| "database unavailable".to_owned())?;
    f(s).map_err(|e| e.to_string())
}

impl FeedWorker {
    /// Spawn the worker thread.
    #[must_use]
    pub fn spawn(cfg: FeedWorkerConfig) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<FeedRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<FeedResponse>();
        let _ = thread::Builder::new()
            .name("muster-feeds".to_owned())
            .spawn(move || worker_loop(&req_rx, resp_tx, cfg));
        Self {
            tx: req_tx,
            rx: resp_rx,
        }
    }

    /// Queue a request (never blocks).
    pub fn send(&self, req: FeedRequest) {
        let _ = self.tx.send(req);
    }

    /// Drain all ready responses without blocking.
    pub fn drain(&self) -> Vec<FeedResponse> {
        self.rx.try_iter().collect()
    }

    /// Wait for one response (tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<FeedResponse> {
        self.rx.recv_timeout(timeout).ok()
    }
}

fn worker_loop(rx: &Receiver<FeedRequest>, tx: Sender<FeedResponse>, cfg: FeedWorkerConfig) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .thread_name("muster-feeds-io")
        .build()
        .ok();
    let ctx = Arc::new(Ctx {
        store: Arc::new(Mutex::new(None)),
        target: cfg.store,
        refresh_http: HttpClient::new(cfg.refresh_policy).map_err(|e| e.to_string()),
        reader_http: HttpClient::new(cfg.reader_policy).map_err(|e| e.to_string()),
        feeds: cfg.feeds,
        feeds_file: cfg.feeds_file,
        now: cfg.now,
        tx,
    });
    while let Ok(req) = rx.recv() {
        let Some(rt) = runtime.as_ref() else {
            let _ = ctx.tx.send(FeedResponse::Cache(Err(
                "async runtime unavailable".to_owned()
            )));
            continue;
        };
        let ctx = Arc::clone(&ctx);
        rt.spawn(async move { handle(ctx, req).await });
    }
}

async fn blocking<T: Send + 'static>(
    ctx: &Arc<Ctx>,
    f: impl FnOnce(&mut Store) -> Result<T, FeedError> + Send + 'static,
) -> Result<T, String> {
    let store = Arc::clone(&ctx.store);
    let target = ctx.target.clone();
    tokio::task::spawn_blocking(move || with_store(&store, &target, f))
        .await
        .map_err(|e| format!("feed worker task failed: {e}"))?
}

async fn load_cache(ctx: &Arc<Ctx>) -> Result<Box<NewsCache>, String> {
    let feeds = ctx.feeds.clone();
    let now = ctx.now();
    blocking(ctx, move |s| {
        // First run: mirror feeds.toml into SQLite (same rule as `muster feed refresh`).
        if FeedsRepo::list_sources(s.connection())?.is_empty() {
            sync_config(s.connection_mut(), &feeds, now)?;
        }
        let conn = s.connection();
        Ok(Box::new(NewsCache {
            items: FeedsRepo::list_items(conn, None)?,
            sources: FeedsRepo::list_sources(conn)?,
            mutes: FeedsRepo::list_mutes(conn)?,
        }))
    })
    .await
}

#[allow(clippy::too_many_lines)]
async fn handle(ctx: Arc<Ctx>, req: FeedRequest) {
    let tx = ctx.tx.clone();
    match req {
        FeedRequest::LoadCache => {
            let _ = tx.send(FeedResponse::Cache(load_cache(&ctx).await));
        }
        FeedRequest::Refresh { mode, source_ids } => {
            let result = refresh(&ctx, mode, source_ids).await;
            let ok = result.is_ok();
            let _ = tx.send(FeedResponse::Refreshed(result));
            if ok {
                let _ = tx.send(FeedResponse::Cache(load_cache(&ctx).await));
            }
        }
        FeedRequest::OpenArticle { item_id, url } => {
            let now = ctx.now();
            let id = item_id.clone();
            let cached = blocking(&ctx, move |s| cached_article(s.connection(), &id, now)).await;
            let result = match cached {
                Ok(Some(hit)) => Ok(LoadedArticle {
                    markdown: hit.markdown,
                    from_cache: true,
                }),
                Ok(None) => match &ctx.reader_http {
                    Ok(http) => match fetch_article(http, &url).await {
                        Ok(article) => {
                            let ttl = ctx.feeds.refresh.readability_cache_days;
                            let id = item_id.clone();
                            let md = article.markdown.clone();
                            if let Err(err) = blocking(&ctx, move |s| {
                                store_article(s.connection(), &id, &md, now, ttl)
                            })
                            .await
                            {
                                tracing::warn!(%err, "readability cache write failed");
                            }
                            Ok(LoadedArticle {
                                markdown: article.markdown,
                                from_cache: false,
                            })
                        }
                        Err(err) => Err(err.to_string()),
                    },
                    Err(err) => Err(err.clone()),
                },
                Err(err) => Err(err),
            };
            let _ = tx.send(FeedResponse::Article { item_id, result });
        }
        FeedRequest::LoadImage { item_id, url } => {
            let result = match &ctx.reader_http {
                Ok(http) => {
                    match tokio::time::timeout(IMAGE_LOAD_TIMEOUT, fetch_image(http, &url)).await {
                        Ok(Ok(bytes)) => tokio::task::spawn_blocking(move || decode_image(&bytes))
                            .await
                            .map_err(|e| format!("image decode task failed: {e}"))
                            .and_then(|r| r.map(Arc::new)),
                        Ok(Err(err)) => Err(err.to_string()),
                        Err(_) => Err("image load timed out".to_owned()),
                    }
                }
                Err(err) => Err(err.clone()),
            };
            let _ = tx.send(FeedResponse::Image {
                item_id,
                url,
                result,
            });
        }
        FeedRequest::LoadComments {
            item_id,
            discussion,
        } => {
            let endpoints = muster_feeds::Endpoints::from_config(&ctx.feeds.endpoints);
            let result = match &ctx.reader_http {
                Ok(http) => fetch_thread(http, &endpoints, &discussion)
                    .await
                    .map(Box::new)
                    .map_err(|e| e.to_string()),
                Err(err) => Err(err.clone()),
            };
            let _ = tx.send(FeedResponse::Comments { item_id, result });
        }
        FeedRequest::SetSaved { item_id, saved } => {
            let id = item_id.clone();
            let result = blocking(&ctx, move |s| {
                Ok(FeedsRepo::set_saved(s.connection(), &id, saved)?)
            })
            .await;
            let _ = tx.send(FeedResponse::Saved {
                item_id,
                saved,
                result,
            });
            let _ = tx.send(FeedResponse::Cache(load_cache(&ctx).await));
        }
        FeedRequest::MarkRead { item_id } => {
            let _ = blocking(&ctx, move |s| {
                Ok(FeedsRepo::set_read(s.connection(), &item_id, true)?)
            })
            .await;
        }
        FeedRequest::AddMute { kind, pattern } => {
            let rule = MuteRule::new(kind, &pattern);
            let (label, result) = match rule {
                Ok(rule) => {
                    let label = rule.to_string();
                    let now = ctx.now();
                    let r = blocking(&ctx, move |s| {
                        Ok(FeedsRepo::add_mute(
                            s.connection(),
                            rule.kind.as_str(),
                            &rule.pattern,
                            now,
                        )?)
                    })
                    .await;
                    (label, r)
                }
                Err(err) => (format!("{} {pattern}", kind.as_str()), Err(err.to_string())),
            };
            let _ = tx.send(FeedResponse::MuteAdded {
                rule: label,
                result,
            });
            let _ = tx.send(FeedResponse::Cache(load_cache(&ctx).await));
        }
        FeedRequest::ExportConfig => {
            let result = match ctx.feeds_file.clone() {
                None => Err("no feeds.toml path configured".to_owned()),
                Some(path) => {
                    blocking(&ctx, move |s| {
                        let report = export_config(s.connection(), &path, false)?;
                        let name = path.file_name().map_or_else(
                            || path.display().to_string(),
                            |n| n.to_string_lossy().into_owned(),
                        );
                        Ok(if report.changes.is_empty() {
                            format!("{name} already up to date")
                        } else {
                            format!(
                                "Saved to {name}: {}{}",
                                report.changes.join("; "),
                                if report.backup.is_some() {
                                    " (backup .bak kept)"
                                } else {
                                    ""
                                }
                            )
                        })
                    })
                    .await
                }
            };
            let _ = tx.send(FeedResponse::ConfigExported(result));
        }
    }
}

async fn refresh(
    ctx: &Arc<Ctx>,
    mode: RefreshMode,
    source_ids: Option<Vec<String>>,
) -> Result<RefreshSummary, String> {
    let http = ctx.refresh_http.clone()?;
    let feeds = ctx.feeds.clone();
    let now = ctx.now();
    let to_fetch = blocking(ctx, {
        let feeds = feeds.clone();
        move |s| {
            if FeedsRepo::list_sources(s.connection())?.is_empty() {
                sync_config(s.connection_mut(), &feeds, now)?;
            }
            let conn = s.connection();
            let mutes = MuteSet::from_records(&FeedsRepo::list_mutes(conn)?);
            let mut out = Vec::new();
            for source in FeedsRepo::list_sources(conn)? {
                if let Some(ids) = &source_ids {
                    if !ids.contains(&source.id) {
                        continue;
                    }
                } else if !source.in_config {
                    continue;
                }
                if skip_reason(&source, &mutes, &feeds, mode, now).is_none() {
                    out.push(source);
                }
            }
            let before: std::collections::HashSet<String> = FeedsRepo::list_items(conn, None)?
                .into_iter()
                .map(|i| i.id)
                .collect();
            // A scheduled refresh is marked in flight in `scheduler_runs`, so a daemon that
            // takes the scheduler lease meanwhile waits for it instead of fetching the same
            // sources again (ticket 28 P-53).
            let run = if mode == RefreshMode::Due && !out.is_empty() {
                let pid = std::process::id();
                Some(SchedulerRunsRepo::start(
                    conn,
                    "feeds",
                    &format!("tui pid {pid} (feeds)"),
                    pid,
                    now,
                )?)
            } else {
                None
            };
            Ok((out, before, run))
        }
    })
    .await?;
    let (to_fetch, before, run) = (to_fetch.0, to_fetch.1, to_fetch.2);
    if to_fetch.is_empty() {
        return Ok(RefreshSummary::default());
    }
    let result = fetch_and_apply(ctx, feeds, http, now, to_fetch, before).await;
    if let Some(run) = run {
        let (outcome, detail) = match &result {
            Ok(s) => (
                if s.attempted > 0 && s.failed == s.attempted {
                    RunOutcome::Error
                } else {
                    RunOutcome::Ok
                },
                format!("{} polled, {} failed (tui)", s.attempted, s.failed),
            ),
            Err(e) => (RunOutcome::Error, e.clone()),
        };
        let finished = ctx.now();
        let _ = blocking(ctx, move |s| {
            Ok(SchedulerRunsRepo::finish(
                s.connection(),
                run,
                outcome,
                Some(&detail),
                finished,
            )?)
        })
        .await;
    }
    result
}

async fn fetch_and_apply(
    ctx: &Arc<Ctx>,
    feeds: FeedsConfig,
    http: HttpClient,
    now: Timestamp,
    to_fetch: Vec<FeedSource>,
    before: std::collections::HashSet<String>,
) -> Result<RefreshSummary, String> {
    let engine = FeedEngine::with_http(&feeds, http);
    let fetches = engine.fetch_sources(to_fetch).await;
    let max_items = feeds.refresh.max_items_per_poll.max(1);
    let retention = i64::try_from(feeds.refresh.retention_days).unwrap_or(i64::MAX / 48);
    blocking(ctx, move |s| {
        let reports = apply_fetches(s.connection_mut(), fetches, max_items, now)?;
        let mut summary = RefreshSummary::default();
        let mut network_failures = 0;
        for r in &reports {
            match &r.status {
                SourceStatus::Updated { inserted, .. } => {
                    summary.attempted += 1;
                    summary.inserted += inserted;
                }
                SourceStatus::NotModified => summary.attempted += 1,
                SourceStatus::Failed { error, network } => {
                    summary.attempted += 1;
                    summary.failed += 1;
                    network_failures += usize::from(*network);
                    summary.errors.push((r.name.clone(), error.clone()));
                }
                SourceStatus::Skipped { .. } => {}
            }
        }
        summary.offline = summary.attempted > 0 && network_failures == summary.attempted;
        // Never prune while offline: the cache is what the user falls back on.
        if summary.failed < summary.attempted {
            FeedsRepo::prune_items(s.connection_mut(), now, retention)?;
            FeedsRepo::prune_readability(s.connection(), now)?;
        }
        summary.new_item_ids = FeedsRepo::list_items(s.connection(), None)?
            .into_iter()
            .map(|i| i.id)
            .filter(|id| !before.contains(id))
            .collect();
        Ok(summary)
    })
    .await
}
