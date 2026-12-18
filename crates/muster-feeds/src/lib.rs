//! Async feed engine for Muster (SPEC §7.3, §7.4).
//!
//! - [`fetch`]: the [`FeedFetcher`] trait and the six v1 fetchers (Hacker News, Lobsters, GitHub
//!   Trending, dev.to, generic RSS/Atom/JSON Feed incl. GitHub `releases.atom`, opt-in arXiv).
//! - [`http`]: conditional GET (ETag / If-Modified-Since), retries with exponential backoff and a
//!   per-host rate limiter.
//! - [`canonical`]: canonical URL rules for cross-source deduplication.
//! - [`interests`], [`mute`], [`rank`], [`view`]: whole-word interest matching, reversible mutes,
//!   the `Ranked` score, and the merged / per-source item lists.
//! - [`engine`]: fetch sources concurrently, then persist results through `muster-store`
//!   ([`engine::apply_fetches`]), or do both from synchronous code with
//!   [`engine::refresh_blocking`].
//! - [`readability`]: lazy article extraction for the reader preview and its SQLite cache.
//! - [`comments`]: HN / Lobsters discussion threads for the reader's `c` key.
//! - [`config_sync`], [`opml`]: `feeds.toml` ↔ SQLite reconciliation and OPML import/export.
//!
//! Network work is async (Tokio + reqwest). SQLite access is synchronous; async callers should run
//! [`engine::apply_fetches`] and [`view::list_feed`] off their async threads.

pub mod canonical;
pub mod comments;
pub mod config_sync;
pub mod engine;
pub mod error;
pub mod fetch;
pub mod http;
pub mod interests;
pub mod mute;
pub mod opml;
pub mod rank;
pub mod readability;
pub mod sources;
pub mod view;

pub use canonical::{canonicalize_url, host_of};
pub use comments::{
    CommentNode, CommentThread, Discussion, DiscussionKind, LobstersClient, discussions,
    fetch_thread, flatten_hn, parse_lobsters_thread,
};
pub use config_sync::{
    ExportReport, SyncReport, export_config, export_config_text, sync_config,
    write_atomic_with_backup,
};
pub use engine::{
    FeedEngine, RefreshMode, RefreshOptions, RefreshReport, SourceFetch, SourceReport,
    SourceStatus, apply_fetches, refresh_blocking, runtime_starts,
};
pub use error::FeedError;
pub use fetch::hn::{CommentLimits, HnClient, HnComment, HnItem};
pub use fetch::{FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, Validators};
pub use http::{HttpClient, HttpDocument, HttpPolicy};
pub use interests::{InterestMatcher, phrase_matches};
pub use mute::{MuteKind, MuteRule, MuteSet};
pub use opml::{
    OpmlOutline, config_outlines, import_into_config, parse_opml, remove_from_config, render_opml,
};
pub use readability::{
    Article, ArticleImage, MAX_IMAGE_BYTES, cached_article, extract_article, fetch_article,
    fetch_image, html_fragment_to_text, reader_policy, store_article,
};
pub use sources::{Endpoints, build_fetcher, resolve_source_filter, source_label, source_specs};
pub use view::{FeedItemView, FeedQuery, FeedSort, SourceBadge, list_feed};
