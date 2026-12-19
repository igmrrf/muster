//! Synchronous building blocks for summary callers without a UI loop: `muster summary` and the
//! daemon's opt-in triggers (`ai.brief_on_launch`, `ai.digest_auto`). The TUI drives the same
//! steps through its DB worker and AI worker.

use jiff::Timestamp;
use muster_core::config::AiConfig;
use muster_store::{AiConsent, AiRepo, AiSummariesRepo, AiSummaryRow, AiUsageTotals, StoreError};
use muster_sync::SecretStore;
use rusqlite::Connection;

use super::summary::{SummaryData, finalize, limits, prompt};
use crate::budget::Trigger;
use crate::credentials::EnvSource;
use crate::route::Overrides;
use crate::session::{self, PrepareError, PrepareInput, Prepared};
use crate::transport::CancelToken;
use crate::wire::{ChatResponse, FinishReason};

/// Everything besides the snapshot that a summary call needs.
#[derive(Clone, Copy)]
pub struct SummaryEnv<'a> {
    pub cfg: &'a AiConfig,
    pub env: &'a dyn EnvSource,
    pub secrets: &'a dyn SecretStore,
    pub overrides: &'a Overrides,
    pub grants: &'a [AiConsent],
    pub month_usage: &'a [AiUsageTotals],
    pub trigger: Trigger,
    pub allow_once: bool,
}

/// Route, scope, budget gate and consent for `data`, with the payload rebuilt from the
/// snapshot (see [`finalize`]).
pub fn prepare_summary(e: &SummaryEnv<'_>, data: &SummaryData) -> Result<Prepared, PrepareError> {
    let label = data.context_label();
    let input = PrepareInput {
        cfg: e.cfg,
        feature: data.kind.feature(),
        overrides: e.overrides,
        env: e.env,
        secrets: e.secrets,
        workspaces: &data.workspaces,
        context: &data.context,
        context_label: &label,
        tasks: &[],
        events: &[],
        grants: e.grants,
        month_usage: e.month_usage,
        trigger: e.trigger,
        allow_once: e.allow_once,
        limits: limits(data.kind),
    };
    let mut prepared = session::prepare(&input, prompt(data.kind))?;
    finalize(&mut prepared, data);
    Ok(prepared)
}

/// Log the usage row of a completed call and cache the reply when it finished normally.
/// Returns the cached row (`None` for refusals / truncation / empty replies).
pub fn record(
    conn: &Connection,
    cfg: &AiConfig,
    data: &SummaryData,
    prepared: &Prepared,
    resp: &ChatResponse,
    now: Timestamp,
) -> Result<Option<AiSummaryRow>, StoreError> {
    AiRepo::record_usage(conn, &prepared.usage_row(cfg, resp), now)?;
    if resp.finish != FinishReason::Stop || resp.text.trim().is_empty() {
        return Ok(None);
    }
    let row = super::summary::cache_row(data, prepared, &resp.text, now);
    Ok(AiSummariesRepo::put(conn, &row)?.then_some(row))
}

/// Outcome of a background (daemon) generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Background {
    /// Generated and cached.
    Cached(AiSummaryRow),
    /// Nothing was sent (not configured, nothing eligible, budget paused, consent needed).
    Skipped(String),
    /// Sent but no usable reply (error, refusal, truncation).
    Failed(String),
}

/// Phase 1 of a background generation (needs the database, not the network): either the
/// outcome is already known (nothing will be sent) or the prepared request to send.
pub enum BackgroundPlan {
    /// Nothing is sent: not configured, nothing eligible, budget paused or consent needed.
    Done(Background),
    /// Send this request with [`call_background`] (no database access), then record the
    /// reply with [`finish_background`].
    Send(Box<Prepared>),
}

impl std::fmt::Debug for BackgroundPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done(b) => f.debug_tuple("Done").field(b).finish(),
            Self::Send(_) => f.write_str("Send(..)"),
        }
    }
}

/// Phase 1: route, scope, budget and consent for a background call. Never prompts, never
/// bypasses consent or the budget (paused at 100 %), and plans nothing to send unless a
/// consent grant already covers the scope.
pub fn plan_background(
    conn: &Connection,
    cfg: &AiConfig,
    env: &dyn EnvSource,
    secrets: &dyn SecretStore,
    data: &SummaryData,
    now: Timestamp,
) -> Result<BackgroundPlan, StoreError> {
    let grants = AiRepo::consents(conn)?;
    let usage = session::month_totals(conn, now, &data.tz)?;
    let e = SummaryEnv {
        cfg,
        env,
        secrets,
        overrides: &Overrides::default(),
        grants: &grants,
        month_usage: &usage,
        trigger: Trigger::Background,
        allow_once: false,
    };
    let prepared = match prepare_summary(&e, data) {
        Ok(p) => p,
        Err(err) => return Ok(BackgroundPlan::Done(Background::Skipped(err.to_string()))),
    };
    if prepared.consent.is_some() {
        return Ok(BackgroundPlan::Done(Background::Skipped(
            "consent needed: run the feature once in the TUI first".to_owned(),
        )));
    }
    Ok(BackgroundPlan::Send(Box::new(prepared)))
}

/// Phase 2: send the prepared request and wait for the whole reply. Touches no database, so
/// callers run it without holding any store lock.
pub fn call_background(prepared: &Prepared) -> Result<ChatResponse, String> {
    session::run_blocking(prepared, &mut |_| {}, &CancelToken::new()).map_err(|e| e.to_string())
}

/// Phase 3: log usage and cache a normal reply.
pub fn finish_background(
    conn: &Connection,
    cfg: &AiConfig,
    data: &SummaryData,
    prepared: &Prepared,
    reply: Result<ChatResponse, String>,
    now: Timestamp,
) -> Result<Background, StoreError> {
    let resp = match reply {
        Ok(r) => r,
        Err(err) => return Ok(Background::Failed(err)),
    };
    match record(conn, cfg, data, prepared, &resp, now)? {
        Some(row) => Ok(Background::Cached(row)),
        None => Ok(Background::Failed(format!(
            "no usable reply (finish {})",
            resp.finish.as_str()
        ))),
    }
}

/// Generate `data` in the background in one go ([`plan_background`], [`call_background`],
/// [`finish_background`]). This holds `conn` across the network call; long-running callers
/// (the daemon scheduler) run the three phases separately instead.
pub fn run_background(
    conn: &Connection,
    cfg: &AiConfig,
    env: &dyn EnvSource,
    secrets: &dyn SecretStore,
    data: &SummaryData,
    now: Timestamp,
) -> Result<Background, StoreError> {
    match plan_background(conn, cfg, env, secrets, data, now)? {
        BackgroundPlan::Done(b) => Ok(b),
        BackgroundPlan::Send(prepared) => {
            let reply = call_background(&prepared);
            finish_background(conn, cfg, data, &prepared, reply, now)
        }
    }
}
