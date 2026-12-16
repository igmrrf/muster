//! Async feed fetchers, URL deduplication, and readability extraction.

use thiserror::Error;

/// Errors returned by feed fetchers and parsers.
#[derive(Debug, Error)]
pub enum FeedError {
    /// HTTP transport failure.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    /// Feed parsing error.
    #[error("feed parse error: {0}")]
    Parse(String),
}
