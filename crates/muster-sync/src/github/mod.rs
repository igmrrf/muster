//! GitHub work integration (SPEC §9.1; ticket 18).
//!
//! **Pull.** Search queries `is:open assignee:@me`, `is:open is:pr author:@me` and
//! `is:open is:pr review-requested:@me` (plus `is:open mentions:@me` when
//! `include_mentions_as_tasks = true`) become [`RemoteItem`]s deduplicated by node id (the
//! `(repo, node_id)` key: node ids are globally unique). Incremental pulls send the stored
//! `ETag`s (`If-None-Match`); a `304` means the query is unchanged and costs no rate limit.
//! Open linked tasks that no query returned are looked up by node id over GraphQL, so remote
//! completion (`done`), `not_planned` (`cancelled`), reassignment away (still listed, no longer
//! mine) and deletion (absent → "Removed remotely") follow SPEC §9 on reconcile.
//!
//! **Side data** (never tasks): PR CI check roll-ups (`✓` / `✗` / `●`), the unread
//! notifications (`If-Modified-Since`) and, on full pulls, daily repo-pulse samples. They are
//! cached in SQLite through [`Provider::persist_extras`] for the Home widgets. Side data is
//! optional: only `401` and rate limits abort the pull. Any other failure (a plain `403` from a
//! token without that permission, e.g. a fine-grained token on `/notifications`, or a `404`)
//! skips that source, is logged and recorded in `github_side_skips` (`muster sync --status`),
//! and the work items still sync.
//!
//! **Push** (read-safe: only queued when `push_status = true`, or by the explicit comment
//! action). `done` closes an issue as completed, `cancelled` closes it as not planned, and
//! reopening from `done` / `cancelled` reopens it. Pull requests are **never** closed or merged:
//! a PR status change is acknowledged without a request. With `mark_notifications_read = true`
//! a completed item's notification threads are marked read.
//!
//! Account settings (`[integrations.github.accounts.<id>]`): `base_url` (REST base, for GitHub
//! Enterprise `https://<host>/api/v3`; default `https://api.github.com`), `graphql_url`
//! (derived), `include_mentions_as_tasks` (default `false`), `pulse_repos` (default: your five
//! most recently pushed repositories), `mark_notifications_read` (default `false`).

pub mod api;
pub mod model;
pub mod token;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use jiff::Timestamp;
use muster_core::{AccountConfig, SecretString, TaskStatus};
use muster_store::{CiState, GithubCacheUpdate, GithubItemKind, GithubRepo, PulseSample};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::provider::{
    Capabilities, ChangeKind, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    PushOutcome, RemoteAck,
};
use api::{Api, Conditional, Fetched};
use model::{Item, Reasons, SearchResponse, Thread};

/// Provider id.
pub const PROVIDER: &str = "github";
/// Search pages fetched per query at most (100 items each).
const MAX_PAGES: u32 = 10;
/// PRs whose CI is refreshed per pull at most.
const MAX_CI: usize = 30;
/// Repos sampled for `repo_pulse` when `pulse_repos` is not set.
const DEFAULT_PULSE_REPOS: usize = 5;
/// Pulse samples older than this are pruned.
const PULSE_KEEP_DAYS: i64 = 30;

/// Parsed account settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub base_url: Option<String>,
    pub graphql_url: Option<String>,
    pub include_mentions_as_tasks: bool,
    pub mark_notifications_read: bool,
    pub pulse_repos: Option<Vec<String>>,
}

impl Settings {
    /// Read settings from an account table (unknown extras are ignored).
    pub fn from_config(cfg: &AccountConfig) -> Result<Self, String> {
        let bool_extra = |key: &str| -> Result<bool, String> {
            match cfg.extra.get(key) {
                None => Ok(false),
                Some(toml::Value::Boolean(b)) => Ok(*b),
                Some(_) => Err(format!("`{key}` must be true or false")),
            }
        };
        let str_extra = |key: &str| -> Result<Option<String>, String> {
            match cfg.extra.get(key) {
                None => Ok(None),
                Some(toml::Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(format!("`{key}` must be a string")),
            }
        };
        let pulse_repos = match cfg.extra.get("pulse_repos") {
            None => None,
            Some(toml::Value::Array(a)) => Some(
                a.iter()
                    .map(|v| {
                        v.as_str()
                            .filter(|s| s.split('/').count() == 2)
                            .map(str::to_owned)
                            .ok_or_else(|| "`pulse_repos` entries are `owner/name`".to_owned())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Some(_) => return Err("`pulse_repos` must be a list of `owner/name`".to_owned()),
        };
        Ok(Self {
            base_url: cfg.base_url.clone(),
            graphql_url: str_extra("graphql_url")?,
            include_mentions_as_tasks: bool_extra("include_mentions_as_tasks")?,
            mark_notifications_read: cfg.mark_notifications_read,
            pulse_repos,
        })
    }
}

/// Incremental state carried in the engine's opaque cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// `ETag` of page 1 per query name.
    #[serde(default)]
    etags: BTreeMap<String, String>,
    /// `Last-Modified` of the notifications list.
    #[serde(default)]
    notifications_lm: Option<String>,
    /// Open PRs (`node_id`, `owner/name`, number) whose CI is refreshed even on a `304`.
    #[serde(default)]
    prs: Vec<(String, String, u64)>,
    /// Node ids each query returned on its last `200`. A query answering `304` still reports
    /// them, so its reasons and membership are not lost on a mixed pull (ticket 28 P-80).
    #[serde(default)]
    ids: BTreeMap<String, Vec<String>>,
}

impl State {
    fn parse(cursor: Option<&Cursor>) -> Self {
        cursor
            .and_then(|c| serde_json::from_str(&c.0).ok())
            .unwrap_or_default()
    }

    fn cursor(&self) -> Cursor {
        Cursor(serde_json::to_string(self).unwrap_or_default())
    }
}

/// One GitHub account.
pub struct GitHubProvider {
    account_id: String,
    api: Api,
    settings: Settings,
    linked: Mutex<Vec<String>>,
    /// Done / cancelled linked items whose recorded remote state is still open (full pulls).
    closed_linked: Mutex<Vec<String>>,
    extras: Mutex<Option<GithubCacheUpdate>>,
}

impl std::fmt::Debug for GitHubProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubProvider")
            .field("account_id", &self.account_id)
            .field("api", &self.api)
            .finish_non_exhaustive()
    }
}

const SEARCH_QUERIES: [(&str, &str); 3] = [
    ("assigned", "is:open assignee:@me"),
    ("authored", "is:open is:pr author:@me"),
    ("review", "is:open is:pr review-requested:@me"),
];
const MENTIONS_QUERY: (&str, &str) = ("mentions", "is:open mentions:@me");

const NODES_QUERY: &str = "query($ids: [ID!]!) { viewer { login } nodes(ids: $ids) { __typename \
... on Issue { id number title body url state stateReason updatedAt \
repository { nameWithOwner } labels(first: 50) { nodes { name } } milestone { dueOn } \
assignees(first: 50) { nodes { login } } } \
... on PullRequest { id number title body url state merged updatedAt \
repository { nameWithOwner } labels(first: 50) { nodes { name } } milestone { dueOn } \
author { login } assignees(first: 50) { nodes { login } } \
reviewRequests(first: 50) { nodes { requestedReviewer { ... on User { login } } } } \
viewerLatestReview { state } } } }";

const NODE_QUERY: &str = "query($id: ID!) { node(id: $id) { __typename \
... on Issue { number state repository { nameWithOwner } } \
... on PullRequest { number state repository { nameWithOwner } } } }";

fn reasons_for(query: &str) -> Reasons {
    Reasons {
        assigned: query == "assigned",
        authored: query == "authored",
        review_requested: query == "review",
        mentioned: query == "mentions",
        reviewed: false,
    }
}

fn encode_query(q: &str) -> String {
    q.replace(' ', "+")
        .replace(':', "%3A")
        .replace('@', "%40")
        .replace('/', "%2F")
}

/// Whether a side-data error must abort the pull: bad credentials (`401`) or a rate limit
/// (`429`, which includes GitHub's rate-limit `403`s, see [`api`]). A plain `403` only means the
/// token lacks that permission (fine-grained tokens cannot read notifications at all), and a
/// `404` that the resource is not visible: both skip that optional source instead.
fn fatal(e: &ProviderError) -> bool {
    matches!(
        e,
        ProviderError::Http {
            status: 401 | 429,
            ..
        }
    )
}

/// Skip note for one side-data source (`side` entry of the cache update).
fn skip_note(e: &ProviderError, source: &str) -> String {
    let hint = match (source, e) {
        ("notifications", ProviderError::Http { status: 403, .. }) => {
            " (fine-grained tokens cannot read notifications; use `gh` or a classic token with \
             the `notifications` scope)"
        }
        _ => "",
    };
    format!("{e}{hint}")
}

impl GitHubProvider {
    /// Provider for one configured account.
    pub fn from_config(
        account_id: &str,
        cfg: &AccountConfig,
        token: Option<SecretString>,
    ) -> Result<Self, String> {
        let settings = Settings::from_config(cfg)?;
        let api = Api::new(
            settings.base_url.as_deref(),
            settings.graphql_url.as_deref(),
            token,
        );
        Ok(Self {
            account_id: account_id.to_owned(),
            api,
            settings,
            linked: Mutex::new(Vec::new()),
            closed_linked: Mutex::new(Vec::new()),
            extras: Mutex::new(None),
        })
    }

    fn queries(&self) -> Vec<(&'static str, &'static str)> {
        let mut q = SEARCH_QUERIES.to_vec();
        if self.settings.include_mentions_as_tasks {
            q.push(MENTIONS_QUERY);
        }
        q
    }

    /// Run one search query (all pages). `None` = `304` on page 1 (unchanged).
    async fn search(
        &self,
        query: &str,
        etag: Option<&str>,
    ) -> Result<Option<(Vec<model::SearchItem>, Option<String>)>, ProviderError> {
        let mut items = Vec::new();
        let mut first_etag = None;
        let mut pages = 0;
        for page in 1..=MAX_PAGES {
            pages = page;
            let path = format!(
                "/search/issues?q={}&per_page=100&page={page}",
                encode_query(query)
            );
            let cond = (page == 1).then(|| Conditional {
                etag: etag.map(str::to_owned),
                last_modified: None,
            });
            match self
                .api
                .get::<SearchResponse>(&path, cond.as_ref().filter(|c| c.etag.is_some()))
                .await?
            {
                Fetched::NotModified => return Ok(None),
                Fetched::Ok { body, etag, .. } => {
                    if page == 1 {
                        first_etag = etag;
                    }
                    let n = body.items.len();
                    items.extend(body.items);
                    if n < 100 || items.len() as u64 >= body.total_count {
                        break;
                    }
                }
            }
        }
        // Page 1's `ETag` says nothing about later pages: keep it only for a one-page result,
        // so a longer query is fetched in full every time (ticket 28 P-80).
        Ok(Some((items, first_etag.filter(|_| pages == 1))))
    }

    /// Look up node ids that no query returned (closed, reassigned, deleted).
    async fn resolve(&self, ids: &[String]) -> Result<Vec<Item>, ProviderError> {
        Ok(self.resolve_noting_missing(ids).await?.0)
    }

    /// [`Self::resolve`] plus the ids GitHub reports as `NOT_FOUND` (an error whose `path` is
    /// `["nodes", <index>]`). A null node for any other reason (`FORBIDDEN` before SAML SSO is
    /// authorised, a node `from_node` cannot read) is not reported (t28e R1-3).
    async fn resolve_noting_missing(
        &self,
        ids: &[String],
    ) -> Result<(Vec<Item>, Vec<String>), ProviderError> {
        let mut out = Vec::new();
        let mut not_found = Vec::new();
        for chunk in ids.chunks(100) {
            let (data, errors) = self
                .api
                .graphql_with_errors(NODES_QUERY, json!({ "ids": chunk }))
                .await?;
            let viewer = data["viewer"]["login"].as_str().unwrap_or_default();
            if let Some(nodes) = data["nodes"].as_array() {
                out.extend(nodes.iter().filter_map(|n| Item::from_node(n, viewer)));
            }
            for e in &errors {
                if e["type"].as_str() != Some("NOT_FOUND") || e["path"][0] != "nodes" {
                    continue;
                }
                if let Some(i) = e["path"][1].as_u64().and_then(|i| usize::try_from(i).ok())
                    && let Some(id) = chunk.get(i)
                    && data["nodes"][i].is_null()
                {
                    not_found.push(id.clone());
                }
            }
        }
        Ok((out, not_found))
    }

    /// CI roll-up of a PR's head commit (`Ok(None)` when it has no checks).
    async fn ci(&self, repo: &str, number: u64) -> Result<Option<CiState>, ProviderError> {
        let pr: Value = self
            .api
            .get_json(&format!("/repos/{repo}/pulls/{number}"))
            .await?;
        let Some(sha) = pr["head"]["sha"].as_str() else {
            return Ok(None);
        };
        let runs: Value = self
            .api
            .get_json(&format!(
                "/repos/{repo}/commits/{sha}/check-runs?per_page=100"
            ))
            .await?;
        Ok(model::ci_rollup(&runs))
    }

    async fn notifications(
        &self,
        state: &State,
        full: bool,
    ) -> Result<Option<(Vec<Thread>, Option<String>)>, ProviderError> {
        let cond = Conditional {
            etag: None,
            last_modified: if full {
                None
            } else {
                state.notifications_lm.clone()
            },
        };
        let cond = cond.last_modified.is_some().then_some(cond);
        match self
            .api
            .get::<Vec<Thread>>("/notifications?per_page=50", cond.as_ref())
            .await?
        {
            Fetched::NotModified => Ok(None),
            Fetched::Ok {
                body,
                last_modified,
                ..
            } => Ok(Some((body, last_modified))),
        }
    }

    /// Pulse samples plus a note about repos that could not be read (`None` = all read).
    async fn pulse(
        &self,
        now: Timestamp,
    ) -> Result<(Vec<PulseSample>, Option<String>), ProviderError> {
        let repos = if let Some(r) = &self.settings.pulse_repos {
            r.clone()
        } else {
            let owned: Vec<Value> = self
                .api
                .get_json(&format!(
                    "/user/repos?affiliation=owner&sort=pushed&per_page={DEFAULT_PULSE_REPOS}"
                ))
                .await?;
            owned
                .iter()
                .filter_map(|r| r["full_name"].as_str().map(str::to_owned))
                .collect()
        };
        let day = now.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        let mut out = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let total = repos.len();
        for repo in repos {
            let info: Value = match self.api.get_json(&format!("/repos/{repo}")).await {
                Ok(v) => v,
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(%repo, error = %e, "github: repo pulse skipped");
                    skipped.push(format!("{repo}: {e}"));
                    continue;
                }
            };
            let prs: SearchResponse = match self
                .api
                .get_json(&format!(
                    "/search/issues?q={}&per_page=1",
                    encode_query(&format!("repo:{repo} is:pr is:open"))
                ))
                .await
            {
                Ok(v) => v,
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(%repo, error = %e, "github: repo pulse skipped");
                    skipped.push(format!("{repo}: {e}"));
                    continue;
                }
            };
            let open = info["open_issues_count"].as_u64().unwrap_or(0);
            out.push(PulseSample {
                account_id: self.account_id.clone(),
                repo,
                day,
                stars: info["stargazers_count"].as_u64().unwrap_or(0),
                open_issues: open.saturating_sub(prs.total_count),
                open_prs: prs.total_count,
            });
        }
        let note = skipped
            .first()
            .map(|first| format!("{first} ({} of {total} repos skipped)", skipped.len()));
        Ok((out, note))
    }

    /// Resolve a node id to its kind, `owner/name` and number.
    async fn locate(&self, node_id: &str) -> Result<(GithubItemKind, String, u64), ProviderError> {
        let data = self
            .api
            .graphql(NODE_QUERY, json!({ "id": node_id }))
            .await?;
        let node = &data["node"];
        let kind = match node["__typename"].as_str() {
            Some("Issue") => GithubItemKind::Issue,
            Some("PullRequest") => GithubItemKind::PullRequest,
            _ => {
                return Err(ProviderError::Http {
                    status: 404,
                    message: "the GitHub item no longer exists or is not visible".to_owned(),
                    retry_after: None,
                    rate_limit_reset: None,
                });
            }
        };
        let repo = node["repository"]["nameWithOwner"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let number = node["number"].as_u64().unwrap_or(0);
        Ok((kind, repo, number))
    }

    async fn mark_threads_read(&self, repo: &str, number: u64) -> Result<usize, ProviderError> {
        let threads: Vec<Thread> = self.api.get_json("/notifications?per_page=50").await?;
        let mut n = 0;
        for t in threads
            .iter()
            .filter(|t| t.unread && t.is_about(repo, number))
        {
            self.api
                .send(
                    Method::PATCH,
                    &format!("/notifications/threads/{}", t.id),
                    None,
                )
                .await?;
            n += 1;
        }
        Ok(n)
    }
}

#[async_trait]
impl Provider for GitHubProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    fn note_linked_items(&self, remote_ids: &[String]) {
        if let Ok(mut l) = self.linked.lock() {
            *l = remote_ids.to_vec();
        }
    }

    fn note_closed_linked_items(&self, items: &[(String, Option<String>)]) {
        // A task closed in Muster whose issue / PR was last seen open: look it up on full pulls
        // so its real remote state is recorded and a later remote reopen is detected (SPEC §9).
        if let Ok(mut l) = self.closed_linked.lock() {
            *l = items
                .iter()
                .filter(|(_, status)| {
                    status
                        .as_deref()
                        .is_none_or(|s| model::map_status(s).is_open())
                })
                .map(|(id, _)| id.clone())
                .collect();
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        let full = since.is_none();
        let mut state = State::parse(since.as_ref());
        let now = Timestamp::now();

        // 1. Work queries, deduplicated by node id.
        let mut found: HashMap<String, Item> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut changed = full;
        // Queries that answered `304`: their last item ids still hold.
        let mut unchanged: Vec<&str> = Vec::new();
        for (name, query) in self.queries() {
            // An ETag with no cached ids (a cursor from before P-80) cannot answer a `304`
            // with this query's items: ask once without it (t28e R1-6).
            let etag = if full || !state.ids.contains_key(name) {
                None
            } else {
                state.etags.get(name).cloned()
            };
            let Some((items, etag)) = self.search(query, etag.as_deref()).await? else {
                unchanged.push(name);
                continue;
            };
            changed = true;
            match etag {
                Some(e) => state.etags.insert(name.to_owned(), e),
                None => state.etags.remove(name),
            };
            state.ids.insert(
                name.to_owned(),
                items.iter().map(|s| s.node_id.clone()).collect(),
            );
            for s in items {
                let it = Item::from_search(s, reasons_for(name));
                match found.get_mut(&it.node_id) {
                    Some(existing) => existing.reasons.union(it.reasons),
                    None => {
                        order.push(it.node_id.clone());
                        found.insert(it.node_id.clone(), it);
                    }
                }
            }
        }
        // An item a changed query returned keeps the reasons of the unchanged (`304`) queries
        // that still list it, so `authored` / `review_requested` survive a mixed pull (P-80).
        let mut known_unchanged: HashSet<String> = HashSet::new();
        for name in &unchanged {
            for id in state.ids.get(*name).into_iter().flatten() {
                if let Some(it) = found.get_mut(id) {
                    it.reasons.union(reasons_for(name));
                }
                known_unchanged.insert(id.clone());
            }
        }
        let mut items: Vec<Item> = order.iter().filter_map(|id| found.remove(id)).collect();
        if !self.settings.include_mentions_as_tasks {
            state.etags.remove(MENTIONS_QUERY.0);
            state.ids.remove(MENTIONS_QUERY.0);
        }

        // 2. Linked items no query returned: closed, reassigned or deleted.
        let mut gone: Vec<String> = Vec::new();
        if changed {
            let present: HashSet<&str> = items.iter().map(|i| i.node_id.as_str()).collect();
            let missing: Vec<String> = self
                .linked
                .lock()
                .map(|l| {
                    // Ids an unchanged query still returns are known: no lookup (P-80).
                    l.iter()
                        .filter(|id| {
                            !id.is_empty()
                                && !present.contains(id.as_str())
                                && !known_unchanged.contains(*id)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            // Full pulls: also items closed in Muster but last seen open (see
            // `note_closed_linked_items`). Best effort: only `401` / rate limits abort.
            let recheck: Vec<String> = if full {
                self.closed_linked
                    .lock()
                    .map(|l| {
                        l.iter()
                            .filter(|id| {
                                !id.is_empty()
                                    && !present.contains(id.as_str())
                                    && !missing.contains(id)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if !missing.is_empty() {
                items.extend(self.resolve(&missing).await?);
            }
            if !recheck.is_empty() {
                match self.resolve_noting_missing(&recheck).await {
                    Ok((found, not_found)) => {
                        // An id GitHub reports as NOT_FOUND is gone for good: mark it terminal
                        // so later full pulls stop looking it up (ticket 28 P-81). Other nulls
                        // (FORBIDDEN, unreadable) are looked up again next time (t28e R1-3).
                        gone = not_found;
                        items.extend(found);
                    }
                    Err(e) if fatal(&e) => return Err(e),
                    Err(e) => {
                        tracing::warn!(error = %e, "github: closed-item recheck skipped");
                    }
                }
            }
        }

        // 3. CI roll-ups for open PRs (also refreshed when the queries were unchanged).
        let prs: Vec<(String, String, u64)> = if changed {
            items
                .iter()
                .filter(|i| i.kind == GithubItemKind::PullRequest && i.remote_status == "open")
                .map(|i| (i.node_id.clone(), i.repo.clone(), i.number))
                .collect()
        } else {
            state.prs.clone()
        };
        let mut ci_updates = Vec::new();
        let mut side: Vec<(String, Option<String>)> = Vec::new();
        let mut ci_skips: Vec<String> = Vec::new();
        let ci_total = prs.len().min(MAX_CI);
        for (node, repo, number) in prs.iter().take(MAX_CI) {
            let ci = match self.ci(repo, *number).await {
                Ok(ci) => ci,
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(%repo, number, error = %e, "github: CI status skipped");
                    ci_skips.push(format!("{repo}#{number}: {e}"));
                    continue;
                }
            };
            if let Some(it) = items.iter_mut().find(|i| &i.node_id == node) {
                it.ci = ci;
            } else {
                ci_updates.push((node.clone(), ci));
            }
        }
        state.prs = prs;
        if ci_total > 0 {
            side.push((
                "ci".to_owned(),
                ci_skips
                    .first()
                    .map(|first| format!("{first} ({} of {ci_total} PRs skipped)", ci_skips.len())),
            ));
        }

        // 4. Notifications (a list, never tasks).
        let notifications = match self.notifications(&state, full).await {
            Ok(Some((threads, lm))) => {
                state.notifications_lm = lm;
                side.push(("notifications".to_owned(), None));
                Some(
                    threads
                        .iter()
                        .map(|t| t.cache_row(&self.account_id))
                        .collect(),
                )
            }
            Ok(None) => {
                side.push(("notifications".to_owned(), None));
                None
            }
            Err(e) if fatal(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "github: notifications skipped");
                side.push((
                    "notifications".to_owned(),
                    Some(skip_note(&e, "notifications")),
                ));
                None
            }
        };

        // 5. Repo pulse on full pulls.
        let pulse = if full {
            match self.pulse(now).await {
                Ok((p, skipped)) => {
                    side.push(("pulse".to_owned(), skipped));
                    p
                }
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(error = %e, "github: repo pulse skipped");
                    side.push(("pulse".to_owned(), Some(skip_note(&e, "pulse"))));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let update = GithubCacheUpdate {
            account_id: self.account_id.clone(),
            items: items
                .iter()
                .map(|i| i.cache_row(&self.account_id))
                .collect(),
            prune_items: full,
            ci: ci_updates,
            notifications,
            pulse,
            side,
            gone,
        };
        if let Ok(mut x) = self.extras.lock() {
            *x = Some(update);
        }
        Ok(PullResult {
            items: items.iter().map(Item::remote_item).collect(),
            cursor: Some(state.cursor()),
        })
    }

    async fn push(&self, change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        self.push_with_state(change).await.map(|o| o.ack)
    }

    /// Like `push`, and reports the issue state a status push set (`closed:completed`,
    /// `closed:not_planned`, `open`) so the engine records it. PR acks and no-op moves report
    /// `None`.
    async fn push_with_state(&self, change: &LocalChange) -> Result<PushOutcome, ProviderError> {
        let node = change
            .remote_id
            .clone()
            .ok_or_else(|| ProviderError::Unsupported("the task has no GitHub id".to_owned()))?;
        let ack = RemoteAck {
            remote_id: Some(node.clone()),
            etag: None,
        };
        match &change.kind {
            ChangeKind::Status { from, to } => {
                let (kind, repo, number) = self.locate(&node).await?;
                let closing = !to.is_open();
                let mut remote_status = None;
                if kind == GithubItemKind::Issue {
                    let body = match to {
                        TaskStatus::Done => Some((
                            json!({ "state": "closed", "state_reason": "completed" }),
                            "closed:completed",
                        )),
                        TaskStatus::Cancelled => Some((
                            json!({ "state": "closed", "state_reason": "not_planned" }),
                            "closed:not_planned",
                        )),
                        _ if !from.is_open() => Some((json!({ "state": "open" }), "open")),
                        _ => None,
                    };
                    if let Some((body, status)) = body {
                        self.api
                            .send(
                                Method::PATCH,
                                &format!("/repos/{repo}/issues/{number}"),
                                Some(&body),
                            )
                            .await?;
                        remote_status = Some(status.to_owned());
                    }
                }
                // Pull requests: never closed, merged or reopened from Muster (SPEC §9).
                // Marking threads read is a courtesy: a token that cannot use the notifications
                // API (plain `403`, e.g. a fine-grained token) must not fail the status push.
                if closing
                    && self.settings.mark_notifications_read
                    && let Err(e) = self.mark_threads_read(&repo, number).await
                {
                    if fatal(&e) {
                        return Err(e);
                    }
                    tracing::warn!(%repo, number, error = %e, "github: mark notifications read skipped");
                }
                Ok(PushOutcome { ack, remote_status })
            }
            ChangeKind::Comment { body } => {
                if body.trim().is_empty() {
                    return Err(ProviderError::Unsupported("empty comment".to_owned()));
                }
                let (_, repo, number) = self.locate(&node).await?;
                self.api
                    .send(
                        Method::POST,
                        &format!("/repos/{repo}/issues/{number}/comments"),
                        Some(&json!({ "body": body })),
                    )
                    .await?;
                Ok(PushOutcome {
                    ack,
                    remote_status: None,
                })
            }
            ChangeKind::Worklog { .. } => Err(ProviderError::Unsupported(
                "GitHub has no worklogs".to_owned(),
            )),
            ChangeKind::Other { operation } => Err(ProviderError::Unsupported(format!(
                "GitHub does not support `{operation}`"
            ))),
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            comments: true,
            worklogs: false,
            time_blocks: false,
        }
    }

    fn persist_extras(
        &self,
        store: &muster_store::Store,
        now: Timestamp,
    ) -> Result<(), muster_store::StoreError> {
        let update = self.extras.lock().ok().and_then(|mut x| x.take());
        if let Some(update) = update {
            GithubRepo::persist(store.connection(), &update, now)?;
            if !update.pulse.is_empty() {
                let keep = now
                    .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                    .date()
                    .checked_sub(jiff::Span::new().days(PULSE_KEEP_DAYS))
                    .ok();
                if let Some(before) = keep {
                    GithubRepo::prune_pulse(store.connection(), before)?;
                }
            }
        }
        Ok(())
    }
}
