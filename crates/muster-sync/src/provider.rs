//! The shared [`Provider`] trait every external work integration implements (SPEC §9), plus the
//! value types exchanged with the sync engine.

use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use muster_core::{Priority, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Provider identifier (`"github"`, `"linear"`, `"atlassian"`, `"google"`, `"fixture"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProviderId(pub String);

impl ProviderId {
    /// Borrow the identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Opaque incremental-pull cursor (sync token, `updatedAt` watermark, page token...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor(pub String);

/// One remote work item as seen by a pull.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteItem {
    /// Stable remote id (node id / UUID), the dedupe key with the account.
    pub remote_id: String,
    /// Human key (`acme/web#42`, `ENG-123`).
    pub key: Option<String>,
    /// Remote-owned title.
    pub title: String,
    /// Remote-owned body / description.
    pub body: String,
    /// Web URL.
    pub url: Option<String>,
    /// Raw remote status name (stored in `external_ref.remote_status`).
    pub remote_status: String,
    /// Remote status mapped to a local status by the provider's status map.
    pub mapped_status: TaskStatus,
    /// Shared: remote priority.
    pub priority: Option<Priority>,
    /// Shared: remote due date / milestone.
    pub due_at: Option<Timestamp>,
    /// Shared (additive): remote labels → local tags.
    pub labels: Vec<String>,
    /// Routing scope matched against workspace rules (`acme/web`, `ENG`, `site/PROJ`).
    pub scope: String,
    /// Still assigned to the authenticated user (reassignment away is detected on reconcile).
    pub assigned_to_me: bool,
    /// Concurrency token (calendar `etag`) when the provider has one.
    pub etag: Option<String>,
}

/// Result of [`Provider::pull`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PullResult {
    /// Items changed since the cursor (a full listing when the pull had no cursor).
    pub items: Vec<RemoteItem>,
    /// Cursor for the next incremental pull.
    pub cursor: Option<Cursor>,
}

/// Kind of a queued local change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeKind {
    /// Status change (coalescible).
    Status { from: TaskStatus, to: TaskStatus },
    /// Explicit comment (never coalesced).
    Comment { body: String },
    /// Worklog push (never coalesced).
    Worklog {
        seconds: u64,
        started_at: Option<Timestamp>,
    },
    /// Any other provider-specific operation (`upsert_time_block`, ...).
    Other { operation: String },
}

/// A queued local change handed to [`Provider::push`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalChange {
    /// Outbox row id (idempotency key).
    pub outbox_id: String,
    /// Local entity id (task id).
    pub entity_id: String,
    /// Remote id of the linked item, when known.
    pub remote_id: Option<String>,
    pub kind: ChangeKind,
    /// Override a remote precondition (`Keep Local` after a conflict).
    pub force: bool,
    /// Raw outbox payload (provider-specific fields).
    pub payload: Value,
}

/// Provider acknowledgement of a push.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAck {
    pub remote_id: Option<String>,
    pub etag: Option<String>,
}

/// A push acknowledgement plus the remote state the push left behind (see
/// [`Provider::push_with_state`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOutcome {
    pub ack: RemoteAck,
    /// Raw remote status the push set (same vocabulary as [`RemoteItem::remote_status`], e.g.
    /// GitHub `closed:completed`). The engine records it in `external_ref.remote_status`, so
    /// the remote-owned field reflects what was pushed and a later remote change away from it
    /// (a reopen) is detected by the next pull. `None` = the push did not change the remote
    /// status (comment, PR status ack, no-op move) or the provider does not report it.
    pub remote_status: Option<String>,
}

/// What [`Provider::push`] supports.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub status: bool,
    pub comments: bool,
    pub worklogs: bool,
    pub time_blocks: bool,
}

/// Typed provider failure; the retry policy classifies these (see [`crate::retry`]).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderError {
    /// Non-success HTTP status with the rate-limit hints the response carried.
    #[error("HTTP {status}: {message}")]
    Http {
        status: u16,
        message: String,
        /// Parsed `Retry-After` (seconds form or HTTP date).
        retry_after: Option<Duration>,
        /// Parsed `X-RateLimit-Reset` (epoch seconds).
        rate_limit_reset: Option<Timestamp>,
    },
    /// Transport failure (DNS, connect, timeout, reset).
    #[error("network error: {0}")]
    Network(String),
    /// No credential for the account in the secret store.
    #[error("no credential stored for `{key}` (service \"muster\")")]
    MissingCredential { key: String },
    /// The provider cannot perform this change (unsupported op, bad payload).
    #[error("unsupported change: {0}")]
    Unsupported(String),
    /// The provider answered with something we cannot parse.
    #[error("invalid response: {0}")]
    InvalidResponse(String),
}

/// Outcome of a provider hook that touches SQLite: the outer error is a local store failure
/// (aborts the run), the inner one a provider failure (classified by the retry policy).
pub type StoreResult<T> = Result<Result<T, ProviderError>, muster_store::StoreError>;

/// One configured account of one provider (SPEC §9 `Provider` trait).
#[async_trait]
pub trait Provider: Send + Sync {
    /// Provider identifier.
    fn id(&self) -> ProviderId;
    /// Account id within the provider.
    fn account_id(&self) -> &str;
    /// Items changed since `since` (`None` = full listing, used by the full reconcile).
    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError>;
    /// Push one local change (status / comment / worklog).
    async fn push(&self, change: &LocalChange) -> Result<RemoteAck, ProviderError>;
    /// What `push` supports.
    fn capabilities(&self) -> Capabilities;

    /// Whether the account needs a stored credential (read-only ICS subscriptions do not).
    fn needs_credential(&self) -> bool {
        true
    }

    /// Providers that mirror into their own tables (calendars and events, ticket 17) run their
    /// whole pull here and return the number of remote items seen. `None` (the default) means
    /// the engine calls [`Provider::pull`] and merges the items into tasks.
    async fn pull_store(
        &self,
        _store: &mut muster_store::Store,
        _full: bool,
        _now: Timestamp,
    ) -> Option<StoreResult<usize>> {
        None
    }

    /// Push with access to SQLite (calendar time blocks read the task's current state and
    /// record the remote event they create). `None` (the default) falls back to
    /// [`Provider::push`].
    async fn push_store(
        &self,
        _store: &mut muster_store::Store,
        _change: &LocalChange,
        _now: Timestamp,
    ) -> Option<StoreResult<RemoteAck>> {
        None
    }

    /// Called before each pull with the remote ids of this account's open linked tasks, so a
    /// provider whose listing only returns open / assigned items can look the others up and
    /// report them closed or reassigned instead of letting a full reconcile treat them as
    /// deleted (GitHub). Default: ignored.
    fn note_linked_items(&self, _remote_ids: &[String]) {}

    /// [`Provider::push`] that also reports the remote status the push left, so the engine can
    /// record it on ack. Default: `push`, reporting no status change.
    async fn push_with_state(&self, change: &LocalChange) -> Result<PushOutcome, ProviderError> {
        Ok(PushOutcome {
            ack: self.push(change).await?,
            remote_status: None,
        })
    }

    /// Called before each pull with this account's done / cancelled linked tasks as
    /// `(remote id, last-synced remote status)`; non-empty only on full pulls. A provider whose
    /// listing omits closed items can look up those whose recorded remote state is still open
    /// (the local close was never observed remotely), so a later remote change to them (a
    /// reopen) is detected. Default: ignored.
    fn note_closed_linked_items(&self, _items: &[(String, Option<String>)]) {}

    /// Persist provider-specific side data gathered by the last successful pull (widget caches,
    /// notifications) right after the engine applied it. Default: nothing.
    fn persist_extras(
        &self,
        _store: &muster_store::Store,
        _now: Timestamp,
    ) -> Result<(), muster_store::StoreError> {
        Ok(())
    }
}

/// Parse an HTTP `Retry-After` header (delta-seconds or IMF-fixdate) relative to `now`.
#[must_use]
pub fn parse_retry_after(raw: &str, now: Timestamp) -> Option<Duration> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let parsed = jiff::fmt::rfc2822::parse(raw).ok()?.timestamp();
    let delta = parsed.as_second() - now.as_second();
    Some(Duration::from_secs(
        u64::try_from(delta.max(0)).unwrap_or(0),
    ))
}

/// Parse `X-RateLimit-Reset` (epoch seconds).
#[must_use]
pub fn parse_rate_limit_reset(raw: &str) -> Option<Timestamp> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .and_then(|s| Timestamp::from_second(s).ok())
}

/// Replace every occurrence of `secret` in `text` with `[REDACTED]` (error bodies may echo
/// request headers); also truncates to 300 characters.
#[must_use]
pub fn scrub(text: &str, secret: Option<&muster_core::SecretString>) -> String {
    let mut out = text.to_owned();
    if let Some(s) = secret
        && !s.is_empty()
    {
        out = out.replace(s.expose(), muster_core::secret::REDACTED);
    }
    if out.chars().count() > 300 {
        out = out.chars().take(300).collect::<String>() + "...";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_forms() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        assert_eq!(
            parse_retry_after("120", now),
            Some(Duration::from_secs(120))
        );
        let date = "Fri, 15 Jan 2027 08:00:30 +0000";
        let at = jiff::fmt::rfc2822::parse(date).unwrap().timestamp();
        let d = parse_retry_after(
            date,
            at.checked_sub(jiff::SignedDuration::from_secs(30)).unwrap(),
        );
        assert_eq!(d, Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after("soon", now), None);
        assert_eq!(
            parse_rate_limit_reset("1800000060"),
            Some(Timestamp::from_second(1_800_000_060).unwrap())
        );
    }

    #[test]
    fn scrub_removes_secret_and_truncates() {
        let s = muster_core::SecretString::new("tok-abc-123");
        let out = scrub("bad token tok-abc-123 in header", Some(&s));
        assert!(!out.contains("tok-abc-123"));
        assert!(out.contains("[REDACTED]"));
        assert_eq!(scrub(&"x".repeat(400), None).chars().count(), 303);
    }
}
