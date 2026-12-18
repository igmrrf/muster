//! Pure mapping from the cached feed rows to what the Home news widgets and the reader list show:
//! which sources a widget reads, the deduplicated item views (combined source badges, interest
//! badges, mutes applied), and the reader's source pane.

use jiff::Timestamp;
use muster_core::FeedsConfig;
use muster_core::config::WidgetConfig;
use muster_feeds::sources::url_identity;
use muster_feeds::view::{FeedQuery, FeedSort, build_views};
use muster_feeds::{FeedItemView, InterestMatcher, MuteSet};
use muster_store::FeedSource;

use crate::feeds::worker::NewsCache;

/// News widget kinds backed by the feed cache (`digest` is the AI digest, rendered elsewhere).
pub const FEED_BACKED_KINDS: [&str; 5] =
    ["feed", "oss_news", "github_trending", "releases", "arxiv"];

/// Whether `kind` renders feed items.
#[must_use]
pub fn is_feed_widget(kind: &str) -> bool {
    FEED_BACKED_KINDS.contains(&kind)
}

/// One row of the reader's sources pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderSource {
    /// Merged view of every source (default `Ranked`).
    All,
    /// Read-later queue (saved items, exempt from mutes and retention).
    Saved,
    /// A single source (default `Newest`).
    Source {
        id: String,
        key: String,
        label: String,
    },
}

impl ReaderSource {
    /// Display label.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::All => "All sources",
            Self::Saved => "Read later",
            Self::Source { label, .. } => label,
        }
    }

    /// Default sort: `Ranked` for merged views, `Newest` for one source and the saved queue.
    #[must_use]
    pub fn default_sort(&self) -> FeedSort {
        match self {
            Self::All => FeedSort::Ranked,
            Self::Saved | Self::Source { .. } => FeedSort::Newest,
        }
    }
}

/// Short label for a source in the reader pane (`HN top`, `Lobsters hottest`, feed names).
#[must_use]
pub fn source_display(s: &FeedSource) -> String {
    let (provider, rest) = s.key.split_once(':').unwrap_or((s.key.as_str(), ""));
    match provider {
        "hn" => format!("HN {rest}"),
        "lobsters" => format!("Lobsters {}", rest.replace("tag/", "#")),
        "devto" => format!("dev.to {}", rest.replace("tag/", "#")),
        "github_trending" => format!("GH Trending {}", rest.replace(':', " ")),
        "arxiv" => format!("arXiv {rest}"),
        _ => s.name.clone(),
    }
}

/// Sources pane rows: `All`, `Saved`, then every configured, enabled source in file order.
#[must_use]
pub fn reader_sources(cache: &NewsCache) -> Vec<ReaderSource> {
    let mut out = vec![ReaderSource::All, ReaderSource::Saved];
    out.extend(
        cache
            .sources
            .iter()
            .filter(|s| s.in_config && s.enabled)
            .map(|s| ReaderSource::Source {
                id: s.id.clone(),
                key: s.key.clone(),
                label: source_display(s),
            }),
    );
    out
}

fn views_for(
    cache: &NewsCache,
    cfg: &FeedsConfig,
    keep: impl Fn(&muster_store::FeedItemRecord) -> bool,
    sort: FeedSort,
    limit: Option<usize>,
    now: Timestamp,
) -> Vec<FeedItemView> {
    let items = cache.items.iter().filter(|i| keep(i)).cloned().collect();
    build_views(
        items,
        &MuteSet::from_records(&cache.mutes),
        &InterestMatcher::new(&cfg.interests),
        &FeedQuery {
            source_ids: None,
            sort,
            include_muted: false,
            limit,
        },
        now,
    )
}

/// Items for the reader's selected source.
#[must_use]
pub fn reader_items(
    cache: &NewsCache,
    cfg: &FeedsConfig,
    source: &ReaderSource,
    sort: FeedSort,
    now: Timestamp,
) -> Vec<FeedItemView> {
    match source {
        ReaderSource::All => views_for(cache, cfg, |_| true, sort, None, now),
        ReaderSource::Saved => views_for(cache, cfg, |i| i.saved, sort, None, now),
        ReaderSource::Source { id, .. } => views_for(
            cache,
            cfg,
            |i| i.sources.iter().any(|s| &s.source_id == id),
            sort,
            None,
            now,
        ),
    }
}

/// Source ids a news widget reads.
#[must_use]
pub fn widget_source_ids(w: &WidgetConfig, cache: &NewsCache, cfg: &FeedsConfig) -> Vec<String> {
    let explicit = |s: &FeedSource| {
        w.sources.iter().any(|want| {
            let want = want.trim().to_lowercase();
            s.key.to_lowercase() == want
                || s.fetcher == want
                || s.name.to_lowercase() == want
                || (want.starts_with("http") && url_identity(&want) == url_identity(&s.url))
        })
    };
    let oss_urls: Vec<String> = cfg.oss_news.iter().map(|f| url_identity(&f.url)).collect();
    cache
        .sources
        .iter()
        .filter(|s| s.enabled)
        .filter(|s| {
            if !w.sources.is_empty() {
                return explicit(s);
            }
            match w.kind.as_str() {
                "feed" => s.in_config && matches!(s.fetcher.as_str(), "hn" | "lobsters" | "devto"),
                "oss_news" => s.fetcher == "rss" && oss_urls.contains(&url_identity(&s.url)),
                "github_trending" => {
                    s.fetcher == "github_trending"
                        && (w.language.is_empty()
                            || w.language.iter().any(|l| {
                                s.key
                                    .to_lowercase()
                                    .contains(&format!(":{}:", l.to_lowercase()))
                            }))
                }
                "releases" => s.fetcher == "releases",
                "arxiv" => s.fetcher == "arxiv",
                _ => false,
            }
        })
        .map(|s| s.id.clone())
        .collect()
}

/// Deduplicated, mute-filtered rows for a news widget (`feed` ranked, the others newest first).
#[must_use]
pub fn widget_items(
    w: &WidgetConfig,
    cache: &NewsCache,
    cfg: &FeedsConfig,
    now: Timestamp,
) -> Vec<FeedItemView> {
    let ids = widget_source_ids(w, cache, cfg);
    if ids.is_empty() {
        return Vec::new();
    }
    let sort = if w.kind == "feed" {
        FeedSort::Ranked
    } else {
        FeedSort::Newest
    };
    views_for(
        cache,
        cfg,
        |i| i.sources.iter().any(|s| ids.contains(&s.source_id)),
        sort,
        Some(50),
        now,
    )
}

/// Compact age label (`5m`, `3h`, `2d`).
#[must_use]
pub fn age_label(then: Timestamp, now: Timestamp) -> String {
    let secs = now.as_second().saturating_sub(then.as_second()).max(0);
    match secs {
        0..=59 => "now".to_owned(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}
