//! Shared external-work sync framework (SPEC §9, §9.4; ticket 16).
//!
//! - [`provider`]: the [`Provider`] trait every integration implements plus its value types.
//! - [`mapping`]: ordered first-match workspace routing and the Inbox `auto_accept` rule.
//! - [`merge`]: the three-tier field-ownership merge (remote-owned / Muster-owned / shared).
//! - [`coalesce`] and [`retry`]: the outbox coalescing plan and the retry / backoff policy.
//! - [`engine`]: per-account pull / full reconcile and the coalescing FIFO outbox drain.
//! - [`secrets`]: the credential store trait (macOS Keychain, in-memory and dev file stores).
//! - [`status`]: the status-bar pill and single-toast state machine.
//!
//! Real providers (GitHub, Linear, Jira, Google Calendar) plug in through
//! `engine::build_client` (tickets 17–20). The `fixture` provider used by tests and runtime
//! checks only exists with the non-default `dev-fixtures` feature.

pub mod apply;
pub mod atlassian;
pub mod cadence;
pub mod coalesce;
pub mod config_check;
pub mod engine;
#[cfg(any(test, feature = "dev-fixtures"))]
pub mod fixture;
pub mod github;
pub mod google;
pub mod ics;
pub mod linear;
pub mod mapping;
pub mod merge;
pub mod provider;
pub mod retry;
pub mod secrets;
pub mod status;

use thiserror::Error;

pub use engine::{AccountHandle, AccountReport, SyncEngine, SyncOptions, SyncReport};
pub use provider::PushOutcome;
pub use provider::{
    Capabilities, ChangeKind, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    RemoteAck, RemoteItem,
};
pub use secrets::{SecretStore, default_store, token_key};
pub use status::{PillState, ToastTracker, pill_state};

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

/// Whether this build includes the `fixture` provider (`dev-fixtures` feature).
#[must_use]
pub const fn has_dev_fixtures() -> bool {
    cfg!(feature = "dev-fixtures")
}
#[cfg(test)]
mod engine_tests;
