//! Async external work and calendar provider sync adapters (GitHub, Linear, Jira, Google Calendar).

use thiserror::Error;

/// Errors returned by external sync providers.
#[derive(Debug, Error)]
pub enum SyncError {
    /// HTTP transport failure.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    /// Provider is not configured or missing credentials.
    #[error("provider `{provider}` is not configured")]
    NotConfigured { provider: String },
}
