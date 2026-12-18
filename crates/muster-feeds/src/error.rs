//! Typed errors for the feed engine.

use thiserror::Error;

/// Errors returned by fetchers, parsers, config sync, and OPML handling.
///
/// A fetch error is always scoped to one source: the engine records it on that source and keeps
/// polling the others, leaving the cached items untouched.
#[derive(Debug, Error)]
pub enum FeedError {
    /// HTTP transport failure (DNS, connect, timeout, TLS, body read).
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),

    /// Non-success HTTP status after retries.
    #[error("http {status} from {url}")]
    Status {
        /// HTTP status code.
        status: u16,
        /// Requested URL.
        url: String,
    },

    /// Malformed feed / JSON payload.
    #[error("parse error: {0}")]
    Parse(String),

    /// Scraped HTML no longer has the expected structure (e.g. GitHub Trending markup change).
    #[error("unexpected page structure: {0}")]
    Markup(String),

    /// A URL that cannot be fetched or canonicalised.
    #[error("invalid url `{0}`")]
    InvalidUrl(String),

    /// Invalid `feeds.toml` feed entry (unknown aggregator, bad `owner/repo`, ...).
    #[error("feeds.toml: {0}")]
    Config(String),

    /// Unexpected internal failure while fetching one source (e.g. a panicked fetch task).
    #[error("internal error: {0}")]
    Internal(String),

    /// Invalid OPML document.
    #[error("invalid OPML: {0}")]
    Opml(String),

    /// The page cannot be shown in the reader (not HTML, no article content found).
    #[error("{0}")]
    Unreadable(String),

    /// SQLite failure.
    #[error("database error: {0}")]
    Store(#[from] muster_store::StoreError),

    /// File system failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl FeedError {
    /// `true` for transport failures and 5xx / 429 statuses (worth retrying later).
    #[must_use]
    pub fn is_network(&self) -> bool {
        match self {
            Self::Http(_) => true,
            Self::Status { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}
