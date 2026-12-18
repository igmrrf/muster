//! The refresh pipeline: pick due sources, fetch them concurrently (async), then persist the
//! results synchronously. A failing source never affects the others, and a failed poll leaves that
//! source's cached items untouched.
//!
//! Async callers (TUI, daemon) use [`FeedEngine::fetch_sources`] on their runtime and run
//! [`apply_fetches`] on a blocking thread. Synchronous callers (`muster feed refresh`) use
//! [`refresh_blocking`], which owns a short-lived current-thread runtime; it is the only place in
//! the CLI path that starts one.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::FeedsConfig;
use muster_store::{FeedSource, FeedsRepo, NewFeedItem};
use rusqlite::Connection;

use crate::config_sync::sync_config;
use crate::error::FeedError;
use crate::fetch::{FetchOutcome, FetchRequest, Validators};
use crate::http::{HttpClient, HttpPolicy};
use crate::mute::MuteSet;
use crate::sources::{Endpoints, build_fetcher};

/// Hard polling floor for aggregators (Lobsters asks for ≥ 5 minutes; applied to HN/dev.to too).
pub const AGGREGATOR_FLOOR: Duration = Duration::from_secs(5 * 60);
/// Longest persistent backoff after repeated failures.
pub const MAX_BACKOFF: Duration = Duration::from_secs(6 * 3600);

static RUNTIME_STARTS: AtomicUsize = AtomicUsize::new(0);

/// How many async runtimes [`refresh_blocking`] has started in this process (local commands must
/// keep this at zero).
#[must_use]
pub fn runtime_starts() -> usize {
    RUNTIME_STARTS.load(Ordering::SeqCst)
}

/// Which sources a refresh polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// Manual refresh: every enabled source, except aggregators polled within the 5-minute floor.
    Manual,
    /// Scheduled refresh: only sources whose interval elapsed and whose backoff expired.
    Due,
}

/// Refresh options.
#[derive(Debug, Clone)]
pub struct RefreshOptions {
    pub mode: RefreshMode,
    /// Limit to these source ids (from [`crate::resolve_source_filter`]).
    pub source_ids: Option<Vec<String>>,
    pub policy: HttpPolicy,
    /// Clock override for tests.
    pub now: Option<Timestamp>,
}

impl Default for RefreshOptions {
    fn default() -> Self {
        Self {
            mode: RefreshMode::Manual,
            source_ids: None,
            policy: HttpPolicy::default(),
            now: None,
        }
    }
}

/// Per-source refresh result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStatus {
    /// `200`: items stored.
    Updated {
        inserted: usize,
        merged: usize,
        updated: usize,
        /// Items dropped because they had no usable URL or title.
        skipped: usize,
        note: Option<String>,
    },
    /// `304 Not Modified`.
    NotModified,
    /// Fetch or parse failure for this source only; cache left intact.
    Failed { error: String, network: bool },
    /// Not polled (disabled, muted, floor, interval, backoff).
    Skipped { reason: String },
}

/// One source's line in a [`RefreshReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReport {
    pub key: String,
    pub name: String,
    pub status: SourceStatus,
}

/// Result of a refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub sources: Vec<SourceReport>,
    /// Items removed by retention pruning after the refresh.
    pub pruned: usize,
}

impl RefreshReport {
    /// Sources that were polled (not skipped).
    #[must_use]
    pub fn attempted(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| !matches!(s.status, SourceStatus::Skipped { .. }))
            .count()
    }

    /// Sources whose poll failed.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| matches!(s.status, SourceStatus::Failed { .. }))
            .count()
    }
}

/// The outcome of fetching one source (not yet persisted).
#[derive(Debug)]
pub struct SourceFetch {
    pub source: FeedSource,
    pub result: Result<FetchOutcome, FeedError>,
}

/// Concurrent fetcher over a shared HTTP client.
#[derive(Debug, Clone)]
pub struct FeedEngine {
    http: HttpClient,
    endpoints: Endpoints,
    max_items: usize,
}

impl FeedEngine {
    /// Engine for `cfg` (endpoints and per-poll cap) with `policy`.
    pub fn new(cfg: &FeedsConfig, policy: HttpPolicy) -> Result<Self, FeedError> {
        Ok(Self {
            http: HttpClient::new(policy)?,
            endpoints: Endpoints::from_config(&cfg.endpoints),
            max_items: cfg.refresh.max_items_per_poll.max(1),
        })
    }

    /// Engine over an existing client, sharing its connection pool and per-host rate limiter
    /// (the TUI keeps one client alive across refreshes).
    #[must_use]
    pub fn with_http(cfg: &FeedsConfig, http: HttpClient) -> Self {
        Self {
            http,
            endpoints: Endpoints::from_config(&cfg.endpoints),
            max_items: cfg.refresh.max_items_per_poll.max(1),
        }
    }

    /// The shared HTTP client (also used by [`crate::HnClient`] for comment trees).
    #[must_use]
    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// Resolved endpoints.
    #[must_use]
    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Fetch `sources` concurrently (per-host spacing still applies). Results keep input order.
    pub async fn fetch_sources(&self, sources: Vec<FeedSource>) -> Vec<SourceFetch> {
        let mut set = tokio::task::JoinSet::new();
        let total = sources.len();
        // Kept so a panicked task still reports (and backs off) its source instead of vanishing.
        let originals = sources.clone();
        for (idx, source) in sources.into_iter().enumerate() {
            let http = self.http.clone();
            let max_items = self.max_items;
            let fetcher = build_fetcher(&source, &self.endpoints);
            set.spawn(async move {
                let result = match fetcher {
                    Ok(fetcher) => {
                        let req = FetchRequest {
                            validators: Validators {
                                etag: source.etag.clone(),
                                last_modified: source.last_modified.clone(),
                            },
                            max_items,
                        };
                        fetcher.fetch(&http, &req).await
                    }
                    Err(err) => Err(err),
                };
                (idx, SourceFetch { source, result })
            });
        }
        let mut out: Vec<Option<SourceFetch>> = (0..total).map(|_| None).collect();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((idx, fetch)) => out[idx] = Some(fetch),
                Err(err) => tracing::warn!(error = %err, "feed fetch task panicked"),
            }
        }
        out.into_iter()
            .zip(originals)
            .map(|(slot, source)| {
                slot.unwrap_or_else(|| SourceFetch {
                    source,
                    result: Err(FeedError::Internal("fetch task panicked".to_owned())),
                })
            })
            .collect()
    }
}

/// Persistent backoff after `fail_count` consecutive failures: `2^(n-1)` minutes, capped at 6 h.
#[must_use]
pub fn backoff_delay(fail_count: u32) -> Duration {
    let mins = 2u64.saturating_pow(fail_count.saturating_sub(1).min(20));
    Duration::from_secs(mins.saturating_mul(60)).min(MAX_BACKOFF)
}

/// Default polling interval for a source (§7.3): aggregators `aggregator_minutes` (≥ 5),
/// GitHub Trending 60 min daily / 6 h weekly+monthly, RSS / releases / arXiv `rss_minutes`.
/// A per-source `refresh_minutes` override wins (still floored for aggregators).
#[must_use]
pub fn interval_for(source: &FeedSource, cfg: &FeedsConfig) -> Duration {
    let mins = |m: u64| Duration::from_secs(m.saturating_mul(60));
    let base = match source.fetcher.as_str() {
        "hn" | "lobsters" | "devto" => mins(cfg.refresh.aggregator_minutes),
        "github_trending" => {
            if source.key.ends_with(":daily") {
                mins(60)
            } else {
                mins(360)
            }
        }
        _ => mins(cfg.refresh.rss_minutes),
    };
    let chosen = source
        .refresh_interval_sec
        .and_then(|s| u64::try_from(s).ok())
        .map_or(base, Duration::from_secs);
    if is_aggregator(source) {
        chosen.max(AGGREGATOR_FLOOR)
    } else {
        chosen
    }
}

fn is_aggregator(source: &FeedSource) -> bool {
    matches!(source.fetcher.as_str(), "hn" | "lobsters" | "devto")
}

fn since(now: Timestamp, then: Timestamp) -> Duration {
    Duration::from_secs(u64::try_from(now.duration_since(then).as_secs()).unwrap_or(0))
}

fn mins_label(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs >= 60 {
        format!("{}m", secs.div_ceil(60))
    } else {
        format!("{secs}s")
    }
}

/// Why `source` must not be polled now, or `None` when it may be.
#[must_use]
pub fn skip_reason(
    source: &FeedSource,
    mutes: &MuteSet,
    cfg: &FeedsConfig,
    mode: RefreshMode,
    now: Timestamp,
) -> Option<String> {
    if !source.enabled || !source.in_config {
        return Some("disabled".to_owned());
    }
    if let Some(rule) = mutes.source_rule(&source.key, &source.fetcher, &source.name) {
        return Some(format!("muted ({rule}); polling paused"));
    }
    let last = source.last_fetched_at;
    if mode == RefreshMode::Due
        && let Some(next) = source.next_attempt_at
        && next > now
    {
        return Some(format!(
            "backing off after {} failure(s)",
            source.fail_count
        ));
    }
    if is_aggregator(source)
        && let Some(last) = last
    {
        let age = since(now, last);
        if age < AGGREGATOR_FLOOR {
            return Some(format!(
                "polled {} ago (5m floor)",
                mins_label(age.max(Duration::from_secs(1)))
            ));
        }
    }
    if mode == RefreshMode::Due
        && let Some(last) = last
    {
        let interval = interval_for(source, cfg);
        if since(now, last) < interval {
            return Some(format!("not due (every {})", mins_label(interval)));
        }
    }
    None
}

/// Persist fetch results: store items (cap, canonicalise, dedupe), validators and backoff state.
pub fn apply_fetches(
    conn: &mut Connection,
    fetches: Vec<SourceFetch>,
    max_items: usize,
    now: Timestamp,
) -> Result<Vec<SourceReport>, FeedError> {
    let mut out = Vec::new();
    for SourceFetch { source, result } in fetches {
        let status = match result {
            Ok(FetchOutcome::NotModified) => {
                FeedsRepo::record_not_modified(conn, &source.id, now)?;
                SourceStatus::NotModified
            }
            Ok(FetchOutcome::Fetched {
                items,
                validators,
                note,
            }) => {
                let fetched = items.len().min(max_items);
                let normalised: Vec<NewFeedItem> = items
                    .iter()
                    .take(max_items)
                    .enumerate()
                    .filter_map(|(pos, item)| item.normalise(pos))
                    .collect();
                let skipped = fetched - normalised.len();
                let report = FeedsRepo::upsert_items(conn, &source.id, &normalised, now)?;
                FeedsRepo::record_fetch_success(
                    conn,
                    &source.id,
                    validators.etag.as_deref(),
                    validators.last_modified.as_deref(),
                    now,
                )?;
                SourceStatus::Updated {
                    inserted: report.inserted,
                    merged: report.merged,
                    updated: report.updated,
                    skipped,
                    note,
                }
            }
            Err(err) => {
                let network = err.is_network();
                let delay = backoff_delay(source.fail_count.saturating_add(1));
                let next = now
                    .checked_add(SignedDuration::try_from(delay).unwrap_or(SignedDuration::ZERO))
                    .unwrap_or(now);
                let message = err.to_string();
                tracing::warn!(source = %source.key, error = %message, "feed source failed");
                FeedsRepo::record_fetch_failure(conn, &source.id, &message, next, now)?;
                SourceStatus::Failed {
                    error: message,
                    network,
                }
            }
        };
        out.push(SourceReport {
            key: source.key,
            name: source.name,
            status,
        });
    }
    Ok(out)
}

/// Synchronous refresh for CLI use: auto-sync config into an empty source table, select sources,
/// fetch them on a private current-thread runtime, persist, then prune by retention.
///
/// Must not be called from inside an async runtime (use [`FeedEngine`] + [`apply_fetches`]).
pub fn refresh_blocking(
    conn: &mut Connection,
    cfg: &FeedsConfig,
    opts: &RefreshOptions,
) -> Result<RefreshReport, FeedError> {
    let now = opts.now.unwrap_or_else(Timestamp::now);
    if FeedsRepo::list_sources(conn)?.is_empty() {
        sync_config(conn, cfg, now)?;
    }
    let mutes = MuteSet::from_records(&FeedsRepo::list_mutes(conn)?);
    let mut report = RefreshReport::default();
    let mut to_fetch = Vec::new();
    for source in FeedsRepo::list_sources(conn)? {
        if let Some(ids) = &opts.source_ids
            && !ids.contains(&source.id)
        {
            continue;
        }
        if !source.in_config && opts.source_ids.is_none() {
            continue;
        }
        match skip_reason(&source, &mutes, cfg, opts.mode, now) {
            Some(reason) => report.sources.push(SourceReport {
                key: source.key.clone(),
                name: source.name.clone(),
                status: SourceStatus::Skipped { reason },
            }),
            None => to_fetch.push(source),
        }
    }

    if !to_fetch.is_empty() {
        let engine = FeedEngine::new(cfg, opts.policy.clone())?;
        RUNTIME_STARTS.fetch_add(1, Ordering::SeqCst);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let fetches = rt.block_on(engine.fetch_sources(to_fetch));
        drop(rt);
        let applied = apply_fetches(conn, fetches, engine.max_items, now)?;
        report.sources.extend(applied);
    }

    // When every poll failed (offline, say) nothing was confirmed as still listed, so pruning now
    // would delete the cache the user is about to fall back on. Prune on the next refresh that
    // reaches at least one source.
    if report.attempted() == 0 || report.failed() < report.attempted() {
        let retention = i64::try_from(cfg.refresh.retention_days).unwrap_or(i64::MAX / 48);
        report.pruned = FeedsRepo::prune_items(conn, now, retention)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_store::FeedSourceKind;

    fn source(fetcher: &str, key: &str) -> FeedSource {
        FeedSource {
            id: "s".into(),
            key: key.into(),
            name: key.into(),
            kind: FeedSourceKind::Aggregator,
            fetcher: fetcher.into(),
            url: "https://example.com".into(),
            enabled: true,
            in_config: true,
            refresh_interval_sec: None,
            etag: None,
            last_modified: None,
            last_fetched_at: None,
            last_success_at: None,
            fail_count: 0,
            next_attempt_at: None,
            last_error: None,
        }
    }

    fn now() -> Timestamp {
        "2026-12-17T12:00:00Z".parse().unwrap()
    }

    fn mins_ago(m: i64) -> Timestamp {
        now() - SignedDuration::from_mins(m)
    }

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        assert_eq!(backoff_delay(1), Duration::from_secs(60));
        assert_eq!(backoff_delay(2), Duration::from_secs(120));
        assert_eq!(backoff_delay(4), Duration::from_secs(480));
        assert_eq!(backoff_delay(30), MAX_BACKOFF);
    }

    #[test]
    fn intervals_follow_spec_defaults_and_floor() {
        let cfg = FeedsConfig::default();
        assert_eq!(
            interval_for(&source("hn", "hn:top"), &cfg),
            Duration::from_secs(15 * 60)
        );
        assert_eq!(
            interval_for(&source("github_trending", "github_trending:daily"), &cfg),
            Duration::from_secs(3600)
        );
        assert_eq!(
            interval_for(&source("github_trending", "github_trending:weekly"), &cfg),
            Duration::from_secs(6 * 3600)
        );
        assert_eq!(
            interval_for(&source("rss", "rss:x"), &cfg),
            Duration::from_secs(3600)
        );
        let mut fast = source("lobsters", "lobsters:hottest");
        fast.refresh_interval_sec = Some(60);
        assert_eq!(
            interval_for(&fast, &cfg),
            AGGREGATOR_FLOOR,
            "5 minute floor"
        );
    }

    #[test]
    fn skip_rules_floor_due_backoff_mute_disabled() {
        let cfg = FeedsConfig::default();
        let none = MuteSet::default();
        let mut lob = source("lobsters", "lobsters:hottest");
        lob.last_fetched_at = Some(mins_ago(2));
        assert!(
            skip_reason(&lob, &none, &cfg, RefreshMode::Manual, now())
                .unwrap()
                .contains("5m floor")
        );
        lob.last_fetched_at = Some(mins_ago(6));
        assert!(skip_reason(&lob, &none, &cfg, RefreshMode::Manual, now()).is_none());
        assert!(
            skip_reason(&lob, &none, &cfg, RefreshMode::Due, now())
                .unwrap()
                .contains("not due")
        );
        lob.last_fetched_at = Some(mins_ago(16));
        assert!(skip_reason(&lob, &none, &cfg, RefreshMode::Due, now()).is_none());

        // RSS has no floor for manual refresh.
        let mut rss = source("rss", "rss:x");
        rss.last_fetched_at = Some(mins_ago(1));
        assert!(skip_reason(&rss, &none, &cfg, RefreshMode::Manual, now()).is_none());
        rss.next_attempt_at = Some(now() + SignedDuration::from_mins(3));
        rss.last_fetched_at = Some(mins_ago(120));
        rss.fail_count = 2;
        assert!(
            skip_reason(&rss, &none, &cfg, RefreshMode::Due, now())
                .unwrap()
                .contains("backing off")
        );

        let muted = MuteSet::new(vec![crate::MuteRule::parse("source", "lobsters").unwrap()]);
        assert!(
            skip_reason(&lob, &muted, &cfg, RefreshMode::Manual, now())
                .unwrap()
                .contains("paused")
        );
        lob.enabled = false;
        assert_eq!(
            skip_reason(&lob, &none, &cfg, RefreshMode::Manual, now()).unwrap(),
            "disabled"
        );
    }
}
