//! Google Calendar two-way sync (SPEC §8.2; ticket 17).
//!
//! - [`oauth`]: BYO Desktop client, PKCE + loopback sign-in, token refresh.
//! - [`GoogleProvider`]: the [`Provider`] for one Google account. Its pull mirrors
//!   `calendarList` into `calendars` (auto-enabling only `primary` and the auto-created
//!   `Muster` calendar), writes the workspace binding, and pulls each enabled calendar's events
//!   incrementally by `syncToken` (`410 Gone` clears the calendar and resyncs it from the
//!   `-30d..+180d` window). Its push writes a task's single, non-recurring time-block event
//!   (`If-Match: <etag>`) and the user's own plain events.
//!
//! Field authority: time and deletion sync both ways; the title only goes Muster -> Google.

pub mod oauth;

use std::collections::HashSet;
use std::sync::Mutex;

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::calendar_config::GoogleAccountSettings;
use muster_core::{
    AccountConfig, AuditActor, EventAttendee, EventId, EventStatus, EventTransparency,
    SecretString, Task, TaskId, TaskStatus, WorkspaceId,
};
use muster_store::{
    CalendarRow, CalendarSyncRepo, DEFAULT_WORKSPACE_SLUG, EventsRepo, NewConflict, NewOutboxOp,
    OP_DELETE_EVENT, OP_DELETE_TIME_BLOCK, OP_UPSERT_EVENT, OUTBOX_OP_TIME_BLOCK, OutboxStatus,
    RemoteEvent, Store, StoreError, SyncRepo, TaskBlockLink, TasksRepo, WorkspacesRepo,
};
use reqwest::Method;
use serde_json::{Value, json};

use crate::provider::{
    Capabilities, ChangeKind, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    RemoteAck, StoreResult, parse_rate_limit_reset, parse_retry_after, scrub,
};
use crate::secrets::token_key;
use oauth::{Endpoints, GoogleCredential};

/// Provider id.
pub const PROVIDER: &str = "google";
/// Name of the secondary calendar Muster creates per account for time blocks.
pub const MUSTER_CALENDAR: &str = "Muster";
/// Initial / full sync window before `now`.
pub const WINDOW_PAST_DAYS: i64 = 30;
/// Initial / full sync window after `now`.
pub const WINDOW_FUTURE_DAYS: i64 = 180;
/// Prefix of completed time blocks (`done_prefix = true`).
pub const DONE_PREFIX: &str = "✓ ";

fn days(n: i64) -> SignedDuration {
    SignedDuration::from_hours(24 * n)
}

fn shift(now: Timestamp, d: SignedDuration) -> Timestamp {
    now.checked_add(d).unwrap_or(now)
}

/// Local `calendars.id` of a Google calendar.
#[must_use]
pub fn local_calendar_id(account_id: &str, remote_id: &str) -> String {
    format!("google:{account_id}:{remote_id}")
}

fn enc(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

/// Internal failure split into store (abort the run) and provider (retry policy) errors.
#[derive(Debug)]
enum Fail {
    P(ProviderError),
    S(StoreError),
}

impl From<ProviderError> for Fail {
    fn from(e: ProviderError) -> Self {
        Self::P(e)
    }
}

impl From<StoreError> for Fail {
    fn from(e: StoreError) -> Self {
        Self::S(e)
    }
}

fn split<T>(r: Result<T, Fail>) -> StoreResult<T> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(Fail::P(e)) => Ok(Err(e)),
        Err(Fail::S(e)) => Err(e),
    }
}

/// What a task's time block should look like remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Desired {
    /// No remote event (unscheduled, trashed, cancelled future block, gone).
    Delete,
    /// Leave the remote event alone (cancelled past block: history).
    Keep,
    Upsert {
        summary: String,
        start: Timestamp,
        end: Timestamp,
    },
}

/// One Google account.
pub struct GoogleProvider {
    account_id: String,
    settings: GoogleAccountSettings,
    workspace_slug: String,
    endpoints: Endpoints,
    http: reqwest::Client,
    credential: Option<GoogleCredential>,
    credential_error: Option<String>,
    /// Cached access token and its expiry (epoch seconds).
    access: Mutex<Option<(SecretString, i64)>>,
}

impl std::fmt::Debug for GoogleProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleProvider")
            .field("account_id", &self.account_id)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl GoogleProvider {
    /// Build from `[integrations.google.accounts.<id>]` and the stored credential blob.
    ///
    /// Endpoint overrides (`base_url`, `auth_url`, `token_url`) are honoured only in builds
    /// with the `dev-fixtures` feature (tests and runtime checks); release builds always talk
    /// to Google.
    pub fn from_config(
        account_id: &str,
        cfg: &AccountConfig,
        token: Option<SecretString>,
    ) -> Result<Self, String> {
        let settings = GoogleAccountSettings::from_account(cfg, account_id, "config.toml")
            .map_err(|e| e.to_string())?;
        let endpoints = endpoints_for(cfg, &settings);
        let (credential, credential_error) = match token.as_ref().filter(|t| !t.is_empty()) {
            None => (None, None),
            Some(t) => match GoogleCredential::from_secret(t) {
                Ok(c) => (Some(c), None),
                Err(e) => (None, Some(e)),
            },
        };
        Ok(Self {
            account_id: account_id.to_owned(),
            workspace_slug: cfg
                .default_workspace
                .clone()
                .unwrap_or_else(|| DEFAULT_WORKSPACE_SLUG.to_owned()),
            settings,
            endpoints,
            http: oauth::http_client()?,
            credential,
            credential_error,
            access: Mutex::new(None),
        })
    }

    /// Endpoints in use (tests).
    #[must_use]
    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    fn secrets(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(c) = &self.credential {
            out.push(c.refresh_token.clone());
            out.extend(c.access_token.clone());
            out.extend(c.client_secret.clone());
        }
        if let Ok(g) = self.access.lock()
            && let Some((t, _)) = g.as_ref()
        {
            out.push(t.expose().to_owned());
        }
        out
    }

    fn scrubbed(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for s in self.secrets() {
            if !s.is_empty() {
                out = out.replace(&s, muster_core::secret::REDACTED);
            }
        }
        scrub(&out, None)
    }

    /// A valid access token, refreshing it when it expires within a minute.
    async fn access_token(&self, now: Timestamp) -> Result<SecretString, ProviderError> {
        let Some(cred) = &self.credential else {
            if let Some(e) = &self.credential_error {
                return Err(ProviderError::Http {
                    status: 401,
                    message: e.clone(),
                    retry_after: None,
                    rate_limit_reset: None,
                });
            }
            return Err(ProviderError::MissingCredential {
                key: token_key(PROVIDER, &self.account_id),
            });
        };
        let fresh = |exp: i64| exp > now.as_second() + 60;
        if let Ok(g) = self.access.lock()
            && let Some((t, exp)) = g.as_ref()
            && fresh(*exp)
        {
            return Ok(t.clone());
        }
        if let (Some(t), Some(exp)) = (&cred.access_token, cred.expires_at)
            && fresh(exp)
        {
            let t = SecretString::new(t.clone());
            if let Ok(mut g) = self.access.lock() {
                *g = Some((t.clone(), exp));
            }
            return Ok(t);
        }
        let tok = oauth::refresh(&self.http, &self.endpoints.token_url, cred)
            .await
            .map_err(|(status, msg)| match status {
                0 => ProviderError::Network(msg),
                400 | 401 if msg.contains("invalid_grant") || status == 401 => {
                    ProviderError::Http {
                        status: 401,
                        message: format!(
                            "refresh token rejected ({}); run `muster auth google {}`",
                            if msg.contains("invalid_grant") {
                                "invalid_grant"
                            } else {
                                "unauthorized"
                            },
                            self.account_id
                        ),
                        retry_after: None,
                        rate_limit_reset: None,
                    }
                }
                s => ProviderError::Http {
                    status: s,
                    message: format!("token refresh failed: {msg}"),
                    retry_after: None,
                    rate_limit_reset: None,
                },
            })?;
        let exp = tok
            .expires_at(now)
            .unwrap_or_else(|| now.as_second() + 3600);
        let t = SecretString::new(tok.access_token);
        if let Ok(mut g) = self.access.lock() {
            *g = Some((t.clone(), exp));
        }
        Ok(t)
    }

    /// Send one API request and parse its JSON body (`Null` for an empty body).
    async fn call(
        &self,
        token: &SecretString,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        if_match: Option<&str>,
    ) -> Result<Value, ProviderError> {
        let raw = format!("{}{path}", self.endpoints.api_base.trim_end_matches('/'));
        let mut url = url::Url::parse(&raw)
            .map_err(|e| ProviderError::Unsupported(format!("bad API URL: {e}")))?;
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let mut req = self.http.request(method, url).bearer_auth(token.expose());
        if let Some(etag) = if_match {
            req = req.header("If-Match", etag);
        }
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body(b.to_string());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ProviderError::Network(self.scrubbed(&e.without_url().to_string())))?;
        let status = resp.status().as_u16();
        let header = |n: &str| -> Option<String> {
            resp.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string)
        };
        let retry_after =
            header("retry-after").and_then(|v: String| parse_retry_after(&v, Timestamp::now()));
        let reset = header("x-ratelimit-reset").and_then(|v: String| parse_rate_limit_reset(&v));
        let text = resp.text().await.unwrap_or_default();
        if (200..300).contains(&status) {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|_| {
                ProviderError::InvalidResponse("Google answered with non-JSON".into())
            });
        }
        // Google reports quota exhaustion as 403 `rateLimitExceeded`: treat it like a 429.
        let rate = status == 403
            && [
                "rateLimitExceeded",
                "userRateLimitExceeded",
                "quotaExceeded",
            ]
            .iter()
            .any(|r| text.contains(r));
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
            .unwrap_or(text);
        Err(ProviderError::Http {
            status: if rate { 429 } else { status },
            message: self.scrubbed(&message),
            retry_after,
            rate_limit_reset: reset,
        })
    }

    fn summary_for(&self, task: &Task) -> String {
        if task.status == TaskStatus::Done && self.settings.done_prefix {
            format!("{DONE_PREFIX}{}", task.title)
        } else {
            task.title.clone()
        }
    }

    fn desired(
        &self,
        task: Option<&Task>,
        link: Option<&TaskBlockLink>,
        now: Timestamp,
    ) -> Desired {
        let Some(task) = task.filter(|t| !t.is_deleted()) else {
            return Desired::Delete;
        };
        let (Some(start), Some(end)) = (task.start_at, task.end_at) else {
            return Desired::Delete;
        };
        if task.status == TaskStatus::Cancelled {
            // `cancelled` deletes future events only; past blocks stay as history.
            return if link.is_some_and(|l| l.end > now) {
                Desired::Delete
            } else {
                Desired::Keep
            };
        }
        Desired::Upsert {
            summary: self.summary_for(task),
            start,
            end,
        }
    }

    // ------------------------------------------------------------------ pull

    async fn pull_impl(
        &self,
        store: &mut Store,
        full: bool,
        now: Timestamp,
    ) -> Result<usize, Fail> {
        let token = self.access_token(now).await?;
        let mut listed = self.list_calendars(&token).await?;
        let wants_muster = self.settings.target_calendar == "muster"
            || self
                .settings
                .workspace_calendars
                .values()
                .any(|v| v == "muster");
        if wants_muster && !listed.iter().any(is_muster) {
            let created = self
                .call(
                    &token,
                    Method::POST,
                    "/calendars",
                    &[],
                    Some(&json!({ "summary": MUSTER_CALENDAR })),
                    None,
                )
                .await?;
            let id = created["id"]
                .as_str()
                .ok_or_else(|| ProviderError::InvalidResponse("calendar without id".into()))?;
            listed.push(json!({
                "id": id, "summary": MUSTER_CALENDAR, "accessRole": "owner",
            }));
            tracing::info!(account = %self.account_id, "created the Muster calendar");
        }

        let bound = self.workspace(store, &self.workspace_slug)?;
        let mut rows: Vec<(CalendarRow, bool)> = Vec::new();
        for c in &listed {
            let Some(remote_id) = c["id"].as_str() else {
                continue;
            };
            let muster = is_muster(c);
            let primary = c["primary"].as_bool().unwrap_or(false);
            let role = c["accessRole"].as_str().unwrap_or("reader").to_owned();
            let mut aliases = Vec::new();
            if primary {
                aliases.push("primary");
            }
            if muster {
                aliases.push("muster");
            }
            let flags = self.settings.flags_for(remote_id, &aliases);
            let row = CalendarRow {
                id: local_calendar_id(&self.account_id, remote_id),
                workspace_id: bound,
                provider: PROVIDER.to_owned(),
                account_id: Some(self.account_id.clone()),
                external_id: remote_id.to_owned(),
                name: c["summaryOverride"]
                    .as_str()
                    .or_else(|| c["summary"].as_str())
                    .unwrap_or(remote_id)
                    .to_owned(),
                color: c["backgroundColor"].as_str().map(str::to_owned),
                is_primary: primary,
                read_only: !matches!(role.as_str(), "owner" | "writer"),
                // Only `primary` and `Muster` are on by default; others are opt-in.
                enabled: flags.enabled.unwrap_or(primary || muster),
                visible: flags.visible.unwrap_or(true),
                blocks_planner: flags.blocks_planner.unwrap_or(true),
                access_role: Some(role),
                sync_token: None,
            };
            if CalendarSyncRepo::upsert_calendar(store.connection(), &row, now)? {
                rows.push((row, muster));
            }
        }
        let keep: HashSet<String> = rows.iter().map(|(r, _)| r.id.clone()).collect();
        for old in
            CalendarSyncRepo::calendars_for_account(store.connection(), PROVIDER, &self.account_id)?
        {
            if !keep.contains(&old.id) {
                CalendarSyncRepo::delete_calendar(store.connection(), &old.id)?;
            }
        }
        self.write_bindings(store, &rows, bound, now)?;
        let first = SyncRepo::list_accounts(store.connection())?
            .into_iter()
            .filter(|a| a.provider == PROVIDER && a.enabled)
            .map(|a| a.account_id)
            .min();
        CalendarSyncRepo::backfill_null_accounts(
            store.connection(),
            PROVIDER,
            &self.account_id,
            first.as_deref() == Some(self.account_id.as_str()),
        )?;

        let mut seen = 0;
        for (row, _) in &rows {
            let Some(cal) = CalendarSyncRepo::get_calendar(store.connection(), &row.id)? else {
                continue;
            };
            if !cal.enabled {
                CalendarSyncRepo::clear_calendar_events(store.connection(), &cal.id)?;
                CalendarSyncRepo::set_sync_token(store.connection(), &cal.id, None)?;
                continue;
            }
            seen += self.sync_calendar(store, &token, &cal, full, now).await?;
        }
        self.queue_drift(store, now)?;
        Ok(seen)
    }

    async fn list_calendars(&self, token: &SecretString) -> Result<Vec<Value>, ProviderError> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..50 {
            let mut q = vec![("maxResults", "250".to_owned())];
            if let Some(p) = &page {
                q.push(("pageToken", p.clone()));
            }
            let v = self
                .call(token, Method::GET, "/users/me/calendarList", &q, None, None)
                .await?;
            out.extend(v["items"].as_array().cloned().unwrap_or_default());
            page = v["nextPageToken"].as_str().map(str::to_owned);
            if page.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn workspace(&self, store: &Store, slug: &str) -> Result<WorkspaceId, StoreError> {
        let conn = store.connection();
        if let Some(ws) = WorkspacesRepo::get_by_slug(conn, slug)? {
            return Ok(ws.id);
        }
        tracing::warn!(account = %self.account_id, workspace = %slug, "unknown workspace; binding to personal");
        WorkspacesRepo::get_by_slug(conn, DEFAULT_WORKSPACE_SLUG)?
            .map(|w| w.id)
            .ok_or_else(|| StoreError::NotFound {
                entity: "workspace",
                id: DEFAULT_WORKSPACE_SLUG.to_owned(),
            })
    }

    fn write_bindings(
        &self,
        store: &Store,
        rows: &[(CalendarRow, bool)],
        bound: WorkspaceId,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let conn = store.connection();
        let resolve = |target: &str| -> Option<String> {
            rows.iter()
                .find(|(r, muster)| match target {
                    "muster" => *muster,
                    "primary" => r.is_primary,
                    other => r.external_id == other,
                })
                .filter(|(r, _)| !r.read_only)
                .map(|(r, _)| r.id.clone())
        };
        let target = self.settings.target_calendar.as_str();
        let mut out = vec![(bound, target.to_owned(), resolve(target))];
        for (slug, t) in &self.settings.workspace_calendars {
            match WorkspacesRepo::get_by_slug(conn, slug)? {
                Some(ws) => out.push((ws.id, t.clone(), resolve(t))),
                None => {
                    tracing::warn!(workspace = %slug, "workspace_calendars names an unknown workspace")
                }
            }
        }
        CalendarSyncRepo::replace_bindings(conn, PROVIDER, &self.account_id, &out, now)
    }

    async fn sync_calendar(
        &self,
        store: &mut Store,
        token: &SecretString,
        cal: &CalendarRow,
        full: bool,
        now: Timestamp,
    ) -> Result<usize, Fail> {
        let path = format!("/calendars/{}/events", enc(&cal.external_id));
        let mut sync_token = if full { None } else { cal.sync_token.clone() };
        let mut count = 0;
        'resync: for _attempt in 0..2 {
            let incremental = sync_token.is_some();
            let mut seen_ids: HashSet<String> = HashSet::new();
            let mut page: Option<String> = None;
            let mut next_sync: Option<String> = None;
            count = 0;
            for _ in 0..200 {
                let mut q = vec![
                    ("singleEvents", "true".to_owned()),
                    ("maxResults", "250".to_owned()),
                ];
                match &sync_token {
                    Some(t) => q.push(("syncToken", t.clone())),
                    None => {
                        q.push(("timeMin", shift(now, -days(WINDOW_PAST_DAYS)).to_string()));
                        q.push(("timeMax", shift(now, days(WINDOW_FUTURE_DAYS)).to_string()));
                    }
                }
                if let Some(p) = &page {
                    q.push(("pageToken", p.clone()));
                }
                let v = match self.call(token, Method::GET, &path, &q, None, None).await {
                    Ok(v) => v,
                    Err(ProviderError::Http { status: 410, .. }) if incremental => {
                        // Token expired: clear this calendar and run a full sync without it.
                        tracing::info!(calendar = %cal.id, "syncToken expired (410 Gone); full resync");
                        CalendarSyncRepo::clear_calendar_events(store.connection(), &cal.id)?;
                        CalendarSyncRepo::set_sync_token(store.connection(), &cal.id, None)?;
                        sync_token = None;
                        continue 'resync;
                    }
                    Err(e) => return Err(e.into()),
                };
                for item in v["items"].as_array().cloned().unwrap_or_default() {
                    if let Some(id) = item["id"].as_str() {
                        seen_ids.insert(id.to_owned());
                    }
                    self.apply_event(store, cal, &item, now)?;
                    count += 1;
                }
                page = v["nextPageToken"].as_str().map(str::to_owned);
                if page.is_none() {
                    next_sync = v["nextSyncToken"].as_str().map(str::to_owned);
                    break;
                }
            }
            if !incremental {
                // A full listing is authoritative for plain events: drop rows no longer listed
                // (locally created events that were never pushed have no etag and stay).
                let conn = store.connection();
                for pid in CalendarSyncRepo::remote_ids(conn, &cal.id)? {
                    if seen_ids.contains(&pid) {
                        continue;
                    }
                    if let Some((_, Some(_))) = CalendarSyncRepo::find_event(conn, &cal.id, &pid)? {
                        CalendarSyncRepo::delete_remote_event(conn, &cal.id, &pid)?;
                    }
                }
                // ...and for this calendar's linked time blocks inside the listed window: one
                // that vanished with no tombstone (after `410 Gone`, or a missed delete) is a
                // remote delete too (ticket 28 P-69).
                let (from, to) = (
                    shift(now, -days(WINDOW_PAST_DAYS)),
                    shift(now, days(WINDOW_FUTURE_DAYS)),
                );
                let gone: Vec<TaskBlockLink> =
                    CalendarSyncRepo::links_for_account(conn, PROVIDER, &self.account_id)?
                        .into_iter()
                        .filter(|l| l.calendar_id == cal.id && !seen_ids.contains(&l.event_id))
                        .filter(|l| l.end >= from && l.start <= to)
                        .collect();
                // Missing from the listing is not proof of a delete: the event may have moved
                // out of the window. Ask for it: 404/410 or `cancelled` is a delete; otherwise
                // it is applied as a move (t28e R1-2).
                for l in gone {
                    let one = format!("{path}/{}", enc(&l.event_id));
                    match self.call(token, Method::GET, &one, &[], None, None).await {
                        Ok(item) => self.apply_event(store, cal, &item, now)?,
                        Err(ProviderError::Http {
                            status: 404 | 410, ..
                        }) => {
                            let tombstone = json!({"id": l.event_id, "status": "cancelled"});
                            self.remote_tombstone(store, &l, &tombstone, now)?;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            CalendarSyncRepo::set_sync_token(store.connection(), &cal.id, next_sync.as_deref())?;
            return Ok(count);
        }
        Ok(count)
    }

    fn apply_event(
        &self,
        store: &mut Store,
        cal: &CalendarRow,
        item: &Value,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let Some(id) = item["id"].as_str() else {
            return Ok(());
        };
        let task_ref = item["extendedProperties"]["private"]["muster_task_id"].as_str();
        let link =
            CalendarSyncRepo::link_by_event(store.connection(), PROVIDER, &self.account_id, id)?;
        if task_ref.is_some() || link.is_some() {
            return self.apply_task_event(store, item, link, task_ref, now);
        }
        let conn = store.connection();
        if item["status"].as_str() == Some("cancelled") {
            CalendarSyncRepo::delete_remote_event(conn, &cal.id, id)?;
            return Ok(());
        }
        let Some((start, end, all_day)) = event_times(item) else {
            return Ok(());
        };
        if end < shift(now, -days(WINDOW_PAST_DAYS)) || start > shift(now, days(WINDOW_FUTURE_DAYS))
        {
            CalendarSyncRepo::delete_remote_event(conn, &cal.id, id)?;
            return Ok(());
        }
        let etag = item["etag"].as_str().map(str::to_owned);
        if let Some((eid, old)) = CalendarSyncRepo::find_event(conn, &cal.id, id)?
            && old != etag
            && let Some(op) =
                CalendarSyncRepo::open_op_for(conn, PROVIDER, &eid.to_string(), OP_UPSERT_EVENT)?
        {
            self.pull_conflict(store, &op, "event", &eid.to_string(), item, now)?;
            return Ok(());
        }
        let attendees = item["attendees"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some(EventAttendee {
                            email: p["email"].as_str()?.to_owned(),
                            name: p["displayName"].as_str().map(str::to_owned),
                            response_status: p["responseStatus"].as_str().map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let meet_url = item["hangoutLink"].as_str().map(str::to_owned).or_else(|| {
            item["conferenceData"]["entryPoints"]
                .as_array()
                .and_then(|eps| {
                    eps.iter()
                        .find(|e| e["entryPointType"].as_str() == Some("video"))
                        .and_then(|e| e["uri"].as_str().map(str::to_owned))
                })
        });
        let ev = RemoteEvent {
            calendar_id: cal.id.clone(),
            workspace_id: cal.workspace_id,
            provider_id: id.to_owned(),
            etag,
            title: item["summary"].as_str().unwrap_or("(no title)").to_owned(),
            start,
            end,
            all_day,
            location: item["location"].as_str().map(str::to_owned),
            meet_url,
            attendees,
            status: match item["status"].as_str() {
                Some("tentative") => EventStatus::Tentative,
                _ => EventStatus::Confirmed,
            },
            transparency: if item["transparency"].as_str() == Some("transparent") {
                EventTransparency::Transparent
            } else {
                EventTransparency::Opaque
            },
            // Other people's invites are read-only (organizer-only edits).
            organizer_self: item
                .get("organizer")
                .is_none_or(|o| o["self"].as_bool() == Some(true)),
            visible: cal.visible,
            blocks_planner: cal.blocks_planner,
        };
        CalendarSyncRepo::upsert_remote_event(store.connection(), &ev, now)
    }

    /// A time-block event changed remotely (time moved, deleted, or adopted after a resync).
    fn apply_task_event(
        &self,
        store: &mut Store,
        item: &Value,
        link: Option<TaskBlockLink>,
        task_ref: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let cancelled = item["status"].as_str() == Some("cancelled");
        let etag = item["etag"].as_str().map(str::to_owned);
        let Some(link) = link else {
            // Unknown block carrying our task id (local link lost): adopt it.
            if cancelled {
                return Ok(());
            }
            let Some(task_id) = task_ref.and_then(|s| TaskId::parse(s).ok()) else {
                return Ok(());
            };
            let conn = store.connection();
            let task = TasksRepo::get(conn, task_id)?.filter(|t| !t.is_deleted());
            if task.is_none() || CalendarSyncRepo::link_for_task(conn, task_id)?.is_some() {
                return Ok(());
            }
            let Some((start, end, _)) = event_times(item) else {
                return Ok(());
            };
            let remote_cal = item["organizer"]["email"].as_str().unwrap_or_default();
            let cal = CalendarSyncRepo::calendars_for_account(conn, PROVIDER, &self.account_id)?
                .into_iter()
                .find(|c| c.external_id == remote_cal)
                .or(
                    CalendarSyncRepo::calendars_for_account(conn, PROVIDER, &self.account_id)?
                        .into_iter()
                        .next(),
                );
            if let Some(cal) = cal {
                CalendarSyncRepo::upsert_link(
                    conn,
                    &TaskBlockLink {
                        task_id,
                        provider: PROVIDER.to_owned(),
                        account_id: self.account_id.clone(),
                        calendar_id: cal.id,
                        external_calendar_id: cal.external_id,
                        event_id: item["id"].as_str().unwrap_or_default().to_owned(),
                        etag,
                        start,
                        end,
                        summary: item["summary"].as_str().unwrap_or_default().to_owned(),
                    },
                    now,
                )?;
            }
            return Ok(());
        };
        if cancelled {
            return self.remote_tombstone(store, &link, item, now);
        }
        if etag == link.etag {
            return Ok(());
        }
        let task_key = link.task_id.to_string();
        if let Some(op) = CalendarSyncRepo::open_op_for(
            store.connection(),
            PROVIDER,
            &task_key,
            OUTBOX_OP_TIME_BLOCK,
        )? {
            // Two-sided change: pause the local push until the user picks a side.
            return self.pull_conflict(store, &op, "task", &task_key, item, now);
        }
        let Some((start, end, all_day)) = event_times(item) else {
            return Ok(());
        };
        if all_day {
            return Ok(());
        }
        let tz = TimeZone::system();
        let actor = AuditActor::Sync {
            provider: PROVIDER.to_owned(),
        };
        store.batch(actor, now, |batch| {
            if let Some(mut task) = TasksRepo::get(batch.tx(), link.task_id)?
                && (task.start_at != Some(start) || task.end_at != Some(end))
            {
                task.start_at = Some(start);
                task.end_at = Some(end);
                if task.scheduled_for.is_some() {
                    task.scheduled_for = Some(start.to_zoned_datetime(tz.clone()).date());
                }
                TasksRepo::update(batch, &task)?;
            }
            Ok(())
        })?;
        CalendarSyncRepo::upsert_link(
            store.connection(),
            &TaskBlockLink {
                etag,
                start,
                end,
                ..link
            },
            now,
        )
    }

    /// The linked block's event is gone remotely (a `cancelled` tombstone, or absent from an
    /// authoritative full listing, P-69). With no local push queued, unschedule the task (never
    /// delete or cancel it) and drop the link. With a local push pending, it is a two-sided
    /// change (SPEC §8.2): pause the push as a conflict instead of dropping the local move
    /// (ticket 28 P-66). Keep Local re-creates the event; Keep Remote re-reads the calendar,
    /// whose full listing then unschedules the task.
    fn remote_tombstone(
        &self,
        store: &mut Store,
        link: &TaskBlockLink,
        item: &Value,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let task_key = link.task_id.to_string();
        if let Some(op) = CalendarSyncRepo::open_op_for(
            store.connection(),
            PROVIDER,
            &task_key,
            OUTBOX_OP_TIME_BLOCK,
        )? {
            return self.pull_conflict(store, &op, "task", &task_key, item, now);
        }
        self.unschedule(store, link.task_id, now)?;
        CalendarSyncRepo::delete_link_for(
            store.connection(),
            link.task_id,
            &self.account_id,
            &link.event_id,
        )?;
        Ok(())
    }

    fn pull_conflict(
        &self,
        store: &Store,
        op_id: &str,
        entity_type: &str,
        entity_id: &str,
        item: &Value,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let conn = store.connection();
        let Some(op) = SyncRepo::get_op(conn, op_id)? else {
            return Ok(());
        };
        if op.status != OutboxStatus::Pending {
            // In flight: its If-Match will fail with 412 and become the conflict.
            return Ok(());
        }
        let deleted = item["status"].as_str() == Some("cancelled");
        let change = if deleted { "deleted" } else { "changed" };
        SyncRepo::mark_failed(
            conn,
            op_id,
            &format!("conflict: {change} in Google Calendar while a local change was pending"),
            false,
            now,
        )?;
        let (start, end) = event_times(item).map_or((None, None), |(s, e, _)| (Some(s), Some(e)));
        SyncRepo::record_conflict(
            conn,
            &NewConflict {
                provider: PROVIDER.to_owned(),
                account_id: Some(self.account_id.clone()),
                outbox_id: Some(op_id.to_owned()),
                entity_type: entity_type.to_owned(),
                entity_id: entity_id.to_owned(),
                summary: format!(
                    "{entity_type} {change} in Google Calendar while a local change was pending"
                ),
                local_json: op.payload_json,
                remote_json: json!({
                    "event_id": item["id"],
                    "etag": item["etag"],
                    "deleted": deleted,
                    "start": start.map(|t| t.to_string()),
                    "end": end.map(|t| t.to_string()),
                })
                .to_string(),
            },
            now,
        )?;
        Ok(())
    }

    fn unschedule(
        &self,
        store: &mut Store,
        task_id: TaskId,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let actor = AuditActor::Sync {
            provider: PROVIDER.to_owned(),
        };
        store.batch(actor, now, |batch| {
            if let Some(mut task) = TasksRepo::get(batch.tx(), task_id)?
                && task.start_at.is_some()
            {
                task.start_at = None;
                task.end_at = None;
                TasksRepo::update(batch, &task)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Queue pushes for linked blocks whose task drifted from what was last pushed without a
    /// queued push (undo / redo restore rows without the write hooks), and for bound blocks
    /// that were never pushed (created before the account's first sync).
    fn queue_drift(&self, store: &Store, now: Timestamp) -> Result<(), StoreError> {
        let conn = store.connection();
        for link in CalendarSyncRepo::links_for_account(conn, PROVIDER, &self.account_id)? {
            let key = link.task_id.to_string();
            if CalendarSyncRepo::open_op_for(conn, PROVIDER, &key, OUTBOX_OP_TIME_BLOCK)?.is_some()
                || CalendarSyncRepo::has_failed_op(conn, PROVIDER, &key, OUTBOX_OP_TIME_BLOCK)?
            {
                continue;
            }
            let task = TasksRepo::get(conn, link.task_id)?;
            // Time and deletion only: a title kept remote (Keep Remote) is not re-pushed until the
            // next local change.
            let drift = match self.desired(task.as_ref(), Some(&link), now) {
                Desired::Keep => false,
                Desired::Delete => true,
                Desired::Upsert { start, end, .. } => start != link.start || end != link.end,
            };
            if drift {
                self.queue_block_push(store, link.task_id, now)?;
            }
        }
        // Blocks that were never pushed: created before this account's first sync, when no
        // binding existed and the write hook queued nothing (ticket 26 A-3). Pushed blocks
        // have a link, so they are never queued twice.
        for task_id in
            CalendarSyncRepo::unlinked_blocks_for_account(conn, PROVIDER, &self.account_id, now)?
        {
            let key = task_id.to_string();
            if CalendarSyncRepo::open_op_for(conn, PROVIDER, &key, OUTBOX_OP_TIME_BLOCK)?.is_some()
                || CalendarSyncRepo::has_failed_op(conn, PROVIDER, &key, OUTBOX_OP_TIME_BLOCK)?
            {
                continue;
            }
            let task = TasksRepo::get(conn, task_id)?;
            if matches!(
                self.desired(task.as_ref(), None, now),
                Desired::Upsert { .. }
            ) {
                self.queue_block_push(store, task_id, now)?;
            }
        }
        Ok(())
    }

    fn queue_block_push(
        &self,
        store: &Store,
        task_id: TaskId,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        CalendarSyncRepo::enqueue_or_touch(
            store.connection(),
            &NewOutboxOp {
                provider: PROVIDER.to_owned(),
                account_id: Some(self.account_id.clone()),
                entity_type: "task".to_owned(),
                entity_id: task_id.to_string(),
                operation: OUTBOX_OP_TIME_BLOCK.to_owned(),
                payload: json!({ "task_id": task_id.to_string() }),
            },
            now,
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------ push

    async fn push_impl(
        &self,
        store: &mut Store,
        change: &LocalChange,
        now: Timestamp,
    ) -> Result<RemoteAck, Fail> {
        let ChangeKind::Other { operation } = &change.kind else {
            return Err(ProviderError::Unsupported(
                "Google Calendar only pushes time blocks and events".into(),
            )
            .into());
        };
        match operation.as_str() {
            OUTBOX_OP_TIME_BLOCK => self.push_time_block(store, change, now).await,
            OP_DELETE_TIME_BLOCK => {
                let cal = change.payload["external_calendar_id"]
                    .as_str()
                    .unwrap_or_default();
                let event = change.payload["event_id"].as_str().unwrap_or_default();
                if cal.is_empty() || event.is_empty() {
                    return Err(
                        ProviderError::Unsupported("delete without an event id".into()).into(),
                    );
                }
                let token = self.access_token(now).await?;
                self.delete_remote(&token, cal, event, None).await?;
                if let Ok(task) = TaskId::parse(&change.entity_id) {
                    CalendarSyncRepo::delete_link_for(
                        store.connection(),
                        task,
                        &self.account_id,
                        event,
                    )?;
                }
                Ok(RemoteAck::default())
            }
            OP_UPSERT_EVENT => self.push_event(store, change, now).await,
            OP_DELETE_EVENT => {
                let cal = change.payload["external_calendar_id"]
                    .as_str()
                    .unwrap_or_default();
                let event = change.payload["event_id"].as_str().unwrap_or_default();
                let etag = change.payload["etag"].as_str();
                let token = self.access_token(now).await?;
                self.delete_remote(&token, cal, event, etag.filter(|_| !change.force))
                    .await?;
                Ok(RemoteAck::default())
            }
            other => Err(
                ProviderError::Unsupported(format!("unknown Google operation `{other}`")).into(),
            ),
        }
    }

    async fn delete_remote(
        &self,
        token: &SecretString,
        calendar: &str,
        event: &str,
        if_match: Option<&str>,
    ) -> Result<(), ProviderError> {
        let path = format!("/calendars/{}/events/{}", enc(calendar), enc(event));
        match self
            .call(token, Method::DELETE, &path, &[], None, if_match)
            .await
        {
            // Already gone remotely: the delete is done.
            Ok(_)
            | Err(ProviderError::Http {
                status: 404 | 410, ..
            }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn push_time_block(
        &self,
        store: &mut Store,
        change: &LocalChange,
        now: Timestamp,
    ) -> Result<RemoteAck, Fail> {
        let task_id = TaskId::parse(&change.entity_id)
            .map_err(|_| ProviderError::Unsupported("time block without a task id".into()))?;
        let (task, link) = {
            let conn = store.connection();
            let link = CalendarSyncRepo::link_for_task(conn, task_id)?
                .filter(|l| l.provider == PROVIDER && l.account_id == self.account_id);
            (TasksRepo::get(conn, task_id)?, link)
        };
        let desired = self.desired(task.as_ref(), link.as_ref(), now);
        let (summary, start, end) = match desired {
            Desired::Keep => return Ok(RemoteAck::default()),
            Desired::Delete => {
                if let Some(l) = link {
                    let token = self.access_token(now).await?;
                    let etag = l.etag.as_deref().filter(|_| !change.force);
                    self.delete_remote(&token, &l.external_calendar_id, &l.event_id, etag)
                        .await?;
                    CalendarSyncRepo::delete_link_for(
                        store.connection(),
                        task_id,
                        &self.account_id,
                        &l.event_id,
                    )?;
                }
                return Ok(RemoteAck::default());
            }
            Desired::Upsert {
                summary,
                start,
                end,
            } => (summary, start, end),
        };
        let token = self.access_token(now).await?;
        // Single, non-recurring event: never a `recurrence` / RRULE, even for recurring tasks
        // (only the current open instance is pushed).
        if let Some(l) = link {
            let path = format!(
                "/calendars/{}/events/{}",
                enc(&l.external_calendar_id),
                enc(&l.event_id)
            );
            let mut body = json!({
                "summary": summary,
                "start": { "dateTime": start.to_string() },
                "end": { "dateTime": end.to_string() },
            });
            if change.force {
                // Keep Local after a remote delete (P-66): if Google accepts a PATCH of the
                // cancelled event, this restores it instead of editing a deleted event.
                body["status"] = json!("confirmed");
            }
            let etag = l.etag.as_deref().filter(|_| !change.force);
            let done = match self
                .call(&token, Method::PATCH, &path, &[], Some(&body), etag)
                .await
            {
                Ok(v) if change.force && v["status"].as_str() == Some("cancelled") => {
                    // Accepted but still cancelled: treat it as gone and create it again.
                    CalendarSyncRepo::delete_link_for(
                        store.connection(),
                        task_id,
                        &self.account_id,
                        &l.event_id,
                    )?;
                    None
                }
                Ok(v) => {
                    let etag = v["etag"].as_str().map(str::to_owned);
                    CalendarSyncRepo::upsert_link(
                        store.connection(),
                        &TaskBlockLink {
                            etag: etag.clone(),
                            start,
                            end,
                            summary: summary.clone(),
                            ..l.clone()
                        },
                        now,
                    )?;
                    Some(Ok(RemoteAck {
                        remote_id: Some(l.event_id),
                        etag,
                    }))
                }
                Err(ProviderError::Http {
                    status: 404 | 410, ..
                }) if change.force => {
                    // Keep Local on a block deleted remotely (P-66): drop the dead link and
                    // create the event again below.
                    CalendarSyncRepo::delete_link_for(
                        store.connection(),
                        task_id,
                        &self.account_id,
                        &l.event_id,
                    )?;
                    None
                }
                Err(ProviderError::Http {
                    status: 404 | 410, ..
                }) => {
                    // Deleted remotely before the push: remote deletion unschedules the task.
                    self.unschedule(store, task_id, now)?;
                    CalendarSyncRepo::delete_link_for(
                        store.connection(),
                        task_id,
                        &self.account_id,
                        &l.event_id,
                    )?;
                    Some(Ok(RemoteAck::default()))
                }
                Err(e) => Some(Err(e.into())),
            };
            if let Some(done) = done {
                return done;
            }
        }
        let Some(task) = task else {
            return Ok(RemoteAck::default());
        };
        let (cal, slug) = {
            let conn = store.connection();
            let binding = CalendarSyncRepo::binding_for_workspace(conn, task.workspace_id)?
                .filter(|b| b.provider == PROVIDER && b.account_id == self.account_id);
            let Some(binding) = binding else {
                // The task's workspace is no longer bound to this account.
                return Ok(RemoteAck::default());
            };
            let Some(cal_id) = binding.calendar_id else {
                return Err(ProviderError::Network(
                    "target calendar not resolved yet (waiting for the first pull)".into(),
                )
                .into());
            };
            let cal = CalendarSyncRepo::get_calendar(conn, &cal_id)?
                .filter(|c| !c.read_only)
                .ok_or_else(|| {
                    ProviderError::Unsupported("the target calendar is read-only".into())
                })?;
            let slug = WorkspacesRepo::get(conn, task.workspace_id)?
                .map(|w| w.slug)
                .unwrap_or_default();
            (cal, slug)
        };
        let body = json!({
            "summary": summary,
            "description": if self.settings.include_description { task.description.clone() } else { String::new() },
            "start": { "dateTime": start.to_string() },
            "end": { "dateTime": end.to_string() },
            "transparency": self.settings.transparency,
            "visibility": self.settings.visibility,
            "reminders": { "useDefault": false },
            "extendedProperties": { "private": {
                "muster_task_id": task.id.to_string(),
                "muster_workspace": slug,
            }},
        });
        let path = format!("/calendars/{}/events", enc(&cal.external_id));
        let v = self
            .call(&token, Method::POST, &path, &[], Some(&body), None)
            .await?;
        let event_id = v["id"]
            .as_str()
            .ok_or_else(|| ProviderError::InvalidResponse("created event without id".into()))?
            .to_owned();
        let etag = v["etag"].as_str().map(str::to_owned);
        CalendarSyncRepo::upsert_link(
            store.connection(),
            &TaskBlockLink {
                task_id,
                provider: PROVIDER.to_owned(),
                account_id: self.account_id.clone(),
                calendar_id: cal.id,
                external_calendar_id: cal.external_id,
                event_id: event_id.clone(),
                etag: etag.clone(),
                start,
                end,
                summary,
            },
            now,
        )?;
        Ok(RemoteAck {
            remote_id: Some(event_id),
            etag,
        })
    }

    async fn push_event(
        &self,
        store: &mut Store,
        change: &LocalChange,
        now: Timestamp,
    ) -> Result<RemoteAck, Fail> {
        let id = EventId::parse(&change.entity_id)
            .map_err(|_| ProviderError::Unsupported("event push without an event id".into()))?;
        let (event, meta) = {
            let conn = store.connection();
            (
                EventsRepo::get(conn, id)?,
                CalendarSyncRepo::event_meta(conn, id)?,
            )
        };
        let (Some(event), Some(meta)) = (event, meta) else {
            return Ok(RemoteAck::default());
        };
        if meta.provider.as_deref() != Some(PROVIDER)
            || meta.account_id.as_deref() != Some(&self.account_id)
        {
            return Ok(RemoteAck::default());
        }
        if meta.calendar_read_only || !meta.organizer_self {
            return Err(ProviderError::Unsupported(
                "only events you organise on writable calendars can be changed".into(),
            )
            .into());
        }
        let cal = meta.external_calendar_id.unwrap_or_default();
        let (start, end) = if event.all_day {
            let d = |t: Timestamp| t.to_zoned_datetime(TimeZone::UTC).date().to_string();
            (
                json!({ "date": d(event.start) }),
                json!({ "date": d(event.end) }),
            )
        } else {
            (
                json!({ "dateTime": event.start.to_string() }),
                json!({ "dateTime": event.end.to_string() }),
            )
        };
        let body = json!({
            "summary": event.title,
            "location": event.location,
            "start": start,
            "end": end,
        });
        let token = self.access_token(now).await?;
        let v = if event.etag.is_none() {
            let path = format!("/calendars/{}/events", enc(&cal));
            self.call(&token, Method::POST, &path, &[], Some(&body), None)
                .await?
        } else {
            let path = format!(
                "/calendars/{}/events/{}",
                enc(&cal),
                enc(&event.provider_id)
            );
            let etag = event.etag.as_deref().filter(|_| !change.force);
            self.call(&token, Method::PATCH, &path, &[], Some(&body), etag)
                .await?
        };
        let remote = v["id"].as_str().unwrap_or(&event.provider_id).to_owned();
        let etag = v["etag"].as_str().map(str::to_owned);
        CalendarSyncRepo::set_event_remote(store.connection(), id, &remote, etag.as_deref())?;
        Ok(RemoteAck {
            remote_id: Some(remote),
            etag,
        })
    }
}

fn is_muster(c: &Value) -> bool {
    c["summary"].as_str() == Some(MUSTER_CALENDAR) && c["accessRole"].as_str() == Some("owner")
}

/// `(start, end, all_day)` of a Google event (`dateTime` or all-day `date`, stored as UTC
/// midnights).
fn event_times(item: &Value) -> Option<(Timestamp, Timestamp, bool)> {
    let one = |v: &Value| -> Option<(Timestamp, bool)> {
        if let Some(dt) = v["dateTime"].as_str() {
            return dt.parse::<Timestamp>().ok().map(|t| (t, false));
        }
        let d: Date = v["date"].as_str()?.parse().ok()?;
        muster_core::recurrence::local_timestamp(d, jiff::civil::Time::midnight(), &TimeZone::UTC)
            .ok()
            .map(|t| (t, true))
    };
    let (start, all_day) = one(&item["start"])?;
    let (end, _) = one(&item["end"])?;
    Some((start, end.max(start), all_day))
}

/// Endpoints for an account: overrides only with `dev-fixtures`.
fn endpoints_for(cfg: &AccountConfig, settings: &GoogleAccountSettings) -> Endpoints {
    #[allow(unused_mut)]
    let mut e = Endpoints::default();
    #[cfg(any(test, feature = "dev-fixtures"))]
    {
        if let Some(b) = &cfg.base_url {
            e.api_base.clone_from(b);
        }
        if let Some(a) = &settings.auth_url {
            e.auth_url.clone_from(a);
        }
        if let Some(t) = &settings.token_url {
            e.token_url.clone_from(t);
        }
    }
    let _ = (cfg, settings);
    e
}

/// Endpoints for `muster auth google` (same override rules as the provider).
#[must_use]
pub fn auth_endpoints(cfg: Option<&AccountConfig>, account_id: &str) -> Endpoints {
    let Some(cfg) = cfg else {
        return Endpoints::default();
    };
    let settings =
        GoogleAccountSettings::from_account(cfg, account_id, "config.toml").unwrap_or_default();
    endpoints_for(cfg, &settings)
}

#[async_trait]
impl Provider for GoogleProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn pull(&self, _since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        // Calendars mirror into their own tables through `pull_store`.
        Ok(PullResult::default())
    }

    async fn push(&self, _change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        Err(ProviderError::Unsupported(
            "Google Calendar pushes need the store (push_store)".into(),
        ))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            time_blocks: true,
            ..Capabilities::default()
        }
    }

    async fn pull_store(
        &self,
        store: &mut Store,
        full: bool,
        now: Timestamp,
    ) -> Option<StoreResult<usize>> {
        Some(split(self.pull_impl(store, full, now).await))
    }

    async fn push_store(
        &self,
        store: &mut Store,
        change: &LocalChange,
        now: Timestamp,
    ) -> Option<StoreResult<RemoteAck>> {
        Some(split(self.push_impl(store, change, now).await))
    }
}

#[cfg(test)]
mod tests;
