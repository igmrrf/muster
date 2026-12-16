//! Multi-provider AI wire adapters (Anthropic, OpenAI-compatible, Gemini), privacy guard, and budget policy.

use thiserror::Error;

/// Errors returned by AI provider adapters and privacy/budget checks.
#[derive(Debug, Error)]
pub enum AiError {
    /// HTTP transport failure.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    /// No AI provider credentials are available.
    #[error("no AI provider configured")]
    NoProvider,
}
