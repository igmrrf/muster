//! The sync engine: per-account incremental pull / full reconcile and the coalescing FIFO
//! outbox drain with the retry policy (SPEC §9.4).
//!
//! The engine is async (providers speak HTTP) but every SQLite access goes through the
//! synchronous `muster-store` on the calling thread. [`SyncEngine::sync_blocking`] and
//! [`SyncEngine::drain_blocking`] own a short-lived current-thread Tokio runtime so synchronous
//! callers (the scheduler hook, the CLI) never need one.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::{AccountConfig, Config, TaskStatus};
use muster_store::{
    AccountSettings, AuthState, NewConflict, OP_COMMENT, OP_STATUS, OP_WORKLOG, OutboxOp, Store,
    StoreError, SyncRepo,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::apply::{AccountScope, ApplyReport, apply_pull};
pub use crate::cadence::Cadence;
use crate::coalesce;
use crate::provider::{ChangeKind, Cursor, LocalChange, Provider, ProviderError, PushOutcome};
use crate::retry::{Decision, Jitter, SystemJitter, classify};
use crate::secrets::{SecretStore, token_key};

/// In-flight rows older than this are considered abandoned by a crashed process.
const STALE_IN_FLIGHT: Duration = Duration::from_secs(300);
/// How long a per-account drain lease lasts without renewal (renewed before every send). A
/// crashed drainer's lease expires after this, like its abandoned in-flight rows.
const DRAIN_LEASE: Duration = STALE_IN_FLIGHT;
/// Completed rows are kept this long for inspection, then pruned.
const COMPLETED_RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);
/// While an account is gated as `expired` or `missing` and holds a queued op, the outbox drain
/// re-reads its token from the secret store at most this often (ticket 28 P-58, review R2-1).
/// A re-auth through `muster auth` (token stored, then `auth_state = ok`) is picked up by the
/// next drain tick without waiting for this.
pub const CREDENTIAL_RECHECK: Duration = Duration::from_secs(60);

/// What a drain would do first for one account ([`SyncEngine::next_drain_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainStep {
    /// Nothing until the FIFO head's retry time or debounce passes.
    Wait,
    /// Local bookkeeping only (coalesce, complete ops that will not be sent); no token needed.
    Housekeeping,
    /// Send the FIFO head (after any ops completed without sending).
    Push,
}

/// A drain-lease owner id unique to this engine instance (process id + per-process counter).
fn new_drain_owner() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("pid{}-{n}", std::process::id())
}

/// Monotonic time source for the drain lease and in-flight stamps. A run's `now` is fixed when
/// it starts, so the engine adds the time elapsed since then before every lease or claim write;
/// tests inject a clock they advance by hand.
pub trait DrainClock: Send {
    /// Time elapsed since an arbitrary fixed origin (monotonic).
    fn elapsed(&self) -> Duration;
}

/// [`DrainClock`] backed by [`std::time::Instant`] and the wall clock.
///
/// On macOS `Instant` is `CLOCK_UPTIME_RAW`, which stops while the machine sleeps, so a drain
/// interrupted by sleep would stamp leases and in-flight rows behind wall time (possibly born
/// expired). The elapsed time is therefore the larger of the monotonic and the wall-clock
/// deltas since creation; a backward wall-clock step falls back to the monotonic one
/// (ticket 28 P-65).
#[derive(Debug)]
pub struct SystemDrainClock {
    mono: std::time::Instant,
    wall: std::time::SystemTime,
}

impl Default for SystemDrainClock {
    fn default() -> Self {
        Self {
            mono: std::time::Instant::now(),
            wall: std::time::SystemTime::now(),
        }
    }
}

impl SystemDrainClock {
    /// Elapsed time given the wall-clock reading `wall_now` (testable form of [`DrainClock::elapsed`]).
    #[must_use]
    pub fn elapsed_at(&self, wall_now: std::time::SystemTime) -> Duration {
        let wall = wall_now.duration_since(self.wall).unwrap_or(Duration::ZERO);
        self.mono.elapsed().max(wall)
    }

    /// A clock created `ago` before now on both time bases (tests).
    #[must_use]
    pub fn started_before(ago: Duration) -> Self {
        let now = Self::default();
        Self {
            mono: now.mono.checked_sub(ago).unwrap_or(now.mono),
            wall: now.wall.checked_sub(ago).unwrap_or(now.wall),
        }
    }
}

impl DrainClock for SystemDrainClock {
    fn elapsed(&self) -> Duration {
        self.elapsed_at(std::time::SystemTime::now())
    }
}

fn add(ts: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|sd| ts.checked_add(sd).ok())
        .unwrap_or(ts)
}

fn sub(ts: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|sd| ts.checked_sub(sd).ok())
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

/// One configured account and its provider client.
pub struct AccountHandle {
    pub provider: String,
    pub account_id: String,
    pub config: AccountConfig,
    client: Option<Box<dyn Provider>>,
    /// Why no client could be built (provider not in this build, bad config, store error).
    unavailable: Option<String>,
    has_credential: bool,
    /// SHA-256 of the token the client was built with (`None` = no token), so a sync run can
    /// tell a stored, rotated or removed credential from the one in use (ticket 28 P-58).
    token_digest: Option<[u8; 32]>,
}

fn token_digest(token: Option<&muster_core::SecretString>) -> Option<[u8; 32]> {
    use sha2::Digest as _;
    token
        .filter(|t| !t.is_empty())
        .map(|t| sha2::Sha256::digest(t.expose().as_bytes()).into())
}

impl std::fmt::Debug for AccountHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountHandle")
            .field("provider", &self.provider)
            .field("account_id", &self.account_id)
            .field("unavailable", &self.unavailable)
            .field("has_credential", &self.has_credential)
            .finish_non_exhaustive()
    }
}

impl AccountHandle {
    /// Handle with an explicit client (tests, custom registries).
    #[must_use]
    pub fn with_client(
        config: AccountConfig,
        client: Box<dyn Provider>,
        has_credential: bool,
    ) -> Self {
        Self {
            provider: client.id().0,
            account_id: client.account_id().to_owned(),
            config,
            client: Some(client),
            unavailable: None,
            has_credential,
            token_digest: None,
        }
    }

    /// Whether this build can sync the account.
    #[must_use]
    pub fn available(&self) -> bool {
        self.client.is_some()
    }

    /// Why the account cannot sync, if it cannot.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }
}

/// Mirror every enabled account's config-derived settings (`push_status`, `push_worklogs`,
/// label) into `sync_accounts` when they differ from the stored row, without credentials or
/// network. Local writes read the push flags from that row, so callers run this before a write
/// (CLI write commands, TUI start): a `push_status` flip in `config.toml` then applies to the
/// next status change instead of only after the next sync (ticket 28 P-86). Returns the rows
/// written; an up-to-date database is only read.
pub fn mirror_account_settings(
    config: &Config,
    store: &Store,
    now: Timestamp,
) -> Result<usize, StoreError> {
    let conn = store.connection();
    let mut written = 0;
    for (provider, integration) in &config.integrations {
        for (id, acct) in &integration.accounts {
            if !acct.enabled {
                continue;
            }
            let settings = AccountSettings {
                provider: provider.clone(),
                account_id: id.clone(),
                label: acct.label.clone(),
                enabled: true,
                push_status: acct.push_status,
                push_worklogs: acct.push_worklogs,
            };
            let current = SyncRepo::get_account(conn, provider, id)?;
            let same = current.is_some_and(|r| {
                r.enabled
                    && r.label == settings.label
                    && r.push_status == settings.push_status
                    && r.push_worklogs == settings.push_worklogs
            });
            if !same {
                SyncRepo::upsert_account(conn, &settings, now)?;
                written += 1;
            }
        }
    }
    Ok(written)
}

/// Build a provider client for `provider` (`None` with the reason when this build lacks it).
///
/// Tickets 17–20 add `github`, `linear`, `atlassian` and `google` arms here.
fn build_client(
    provider: &str,
    account_id: &str,
    cfg: &AccountConfig,
    token: Option<muster_core::SecretString>,
) -> Result<Box<dyn Provider>, String> {
    match provider {
        #[cfg(any(test, feature = "dev-fixtures"))]
        crate::fixture::FIXTURE => {
            let base = cfg
                .base_url
                .as_deref()
                .ok_or_else(|| "`base_url` is required for the fixture provider".to_owned())?;
            Ok(Box::new(crate::fixture::FixtureProvider::new(
                account_id, base, token,
            )))
        }
        crate::google::PROVIDER => Ok(Box::new(crate::google::GoogleProvider::from_config(
            account_id, cfg, token,
        )?)),
        crate::ics::PROVIDER => Ok(Box::new(crate::ics::IcsProvider::from_config(
            account_id, cfg,
        )?)),
        crate::github::PROVIDER => Ok(Box::new(crate::github::GitHubProvider::from_config(
            account_id, cfg, token,
        )?)),
        crate::linear::PROVIDER => Ok(Box::new(crate::linear::LinearProvider::from_config(
            account_id, cfg, token,
        )?)),
        crate::atlassian::PROVIDER => Ok(Box::new(crate::atlassian::JiraProvider::from_config(
            account_id, cfg, token,
        )?)),
        other => {
            let _ = (account_id, cfg, token);
            Err(format!("provider `{other}` is not available in this build"))
        }
    }
}

/// What the provider client of account `account_id` can push (status, comments, worklogs),
/// built from its config without a token or network, so callers can refuse an op at queue
/// time instead of failing at push time (ticket 28 P-83). `Err` names why no client could be
/// built (provider not in this build, invalid config).
pub fn account_capabilities(
    provider: &str,
    account_id: &str,
    cfg: &AccountConfig,
) -> Result<crate::provider::Capabilities, String> {
    build_client(provider, account_id, cfg, None).map(|c| c.capabilities())
}

/// What a sync run should do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncOptions {
    /// Only this provider (`github`) or `provider/account` (`github/work`).
    pub provider: Option<String>,
    /// Force a full reconcile.
    pub full: bool,
    /// Skip the write debounce (`R`, `muster sync`, reconnect).
    pub flush: bool,
    /// Explicit user request: retry accounts whose auth previously expired.
    pub manual: bool,
}

/// Per-account outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AccountReport {
    pub provider: String,
    pub account_id: String,
    /// `ok`, `rate_limited`, `auth_expired`, `auth_missing`, `error`, `unavailable`, `skipped`,
    /// `busy` (another live process holds the account's outbox drain lease; it sends the ops).
    pub state: String,
    pub full: bool,
    pub pulled: Option<usize>,
    #[serde(flatten)]
    pub applied: ApplyReport,
    pub pushed: usize,
    pub failed: usize,
    pub retrying: usize,
    pub coalesced: usize,
    pub conflicts: usize,
    pub rate_limited_until: Option<String>,
    pub error: Option<String>,
}

/// Result of a sync run or drain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub accounts: Vec<AccountReport>,
}

impl SyncReport {
    /// Sum a counter over accounts.
    fn sum(&self, f: impl Fn(&AccountReport) -> usize) -> usize {
        self.accounts.iter().map(f).sum()
    }

    /// Ops pushed.
    #[must_use]
    pub fn pushed(&self) -> usize {
        self.sum(|a| a.pushed)
    }

    /// Ops failed terminally in this run.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.sum(|a| a.failed)
    }

    /// Whether any account ended in an error state.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.accounts.iter().any(|a| {
            matches!(
                a.state.as_str(),
                "error" | "auth_expired" | "auth_missing" | "rate_limited"
            )
        }) || self.failed() > 0
            || self.sum(|a| a.conflicts) > 0
    }

    /// Whether anything was written.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.accounts.iter().any(|a| {
            a.pushed + a.failed + a.retrying + a.coalesced + a.conflicts > 0
                || a.applied != ApplyReport::default()
                || a.pulled.is_some()
        })
    }

    /// One-line human summary.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.accounts.is_empty() {
            return "no integrations configured".to_owned();
        }
        let parts: Vec<String> = self
            .accounts
            .iter()
            .map(|a| {
                let mut s = format!("{}/{}: {}", a.provider, a.account_id, a.state);
                if let Some(n) = a.pulled {
                    s.push_str(&format!(
                        ", pulled {n} (+{} ~{} closed {})",
                        a.applied.created,
                        a.applied.updated,
                        a.applied.closed + a.applied.removed
                    ));
                }
                if a.pushed + a.failed + a.retrying > 0 {
                    s.push_str(&format!(
                        ", pushed {} failed {} retrying {}",
                        a.pushed, a.failed, a.retrying
                    ));
                }
                if let Some(u) = &a.rate_limited_until {
                    s.push_str(&format!(" until {u}"));
                }
                s
            })
            .collect();
        parts.join("; ")
    }
}

/// The sync engine for every configured account.
pub struct SyncEngine {
    accounts: Vec<AccountHandle>,
    debounce: Duration,
    full_every: Duration,
    jitter: Box<dyn Jitter>,
    /// This engine's id in `sync_drain_locks`.
    drain_owner: String,
    clock: Box<dyn DrainClock>,
    /// The current run's `now` and the clock reading when it started (see [`Self::clock_now`]).
    run_start: (Timestamp, Duration),
    /// Scheduler role whose per-provider pull cadences gate scheduled (non-manual) runs.
    cadence: Option<Cadence>,
    /// `[daemon]` / `[integrations.<provider>]` cadences (see [`Self::pull_interval`]).
    cadences: crate::cadence::Cadences,
    /// Where tokens are re-read before every sync run (`None` for engines built from explicit
    /// handles).
    secrets: Option<Arc<dyn SecretStore>>,
    /// Per account index: [`DrainClock`] reading of the last secret-store read (none = when the
    /// engine was built) and the `auth_state` the last drain saw (P-58, R2-1).
    credential_seen: std::collections::HashMap<usize, (Duration, Option<AuthState>)>,
}

impl std::fmt::Debug for SyncEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncEngine")
            .field("accounts", &self.accounts)
            .field("debounce", &self.debounce)
            .finish_non_exhaustive()
    }
}

impl SyncEngine {
    /// Engine for every enabled account in `config`, reading tokens from `secrets`.
    #[must_use]
    pub fn from_config(config: &Config, secrets: &Arc<dyn SecretStore>) -> Self {
        let mut accounts = Vec::new();
        for (provider, integration) in &config.integrations {
            for (id, acct) in &integration.accounts {
                if !acct.enabled {
                    continue;
                }
                accounts.push(Self::build_handle(provider, id, acct, secrets));
            }
        }
        let mut engine = Self::new(accounts, config);
        engine.secrets = Some(Arc::clone(secrets));
        engine
    }

    fn build_handle(
        provider: &str,
        id: &str,
        acct: &AccountConfig,
        secrets: &Arc<dyn SecretStore>,
    ) -> AccountHandle {
        Self::build_handle_from(
            provider,
            id,
            acct,
            secrets
                .get(&token_key(provider, id))
                .map_err(|e| e.to_string()),
        )
    }

    /// [`Self::build_handle`] from a token already read from the secret store.
    fn build_handle_from(
        provider: &str,
        id: &str,
        acct: &AccountConfig,
        read: Result<Option<muster_core::SecretString>, String>,
    ) -> AccountHandle {
        let (token, store_err) = match read {
            Ok(t) => (t, None),
            Err(e) => (None, Some(e)),
        };
        let digest = token_digest(token.as_ref());
        let mut has_credential = digest.is_some();
        let (client, unavailable) = match build_client(provider, id, acct, token) {
            Ok(c) => (Some(c), store_err),
            Err(e) => (None, Some(e)),
        };
        // Read-only ICS subscriptions need no credential.
        has_credential |= client.as_ref().is_some_and(|c| !c.needs_credential());
        AccountHandle {
            provider: provider.to_owned(),
            account_id: id.to_owned(),
            config: acct.clone(),
            client,
            unavailable,
            has_credential,
            token_digest: digest,
        }
    }

    /// Re-read every account's token (see [`Self::refresh_credential`]); start of every sync run.
    fn refresh_credentials(&mut self) {
        for idx in 0..self.accounts.len() {
            self.refresh_credential(idx);
        }
    }

    /// Re-read account `idx`'s token and rebuild its client when the credential was stored,
    /// rotated or removed since it was built, so a long-lived engine (daemon, TUI scheduler)
    /// never keeps an `auth_missing` account or a stale token until restart (ticket 28 P-58).
    /// An unchanged account keeps its client (and its in-memory caches). Shared by
    /// [`Self::sync`] (every account) and [`Self::drain`] (accounts with queued ops), so a
    /// re-auth while the daemon runs is used by the next outbox tick, not only the next pull.
    fn refresh_credential(&mut self, idx: usize) {
        let Some(secrets) = self.secrets.clone() else {
            return;
        };
        let read_at = self.clock.elapsed();
        let seen = self.credential_seen.get(&idx).and_then(|&(_, s)| s);
        self.credential_seen.insert(idx, (read_at, seen));
        let handle = &mut self.accounts[idx];
        let key = token_key(&handle.provider, &handle.account_id);
        let Ok(token) = secrets.get(&key) else {
            return; // Store unavailable now: keep what we have.
        };
        if token_digest(token.as_ref()) == handle.token_digest {
            return;
        }
        tracing::info!(provider = %handle.provider, account = %handle.account_id,
            "credential changed in the secret store; rebuilding the client");
        *handle = Self::build_handle_from(
            &handle.provider,
            &handle.account_id,
            &handle.config,
            Ok(token),
        );
    }

    /// Engine from explicit handles (tests).
    #[must_use]
    pub fn new(accounts: Vec<AccountHandle>, config: &Config) -> Self {
        Self {
            accounts,
            debounce: Duration::from_secs(config.sync.debounce_secs),
            full_every: Duration::from_secs(config.sync.full_reconcile_hours.saturating_mul(3600)),
            jitter: Box::new(SystemJitter::default()),
            drain_owner: new_drain_owner(),
            clock: Box::new(SystemDrainClock::default()),
            run_start: (Timestamp::UNIX_EPOCH, Duration::ZERO),
            cadence: None,
            cadences: crate::cadence::Cadences::from_config(config),
            secrets: None,
            credential_seen: std::collections::HashMap::new(),
        }
    }

    /// Replace the drain clock (deterministic tests).
    #[must_use]
    pub fn with_clock(mut self, clock: Box<dyn DrainClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Start a run at `now` and return the run's effective start: later [`Self::clock_now`]
    /// calls advance from it.
    ///
    /// A caller that reuses a `now` taken before an earlier (possibly long) run on the same
    /// engine, like a scheduler tick that drains and then syncs, passes a `now` at or after that
    /// run's start: the start then never steps back behind this engine's clock, so it cannot
    /// write leases, in-flight stamps or retry windows that are already in the past. A `now`
    /// before the previous run's start can only come from a backward wall-clock step (manual
    /// change, NTP): the engine re-bases on it instead of stamping ahead of wall time by the
    /// step until restart (ticket 28 P-64).
    fn start_run(&mut self, now: Timestamp) -> Timestamp {
        let (previous_start, _) = self.run_start;
        let start = if now >= previous_start {
            now.max(self.clock_now())
        } else {
            now
        };
        self.run_start = (start, self.clock.elapsed());
        start
    }

    /// The run's `now` plus the time spent in the run so far (sleep included, P-65).
    /// Drain-lease and in-flight stamps use this so a run longer than [`DRAIN_LEASE`] never
    /// writes an already-expired lease.
    fn clock_now(&self) -> Timestamp {
        let (now, mark) = self.run_start;
        add(now, self.clock.elapsed().saturating_sub(mark))
    }

    /// Gate scheduled (non-manual, non-full) runs by each account's own pull cadence under
    /// `cadence` (the scheduler runs at [`Self::min_pull_interval`]).
    #[must_use]
    pub fn with_cadence(mut self, cadence: Cadence) -> Self {
        self.cadence = Some(cadence);
        self
    }

    /// See [`Self::with_cadence`].
    pub fn set_cadence(&mut self, cadence: Cadence) {
        self.cadence = Some(cadence);
    }

    /// Shortest pull interval over the configured accounts under `cadence` (the scheduler's
    /// tick interval for the sync job); `None` without accounts.
    #[must_use]
    pub fn min_pull_interval(&self, cadence: Cadence) -> Option<Duration> {
        self.accounts
            .iter()
            .filter(|a| a.available())
            .map(|a| {
                self.cadences
                    .pull_every(&a.provider, &a.account_id, cadence)
            })
            .min()
    }

    /// Whether a scheduled run should pull account `idx` now.
    fn pull_due(
        &self,
        store: &Store,
        idx: usize,
        opts: &SyncOptions,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let Some(cadence) = self.cadence else {
            return Ok(true);
        };
        if opts.manual || opts.full {
            return Ok(true);
        }
        let a = &self.accounts[idx];
        let every = self
            .cadences
            .pull_every(&a.provider, &a.account_id, cadence);
        let last = SyncRepo::get_account(store.connection(), &a.provider, &a.account_id)?
            .and_then(|r| r.last_pull_at);
        Ok(last.is_none_or(|t| t <= sub(now, every)))
    }

    /// Replace the jitter source (deterministic tests).
    #[must_use]
    pub fn with_jitter(mut self, jitter: Box<dyn Jitter>) -> Self {
        self.jitter = jitter;
        self
    }

    /// Accounts this build can sync.
    #[must_use]
    pub fn integrations(&self) -> usize {
        self.accounts.iter().filter(|a| a.available()).count()
    }

    /// Every configured, enabled account.
    #[must_use]
    pub fn accounts(&self) -> &[AccountHandle] {
        &self.accounts
    }

    /// Mirror account settings into `sync_accounts` (push flags drive outbox enqueue) and drop
    /// rows of accounts no longer configured.
    pub fn register_accounts(&self, store: &Store, now: Timestamp) -> Result<(), StoreError> {
        let conn = store.connection();
        let mut keep = Vec::new();
        for a in &self.accounts {
            SyncRepo::upsert_account(
                conn,
                &AccountSettings {
                    provider: a.provider.clone(),
                    account_id: a.account_id.clone(),
                    label: a.config.label.clone(),
                    enabled: true,
                    push_status: a.config.push_status,
                    push_worklogs: a.config.push_worklogs,
                },
                now,
            )?;
            if a.available() && !a.has_credential {
                SyncRepo::set_auth_state(
                    conn,
                    &a.provider,
                    &a.account_id,
                    AuthState::Missing,
                    None,
                    now,
                )?;
            }
            keep.push((a.provider.clone(), a.account_id.clone()));
        }
        SyncRepo::retain_accounts(conn, &keep)?;
        Ok(())
    }

    fn selected(&self, filter: Option<&str>) -> Vec<usize> {
        self.accounts
            .iter()
            .enumerate()
            .filter(|(_, a)| match filter {
                None => true,
                Some(f) => match f.split_once('/') {
                    Some((p, id)) => a.provider == p && a.account_id == id,
                    None => a.provider == f,
                },
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Whether `filter` names at least one configured account.
    #[must_use]
    pub fn matches(&self, filter: &str) -> bool {
        !self.selected(Some(filter)).is_empty()
    }

    /// Full run: pull (full reconcile when forced or due) then drain the outbox.
    pub async fn sync(
        &mut self,
        store: &mut Store,
        opts: &SyncOptions,
        now: Timestamp,
    ) -> Result<SyncReport, StoreError> {
        let now = self.start_run(now);
        self.refresh_credentials();
        self.register_accounts(store, now)?;
        let mut report = SyncReport::default();
        for idx in self.selected(opts.provider.as_deref()) {
            let mut ar = self.base_report(idx);
            if self.accounts[idx].available() {
                let reconnected = if self.pull_due(store, idx, opts, now)? {
                    self.pull_account(store, idx, opts, now, &mut ar).await?
                } else {
                    ar.state = "skipped".to_owned();
                    false
                };
                if !matches!(
                    ar.state.as_str(),
                    "rate_limited" | "auth_expired" | "auth_missing"
                ) {
                    // Reconnect flushes immediately (no debounce), like `R` / `muster sync`.
                    let flush = opts.flush || reconnected;
                    self.drain_account(store, idx, flush, opts.manual, now, &mut ar)
                        .await?;
                }
            }
            report.accounts.push(ar);
        }
        Self::housekeeping(store, now)?;
        Ok(report)
    }

    /// Outbox-only pass (scheduler tick): debounced unless `flush`.
    pub async fn drain(
        &mut self,
        store: &mut Store,
        flush: bool,
        now: Timestamp,
    ) -> Result<SyncReport, StoreError> {
        let now = self.start_run(now);
        let mut report = SyncReport::default();
        for idx in self.selected(None) {
            self.drain_refresh_credential(store, idx, flush, now)?;
            if !self.accounts[idx].available() {
                continue;
            }
            let mut ar = self.base_report(idx);
            self.drain_account(store, idx, flush, false, now, &mut ar)
                .await?;
            if ar.pushed + ar.failed + ar.retrying + ar.coalesced + ar.conflicts > 0
                || ar.state != "ok"
            {
                report.accounts.push(ar);
            }
        }
        Ok(report)
    }

    /// P-58: a re-auth while this engine runs is used by the next drain, without reading the
    /// secret store (Keychain) on every tick (review R2-1). The account's `auth_state` is read
    /// first, and the token only when something can have changed:
    ///
    /// - an idle account (no queued op) is never read;
    /// - an account whose `auth_state` just became `ok` (re-auth: `muster auth` stores the token
    ///   before it sets `ok`, so reading the state first is race-free) is read once;
    /// - an account that can send is read once per drain that will push an op: the account's
    ///   FIFO head after coalescing is due (see [`Self::next_drain_step`]), so a head waiting
    ///   out a retry backoff blocks reads for the ops behind it (review R3-1);
    /// - an account gated as `missing` or `expired` is read at most once per
    ///   [`CREDENTIAL_RECHECK`]; a rate-limited one is not read;
    /// - an account with no client is never read: no token can make it usable (review R3-2).
    fn drain_refresh_credential(
        &mut self,
        store: &Store,
        idx: usize,
        flush: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        if self.secrets.is_none() {
            return Ok(());
        }
        let conn = store.connection();
        let a = &self.accounts[idx];
        let ops = SyncRepo::pending_for_account(conn, &a.provider, Some(&a.account_id))?;
        if ops.is_empty() {
            return Ok(());
        }
        let row = SyncRepo::get_account(conn, &a.provider, &a.account_id)?;
        let state = row.as_ref().map(|r| r.auth_state);
        let (last_read, seen) = self
            .credential_seen
            .get(&idx)
            .copied()
            .unwrap_or((Duration::ZERO, None));
        self.credential_seen.insert(idx, (last_read, state));
        let reauthorised = state == Some(AuthState::Ok) && seen != Some(AuthState::Ok);
        let recheck_due = self.clock.elapsed().saturating_sub(last_read) >= CREDENTIAL_RECHECK;
        let read = if !a.available() {
            // No client: its provider is not in this build or its config is invalid. Every
            // provider builds its client without a token, so no secret can fix it; only a
            // config change (engine rebuild) does (t28d review R3-2).
            false
        } else if reauthorised {
            true
        } else if !a.has_credential || state == Some(AuthState::Expired) {
            recheck_due
        } else if row.as_ref().and_then(|r| r.rate_limited_at(now)).is_some() {
            false
        } else {
            self.next_drain_step(idx, &ops, flush, now) == DrainStep::Push
        };
        if read {
            self.refresh_credential(idx);
        }
        Ok(())
    }

    /// Whether a scheduled (debounced) drain at `now` has work: some account's FIFO head is due
    /// (cheap check for ticks). Uses the drain's own FIFO rule ([`Self::next_drain_step`]), so a
    /// head op waiting out a retry backoff keeps the tick idle even when a later op is due
    /// (t28d review R3-1). Accounts without a client are skipped: a drain cannot send for them
    /// and no secret-store read can change that (review R3-2).
    pub fn has_due_ops(&self, store: &Store, now: Timestamp) -> Result<bool, StoreError> {
        for (idx, a) in self.accounts.iter().enumerate() {
            if !a.available() {
                continue;
            }
            let ops = SyncRepo::pending_for_account(
                store.connection(),
                &a.provider,
                Some(&a.account_id),
            )?;
            if self.next_drain_step(idx, &ops, false, now) != DrainStep::Wait {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What a drain of account `idx` would do first with its pending `queue` (FIFO) at `now`:
    /// the same walk as [`Self::drain_locked`] without the network. The queue is coalesced
    /// first (merged and no-op ops drop out, a surviving op takes the newest timestamp); then
    /// ops are taken in order until one waits on a retry backoff or the debounce. An op the
    /// drain completes without sending (push disabled, capability missing) does not stop the
    /// walk. Shared by [`Self::has_due_ops`] and the credential re-read, so neither runs ahead
    /// of what the drain will actually send (t28d review R3-1).
    fn next_drain_step(
        &self,
        idx: usize,
        queue: &[OutboxOp],
        flush: bool,
        now: Timestamp,
    ) -> DrainStep {
        let plan = coalesce::plan(queue);
        let mut dropped: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut restamped: std::collections::HashMap<&str, Timestamp> =
            std::collections::HashMap::new();
        for m in &plan.merges {
            dropped.extend(m.merged.iter().map(String::as_str));
            restamped.insert(m.keep.as_str(), m.updated_at);
        }
        for run in &plan.noops {
            dropped.extend(run.iter().map(String::as_str));
        }
        let handle = &self.accounts[idx];
        let caps = handle
            .client
            .as_ref()
            .map(|c| c.capabilities())
            .unwrap_or_default();
        let mut step = if dropped.is_empty() {
            DrainStep::Wait
        } else {
            DrainStep::Housekeeping
        };
        for op in queue.iter().filter(|o| !dropped.contains(o.id.as_str())) {
            if op.next_retry_at.is_some_and(|t| t > now) {
                break;
            }
            let updated = restamped
                .get(op.id.as_str())
                .copied()
                .unwrap_or(op.updated_at);
            if !flush && add(updated, self.debounce) > now {
                break;
            }
            let skipped = match op.operation.as_str() {
                OP_STATUS => !handle.config.push_status || !caps.status,
                OP_COMMENT => !caps.comments,
                OP_WORKLOG => !caps.worklogs,
                _ => false,
            };
            if !skipped {
                return DrainStep::Push;
            }
            step = DrainStep::Housekeeping;
        }
        step
    }

    /// [`Self::sync`] on a private current-thread runtime.
    pub fn sync_blocking(
        &mut self,
        store: &mut Store,
        opts: &SyncOptions,
        now: Timestamp,
    ) -> Result<SyncReport, StoreError> {
        let rt = runtime()?;
        rt.block_on(self.sync(store, opts, now))
    }

    /// [`Self::drain`] on a private current-thread runtime.
    pub fn drain_blocking(
        &mut self,
        store: &mut Store,
        flush: bool,
        now: Timestamp,
    ) -> Result<SyncReport, StoreError> {
        let rt = runtime()?;
        rt.block_on(self.drain(store, flush, now))
    }

    fn base_report(&self, idx: usize) -> AccountReport {
        let a = &self.accounts[idx];
        AccountReport {
            provider: a.provider.clone(),
            account_id: a.account_id.clone(),
            state: if a.available() {
                "ok".to_owned()
            } else {
                "unavailable".to_owned()
            },
            error: a.unavailable.clone(),
            ..AccountReport::default()
        }
    }

    /// Account-level gate shared by pull and drain. Returns `false` (and fills `ar`) to skip.
    fn gate(
        &self,
        store: &Store,
        idx: usize,
        manual: bool,
        now: Timestamp,
        ar: &mut AccountReport,
    ) -> Result<bool, StoreError> {
        let a = &self.accounts[idx];
        let conn = store.connection();
        if !a.has_credential {
            SyncRepo::set_auth_state(
                conn,
                &a.provider,
                &a.account_id,
                AuthState::Missing,
                None,
                now,
            )?;
            ar.state = "auth_missing".to_owned();
            ar.error = Some(format!(
                "no credential `{}` in the secret store (service \"muster\")",
                token_key(&a.provider, &a.account_id)
            ));
            return Ok(false);
        }
        let Some(row) = SyncRepo::get_account(conn, &a.provider, &a.account_id)? else {
            return Ok(true);
        };
        if let Some(until) = row.rate_limited_at(now) {
            ar.state = "rate_limited".to_owned();
            ar.rate_limited_until = Some(until.to_string());
            return Ok(false);
        }
        if row.auth_state == AuthState::Expired && !manual {
            ar.state = "auth_expired".to_owned();
            ar.error = row.last_error;
            return Ok(false);
        }
        Ok(true)
    }

    /// Pull one account. Returns whether the pull released ops held by a transient backoff
    /// (a reconnect), so the caller flushes them at once.
    async fn pull_account(
        &mut self,
        store: &mut Store,
        idx: usize,
        opts: &SyncOptions,
        now: Timestamp,
        ar: &mut AccountReport,
    ) -> Result<bool, StoreError> {
        if !self.gate(store, idx, opts.manual, now, ar)? {
            return Ok(false);
        }
        let (provider, account_id) = (
            self.accounts[idx].provider.clone(),
            self.accounts[idx].account_id.clone(),
        );
        let row = SyncRepo::get_account(store.connection(), &provider, &account_id)?;
        let full_every = self.cadences.full_every(&provider, self.full_every);
        let full_due = row
            .as_ref()
            .and_then(|r| r.last_full_at)
            .is_none_or(|t| t <= sub(now, full_every));
        let full = opts.full || full_due;
        let cursor = if full {
            None
        } else {
            SyncRepo::get_cursor(store.connection(), &provider, &account_id)?.map(Cursor)
        };
        ar.full = full;
        // Calendar providers mirror into their own tables (ticket 17).
        let own = match self.accounts[idx].client.as_ref() {
            Some(c) => c.pull_store(store, full, now).await,
            None => return Ok(false),
        };
        if let Some(own) = own {
            if !self.finish_own_pull(store, idx, own?, full, now, ar)? {
                return Ok(false);
            }
            let released =
                SyncRepo::release_backoff(store.connection(), &provider, &account_id, now)?;
            return Ok(released > 0);
        }
        let linked: Vec<String> =
            SyncRepo::open_linked_tasks(store.connection(), &provider, &account_id)?
                .into_iter()
                .map(|(_, remote)| remote)
                .collect();
        // Full pulls also hand over done / cancelled linked tasks, so a provider whose listing
        // omits closed items can re-check those whose recorded remote state is still open.
        let closed: Vec<(String, Option<String>)> = if full {
            SyncRepo::closed_linked_tasks(store.connection(), &provider, &account_id)?
                .into_iter()
                .map(|(_, remote, status)| (remote, status))
                .collect()
        } else {
            Vec::new()
        };
        let result = match self.accounts[idx].client.as_ref() {
            Some(c) => {
                c.note_linked_items(&linked);
                c.note_closed_linked_items(&closed);
                c.pull(cursor).await
            }
            None => return Ok(false),
        };
        let mut reconnected = false;
        match result {
            Ok(pull) => {
                let scope = AccountScope {
                    provider: &provider,
                    account_id: &account_id,
                    config: &self.accounts[idx].config,
                };
                let applied = apply_pull(store, scope, &pull.items, full, now)?;
                if let Some(c) = self.accounts[idx].client.as_ref() {
                    c.persist_extras(store, now)?;
                }
                ar.pulled = Some(pull.items.len());
                ar.applied = applied;
                let conn = store.connection();
                // A remote status change held back by a pending push is not "seen" yet: keep
                // the previous cursor so the next pull re-delivers it (SPEC §9 shared status).
                let kept;
                let next_cursor = if applied.deferred == 0 {
                    pull.cursor.as_ref().map(|c| c.0.as_str())
                } else {
                    tracing::info!(%provider, account = %account_id, deferred = applied.deferred,
                        "remote status changes deferred behind pending pushes; cursor kept");
                    kept = SyncRepo::get_cursor(conn, &provider, &account_id)?;
                    kept.as_deref()
                };
                SyncRepo::set_cursor(conn, &provider, &account_id, next_cursor, now)?;
                SyncRepo::record_pull(conn, &provider, &account_id, full, now)?;
                // Reconnect: the provider answered, so ops waiting out a 5xx / network backoff
                // are sent in this run instead of after their timer (SPEC §9.4).
                let released = SyncRepo::release_backoff(conn, &provider, &account_id, now)?;
                reconnected = released > 0;
                if reconnected {
                    tracing::info!(%provider, account = %account_id, released, "sync reconnected; flushing held ops");
                }
            }
            Err(e) => {
                // Retry-After / backoff windows count from when the answer arrived, not from
                // the run's start (earlier accounts may have taken minutes).
                let received = self.clock_now();
                if !matches!(&e, ProviderError::Http { status: 429, .. }) {
                    SyncRepo::clear_rate_limit(
                        store.connection(),
                        &provider,
                        &account_id,
                        received,
                    )?;
                }
                self.account_failure(store, idx, &e, received, ar)?;
            }
        }
        Ok(reconnected)
    }

    /// Record the outcome of a [`Provider::pull_store`] pull; `true` when it succeeded.
    fn finish_own_pull(
        &mut self,
        store: &Store,
        idx: usize,
        result: Result<usize, ProviderError>,
        full: bool,
        now: Timestamp,
        ar: &mut AccountReport,
    ) -> Result<bool, StoreError> {
        let (provider, account_id) = (
            self.accounts[idx].provider.clone(),
            self.accounts[idx].account_id.clone(),
        );
        match result {
            Ok(n) => {
                ar.pulled = Some(n);
                SyncRepo::record_pull(store.connection(), &provider, &account_id, full, now)?;
                Ok(true)
            }
            Err(e) => {
                let received = self.clock_now();
                if !matches!(&e, ProviderError::Http { status: 429, .. }) {
                    SyncRepo::clear_rate_limit(
                        store.connection(),
                        &provider,
                        &account_id,
                        received,
                    )?;
                }
                self.account_failure(store, idx, &e, received, ar)?;
                Ok(false)
            }
        }
    }

    fn account_failure(
        &mut self,
        store: &Store,
        idx: usize,
        err: &ProviderError,
        now: Timestamp,
        ar: &mut AccountReport,
    ) -> Result<(), StoreError> {
        let a = &self.accounts[idx];
        let conn = store.connection();
        let msg = err.to_string();
        match classify(err, 0, now, self.jitter.as_mut()) {
            Decision::RateLimited { until } => {
                SyncRepo::set_rate_limited(conn, &a.provider, &a.account_id, until, &msg, now)?;
                ar.state = "rate_limited".to_owned();
                ar.rate_limited_until = Some(until.to_string());
            }
            Decision::Fail { auth_expired: true } => {
                SyncRepo::set_auth_state(
                    conn,
                    &a.provider,
                    &a.account_id,
                    AuthState::Expired,
                    Some(&msg),
                    now,
                )?;
                ar.state = "auth_expired".to_owned();
            }
            Decision::MissingCredential => {
                SyncRepo::set_auth_state(
                    conn,
                    &a.provider,
                    &a.account_id,
                    AuthState::Missing,
                    Some(&msg),
                    now,
                )?;
                ar.state = "auth_missing".to_owned();
            }
            _ => {
                SyncRepo::set_account_error(conn, &a.provider, &a.account_id, &msg, now)?;
                ar.state = "error".to_owned();
            }
        }
        tracing::warn!(provider = %a.provider, account = %a.account_id, error = %msg, "sync pull failed");
        ar.error = Some(msg);
        Ok(())
    }

    /// Drain one account's outbox while holding its drain lease, so concurrent drainers
    /// (another `muster sync`, the TUI or daemon scheduler) never send an op twice or out of
    /// FIFO order. If another engine holds the lease, this pass skips the account.
    async fn drain_account(
        &mut self,
        store: &mut Store,
        idx: usize,
        flush: bool,
        manual: bool,
        now: Timestamp,
        ar: &mut AccountReport,
    ) -> Result<(), StoreError> {
        let (provider, account_id) = (
            self.accounts[idx].provider.clone(),
            self.accounts[idx].account_id.clone(),
        );
        let conn = store.connection();
        let current = self.clock_now();
        SyncRepo::reset_stale_in_flight(conn, sub(current, STALE_IN_FLIGHT), current)?;
        // A drainer that died (SIGKILL, Ctrl-C of `muster sync`) no longer blocks the account
        // until its lease expires: take its lease back and requeue its in-flight op (ticket 28
        // P-62). Done before the empty-queue check, since that op is all it may have left.
        if let Some((holder, _)) = SyncRepo::drain_holder(conn, &provider, &account_id)?
            && holder != self.drain_owner
            && owner_is_dead(&holder)
            && SyncRepo::reclaim_dead_drain(conn, &provider, &account_id, &holder, current)?
        {
            tracing::info!(%provider, account = %account_id, %holder,
                "reclaimed the drain lease of a process that no longer runs");
        }
        if SyncRepo::pending_for_account(conn, &provider, Some(&account_id))?.is_empty() {
            return Ok(());
        }
        if !self.gate(store, idx, manual, now, ar)? {
            return Ok(());
        }
        let owner = self.drain_owner.clone();
        // Lease from the clock now, not the run's start: earlier accounts may have taken longer
        // than the lease itself.
        let current = self.clock_now();
        let claim = |store: &Store| {
            SyncRepo::claim_drain(
                store.connection(),
                &provider,
                &account_id,
                &owner,
                add(current, DRAIN_LEASE),
                current,
            )
        };
        if !claim(store)? {
            let until = SyncRepo::drain_holder(store.connection(), &provider, &account_id)?;
            tracing::debug!(%provider, account = %account_id, "outbox drain skipped: another process is draining this account");
            if ar.state == "ok" {
                ar.state = "busy".to_owned();
                ar.error = Some(match until {
                    Some((holder, until)) => {
                        format!("outbox draining elsewhere ({holder}) until {until}")
                    }
                    None => "outbox draining elsewhere".to_owned(),
                });
            }
            return Ok(());
        }
        let result = self
            .drain_locked(store, idx, flush, now, &provider, &account_id, ar)
            .await;
        let released = SyncRepo::release_drain(store.connection(), &provider, &account_id, &owner);
        result.and(released)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn drain_locked(
        &mut self,
        store: &mut Store,
        idx: usize,
        flush: bool,
        now: Timestamp,
        provider: &str,
        account_id: &str,
        ar: &mut AccountReport,
    ) -> Result<(), StoreError> {
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        // Re-read under the lease: another drainer may have sent or coalesced rows meanwhile.
        let queue =
            SyncRepo::pending_for_account(store.connection(), &provider, Some(&account_id))?;
        let conn = store.connection();
        let plan = coalesce::plan(&queue);
        for m in &plan.merges {
            SyncRepo::coalesce(conn, &m.keep, &m.payload, m.updated_at, &m.merged, now)?;
            ar.coalesced += m.merged.len();
        }
        for run in &plan.noops {
            for id in run {
                SyncRepo::mark_skipped(conn, id, muster_store::SKIP_NET_NOOP, now)?;
            }
            ar.coalesced += run.len();
        }
        let queue = SyncRepo::pending_for_account(conn, &provider, Some(&account_id))?;
        for op in queue {
            if op.next_retry_at.is_some_and(|t| t > now) {
                ar.retrying += 1;
                break; // FIFO: a waiting head blocks the account's later ops.
            }
            if !flush && add(op.updated_at, self.debounce) > now {
                break; // Debounce: newer local edits may still coalesce into this op.
            }
            let caps = self.accounts[idx]
                .client
                .as_ref()
                .map(|c| c.capabilities())
                .unwrap_or_default();
            let skip = match op.operation.as_str() {
                OP_STATUS if !self.accounts[idx].config.push_status => {
                    Some("skipped: push_status = false")
                }
                OP_STATUS if !caps.status => Some("skipped: provider cannot push status"),
                OP_COMMENT if !caps.comments => Some("skipped: provider cannot post comments"),
                OP_WORKLOG if !caps.worklogs => Some("skipped: provider cannot push worklogs"),
                _ => None,
            };
            if let Some(reason) = skip {
                SyncRepo::mark_skipped(store.connection(), &op.id, reason, now)?;
                continue;
            }
            let change = local_change(&op);
            // Renew the lease and claim the row stamped with the clock now (`now` is fixed for
            // the run); losing either means another drainer took over.
            let current = self.clock_now();
            if !SyncRepo::claim_drain(
                store.connection(),
                &provider,
                &account_id,
                &self.drain_owner,
                add(current, DRAIN_LEASE),
                current,
            )? || !SyncRepo::mark_in_flight(store.connection(), &op.id, current)?
            {
                break;
            }
            let own = match self.accounts[idx].client.as_ref() {
                Some(c) => c.push_store(store, &change, now).await,
                None => return Ok(()),
            };
            let result = match (own, self.accounts[idx].client.as_ref()) {
                (Some(r), _) => r?.map(|ack| PushOutcome {
                    ack,
                    remote_status: None,
                }),
                (None, Some(c)) => c.push_with_state(&change).await,
                (None, None) => return Ok(()),
            };
            // Stamp the outcome, and count Retry-After / backoff windows, from when the answer
            // arrived: `now` is the run's start and earlier pushes may have taken minutes.
            let received = self.clock_now();
            let conn = store.connection();
            if !matches!(&result, Err(ProviderError::Http { status: 429, .. })) {
                SyncRepo::clear_rate_limit(conn, &provider, &account_id, received)?;
            }
            match result {
                Ok(outcome) => {
                    // Record what the push left remotely (remote-owned `remote_status`, SPEC
                    // §9), so a later remote change away from it (a reopen) is detected even
                    // after the task left the open linked set.
                    if let (Some(status), Some(remote_id)) = (
                        outcome.remote_status.as_deref(),
                        change.remote_id.as_deref(),
                    ) {
                        // The remote now sits in a state the provider chose for the pushed
                        // local status, so that status is its mapping (ticket 28 P-103).
                        let mapped = match &change.kind {
                            ChangeKind::Status { to, .. } => Some(*to),
                            _ => None,
                        };
                        SyncRepo::record_pushed_remote_state(
                            conn,
                            &op.entity_id,
                            remote_id,
                            status,
                            mapped,
                        )?;
                    }
                    SyncRepo::mark_completed(conn, &op.id, received)?;
                    SyncRepo::record_push(conn, &provider, &account_id, received)?;
                    ar.pushed += 1;
                }
                Err(e) => {
                    let msg = e.to_string();
                    tracing::warn!(%provider, account = %account_id, op = %op.id, error = %msg, "outbox push failed");
                    match classify(&e, op.retries, received, self.jitter.as_mut()) {
                        Decision::RateLimited { until } => {
                            SyncRepo::mark_retry(conn, &op.id, until, &msg, false, received)?;
                            SyncRepo::set_rate_limited(
                                conn,
                                &provider,
                                &account_id,
                                until,
                                &msg,
                                received,
                            )?;
                            ar.state = "rate_limited".to_owned();
                            ar.rate_limited_until = Some(until.to_string());
                            ar.retrying += 1;
                            break;
                        }
                        Decision::Retry { at, retry } => {
                            let note = format!("{msg} (retry {retry}/5 at {at})");
                            SyncRepo::mark_retry(conn, &op.id, at, &note, true, received)?;
                            ar.retrying += 1;
                            break;
                        }
                        Decision::Exhausted => {
                            let note = format!("{msg} (gave up after 5 retries)");
                            SyncRepo::mark_failed(conn, &op.id, &note, false, received)?;
                            ar.failed += 1;
                        }
                        Decision::Fail { auth_expired } => {
                            SyncRepo::mark_failed(conn, &op.id, &msg, false, received)?;
                            ar.failed += 1;
                            if auth_expired {
                                SyncRepo::set_auth_state(
                                    conn,
                                    &provider,
                                    &account_id,
                                    AuthState::Expired,
                                    Some(&msg),
                                    received,
                                )?;
                                ar.state = "auth_expired".to_owned();
                                ar.error = Some(msg);
                                break;
                            }
                        }
                        Decision::Conflict => {
                            SyncRepo::mark_failed(
                                conn,
                                &op.id,
                                &format!("conflict: {msg}"),
                                false,
                                received,
                            )?;
                            SyncRepo::record_conflict(
                                conn,
                                &NewConflict {
                                    provider: provider.clone(),
                                    account_id: Some(account_id.clone()),
                                    outbox_id: Some(op.id.clone()),
                                    entity_type: op.entity_type.clone(),
                                    entity_id: op.entity_id.clone(),
                                    summary: format!(
                                        "{} changed remotely while a local {} was pending",
                                        op.entity_type, op.operation
                                    ),
                                    local_json: op.payload_json.clone(),
                                    remote_json: json!({ "error": msg }).to_string(),
                                },
                                received,
                            )?;
                            ar.conflicts += 1;
                        }
                        Decision::MissingCredential => {
                            SyncRepo::mark_retry(conn, &op.id, received, &msg, false, received)?;
                            SyncRepo::set_auth_state(
                                conn,
                                &provider,
                                &account_id,
                                AuthState::Missing,
                                Some(&msg),
                                received,
                            )?;
                            ar.state = "auth_missing".to_owned();
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn housekeeping(store: &Store, now: Timestamp) -> Result<(), StoreError> {
        SyncRepo::prune_completed(store.connection(), sub(now, COMPLETED_RETENTION))?;
        Ok(())
    }
}

/// Whether a drain-lease owner id (`pid<N>-<n>`, see [`new_drain_owner`]) names a process that
/// no longer runs. The database is local, so the owner ran on this host. Unknown formats, this
/// process and any failure to check count as alive (the lease then expires as before).
fn owner_is_dead(owner: &str) -> bool {
    let Some(pid) = owner
        .strip_prefix("pid")
        .and_then(|rest| rest.split('-').next())
        .and_then(|p| p.parse::<u32>().ok())
    else {
        return false;
    };
    if pid == std::process::id() || pid == 0 {
        return false;
    }
    // `kill -0` (no signal sent): exit 0 = the process exists. A pid reused by another user's
    // process answers EPERM (non-zero), which is right: our drainer ran as this user.
    // The workspace forbids `unsafe`, so no direct `kill(2)` call.
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|st| !st.success())
}

fn runtime() -> Result<tokio::runtime::Runtime, StoreError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| StoreError::InvalidData {
            context: "sync runtime",
            reason: e.to_string(),
        })
}

fn parse_status(v: Option<&Value>) -> TaskStatus {
    v.and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or(TaskStatus::Todo)
}

/// Turn an outbox row into the provider-facing change.
#[must_use]
pub fn local_change(op: &OutboxOp) -> LocalChange {
    let payload = op.payload();
    let kind = match op.operation.as_str() {
        OP_STATUS => ChangeKind::Status {
            from: parse_status(payload.get("from")),
            to: parse_status(payload.get("to")),
        },
        OP_COMMENT => ChangeKind::Comment {
            body: payload["body"].as_str().unwrap_or_default().to_owned(),
        },
        OP_WORKLOG => ChangeKind::Worklog {
            seconds: payload["seconds"].as_u64().unwrap_or(0),
            started_at: payload["started_at"].as_str().and_then(|s| s.parse().ok()),
        },
        other => ChangeKind::Other {
            operation: other.to_owned(),
        },
    };
    LocalChange {
        outbox_id: op.id.clone(),
        entity_id: op.entity_id.clone(),
        remote_id: payload["remote_id"].as_str().map(str::to_owned),
        kind,
        force: payload["force"].as_bool().unwrap_or(false),
        payload,
    }
}
