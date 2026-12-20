//! Opt-in background AI summaries (ticket 23; SPEC §6.8 job 4, §10.1).
//!
//! `ai.brief_on_launch = true` generates the Daily Brief once per local day, "morning/launch"
//! (SPEC §10.1): on the first scheduler tick at or after [`BRIEF_NOT_BEFORE`] local time (in
//! the daemon or the lease-holding TUI). A daemon or TUI launched in the morning therefore
//! generates it at launch; one left running overnight generates it at 06:00, never at
//! midnight, and so never posts "Daily Brief ready" in the small hours. Muster has no
//! notification quiet hours setting; the morning boundary is what keeps the brief and its
//! notification out of the night. `ai.digest_auto = true` regenerates the Feed digest at most
//! every [`DIGEST_EVERY`]. Both are `false` by default and then no [`AiTriggers`] exists at
//! all, so the scheduler makes zero AI requests and never reads AI credentials.
//!
//! Background calls never prompt: they send nothing until a consent grant covers the scope,
//! pause at 100 % of the monthly budget, and only cache AI output (see
//! [`muster_ai::features::run::plan_background`]).
//!
//! A trigger runs in three phases so the network call never holds the store (or the daemon's
//! core lock): [`AiTriggers::begin`] claims the run and prepares the request,
//! [`AiJob::call`] sends it without any database access, and [`AiTriggers::complete`] records
//! usage, caches the reply and closes the run-log row. [`AiTriggers::tick`] chains the three
//! for synchronous callers.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use muster_ai::credentials::{EnvSource, ProcessEnv};
use muster_ai::features::gather::gather;
use muster_ai::features::run::{
    Background, BackgroundPlan, call_background, finish_background, plan_background,
};
use muster_ai::features::summary::{DigestItem, SummaryData, SummaryKind};
use muster_ai::session::Prepared;
use muster_ai::wire::ChatResponse;
use muster_core::config::AiConfig;
use muster_core::{Context, FeedsConfig, MusterConfig};
use muster_feeds::view::{FeedQuery, FeedSort, list_feed};
use muster_store::{AiRepo, RunOutcome, SchedulerRunsRepo, Store, StoreError};
use muster_sync::SecretStore;
use rusqlite::Connection;

/// Minimum spacing of automatic digests.
pub const DIGEST_EVERY: Duration = Duration::from_secs(3 * 60 * 60);

/// Earliest local time of day the background Daily Brief runs (06:00). The first tick at or
/// after it (or the first tick after a later launch) generates the day's brief.
pub const BRIEF_NOT_BEFORE: Time = Time::constant(6, 0, 0, 0);

/// `scheduler_runs.job` names.
pub const BRIEF_JOB: &str = "ai.brief";
pub const DIGEST_JOB: &str = "ai.digest";

/// Feed items offered to a digest: unread, unmuted, ranked, at most 30.
pub fn digest_items(
    conn: &Connection,
    feeds: &FeedsConfig,
    now: Timestamp,
) -> Result<Vec<DigestItem>, muster_feeds::FeedError> {
    let query = FeedQuery {
        sort: FeedSort::Ranked,
        ..FeedQuery::default()
    };
    Ok(list_feed(conn, feeds, &query, now)?
        .into_iter()
        .filter(|v| !v.item.read)
        .take(30)
        .map(|v| DigestItem {
            id: v.item.id.clone(),
            source: v
                .badges
                .first()
                .map(|b| b.label.clone())
                .or_else(|| v.domain.clone())
                .unwrap_or_else(|| "feed".to_owned()),
            title: v.item.title.clone(),
            snippet: v.item.summary.clone(),
            interests: v.interests.clone(),
            published: v.item.published_at,
        })
        .collect())
}

/// What one background trigger did (for the run log and IPC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiRun {
    pub kind: SummaryKind,
    pub outcome: Background,
}

/// A background AI run still `running` after this long was interrupted (its process stopped,
/// or a lease hand-over dropped the in-flight request): it is closed and the trigger is
/// claimed again (P-106). Well above the 60 s stream-idle timeout of a live call.
pub const AI_RUN_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn stale_before(now: Timestamp) -> Timestamp {
    now.checked_sub(jiff::SignedDuration::from_secs(
        i64::try_from(AI_RUN_STALE_AFTER.as_secs()).unwrap_or(i64::MAX),
    ))
    .unwrap_or(Timestamp::UNIX_EPOCH)
}

/// The enabled background AI triggers and what they need.
#[derive(Clone)]
pub struct AiTriggers {
    pub brief_on_launch: bool,
    pub digest_auto: bool,
    /// Morning boundary for the brief (default [`BRIEF_NOT_BEFORE`]).
    pub brief_not_before: Time,
    pub ai: AiConfig,
    pub feeds: FeedsConfig,
    pub env: Arc<dyn EnvSource>,
    pub secrets: Arc<dyn SecretStore>,
    /// `config.toml` whose hand-written `[workspaces.*]` privacy keys are re-applied to the
    /// database before a run is prepared, whenever the file changed (`None`: never re-read).
    config_file: Option<std::path::PathBuf>,
    /// Modification time and length of `config_file` when it was last applied.
    config_seen: Option<(Option<std::time::SystemTime>, u64)>,
    /// `config_file` changed and does not load: background runs wait until it does, so a hand
    /// edit meant to restrict AI is never ignored silently.
    config_invalid: bool,
}

impl std::fmt::Debug for AiTriggers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiTriggers")
            .field("brief_on_launch", &self.brief_on_launch)
            .field("digest_auto", &self.digest_auto)
            .field("brief_not_before", &self.brief_not_before)
            .finish_non_exhaustive()
    }
}

impl AiTriggers {
    /// Triggers from configuration with an explicit environment and secret store, or `None`
    /// when both are off (the default) or AI is disabled.
    #[must_use]
    pub fn new(
        config: &MusterConfig,
        env: Arc<dyn EnvSource>,
        secrets: Arc<dyn SecretStore>,
    ) -> Option<Self> {
        let ai = &config.config.ai;
        (ai.enabled && (ai.brief_on_launch || ai.digest_auto)).then(|| Self {
            brief_on_launch: ai.brief_on_launch,
            digest_auto: ai.digest_auto,
            brief_not_before: BRIEF_NOT_BEFORE,
            ai: ai.clone(),
            feeds: config.feeds.clone(),
            env,
            secrets,
            config_file: None,
            config_seen: None,
            config_invalid: false,
        })
    }

    /// Re-apply `path`'s hand-written `[workspaces.*]` privacy keys (`ai`, `ai_provider`,
    /// `kind`) before each run is prepared, whenever the file changed since the last time
    /// ([`Self::refresh_workspace_config`]). A long-running daemon thereby honours an `ai = false`
    /// edited by hand without a restart.
    #[must_use]
    pub fn with_config_file(mut self, path: std::path::PathBuf) -> Self {
        self.config_file = Some(path);
        self
    }

    /// Apply `config.toml`'s workspace privacy keys to `store` if the file changed since the
    /// last call (first call: always). Returns the warnings of an applied pass.
    pub fn refresh_workspace_config(&mut self, store: &mut Store) -> Vec<String> {
        let Some(path) = self.config_file.as_ref() else {
            return Vec::new();
        };
        let stamp = std::fs::metadata(path)
            .map(|m| (m.modified().ok(), m.len()))
            .unwrap_or((None, 0));
        if self.config_seen == Some(stamp) {
            return Vec::new();
        }
        let config = match crate::config::load_config(path) {
            Ok(c) => c,
            Err(err) => {
                // Retried on the next change. Background runs wait until then, so neither the
                // old values nor a half-applied edit are used while the file does not load.
                tracing::warn!(
                    %err,
                    "config.toml invalid; workspace privacy keys not re-applied, background AI \
                     runs paused until it loads"
                );
                self.config_seen = Some(stamp);
                self.config_invalid = true;
                return Vec::new();
            }
        };
        self.config_seen = Some(stamp);
        self.config_invalid = false;
        crate::config::reconcile_workspace_tables(&config, store)
    }

    /// `true` while the watched `config.toml` changed into a file that does not load: no
    /// background run is prepared until it loads again.
    #[must_use]
    pub const fn config_blocked(&self) -> bool {
        self.config_invalid
    }

    /// Production triggers: the process environment and the default secret store (only
    /// constructed when a trigger is enabled).
    #[must_use]
    pub fn from_config(config: &MusterConfig) -> Option<Self> {
        let ai = &config.config.ai;
        if !(ai.enabled && (ai.brief_on_launch || ai.digest_auto)) {
            return None;
        }
        Self::new(config, Arc::new(ProcessEnv), muster_sync::default_store())
    }

    /// Start of the brief window for the local day of `now`: today's [`Self::brief_not_before`],
    /// or `None` while it is still before that boundary.
    fn brief_window(&self, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        let local = now.to_zoned_datetime(tz.clone());
        let boundary = tz
            .to_ambiguous_zoned_datetime(local.date().to_datetime(self.brief_not_before))
            .compatible()
            .ok()?
            .timestamp();
        (now >= boundary).then_some(boundary)
    }

    /// Run the due triggers synchronously ([`Self::begin`], [`AiJob::call`],
    /// [`Self::complete`]). `holder` / `pid` label the run log. Long-running callers use the
    /// phases separately so the network call holds no lock.
    pub fn tick(
        &self,
        store: &Store,
        now: Timestamp,
        tz: &TimeZone,
        holder: &str,
        pid: u32,
    ) -> Result<Vec<AiRun>, StoreError> {
        let jobs = self.begin(store, now, tz, holder, pid)?;
        jobs.into_iter()
            .map(|job| self.complete(store, job.call(), now))
            .collect()
    }

    /// Close the claimed run of `job` as interrupted (lease hand-over while its request is in
    /// flight, P-130): the next holder's claim retries it at once, as for a stale run (P-106).
    /// The job's reply, if it still arrives, is never cached; only its token usage is recorded
    /// ([`record_abandoned_usage`], P-133).
    pub fn abandon(&self, store: &Store, job_run: i64, now: Timestamp) -> Result<(), StoreError> {
        SchedulerRunsRepo::finish(
            store.connection(),
            job_run,
            RunOutcome::Error,
            Some(muster_store::INTERRUPTED_DETAIL),
            now,
        )
    }

    /// Phase 1 (needs the store): claim the due triggers in the run log, gather their
    /// snapshots and prepare the requests. Nothing is sent.
    pub fn begin(
        &self,
        store: &Store,
        now: Timestamp,
        tz: &TimeZone,
        holder: &str,
        pid: u32,
    ) -> Result<Vec<AiJob>, StoreError> {
        let conn = store.connection();
        let mut out = Vec::new();
        if self.brief_on_launch
            && let Some(window) = self.brief_window(now, tz)
            && let Some(run) = SchedulerRunsRepo::claim_reclaiming_stale(
                conn,
                BRIEF_JOB,
                holder,
                pid,
                window,
                stale_before(now),
                now,
            )?
        {
            out.push(self.plan(conn, SummaryKind::Brief, now, tz, run)?);
        }
        if self.digest_auto {
            let since = now
                .checked_sub(jiff::SignedDuration::from_secs(
                    i64::try_from(DIGEST_EVERY.as_secs()).unwrap_or(i64::MAX),
                ))
                .unwrap_or(Timestamp::UNIX_EPOCH);
            if let Some(run) = SchedulerRunsRepo::claim_reclaiming_stale(
                conn,
                DIGEST_JOB,
                holder,
                pid,
                since,
                stale_before(now),
                now,
            )? {
                out.push(self.plan(conn, SummaryKind::Digest, now, tz, run)?);
            }
        }
        Ok(out)
    }

    fn plan(
        &self,
        conn: &Connection,
        kind: SummaryKind,
        now: Timestamp,
        tz: &TimeZone,
        run: i64,
    ) -> Result<AiJob, StoreError> {
        let items = if kind == SummaryKind::Digest {
            digest_items(conn, &self.feeds, now).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "digest: cannot read feed items");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        let data = gather(
            conn,
            kind,
            now,
            tz,
            Context::All,
            items,
            self.feeds.interests.clone(),
        )?;
        let plan = if kind == SummaryKind::Digest && data.feed_items.is_empty() {
            BackgroundPlan::Done(Background::Skipped("no unread feed items".to_owned()))
        } else {
            plan_background(
                conn,
                &self.ai,
                self.env.as_ref(),
                self.secrets.as_ref(),
                &data,
                now,
            )?
        };
        Ok(AiJob {
            kind,
            run,
            data,
            plan,
            reply: None,
        })
    }

    /// Phase 3 (needs the store): log usage, cache a normal reply and close the run-log row.
    pub fn complete(&self, store: &Store, job: AiJob, now: Timestamp) -> Result<AiRun, StoreError> {
        let conn = store.connection();
        let AiJob {
            kind,
            run,
            data,
            plan,
            reply,
        } = job;
        let outcome = match plan {
            BackgroundPlan::Done(b) => b,
            BackgroundPlan::Send(prepared) => {
                let reply = reply.unwrap_or_else(|| Err("request was not sent".to_owned()));
                finish_background(conn, &self.ai, &data, &prepared, reply, now)?
            }
        };
        let (result, detail) = match &outcome {
            Background::Cached(_) => (RunOutcome::Ok, "generated".to_owned()),
            Background::Skipped(why) => (RunOutcome::Ok, format!("skipped: {why}")),
            Background::Failed(why) => (RunOutcome::Error, format!("failed: {why}")),
        };
        SchedulerRunsRepo::finish(conn, run, result, Some(&detail), now)?;
        tracing::info!(kind = kind.key(), %detail, "background AI trigger");
        Ok(AiRun { kind, outcome })
    }
}

/// Record only the token usage of `jobs` whose runs were abandoned at a lease hand-over (P-133).
/// Their replies are not cached and their runs stay closed as interrupted (the next lease
/// holder generates the summary again), but a request that reached the provider still counts
/// toward the monthly AI budget. Returns how many usage rows were written.
pub fn record_abandoned_usage(
    cfg: &AiConfig,
    conn: &Connection,
    jobs: &[AiJob],
    now: Timestamp,
) -> Result<usize, StoreError> {
    let mut written = 0;
    for job in jobs {
        if let (BackgroundPlan::Send(prepared), Some(Ok(resp))) = (&job.plan, &job.reply) {
            AiRepo::record_usage(conn, &prepared.usage_row(cfg, resp), now)?;
            written += 1;
        }
    }
    Ok(written)
}

/// One claimed background trigger between [`AiTriggers::begin`] and
/// [`AiTriggers::complete`]. It owns everything the network call needs, so [`AiJob::call`]
/// runs on any thread without the store.
pub struct AiJob {
    pub kind: SummaryKind,
    run: i64,
    data: SummaryData,
    plan: BackgroundPlan,
    reply: Option<Result<ChatResponse, String>>,
}

impl std::fmt::Debug for AiJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiJob")
            .field("kind", &self.kind)
            .field("run", &self.run)
            .field("sends", &self.sends())
            .finish_non_exhaustive()
    }
}

impl AiJob {
    /// Run-log row claimed for this job.
    #[must_use]
    pub fn run_id(&self) -> i64 {
        self.run
    }

    /// Whether phase 2 sends a request (false when the outcome is already known).
    #[must_use]
    pub fn sends(&self) -> bool {
        matches!(self.plan, BackgroundPlan::Send(_))
    }

    /// The prepared request, when one will be sent.
    #[must_use]
    pub fn prepared(&self) -> Option<&Prepared> {
        match &self.plan {
            BackgroundPlan::Send(p) => Some(p),
            BackgroundPlan::Done(_) => None,
        }
    }

    /// Phase 2: send the request (blocking, no database access). A no-op when nothing is sent.
    #[must_use]
    pub fn call(mut self) -> Self {
        if let BackgroundPlan::Send(prepared) = &self.plan {
            self.reply = Some(call_background(prepared));
        }
        self
    }
}
