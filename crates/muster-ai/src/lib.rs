//! Multi-provider AI core (SPEC §10, §10.2; ADR-0008).
//!
//! - [`preset`]: the seven built-in presets and `[ai.providers.<id>]` custom endpoints.
//! - [`credentials`]: env var > Keychain (`ai_<id>_api_key`) resolution behind an injectable
//!   environment.
//! - [`route`]: `ai.provider = "auto"` resolution (never probing `ollama`) and per-feature
//!   provider / model / effort routing.
//! - [`wire`]: the [`wire::AiProvider`] trait and the three hand-rolled adapters
//!   (`anthropic`, `openai_compat`, `gemini`).
//! - [`transport`]: HTTP, SSE streaming, timeouts, the single jittered retry and `esc`
//!   cancellation.
//! - [`privacy`]: the privacy & data-minimisation guard (scope, `"Busy"` masking, redaction).
//! - [`consent`], [`budget`], [`pricing`]: consent triggers, the monthly weighted budget and
//!   informational USD estimates.
//! - [`session`]: one call end to end (prepare → preview → send → usage row).
//! - [`features`]: the features built on a session: per-feature prompts, schemas and reply
//!   validation (ticket 23: summaries, brief, digest; ticket 24: parse, plan, breakdown, ask).

pub mod budget;
pub mod consent;
pub mod credentials;
pub mod features;
pub mod json;
pub mod preset;
pub mod pricing;
pub mod privacy;
pub mod route;
pub mod session;
pub mod sse;
pub mod transport;
pub mod wire;

use thiserror::Error;

pub use credentials::{CredentialSource, EnvSource, MapEnv, ProcessEnv, secret_key};
pub use preset::{AuthMode, ProviderSpec, WireKind};
pub use route::{Effort, Feature, Overrides, Route, RouteError};
pub use session::{PrepareError, PrepareInput, Prepared, Prompt, prepare};
pub use transport::{CancelToken, Transport};
pub use wire::{AiProvider, ChatRequest, ChatResponse, FinishReason, Usage};

/// Errors returned by AI adapters, the transport and configuration resolution. Messages never
/// contain API keys (provider bodies are scrubbed before they are wrapped).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AiError {
    /// Non-success HTTP status (after the single retry where applicable).
    #[error("{message}")]
    Http { status: u16, message: String },
    /// Connection / transport failure.
    #[error("network error: {0}")]
    Network(String),
    /// Connect, response or stream-idle timeout.
    #[error("AI request timed out ({0})")]
    Timeout(&'static str),
    /// Cancelled by the user (`esc`).
    #[error("AI request cancelled")]
    Cancelled,
    /// Unexpected reply shape or invalid structured output.
    #[error("{0}")]
    Parse(String),
    /// Error object reported by the provider inside a 200 reply or stream.
    #[error("provider error: {0}")]
    Provider(String),
    /// Unknown provider id.
    #[error("unknown AI provider `{0}`")]
    UnknownProvider(String),
    /// Invalid `[ai]` configuration.
    #[error("{0}")]
    Config(String),
    /// No AI provider credentials are available.
    #[error("no AI provider configured")]
    NoProvider,
}

impl AiError {
    /// `true` for `401` / `403` (bad or revoked key).
    #[must_use]
    pub const fn is_auth(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 401 | 403,
                ..
            }
        )
    }

    /// `true` for network-level failures (CLI exit code 3).
    #[must_use]
    pub const fn is_network(&self) -> bool {
        matches!(
            self,
            Self::Network(_)
                | Self::Timeout(_)
                | Self::Http {
                    status: 429 | 500..=599,
                    ..
                }
        )
    }
}
