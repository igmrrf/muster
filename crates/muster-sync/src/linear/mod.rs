//! Linear work sync (SPEC §9.2; ticket 19).
//!
//! One [`LinearProvider`] per `[integrations.linear.accounts.<id>]`, talking GraphQL to
//! `https://api.linear.app/graphql` with a personal API key sent as `Authorization: <KEY>` (no
//! `Bearer` prefix). Hand-written query strings plus `serde_json`; no codegen.
//!
//! - **Pull.** A full pull (no cursor: first sync, the 6 h reconcile, `muster sync --full`) lists
//!   `viewer.assignedIssues` that are not completed / cancelled / duplicate. An incremental pull
//!   lists `issues(filter: { updatedAt: { gte: <cursor> }, assignee: { isMe } })` with
//!   `includeArchived: true`. Both then look up this account's open linked issues by id
//!   (`includeArchived: true`) so issues that were reassigned away, closed, archived or trashed
//!   are reported as such instead of looking deleted; ids the lookup no longer returns were hard
//!   deleted and the engine's full reconcile closes them. A full pull also looks up done /
//!   cancelled linked tasks whose recorded remote state is missing or not known to be closed
//!   (the local close was never observed remotely), so a later remote reopen to that state is
//!   detected. The cursor is the largest remote `updatedAt` seen (server time, so local clock
//!   skew does not matter).
//! - **Keys.** Tasks are keyed on the stable issue UUID; the `ENG-123` identifier (which changes
//!   when an issue moves teams), cycle, priority, due date and labels go to the shared fields and
//!   the `linear_issues` cache that feeds the Home `linear` widget.
//! - **Status map.** Workflow state `type` → local status (see
//!   [`muster_core::linear_config`]) with per-team `status_map` overrides by state name.
//!   Archived open issues and trashed issues map to `cancelled`.
//! - **Push.** Only with `push_status = true` (the engine skips status ops otherwise): the
//!   target state is resolved from the issue's team workflow states (cached in
//!   `linear_team_states`, refetched on a miss) and sent with `issueUpdate(stateId)`. Moves
//!   inside the `todo` family (`todo` / `next` / `someday`) and moves to a status the current
//!   remote state already maps to stay local. Every successful status push records the state
//!   it left the issue in as the task's `remote_status`, so a remote reopen to the pre-push
//!   state is seen as a change by the next pull (delta or full). Comments go out with
//!   `commentCreate` only when the user queued one explicitly; the comment id is derived from
//!   the outbox id so a retried push cannot post twice.
//! - **Rate limits.** HTTP 429 or a GraphQL `RATELIMITED` error becomes
//!   [`ProviderError::Http`] status 429 with `Retry-After` and the `X-RateLimit-Requests-Reset`
//!   hint, so the engine waits it out.
//!
//! The engine calls [`Provider::pull_store`] before [`Provider::pull`]; this provider uses that
//! store access to read its cursor and linked issues, fetch, write the widget cache and stash the
//! result, then returns `None` so the engine applies the stashed items through the normal path
//! (routing, field ownership, reconcile and its counters).

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::linear_config::{LINEAR, LinearAccountSettings};
use muster_core::{AccountConfig, Priority, SecretString, TaskStatus};
use muster_store::{
    LinearCycle, LinearIssue, LinearRepo, LinearState, Store, StoreError, SyncRepo,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::provider::{
    Capabilities, ChangeKind, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    RemoteAck, RemoteItem, StoreResult, parse_retry_after, scrub,
};
use crate::secrets::token_key;

/// Provider id.
pub const PROVIDER: &str = LINEAR;
/// Production GraphQL endpoint.
pub const API_URL: &str = "https://api.linear.app/graphql";
/// Page size of every listing (Linear allows 1..=250; 100 keeps one query well under the
/// 10,000-point complexity cap).
const PAGE: usize = 100;
/// Upper bound on pages per listing (10,000 issues).
const MAX_PAGES: usize = 100;
/// Cursor used when a full pull saw no issue at all: a little before now.
const EMPTY_CURSOR_SKEW: SignedDuration = SignedDuration::from_mins(10);

const ISSUE_FIELDS: &str = "id identifier title description url priority dueDate updatedAt \
     archivedAt trashed assignee { id isMe } state { id name type position } team { id key } \
     cycle { id number name startsAt endsAt isActive } labels(first: 20) { nodes { name } }";

fn full_query() -> String {
    format!(
        "query MusterAssigned($after: String) {{ viewer {{ id assignedIssues(first: {PAGE}, \
         after: $after, orderBy: updatedAt, filter: {{ state: {{ type: {{ nin: [\"completed\", \
         \"canceled\", \"duplicate\"] }} }} }}) {{ nodes {{ {ISSUE_FIELDS} }} pageInfo {{ \
         hasNextPage endCursor }} }} }} }}"
    )
}

fn delta_query() -> String {
    format!(
        "query MusterDelta($since: DateTimeOrDuration!, $after: String) {{ issues(first: {PAGE}, \
         after: $after, orderBy: updatedAt, includeArchived: true, filter: {{ updatedAt: {{ gte: \
         $since }}, assignee: {{ isMe: {{ eq: true }} }} }}) {{ nodes {{ {ISSUE_FIELDS} }} \
         pageInfo {{ hasNextPage endCursor }} }} }}"
    )
}

fn lookup_query(delta: bool) -> String {
    let (decl, filter) = if delta {
        (
            ", $since: DateTimeOrDuration!",
            "{ id: { in: $ids }, updatedAt: { gte: $since } }",
        )
    } else {
        ("", "{ id: { in: $ids } }")
    };
    format!(
        "query MusterLinked($ids: [ID!]!, $after: String{decl}) {{ issues(first: {PAGE}, after: \
         $after, includeArchived: true, filter: {filter}) {{ nodes {{ {ISSUE_FIELDS} }} pageInfo \
         {{ hasNextPage endCursor }} }} }}"
    )
}

const VIEWER_QUERY: &str = "query MusterViewer { viewer { id name } }";
const ISSUE_STATE_QUERY: &str = "query MusterIssueState($id: String!) { issue(id: $id) { id \
     identifier team { id key } state { id name type position } } }";
const TEAM_STATES_QUERY: &str = "query MusterTeamStates($id: String!) { team(id: $id) { id key \
     states(first: 100) { nodes { id name type position } } } }";
const ISSUE_UPDATE_MUTATION: &str = "mutation MusterSetState($id: String!, $stateId: String!) { \
     issueUpdate(id: $id, input: { stateId: $stateId }) { success issue { id updatedAt state { \
     id name type position } } } }";
const COMMENT_MUTATION: &str = "mutation MusterComment($id: String!, $issueId: String!, $body: \
     String!) { commentCreate(input: { id: $id, issueId: $issueId, body: $body }) { success \
     comment { id url } } }";

/// The authenticated user (`viewer { id name }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    pub id: String,
    pub name: String,
}

/// GraphQL endpoint for an account: the production URL, or `base_url` in `dev-fixtures` builds
/// (`<base>/graphql` unless it already ends with `/graphql`).
#[must_use]
pub fn api_url(cfg: Option<&AccountConfig>) -> String {
    #[cfg(any(test, feature = "dev-fixtures"))]
    if let Some(base) = cfg.and_then(|c| c.base_url.as_deref()) {
        let base = base.trim_end_matches('/');
        return if base.ends_with("/graphql") {
            base.to_owned()
        } else {
            format!("{base}/graphql")
        };
    }
    let _ = cfg;
    API_URL.to_owned()
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("muster/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn header(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string)
}

/// `X-RateLimit-*-Reset` is epoch milliseconds on Linear (seconds accepted too).
fn parse_reset(raw: &str) -> Option<Timestamp> {
    let n = raw.trim().parse::<i64>().ok()?;
    let secs = if n > 100_000_000_000 { n / 1000 } else { n };
    Timestamp::from_second(secs).ok()
}

/// POST one GraphQL document and return its `data`, mapping HTTP and GraphQL errors to
/// [`ProviderError`] (secrets scrubbed).
async fn execute(
    http: &reqwest::Client,
    url: &str,
    key: &SecretString,
    query: &str,
    variables: Value,
) -> Result<Value, ProviderError> {
    let body = json!({ "query": query, "variables": variables }).to_string();
    let resp = http
        .post(url)
        .header(reqwest::header::AUTHORIZATION, key.expose())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| ProviderError::Network(scrub(&e.without_url().to_string(), Some(key))))?;
    let status = resp.status().as_u16();
    let retry_after =
        header(&resp, "retry-after").and_then(|v| parse_retry_after(&v, Timestamp::now()));
    let reset = header(&resp, "x-ratelimit-requests-reset")
        .or_else(|| header(&resp, "x-ratelimit-complexity-reset"))
        .and_then(|v| parse_reset(&v));
    let text = resp.text().await.unwrap_or_default();
    let parsed: Option<Value> = serde_json::from_str(&text).ok();
    let errors: Vec<Value> = parsed
        .as_ref()
        .and_then(|v| v["errors"].as_array().cloned())
        .unwrap_or_default();
    let codes: Vec<String> = errors
        .iter()
        .filter_map(|e| e["extensions"]["code"].as_str())
        .map(str::to_ascii_uppercase)
        .collect();
    if (200..300).contains(&status) && errors.is_empty() {
        let data = parsed.map(|mut v| v["data"].take()).unwrap_or(Value::Null);
        if !data.is_object() {
            return Err(ProviderError::InvalidResponse(
                "Linear answered without GraphQL data".into(),
            ));
        }
        return Ok(data);
    }
    let message = {
        let msgs: Vec<&str> = errors
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect();
        if msgs.is_empty() {
            text.clone()
        } else {
            msgs.join("; ")
        }
    };
    let has = |c: &str| codes.iter().any(|x| x == c);
    let status = if status == 429 || has("RATELIMITED") {
        429
    } else if status == 401 || has("AUTHENTICATION_ERROR") {
        401
    } else if status == 403 || has("FORBIDDEN") {
        403
    } else if (200..300).contains(&status) {
        // GraphQL errors on HTTP 200 (validation, partial failures).
        400
    } else {
        status
    };
    Err(ProviderError::Http {
        status,
        message: scrub(&message, Some(key)),
        retry_after,
        rate_limit_reset: reset,
    })
}

/// Verify a personal API key with `viewer { id name }` (used by `muster auth linear`).
pub async fn verify_key(api_url: &str, key: &SecretString) -> Result<Viewer, ProviderError> {
    let http = http_client().map_err(ProviderError::Network)?;
    let data = execute(&http, api_url, key, VIEWER_QUERY, json!({})).await?;
    let v = &data["viewer"];
    match (v["id"].as_str(), v["name"].as_str()) {
        (Some(id), name) => Ok(Viewer {
            id: id.to_owned(),
            name: name.unwrap_or_default().to_owned(),
        }),
        _ => Err(ProviderError::InvalidResponse(
            "Linear answered without a viewer".into(),
        )),
    }
}

/// [`verify_key`] on a private current-thread runtime (synchronous CLI callers).
pub fn verify_key_blocking(api_url: &str, key: &SecretString) -> Result<Viewer, ProviderError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ProviderError::Network(e.to_string()))?
        .block_on(verify_key(api_url, key))
}

/// One issue node as pulled.
#[derive(Debug, Clone, PartialEq)]
struct Node {
    issue: LinearIssue,
    description: String,
    trashed: bool,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn ts(v: &Value) -> Option<Timestamp> {
    v.as_str().and_then(|t| t.parse::<Timestamp>().ok())
}

fn parse_node(account_id: &str, n: &Value) -> Result<Node, ProviderError> {
    let id = n["id"]
        .as_str()
        .filter(|i| !i.is_empty())
        .ok_or_else(|| ProviderError::InvalidResponse("Linear issue without id".into()))?;
    let updated_at = ts(&n["updatedAt"]).ok_or_else(|| {
        ProviderError::InvalidResponse(format!("Linear issue {id} without updatedAt"))
    })?;
    let cycle = n["cycle"].as_object().map(|c| LinearCycle {
        id: s(&c["id"]),
        number: c["number"].as_f64().map(|x| x as i64),
        name: c["name"].as_str().map(str::to_owned),
        starts_at: ts(&c["startsAt"]),
        ends_at: ts(&c["endsAt"]),
        active: c["isActive"].as_bool().unwrap_or(false),
    });
    let priority = n["priority"].as_f64().unwrap_or(0.0).clamp(0.0, 4.0) as u8;
    let labels = n["labels"]["nodes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| l["name"].as_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(Node {
        issue: LinearIssue {
            account_id: account_id.to_owned(),
            issue_id: id.to_owned(),
            identifier: s(&n["identifier"]),
            title: s(&n["title"]),
            url: n["url"].as_str().map(str::to_owned),
            team_id: s(&n["team"]["id"]),
            team_key: s(&n["team"]["key"]),
            state_id: s(&n["state"]["id"]),
            state_name: s(&n["state"]["name"]),
            state_type: s(&n["state"]["type"]),
            state_position: n["state"]["position"].as_f64().unwrap_or(0.0),
            priority,
            due_date: n["dueDate"].as_str().and_then(|d| d.parse::<Date>().ok()),
            cycle,
            labels,
            assigned_to_me: n["assignee"]["isMe"].as_bool().unwrap_or(false),
            archived: !n["archivedAt"].is_null(),
            updated_at,
        },
        description: s(&n["description"]),
        trashed: n["trashed"].as_bool().unwrap_or(false),
    })
}

fn state_from(v: &Value) -> LinearState {
    LinearState {
        id: s(&v["id"]),
        name: s(&v["name"]),
        state_type: s(&v["type"]),
        position: v["position"].as_f64().unwrap_or(0.0),
    }
}

/// Linear priority (0 none, 1 urgent .. 4 low) → local priority.
#[must_use]
pub fn priority_from_linear(p: u8) -> Priority {
    match p {
        1 => Priority::Urgent,
        2 => Priority::High,
        3 => Priority::Medium,
        4 => Priority::Low,
        _ => Priority::None,
    }
}

/// A date-only `dueDate` as local midnight (the convention for date-only dues; `due_has_time` stays false).
fn due_at(date: Date) -> Option<Timestamp> {
    TimeZone::system()
        .to_ambiguous_zoned_datetime(date.at(0, 0, 0, 0))
        .compatible()
        .ok()
        .map(|z| z.timestamp())
}

/// `todo` stands for the whole unmapped GTD family (`todo` / `next` / `someday` / `inbox`).
fn family(s: TaskStatus) -> TaskStatus {
    match s {
        TaskStatus::Inbox | TaskStatus::Next | TaskStatus::Someday => TaskStatus::Todo,
        other => other,
    }
}

/// Workflow state for a local status in a team: states whose effective mapping (override or
/// type default) is `target`, else (for `next` / `someday` / `inbox`) the `todo` ones;
/// `unstarted` before `backlog` before `triage`, then lowest position.
fn pick_state<'a>(
    settings: &LinearAccountSettings,
    team_key: &str,
    states: &'a [LinearState],
    target: TaskStatus,
) -> Option<&'a LinearState> {
    let rank = |st: &LinearState| match st.state_type.as_str() {
        "backlog" => 1,
        "triage" => 2,
        "duplicate" => 9,
        _ => 0,
    };
    let best = |want: TaskStatus| {
        states
            .iter()
            .filter(|st| settings.map_state(team_key, &st.name, &st.state_type) == want)
            .min_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then(a.position.total_cmp(&b.position))
            })
    };
    best(target).or_else(|| {
        (family(target) != target)
            .then(|| best(family(target)))
            .flatten()
    })
}

/// Deterministic UUID v4-shaped id for the comment of one outbox row (idempotent retries).
fn comment_id(account_id: &str, outbox_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"muster-linear-comment:");
    h.update(account_id.as_bytes());
    h.update(b":");
    h.update(outbox_id.as_bytes());
    let d = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Result of one fetch.
#[derive(Debug, Clone)]
struct Fetched {
    nodes: Vec<Node>,
    cursor: String,
    full: bool,
}

/// A fetch made by `pull_store`, handed to the `pull` that follows it.
struct Stash {
    cursor: Option<String>,
    result: Result<PullResult, ProviderError>,
}

/// Failure split into store (abort the run) and provider (retry policy) errors.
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

/// One Linear account.
pub struct LinearProvider {
    account_id: String,
    api_url: String,
    settings: LinearAccountSettings,
    token: Option<SecretString>,
    http: reqwest::Client,
    stash: Mutex<Option<Stash>>,
}

impl std::fmt::Debug for LinearProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinearProvider")
            .field("account_id", &self.account_id)
            .field("api_url", &self.api_url)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl LinearProvider {
    /// Build from `[integrations.linear.accounts.<id>]` and the stored API key. `base_url` is
    /// honoured only in `dev-fixtures` builds (tests and runtime checks).
    pub fn from_config(
        account_id: &str,
        cfg: &AccountConfig,
        token: Option<SecretString>,
    ) -> Result<Self, String> {
        let settings = LinearAccountSettings::from_account(cfg, account_id, "config.toml")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            account_id: account_id.to_owned(),
            api_url: api_url(Some(cfg)),
            settings,
            token,
            http: http_client()?,
            stash: Mutex::new(None),
        })
    }

    /// GraphQL endpoint in use.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.api_url
    }

    fn key(&self) -> Result<&SecretString, ProviderError> {
        self.token
            .as_ref()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ProviderError::MissingCredential {
                key: token_key(PROVIDER, &self.account_id),
            })
    }

    async fn gql(&self, query: &str, variables: Value) -> Result<Value, ProviderError> {
        execute(&self.http, &self.api_url, self.key()?, query, variables).await
    }

    /// Page through one connection (`path` = JSON pointer of the connection in `data`).
    async fn list(
        &self,
        query: &str,
        mut variables: Value,
        path: &str,
        out: &mut Vec<Node>,
        seen: &mut HashSet<String>,
    ) -> Result<(), ProviderError> {
        for _ in 0..MAX_PAGES {
            let data = self.gql(query, variables.clone()).await?;
            let conn = data.pointer(path).ok_or_else(|| {
                ProviderError::InvalidResponse(format!("Linear answered without {path}"))
            })?;
            for n in conn["nodes"].as_array().into_iter().flatten() {
                let node = parse_node(&self.account_id, n)?;
                if seen.insert(node.issue.issue_id.clone()) {
                    out.push(node);
                }
            }
            let info = &conn["pageInfo"];
            match (info["hasNextPage"].as_bool(), info["endCursor"].as_str()) {
                (Some(true), Some(c)) => variables["after"] = json!(c),
                _ => return Ok(()),
            }
        }
        tracing::warn!(account = %self.account_id, "Linear listing truncated at {MAX_PAGES} pages");
        Ok(())
    }

    /// Fetch a full listing (`since` = `None`) or a delta, plus the linked-issue lookup.
    async fn fetch(
        &self,
        since: Option<String>,
        linked: &[String],
        now: Timestamp,
    ) -> Result<Fetched, ProviderError> {
        let mut nodes = Vec::new();
        let mut seen = HashSet::new();
        match &since {
            None => {
                self.list(
                    &full_query(),
                    json!({ "after": null }),
                    "/viewer/assignedIssues",
                    &mut nodes,
                    &mut seen,
                )
                .await?;
            }
            Some(c) => {
                self.list(
                    &delta_query(),
                    json!({ "since": c, "after": null }),
                    "/issues",
                    &mut nodes,
                    &mut seen,
                )
                .await?;
            }
        }
        let missing: Vec<&String> = linked
            .iter()
            .filter(|id| !id.is_empty() && !seen.contains(id.as_str()))
            .collect();
        let query = lookup_query(since.is_some());
        for chunk in missing.chunks(PAGE) {
            let mut vars = json!({ "ids": chunk, "after": null });
            if let Some(c) = &since {
                vars["since"] = json!(c);
            }
            self.list(&query, vars, "/issues", &mut nodes, &mut seen)
                .await?;
        }
        let newest = nodes.iter().map(|n| n.issue.updated_at).max();
        let cursor = match (newest, &since) {
            (Some(t), Some(prev)) => match prev.parse::<Timestamp>() {
                Ok(p) if p > t => prev.clone(),
                _ => t.to_string(),
            },
            (Some(t), None) => t.to_string(),
            (None, Some(prev)) => prev.clone(),
            (None, None) => now
                .checked_sub(EMPTY_CURSOR_SKEW)
                .unwrap_or(now)
                .to_string(),
        };
        Ok(Fetched {
            nodes,
            cursor,
            full: since.is_none(),
        })
    }

    fn remote_item(&self, n: &Node) -> RemoteItem {
        let i = &n.issue;
        let mut mapped = self
            .settings
            .map_state(&i.team_key, &i.state_name, &i.state_type);
        let gone = n.trashed || i.archived;
        if gone && mapped.is_open() {
            mapped = TaskStatus::Cancelled;
        }
        let remote_status = if n.trashed {
            format!("{} (deleted)", i.state_name)
        } else if i.archived {
            format!("{} (archived)", i.state_name)
        } else {
            i.state_name.clone()
        };
        RemoteItem {
            remote_id: i.issue_id.clone(),
            key: Some(i.identifier.clone()).filter(|k| !k.is_empty()),
            title: i.title.clone(),
            body: n.description.clone(),
            url: i.url.clone(),
            remote_status,
            mapped_status: mapped,
            priority: Some(priority_from_linear(i.priority)),
            due_at: i.due_date.and_then(due_at),
            labels: i.labels.clone(),
            scope: i.team_key.clone(),
            assigned_to_me: i.assigned_to_me,
            etag: None,
        }
    }

    fn pull_result(&self, f: &Fetched) -> PullResult {
        PullResult {
            items: f.nodes.iter().map(|n| self.remote_item(n)).collect(),
            cursor: Some(Cursor(f.cursor.clone())),
        }
    }

    /// Workflow states of a team: the cache, or (on a miss / `refresh`) Linear, cached again.
    async fn team_states(
        &self,
        store: &mut Store,
        team_id: &str,
        refresh: bool,
        now: Timestamp,
    ) -> Result<Vec<LinearState>, Fail> {
        if !refresh {
            let cached = LinearRepo::team_states(store.connection(), &self.account_id, team_id)?;
            if !cached.is_empty() {
                return Ok(cached);
            }
        }
        let data = self
            .gql(TEAM_STATES_QUERY, json!({ "id": team_id }))
            .await?;
        let states: Vec<LinearState> = data["team"]["states"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(state_from)
            .filter(|st| !st.id.is_empty())
            .collect();
        LinearRepo::replace_team_states(
            store.connection(),
            &self.account_id,
            team_id,
            &states,
            now,
        )?;
        Ok(states)
    }

    /// Move the issue to the workflow state `target` maps to. Every successful outcome records
    /// the state the issue is left in on the task (`external_ref.remote_status`, remote-owned,
    /// SPEC §9), so the next pull compares against what was pushed and a later remote move away
    /// from it (a reopen) is detected even after the task left the open linked set.
    async fn push_status(
        &self,
        store: &mut Store,
        task_id: &str,
        issue_id: &str,
        target: TaskStatus,
        now: Timestamp,
    ) -> Result<RemoteAck, Fail> {
        // The issue's current team and state (it may have moved teams since the last pull).
        let data = self
            .gql(ISSUE_STATE_QUERY, json!({ "id": issue_id }))
            .await?;
        let issue = &data["issue"];
        let team_id = s(&issue["team"]["id"]);
        let team_key = s(&issue["team"]["key"]);
        if team_id.is_empty() {
            return Err(ProviderError::InvalidResponse(format!(
                "Linear issue {issue_id} has no team"
            ))
            .into());
        }
        let current = state_from(&issue["state"]);
        let current_mapped = self
            .settings
            .map_state(&team_key, &current.name, &current.state_type);
        let ack = RemoteAck {
            remote_id: Some(issue_id.to_owned()),
            etag: None,
        };
        if family(current_mapped) == family(target) {
            tracing::info!(account = %self.account_id, issue = issue_id, %target,
                state = %current.name, "Linear state already matches; nothing to push");
            SyncRepo::record_pushed_remote_state(
                store.connection(),
                task_id,
                issue_id,
                &current.name,
                Some(current_mapped),
            )?;
            return Ok(ack);
        }
        let mut states = self.team_states(store, &team_id, false, now).await?;
        if pick_state(&self.settings, &team_key, &states, target).is_none() {
            states = self.team_states(store, &team_id, true, now).await?;
        }
        let Some(state) = pick_state(&self.settings, &team_key, &states, target).cloned() else {
            tracing::info!(account = %self.account_id, issue = issue_id, %target, team = %team_key,
                "no Linear workflow state maps to this status; the move stays local (add a status_map entry)");
            SyncRepo::record_pushed_remote_state(
                store.connection(),
                task_id,
                issue_id,
                &current.name,
                Some(current_mapped),
            )?;
            return Ok(ack);
        };
        let data = self
            .gql(
                ISSUE_UPDATE_MUTATION,
                json!({ "id": issue_id, "stateId": state.id }),
            )
            .await?;
        let res = &data["issueUpdate"];
        if res["success"].as_bool() != Some(true) {
            return Err(ProviderError::InvalidResponse(
                "Linear issueUpdate did not succeed".into(),
            )
            .into());
        }
        let new_state = match res["issue"]["state"].as_object() {
            Some(_) => state_from(&res["issue"]["state"]),
            None => state,
        };
        LinearRepo::set_issue_state(
            store.connection(),
            &self.account_id,
            issue_id,
            &new_state,
            ts(&res["issue"]["updatedAt"]),
            now,
        )?;
        let new_mapped = self
            .settings
            .map_state(&team_key, &new_state.name, &new_state.state_type);
        SyncRepo::record_pushed_remote_state(
            store.connection(),
            task_id,
            issue_id,
            &new_state.name,
            Some(new_mapped),
        )?;
        Ok(ack)
    }

    /// Done / cancelled linked tasks to re-check on a full pull (the full listing holds open
    /// issues only). A task is looked up by id when its recorded `remote_status` is missing or
    /// not known to be a closed state: the local close was never observed remotely (a row
    /// written before pushes recorded their state, or a close made with `push_status = false`
    /// whose remote close the pulls skipped), so a later remote reopen to that same state name
    /// would look unchanged. Returns `(ids to look up, ids whose cached closed row to keep)`;
    /// the kept cache rows are what makes the check cheap on the next full pull.
    fn closed_rechecks(&self, store: &Store) -> Result<(Vec<String>, Vec<String>), StoreError> {
        let conn = store.connection();
        let mut recheck = Vec::new();
        let mut keep = Vec::new();
        for (_, issue_id, recorded) in
            SyncRepo::closed_linked_tasks(conn, PROVIDER, &self.account_id)?
        {
            if issue_id.is_empty() {
                continue;
            }
            let Some(recorded) = recorded else {
                recheck.push(issue_id);
                continue;
            };
            // Archived / trashed: the full listing never shows it; un-archiving moves
            // `updatedAt`, which the next delta pull re-delivers.
            if recorded.ends_with(" (archived)") || recorded.ends_with(" (deleted)") {
                continue;
            }
            let cached = LinearRepo::issue(conn, &self.account_id, &issue_id)?;
            match cached {
                Some(c)
                    if c.state_name.eq_ignore_ascii_case(&recorded)
                        && !self
                            .settings
                            .map_state(&c.team_key, &c.state_name, &c.state_type)
                            .is_open() =>
                {
                    keep.push(issue_id);
                }
                _ => recheck.push(issue_id),
            }
        }
        Ok((recheck, keep))
    }

    async fn push_comment(
        &self,
        change: &LocalChange,
        issue_id: &str,
        body: &str,
    ) -> Result<RemoteAck, ProviderError> {
        if body.trim().is_empty() {
            return Err(ProviderError::Unsupported("empty comment".into()));
        }
        let id = comment_id(&self.account_id, &change.outbox_id);
        let result = self
            .gql(
                COMMENT_MUTATION,
                json!({ "id": id, "issueId": issue_id, "body": body }),
            )
            .await;
        match result {
            Ok(data) if data["commentCreate"]["success"].as_bool() == Some(true) => Ok(RemoteAck {
                remote_id: data["commentCreate"]["comment"]["id"]
                    .as_str()
                    .map(str::to_owned)
                    .or(Some(id)),
                etag: None,
            }),
            Ok(_) => Err(ProviderError::InvalidResponse(
                "Linear commentCreate did not succeed".into(),
            )),
            // A retry after a lost response: the comment with this id already exists.
            Err(ProviderError::Http {
                status: 400,
                message,
                ..
            }) if message.to_ascii_lowercase().contains("already exists") => Ok(RemoteAck {
                remote_id: Some(id),
                etag: None,
            }),
            Err(e) => Err(e),
        }
    }

    async fn push_impl(
        &self,
        store: &mut Store,
        change: &LocalChange,
        now: Timestamp,
    ) -> Result<RemoteAck, Fail> {
        let issue_id = change
            .remote_id
            .clone()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                ProviderError::Unsupported("task is not linked to a Linear issue".into())
            })?;
        match &change.kind {
            ChangeKind::Status { to, .. } => {
                self.push_status(store, &change.entity_id, &issue_id, *to, now)
                    .await
            }
            ChangeKind::Comment { body } => Ok(self.push_comment(change, &issue_id, body).await?),
            ChangeKind::Worklog { .. } => {
                Err(ProviderError::Unsupported("Linear has no worklogs".into()).into())
            }
            ChangeKind::Other { operation } => {
                Err(ProviderError::Unsupported(format!("Linear cannot push `{operation}`")).into())
            }
        }
    }
}

fn split<T>(r: Result<T, Fail>) -> StoreResult<T> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(Fail::P(e)) => Ok(Err(e)),
        Err(Fail::S(e)) => Err(e),
    }
}

#[async_trait]
impl Provider for LinearProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        let since = since.map(|c| c.0);
        let stashed = self.stash.lock().ok().and_then(|mut g| g.take());
        if let Some(st) = stashed
            && st.cursor == since
        {
            return st.result;
        }
        let f = self.fetch(since, &[], Timestamp::now()).await?;
        Ok(self.pull_result(&f))
    }

    async fn push(&self, change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        match &change.kind {
            ChangeKind::Comment { body } => {
                let issue_id = change.remote_id.clone().unwrap_or_default();
                self.push_comment(change, &issue_id, body).await
            }
            _ => Err(ProviderError::Unsupported(
                "Linear status pushes need the store (push_store)".into(),
            )),
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            comments: true,
            ..Capabilities::default()
        }
    }

    /// Read the cursor and linked issues, fetch, write the widget cache and stash the result for
    /// the [`Provider::pull`] the engine makes next (returns `None`: the engine applies it).
    async fn pull_store(
        &self,
        store: &mut Store,
        full: bool,
        now: Timestamp,
    ) -> Option<StoreResult<usize>> {
        let context = {
            let conn = store.connection();
            let cursor = if full {
                Ok(None)
            } else {
                SyncRepo::get_cursor(conn, PROVIDER, &self.account_id)
            };
            cursor.and_then(|c| {
                let mut linked: Vec<String> =
                    SyncRepo::open_linked_tasks(conn, PROVIDER, &self.account_id)?
                        .into_iter()
                        .map(|(_, r)| r)
                        .collect();
                let mut keep = Vec::new();
                if full {
                    let (recheck, known) = self.closed_rechecks(store)?;
                    linked.extend(recheck);
                    keep = known;
                }
                Ok((c, linked, keep))
            })
        };
        let (cursor, linked, keep) = match context {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let fetched = self.fetch(cursor.clone(), &linked, now).await;
        if let Ok(f) = &fetched {
            let issues: Vec<LinearIssue> = f.nodes.iter().map(|n| n.issue.clone()).collect();
            if let Err(e) = LinearRepo::persist_keeping(
                store.connection(),
                &self.account_id,
                &issues,
                f.full,
                &keep,
                now,
            ) {
                return Some(Err(e));
            }
        }
        let result = fetched.map(|f| self.pull_result(&f));
        if let Ok(mut g) = self.stash.lock() {
            *g = Some(Stash { cursor, result });
        }
        None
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
