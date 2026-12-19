//! Atlassian multi-account auth and Jira Cloud sync (SPEC §9.3; ticket 20).
//!
//! - [`client`]: injectable endpoints, the three auth modes (`scoped_api_token` via
//!   `api.atlassian.com/ex/jira/{cloudId}`, `classic_api_token` directly against the site,
//!   `oauth_3lo` bearer tokens), error mapping and site discovery.
//! - [`oauth`]: the BYO-app 3LO sign-in and the rotating refresh token, refreshed under an
//!   exclusive `flock` so concurrent refreshes never lose a token.
//! - [`issues`]: `/rest/api/3/search/jql` mapping, the overlapping `updated` cursor and the
//!   `statusCategory` status map with per-site / per-project overrides.
//! - [`adf`]: Markdown-lite → ADF for comments, ADF → text for descriptions.
//! - [`JiraProvider`]: the [`Provider`] for one `[integrations.atlassian.accounts.<id>]`.
//!
//! Each account keeps an `AtlassianAccount` + `AtlassianSite` registry in SQLite
//! (`muster_store::AtlassianRepo`), refreshed before every pull: the discovered `cloud_id`s
//! (cached; `cloud_id` in the config overrides), the user's accountId and Jira time zone, the
//! Sprint field and the Home `jira` widget cache.

pub mod adf;
pub mod client;
pub mod issues;
pub mod oauth;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::atlassian_config::{AtlassianSettings, AuthMode, normalize_site};
use muster_core::{AccountConfig, SecretString, TaskStatus, TimeEntryId};
use muster_store::{
    AtlassianAccountUpsert, AtlassianRepo, AtlassianSiteRow, AtlassianSiteUpsert, Store,
    StoreError, SyncRepo, WorklogsRepo, worklog_seconds,
};
use reqwest::Method;
use serde_json::{Value, json};

use crate::provider::{
    Capabilities, ChangeKind, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    PushOutcome, RemoteAck, RemoteItem, StoreResult,
};
use crate::secrets::{SecretStore, token_key};
use client::{AuthHeader, Endpoints, Site, send};
use issues::{
    MAX_PAGES, PAGE_SIZE, PULL_FIELDS, SiteCursors, incremental_jql, jql_cursor, map_issue,
    parse_updated, split_remote_id, target_category,
};
use oauth::{OAuthClient, OAuthToken, REFRESH_LEEWAY, RefreshLock, client_key, refresh_request};

/// Provider id (`[integrations.atlassian.accounts.<id>]`, `atlassian_<id>_token`).
pub const PROVIDER: &str = muster_core::atlassian_config::PROVIDER;

/// Pushed issues stay in `reconcileIssues` this long.
const RECONCILE_WINDOW: SignedDuration = SignedDuration::from_hours(1);
/// `reconcileIssues` accepts at most 50 ids.
const RECONCILE_MAX: usize = 50;
/// Linked issue ids added to the incremental JQL (`OR id in (...)`), per site.
const LINKED_IN_JQL: usize = 200;
/// Issues kept in the widget cache.
const WIDGET_ISSUES: usize = 20;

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

fn http_err(status: u16, message: impl Into<String>) -> ProviderError {
    ProviderError::Http {
        status,
        message: message.into(),
        retry_after: None,
        rate_limit_reset: None,
    }
}

/// State gathered before a pull (from SQLite, when the engine runs it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullPrep {
    /// Remote ids of this account's open linked tasks.
    pub linked: Vec<String>,
    /// Remote ids pushed recently (`reconcileIssues`).
    pub recent: Vec<String>,
}

/// One Atlassian account (Jira Cloud on one or more sites).
pub struct JiraProvider {
    account_id: String,
    label: String,
    settings: AtlassianSettings,
    endpoints: Endpoints,
    http: reqwest::Client,
    /// The stored credential: the API token (basic modes) or the 3LO token record.
    token: Option<SecretString>,
    /// Store used to persist rotated 3LO refresh tokens.
    secrets: Arc<dyn SecretStore>,
    lock_path: PathBuf,
    access: Mutex<Option<(SecretString, i64)>>,
    sites: Mutex<Option<Vec<Site>>>,
    prep: Mutex<PullPrep>,
}

impl std::fmt::Debug for JiraProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JiraProvider")
            .field("account_id", &self.account_id)
            .field("auth_mode", &self.settings.auth_mode)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl JiraProvider {
    /// Build from `[integrations.atlassian.accounts.<id>]` and the stored credential, using
    /// the process secret store for 3LO token rotation and
    /// `$XDG_STATE_HOME/muster/atlassian-<id>.lock` as the refresh lock.
    pub fn from_config(
        account_id: &str,
        cfg: &AccountConfig,
        token: Option<SecretString>,
    ) -> Result<Self, String> {
        // Unit tests never reach the real Keychain (they build providers with `new`).
        #[cfg(test)]
        let secrets: Arc<dyn SecretStore> = Arc::new(crate::secrets::MemoryStore::new());
        #[cfg(not(test))]
        let secrets = crate::secrets::default_store();
        Self::new(
            account_id,
            cfg,
            token,
            secrets,
            oauth::default_lock_path(account_id),
        )
    }

    /// Build with an explicit secret store and refresh-lock path (tests, the CLI).
    pub fn new(
        account_id: &str,
        cfg: &AccountConfig,
        token: Option<SecretString>,
        secrets: Arc<dyn SecretStore>,
        lock_path: PathBuf,
    ) -> Result<Self, String> {
        let settings = AtlassianSettings::from_account(cfg, account_id, "config.toml")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            account_id: account_id.to_owned(),
            label: cfg.label.clone().unwrap_or_else(|| account_id.to_owned()),
            endpoints: client::endpoints_for(cfg, &settings),
            settings,
            http: client::http_client()?,
            token: token.filter(|t| !t.is_empty()),
            secrets,
            lock_path,
            access: Mutex::new(None),
            sites: Mutex::new(None),
            prep: Mutex::new(PullPrep::default()),
        })
    }

    /// Endpoints in use.
    #[must_use]
    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Settings in use.
    #[must_use]
    pub fn settings(&self) -> &AtlassianSettings {
        &self.settings
    }

    /// Hand over the state a pull needs from SQLite (the engine does this in
    /// [`Provider::pull_store`]; tests call it directly).
    pub fn prime(&self, prep: PullPrep) {
        if let Ok(mut g) = self.prep.lock() {
            *g = prep;
        }
    }

    /// Sites resolved by the last pull / push (tests, CLI output).
    #[must_use]
    pub fn known_sites(&self) -> Vec<Site> {
        self.sites
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default()
    }

    /// Verify the credential and discover the account's sites (`muster auth atlassian`).
    pub async fn verify(&self) -> Result<Vec<Site>, ProviderError> {
        let auth = self.auth(Timestamp::now()).await?;
        self.resolve_sites(&[], &auth, true).await
    }

    /// [`Self::verify`] on a private current-thread runtime (the synchronous CLI).
    pub fn verify_blocking(&self) -> Result<Vec<Site>, ProviderError> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ProviderError::Network(e.to_string()))?
            .block_on(self.verify())
    }

    /// Record the account and its verified sites in the registry.
    pub fn register(
        &self,
        store: &Store,
        sites: &[Site],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.write_registry(store, sites, now)
    }

    /// Endpoints of the 3LO sign-in for this account.
    #[must_use]
    pub fn auth_endpoints(&self) -> oauth::AuthEndpoints {
        oauth::AuthEndpoints {
            auth_url: self.endpoints.auth_url.clone(),
            token_url: self.endpoints.token_url.clone(),
        }
    }

    fn scrub_list(&self, auth: Option<&AuthHeader>) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(t) = &self.token {
            out.push(t.expose().to_owned());
            if let Ok(o) = OAuthToken::from_secret(t) {
                out.push(o.refresh_token);
                out.extend(o.access_token);
            }
        }
        if let Some(a) = auth {
            out.push(a.credential_part().to_owned());
        }
        if let Ok(g) = self.access.lock()
            && let Some((t, _)) = g.as_ref()
        {
            out.push(t.expose().to_owned());
        }
        out
    }

    /// The `Authorization` header for this account.
    pub async fn auth(&self, now: Timestamp) -> Result<AuthHeader, ProviderError> {
        if self.settings.auth_mode.is_basic() {
            let Some(token) = &self.token else {
                return Err(ProviderError::MissingCredential {
                    key: token_key(PROVIDER, &self.account_id),
                });
            };
            let email = self.settings.email.as_deref().ok_or_else(|| {
                ProviderError::Unsupported(format!(
                    "set `email` in [integrations.atlassian.accounts.{}] (API-token auth is `email:token`)",
                    self.account_id
                ))
            })?;
            return Ok(AuthHeader::basic(email, token));
        }
        Ok(AuthHeader::bearer(&self.oauth_access(now).await?))
    }

    /// A valid 3LO access token, refreshing (and rotating the refresh token) under the
    /// account's refresh lock when it expires within [`REFRESH_LEEWAY`].
    pub async fn oauth_access(&self, now: Timestamp) -> Result<SecretString, ProviderError> {
        let leeway = i64::try_from(REFRESH_LEEWAY.as_secs()).unwrap_or(600);
        if let Ok(g) = self.access.lock()
            && let Some((t, exp)) = g.as_ref()
            && *exp > now.as_second() + leeway
        {
            return Ok(t.clone());
        }
        let key = token_key(PROVIDER, &self.account_id);
        let relogin = format!("run `muster auth atlassian {}`", self.account_id);
        let path = self.lock_path.clone();
        let lock = tokio::task::spawn_blocking(move || RefreshLock::acquire(&path))
            .await
            .map_err(|e| ProviderError::Unsupported(format!("refresh lock: {e}")))?
            .map_err(|e| {
                ProviderError::Unsupported(format!("cannot lock {}: {e}", self.lock_path.display()))
            })?;
        // Re-read under the lock: another process may have rotated the token meanwhile.
        let stored = self
            .secrets
            .get(&key)
            .map_err(|e| ProviderError::Unsupported(format!("secret store: {e}")))?
            .ok_or_else(|| ProviderError::MissingCredential { key: key.clone() })?;
        let tok = OAuthToken::from_secret(&stored).map_err(|e| http_err(401, e))?;
        if let Some((t, exp)) = tok.fresh_access(now) {
            if let Ok(mut g) = self.access.lock() {
                *g = Some((t.clone(), exp));
            }
            return Ok(t);
        }
        let client = self
            .secrets
            .get(&client_key(&self.account_id))
            .map_err(|e| ProviderError::Unsupported(format!("secret store: {e}")))?
            .ok_or_else(|| {
                http_err(
                    401,
                    format!("no OAuth app stored for this account; {relogin} --client-id ..."),
                )
            })
            .and_then(|s| OAuthClient::from_secret(&s).map_err(|e| http_err(401, e)))?;
        let resp = refresh_request(
            &self.http,
            &self.endpoints.token_url,
            &client,
            &tok.refresh_token,
        )
        .await
        .map_err(|(status, msg)| match status {
            0 => ProviderError::Network(msg),
            400 | 401 | 403 => http_err(401, format!("refresh token rejected ({msg}); {relogin}")),
            s => http_err(s, format!("token refresh failed: {msg}")),
        })?;
        let new = resp
            .into_token(Some(&tok.refresh_token), now)
            .ok_or_else(|| ProviderError::InvalidResponse("no refresh token".into()))?;
        self.secrets.set(&key, &new.to_secret()).map_err(|e| {
            ProviderError::Unsupported(format!("could not store the rotated token: {e}"))
        })?;
        drop(lock);
        let access = new
            .fresh_access(Timestamp::UNIX_EPOCH)
            .ok_or_else(|| ProviderError::InvalidResponse("no access token".into()))?;
        if let Ok(mut g) = self.access.lock() {
            *g = Some(access.clone());
        }
        tracing::info!(account = %self.account_id, "atlassian 3LO token refreshed and rotated");
        Ok(access.0)
    }

    fn site_from_row(row: &AtlassianSiteRow) -> Site {
        let host = normalize_site(&row.site_url).unwrap_or_else(|| row.site_url.clone());
        let mut s = Site::new(&host, &row.cloud_id);
        s.url = row.site_url.trim_end_matches('/').to_owned();
        if !row.site_name.is_empty() {
            s.name.clone_from(&row.site_name);
        }
        s.products.clone_from(&row.products);
        s.scopes.clone_from(&row.scopes);
        s.self_account_id.clone_from(&row.self_account_id);
        s.time_zone.clone_from(&row.time_zone);
        s.sprint_field.clone_from(&row.sprint_field);
        s
    }

    /// Resolve the account's sites: config `cloud_id` > registry cache > discovery
    /// (`_edge/tenant_info` for API tokens, `accessible-resources` for 3LO), then fill in the
    /// user's accountId and time zone from `/myself`.
    async fn resolve_sites(
        &self,
        registry: &[AtlassianSiteRow],
        auth: &AuthHeader,
        rediscover: bool,
    ) -> Result<Vec<Site>, ProviderError> {
        let secrets = self.scrub_list(Some(auth));
        let mut sites = Vec::new();
        if self.settings.auth_mode.is_basic() {
            let host = self.settings.site.clone().unwrap_or_default();
            let cached = registry.iter().find(|r| {
                normalize_site(&r.site_url).as_deref() == Some(host.as_str())
                    && self
                        .settings
                        .cloud_id
                        .as_ref()
                        .is_none_or(|c| c == &r.cloud_id)
            });
            let site = if let Some(row) = cached {
                Self::site_from_row(row)
            } else {
                let cloud_id = match &self.settings.cloud_id {
                    Some(c) => c.clone(),
                    None => match client::tenant_info(&self.http, &self.endpoints, &host).await {
                        Ok(c) => c,
                        // Site-direct calls do not need the cloud id: key the site by host.
                        Err(e) if self.settings.auth_mode == AuthMode::ClassicApiToken => {
                            tracing::debug!(error = %e, "tenant_info failed; keying the site by host");
                            host.clone()
                        }
                        Err(e) => return Err(e),
                    },
                };
                Site::new(&host, &cloud_id)
            };
            sites.push(site);
        } else {
            let cached: Vec<Site> = registry
                .iter()
                .filter(|r| r.enabled)
                .map(Self::site_from_row)
                .collect();
            let discovered = if cached.is_empty() || rediscover {
                let mut found =
                    client::accessible_resources(&self.http, &self.endpoints, auth, &secrets)
                        .await?;
                found.retain(|s| s.products.iter().any(|p| p == "jira"));
                for s in &mut found {
                    if let Some(old) = cached.iter().find(|c| c.cloud_id == s.cloud_id) {
                        s.self_account_id.clone_from(&old.self_account_id);
                        s.time_zone.clone_from(&old.time_zone);
                        s.sprint_field.clone_from(&old.sprint_field);
                    }
                }
                found
            } else {
                cached
            };
            sites = discovered
                .into_iter()
                .filter(|s| {
                    (self.settings.sites.is_empty() || self.settings.sites.contains(&s.host))
                        && self
                            .settings
                            .cloud_id
                            .as_ref()
                            .is_none_or(|c| c == &s.cloud_id)
                })
                .collect();
            if sites.is_empty() {
                return Err(ProviderError::InvalidResponse(
                    "the OAuth app can reach no Jira site (check `sites` and the app's Jira scopes)"
                        .into(),
                ));
            }
        }
        for site in &mut sites {
            if site.self_account_id.is_none() {
                let base = self.endpoints.jira_base(self.settings.auth_mode, site);
                let (me, tz, _) = client::myself(&self.http, &base, auth, &secrets).await?;
                site.self_account_id = me;
                site.time_zone = tz;
            }
        }
        if let Ok(mut g) = self.sites.lock() {
            *g = Some(sites.clone());
        }
        Ok(sites)
    }

    /// Cached sites, else resolve without a registry.
    async fn ensure_sites(&self, auth: &AuthHeader) -> Result<Vec<Site>, ProviderError> {
        if let Some(s) = self.sites.lock().ok().and_then(|g| g.clone()) {
            return Ok(s);
        }
        self.resolve_sites(&[], auth, false).await
    }

    fn write_registry(
        &self,
        store: &Store,
        sites: &[Site],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let conn = store.connection();
        AtlassianRepo::upsert_account(
            conn,
            &AtlassianAccountUpsert {
                id: self.account_id.clone(),
                label: self.label.clone(),
                auth_mode: self.settings.auth_mode.as_str().to_owned(),
                email: self.settings.email.clone(),
                site_url: sites.first().map(|s| s.url.clone()),
                cloud_account_id: sites.iter().find_map(|s| s.self_account_id.clone()),
                verified_at: Some(now),
            },
            now,
        )?;
        for s in sites {
            AtlassianRepo::upsert_site(
                conn,
                &AtlassianSiteUpsert {
                    account_id: self.account_id.clone(),
                    cloud_id: s.cloud_id.clone(),
                    site_url: s.url.clone(),
                    site_name: s.name.clone(),
                    products: s.products.clone(),
                    scopes: s.scopes.clone(),
                },
                now,
            )?;
            AtlassianRepo::set_site_profile(
                conn,
                &self.account_id,
                &s.cloud_id,
                s.self_account_id.as_deref(),
                s.time_zone.as_deref(),
            )?;
            if let Some(f) = &s.sprint_field {
                AtlassianRepo::set_sprint_field(conn, &self.account_id, &s.cloud_id, f)?;
            }
        }
        Ok(())
    }

    /// Everything a pull needs from SQLite plus the registry / widget refresh.
    async fn prepare(&self, store: &mut Store, full: bool, now: Timestamp) -> Result<(), Fail> {
        let registry = AtlassianRepo::sites(store.connection(), &self.account_id)?;
        let auth = self.auth(now).await?;
        let mut sites = self.resolve_sites(&registry, &auth, full).await?;
        if self.settings.sprint {
            let secrets = self.scrub_list(Some(&auth));
            for site in &mut sites {
                if site.sprint_field.is_none() {
                    let base = self.endpoints.jira_base(self.settings.auth_mode, site);
                    match client::sprint_field(&self.http, &base, &auth, &secrets).await {
                        Ok(f) => site.sprint_field = Some(f),
                        Err(e) => tracing::debug!(error = %e, "sprint field discovery failed"),
                    }
                }
            }
            if let Ok(mut g) = self.sites.lock() {
                *g = Some(sites.clone());
            }
        }
        self.write_registry(store, &sites, now)?;
        let conn = store.connection();
        let linked = SyncRepo::open_linked_tasks(conn, PROVIDER, &self.account_id)?
            .into_iter()
            .map(|(_, r)| r)
            .collect();
        let since = now.checked_sub(RECONCILE_WINDOW).unwrap_or(now);
        let recent = AtlassianRepo::recently_pushed_remote_ids(
            conn,
            PROVIDER,
            &self.account_id,
            since,
            RECONCILE_MAX,
        )?;
        self.prime(PullPrep { linked, recent });
        match self.widget_payload(&sites, &auth, now).await {
            Ok(payload) => {
                AtlassianRepo::put_widget_cache(
                    store.connection(),
                    &self.account_id,
                    &payload,
                    now,
                )?;
            }
            Err(e) => {
                // The pull itself reports account-level failures; keep the last good cache.
                tracing::warn!(account = %self.account_id, error = %e, "jira widget refresh failed");
            }
        }
        Ok(())
    }

    /// `/rest/api/3/search/jql` with token pagination (`nextPageToken` until `isLast`).
    #[allow(clippy::too_many_arguments)]
    async fn search(
        &self,
        base: &str,
        auth: &AuthHeader,
        jql: &str,
        fields: &[&str],
        reconcile: &[String],
        max_results: u32,
        max_pages: usize,
    ) -> Result<Vec<Value>, ProviderError> {
        let secrets = self.scrub_list(Some(auth));
        let url = format!("{base}/rest/api/3/search/jql");
        let reconcile: Vec<i64> = reconcile
            .iter()
            .filter_map(|s| s.parse().ok())
            .take(RECONCILE_MAX)
            .collect();
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..max_pages {
            let mut body = json!({"jql": jql, "fields": fields, "maxResults": max_results});
            if let Some(t) = &token {
                body["nextPageToken"] = json!(t);
            }
            if !reconcile.is_empty() {
                body["reconcileIssues"] = json!(reconcile);
            }
            let page = send(
                &self.http,
                Method::POST,
                &url,
                &[],
                Some(&body),
                Some(auth),
                &secrets,
            )
            .await?;
            if let Some(issues) = page["issues"].as_array() {
                out.extend(issues.iter().cloned());
            }
            token = page["nextPageToken"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            if page["isLast"].as_bool() == Some(true) || token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn site_ids(remote_ids: &[String], cloud_id: &str) -> Vec<String> {
        remote_ids
            .iter()
            .filter_map(|r| split_remote_id(r))
            .filter(|(c, _)| *c == cloud_id)
            .map(|(_, i)| i.to_owned())
            .filter(|i| i.chars().all(|c| c.is_ascii_digit()))
            .collect()
    }

    fn absorb(
        &self,
        site: &Site,
        issues: Vec<Value>,
        newest: &mut Option<Timestamp>,
        seen: &mut HashSet<String>,
        items: &mut Vec<RemoteItem>,
    ) {
        for issue in issues {
            if let Some(u) = issue["fields"]["updated"].as_str().and_then(parse_updated) {
                *newest = Some(newest.map_or(u, |n| n.max(u)));
            }
            if let Some(item) = map_issue(site, &self.settings, &issue)
                && seen.insert(item.remote_id.clone())
            {
                items.push(item);
            }
        }
    }

    async fn pull_inner(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        let now = Timestamp::now();
        let auth = self.auth(now).await?;
        let sites = self.ensure_sites(&auth).await?;
        let prep = self.prep.lock().map(|g| g.clone()).unwrap_or_default();
        let cursors = SiteCursors::parse(since.as_ref().map(|c| c.0.as_str()));
        let mut next = SiteCursors::default();
        let mut items: Vec<RemoteItem> = Vec::new();
        for site in &sites {
            let base = self.endpoints.jira_base(self.settings.auth_mode, site);
            let linked = Self::site_ids(&prep.linked, &site.cloud_id);
            let recent = Self::site_ids(&prep.recent, &site.cloud_id);
            let since_ts = since.as_ref().and_then(|_| cursors.get(&site.cloud_id));
            let jql = match since_ts {
                Some(ts) => incremental_jql(
                    &self.settings.jql,
                    &linked[..linked.len().min(LINKED_IN_JQL)],
                    &jql_cursor(ts, site.time_zone.as_deref()),
                ),
                None => self.settings.jql.clone(),
            };
            let mut newest = since_ts;
            let mut seen = HashSet::new();
            let issues = self
                .search(
                    &base,
                    &auth,
                    &jql,
                    &PULL_FIELDS,
                    &recent,
                    PAGE_SIZE,
                    MAX_PAGES,
                )
                .await?;
            self.absorb(site, issues, &mut newest, &mut seen, &mut items);
            if since_ts.is_none() {
                // Full listing: look up linked tasks the filter no longer returns (done,
                // reassigned, moved); whatever stays missing was deleted or is no longer
                // visible and is cancelled by the reconcile.
                let missing: Vec<String> = linked
                    .iter()
                    .filter(|i| !seen.contains(&issues::remote_id(site, i)))
                    .cloned()
                    .collect();
                for chunk in missing.chunks(RECONCILE_MAX) {
                    let found = self
                        .search(
                            &base,
                            &auth,
                            &issues::ids_jql(chunk),
                            &PULL_FIELDS,
                            &[],
                            PAGE_SIZE,
                            MAX_PAGES,
                        )
                        .await?;
                    self.absorb(site, found, &mut newest, &mut seen, &mut items);
                }
            }
            let stamp = newest.unwrap_or(now);
            next.sites.insert(site.cloud_id.clone(), stamp.to_string());
        }
        Ok(PullResult {
            items,
            cursor: Some(Cursor(next.encode())),
        })
    }

    /// Home `jira` widget data: open issues from the widget JQL and sprint progress.
    async fn widget_payload(
        &self,
        sites: &[Site],
        auth: &AuthHeader,
        now: Timestamp,
    ) -> Result<Value, ProviderError> {
        let jql = self
            .settings
            .widget_jql
            .clone()
            .unwrap_or_else(|| self.settings.jql.clone());
        let mut issues_out = Vec::new();
        let mut sprint = Value::Null;
        for site in sites {
            let base = self.endpoints.jira_base(self.settings.auth_mode, site);
            let issues = self
                .search(
                    &base,
                    auth,
                    &jql,
                    &["summary", "status", "priority", "project", "updated"],
                    &[],
                    u32::try_from(WIDGET_ISSUES).unwrap_or(20),
                    1,
                )
                .await?;
            for i in issues {
                let f = &i["fields"];
                let key = i["key"].as_str().unwrap_or_default();
                issues_out.push(json!({
                    "key": key,
                    "summary": f["summary"].as_str().unwrap_or_default(),
                    "status": f["status"]["name"].as_str().unwrap_or_default(),
                    "category": f["status"]["statusCategory"]["key"].as_str().unwrap_or("new"),
                    "priority": f["priority"]["name"].as_str(),
                    "project": f["project"]["key"].as_str(),
                    "site": site.name,
                    "url": format!("{}/browse/{key}", site.url.trim_end_matches('/')),
                }));
            }
            let field = site.sprint_field.clone().unwrap_or_default();
            if sprint.is_null() && self.settings.sprint && !field.is_empty() {
                match self
                    .search(
                        &base,
                        auth,
                        "assignee = currentUser() AND sprint in openSprints()",
                        &["status", field.as_str()],
                        &[],
                        PAGE_SIZE,
                        5,
                    )
                    .await
                {
                    Ok(list) => sprint = sprint_progress(&list, &field),
                    Err(e) => tracing::debug!(error = %e, "sprint progress unavailable"),
                }
            }
        }
        issues_out.truncate(WIDGET_ISSUES);
        Ok(json!({
            "account": self.account_id,
            "label": self.label,
            "sites": sites.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            "jql": jql,
            "issues": issues_out,
            "sprint": sprint,
            "fetched_at": now.to_string(),
        }))
    }

    /// Push one change and report the remote status it left (a status push's target or the
    /// current status on a no-op; `None` for comments and worklogs).
    async fn push_change(&self, change: &LocalChange) -> Result<PushOutcome, ProviderError> {
        let now = Timestamp::now();
        let auth = self.auth(now).await?;
        let sites = self.ensure_sites(&auth).await?;
        let remote = change.remote_id.as_deref().ok_or_else(|| {
            ProviderError::Unsupported("the task is not linked to an issue".into())
        })?;
        let (cloud, issue) = split_remote_id(remote)
            .ok_or_else(|| ProviderError::Unsupported(format!("bad Jira remote id `{remote}`")))?;
        let site = sites.iter().find(|s| s.cloud_id == cloud).ok_or_else(|| {
            ProviderError::Unsupported(format!(
                "the issue's site ({cloud}) is not configured for this account"
            ))
        })?;
        let base = self.endpoints.jira_base(self.settings.auth_mode, site);
        let secrets = self.scrub_list(Some(&auth));
        let result = match &change.kind {
            ChangeKind::Status { to, .. } => self
                .push_status(&base, &auth, &secrets, site, issue, *to)
                .await
                .map(|remote_status| PushOutcome {
                    ack: RemoteAck::default(),
                    remote_status,
                }),
            ChangeKind::Comment { body } => {
                if body.trim().is_empty() {
                    return Err(ProviderError::Unsupported("empty comment".into()));
                }
                let url = format!("{base}/rest/api/3/issue/{issue}/comment");
                let v = send(
                    &self.http,
                    Method::POST,
                    &url,
                    &[],
                    Some(&json!({"body": adf::markdown_to_adf(body)})),
                    Some(&auth),
                    &secrets,
                )
                .await?;
                Ok(PushOutcome {
                    ack: RemoteAck {
                        remote_id: v["id"].as_str().map(str::to_owned),
                        etag: None,
                    },
                    remote_status: None,
                })
            }
            ChangeKind::Worklog {
                seconds,
                started_at,
            } => self
                .push_worklog(
                    &base,
                    &auth,
                    &secrets,
                    issue,
                    WorklogPush {
                        seconds: *seconds,
                        started_at: *started_at,
                        entry: change.payload["time_entry_id"].as_str(),
                        recheck: change.payload[RECHECK_WORKLOG].as_bool() == Some(true),
                    },
                    now,
                )
                .await
                .map(|ack| PushOutcome {
                    ack,
                    remote_status: None,
                }),
            ChangeKind::Other { operation } => Err(ProviderError::Unsupported(format!(
                "Jira cannot push `{operation}`"
            ))),
        };
        // A 403 on one issue is a permission problem there, not an expired credential.
        result.map_err(|e| match e {
            ProviderError::Http {
                status: 403,
                message,
                ..
            } => ProviderError::Unsupported(format!("HTTP 403: {message}")),
            other => other,
        })
    }

    /// Move the issue to the status mapped from `to` and return the status name it is in
    /// afterwards (`None` when Jira did not name it): the chosen transition's `to.name`, or the
    /// current name when it is already
    /// there. The engine records it as the pushed `remote_status`, so a later remote move back
    /// (a reopen, a revert) differs from it and is detected by the next pull.
    #[allow(clippy::too_many_arguments)]
    async fn push_status(
        &self,
        base: &str,
        auth: &AuthHeader,
        secrets: &[String],
        site: &Site,
        issue: &str,
        to: TaskStatus,
    ) -> Result<Option<String>, ProviderError> {
        let current = send(
            &self.http,
            Method::GET,
            &format!("{base}/rest/api/3/issue/{issue}"),
            &[("fields", "status,project".to_owned())],
            None,
            Some(auth),
            secrets,
        )
        .await?;
        let f = &current["fields"];
        let current_name = f["status"]["name"].as_str().unwrap_or("?").to_owned();
        let current_cat = f["status"]["statusCategory"]["key"]
            .as_str()
            .unwrap_or("new");
        let project = f["project"]["key"].as_str().unwrap_or_default();
        let desired = self.settings.statuses_for(&site.host, project, to);
        let category = target_category(to);
        let at_target = if desired.is_empty() {
            current_cat == category
        } else {
            desired
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&current_name))
        };
        if at_target {
            return Ok(f["status"]["name"].as_str().map(str::to_owned));
        }
        let list = send(
            &self.http,
            Method::GET,
            &format!("{base}/rest/api/3/issue/{issue}/transitions"),
            &[],
            None,
            Some(auth),
            secrets,
        )
        .await?;
        let transitions = list["transitions"].as_array().cloned().unwrap_or_default();
        let usable = |t: &&Value| t["isAvailable"].as_bool() != Some(false);
        let by_name = desired.iter().find_map(|d| {
            transitions.iter().filter(usable).find(|t| {
                t["to"]["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(d))
            })
        });
        let pick = by_name.or_else(|| {
            transitions
                .iter()
                .filter(usable)
                .find(|t| t["to"]["statusCategory"]["key"].as_str() == Some(category))
        });
        let Some(t) = pick else {
            let available: Vec<String> = transitions
                .iter()
                .map(|t| {
                    format!(
                        "{} -> {}",
                        t["name"].as_str().unwrap_or("?"),
                        t["to"]["name"].as_str().unwrap_or("?")
                    )
                })
                .collect();
            let want = if desired.is_empty() {
                format!("status category `{category}`")
            } else {
                format!("`{}`", desired.join("` / `"))
            };
            return Err(ProviderError::Unsupported(format!(
                "no Jira transition from `{current_name}` to {want} (local {to}); available: {}",
                if available.is_empty() {
                    "none (missing Transition issues permission?)".to_owned()
                } else {
                    available.join(", ")
                }
            )));
        };
        let id = t["id"].as_str().unwrap_or_default();
        let target = t["to"]["name"].as_str().map(str::to_owned);
        send(
            &self.http,
            Method::POST,
            &format!("{base}/rest/api/3/issue/{issue}/transitions"),
            &[],
            Some(&json!({"transition": {"id": id}})),
            Some(auth),
            secrets,
        )
        .await?;
        // A transition without a target name is recorded as nothing rather than as a guess.
        Ok(target)
    }

    async fn push_worklog(
        &self,
        base: &str,
        auth: &AuthHeader,
        secrets: &[String],
        issue: &str,
        w: WorklogPush<'_>,
        now: Timestamp,
    ) -> Result<RemoteAck, ProviderError> {
        let secs = worklog_seconds(i64::try_from(w.seconds).unwrap_or(i64::MAX))
            .ok_or_else(|| ProviderError::Unsupported("worklog shorter than one minute".into()))?;
        let started = w.started_at.unwrap_or_else(|| {
            now.checked_sub(SignedDuration::from_secs(i64::try_from(secs).unwrap_or(0)))
                .unwrap_or(now)
        });
        // The comment names the time entry, so a retry after a crash between Jira's `201` and
        // storing the worklog id can find the worklog instead of posting it twice (P-101).
        let marker = w.entry.map(worklog_marker);
        if w.recheck
            && let Some(marker) = marker.as_deref()
            && let Some(id) = self
                .find_worklog(base, auth, secrets, issue, started, marker)
                .await?
        {
            return Ok(RemoteAck {
                remote_id: Some(id),
                etag: None,
            });
        }
        let comment = match &marker {
            Some(m) => format!("Logged with Muster ({m})"),
            None => "Logged with Muster".to_owned(),
        };
        let body = json!({
            "timeSpentSeconds": secs,
            "started": worklog_started(started),
            "comment": adf::markdown_to_adf(&comment),
        });
        let result = send(
            &self.http,
            Method::POST,
            &format!("{base}/rest/api/3/issue/{issue}/worklog"),
            &[
                ("notifyUsers", "false".to_owned()),
                ("adjustEstimate", "auto".to_owned()),
            ],
            Some(&body),
            Some(auth),
            secrets,
        )
        .await;
        match result {
            Ok(v) => Ok(RemoteAck {
                remote_id: v["id"].as_str().map(str::to_owned),
                etag: None,
            }),
            // Time tracking disabled / no "Work on issues": terminal, never retried, and not an
            // expired credential.
            Err(ProviderError::Http {
                status: status @ (400 | 403),
                message,
                ..
            }) => Err(ProviderError::Unsupported(format!(
                "worklog rejected (HTTP {status}): {message}; time tracking may be disabled on this site"
            ))),
            Err(e) => Err(e),
        }
    }

    /// The id of a worklog on `issue` started from a minute before `started` whose comment
    /// carries `marker`, if Jira has one (P-101).
    async fn find_worklog(
        &self,
        base: &str,
        auth: &AuthHeader,
        secrets: &[String],
        issue: &str,
        started: Timestamp,
        marker: &str,
    ) -> Result<Option<String>, ProviderError> {
        let after = started
            .checked_sub(SignedDuration::from_mins(1))
            .unwrap_or(started)
            .as_millisecond();
        let v = send(
            &self.http,
            Method::GET,
            &format!("{base}/rest/api/3/issue/{issue}/worklog"),
            &[
                ("startedAfter", after.to_string()),
                ("maxResults", "5000".to_owned()),
            ],
            None,
            Some(auth),
            secrets,
        )
        .await?;
        Ok(v["worklogs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["comment"].to_string().contains(marker))
            .and_then(|w| w["id"].as_str().map(str::to_owned)))
    }

    /// Resolve the sites from the SQLite registry before the first push of a run, so a push
    /// without a preceding pull uses the cached cloud ids instead of rediscovering them.
    async fn sites_from_registry(&self, store: &mut Store) -> Result<(), Fail> {
        if self.sites.lock().ok().and_then(|g| g.clone()).is_none() {
            let registry = AtlassianRepo::sites(store.connection(), &self.account_id)?;
            if !registry.is_empty() {
                let auth = self.auth(Timestamp::now()).await?;
                self.resolve_sites(&registry, &auth, false).await?;
            }
        }
        Ok(())
    }

    /// Worklog push, idempotent through `time_entries.remote_worklog_id`.
    async fn push_worklog_store(
        &self,
        store: &mut Store,
        change: &LocalChange,
    ) -> Result<RemoteAck, Fail> {
        let entry = if matches!(change.kind, ChangeKind::Worklog { .. }) {
            let raw = change.payload["time_entry_id"].as_str().unwrap_or_default();
            let id = TimeEntryId::parse(raw).map_err(|_| {
                ProviderError::Unsupported("worklog op without a time entry".into())
            })?;
            if let Some(done) = WorklogsRepo::remote_worklog_id(store.connection(), id)? {
                // Idempotent: this entry already has a remote worklog.
                return Ok(RemoteAck {
                    remote_id: Some(done),
                    etag: None,
                });
            }
            Some(id)
        } else {
            None
        };
        // A row sent before (more than this attempt) may have reached Jira although its id was
        // never stored: look for it before posting again (P-101).
        let retried = SyncRepo::get_op(store.connection(), &change.outbox_id)?
            .is_some_and(|op| op.attempts > 1);
        let mut change = change.clone();
        if entry.is_some() && retried {
            change.payload[RECHECK_WORKLOG] = json!(true);
        }
        let ack = self.push_change(&change).await?.ack;
        if let (Some(id), Some(remote)) = (entry, ack.remote_id.as_deref()) {
            WorklogsRepo::set_remote_worklog_id(store.connection(), id, remote)?;
        }
        Ok(ack)
    }
}

/// Payload flag set on a worklog op that was sent before (see `push_worklog_store`).
const RECHECK_WORKLOG: &str = "recheck_worklog";

/// One worklog push (see `push_worklog`).
struct WorklogPush<'a> {
    seconds: u64,
    started_at: Option<Timestamp>,
    /// The time entry id, named in the worklog comment.
    entry: Option<&'a str>,
    /// Look for an earlier, unrecorded copy before posting.
    recheck: bool,
}

/// The time-entry marker a worklog comment carries (P-101).
fn worklog_marker(entry: &str) -> String {
    format!("muster entry {entry}")
}

/// `started` in Jira's `yyyy-MM-dd'T'HH:mm:ss.SSSZ` form (UTC, `+0000`).
#[must_use]
pub fn worklog_started(ts: Timestamp) -> String {
    ts.to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%S%.3f+0000")
        .to_string()
}

/// Sprint progress from `sprint in openSprints()` issues: active sprint name / end and issue
/// counts by status category.
#[must_use]
pub fn sprint_progress(issues: &[Value], field: &str) -> Value {
    let (mut todo, mut doing, mut done) = (0_u64, 0_u64, 0_u64);
    let mut name = None;
    let mut end = None;
    for i in issues {
        match i["fields"]["status"]["statusCategory"]["key"].as_str() {
            Some("done") => done += 1,
            Some("indeterminate") => doing += 1,
            _ => todo += 1,
        }
        if name.is_none()
            && let Some(sprints) = i["fields"][field].as_array()
            && let Some(active) = sprints
                .iter()
                .find(|s| s["state"].as_str() == Some("active"))
                .or_else(|| sprints.first())
        {
            name = active["name"].as_str().map(str::to_owned);
            end = active["endDate"].as_str().map(str::to_owned);
        }
    }
    if issues.is_empty() {
        return Value::Null;
    }
    json!({
        "name": name,
        "end": end,
        "todo": todo,
        "in_progress": doing,
        "done": done,
        "total": todo + doing + done,
    })
}

#[async_trait]
impl Provider for JiraProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        self.pull_inner(since).await
    }

    async fn push(&self, change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        self.push_change(change).await.map(|o| o.ack)
    }

    /// Status pushes report the status the issue is in afterwards, which the engine records
    /// as the task's `remote_status` (see [`Self::push_status`]).
    async fn push_with_state(&self, change: &LocalChange) -> Result<PushOutcome, ProviderError> {
        self.push_change(change).await
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            comments: true,
            worklogs: true,
            time_blocks: false,
        }
    }

    /// Pre-pull hook with SQLite access: refresh the site registry and the widget cache and
    /// hand the linked / recently pushed ids to [`Provider::pull`]. Returns `None` so the
    /// engine then runs the regular pull and merge; a failure here is the pull's failure.
    async fn pull_store(
        &self,
        store: &mut Store,
        full: bool,
        now: Timestamp,
    ) -> Option<StoreResult<usize>> {
        match self.prepare(store, full, now).await {
            Ok(()) => None,
            Err(Fail::S(e)) => Some(Err(e)),
            Err(Fail::P(e)) => Some(Ok(Err(e))),
        }
    }

    /// Push with SQLite access. Every push first resolves the sites from the registry;
    /// worklogs are then sent here (idempotent through `remote_worklog_id`). Status and comment
    /// pushes return `None`, so the engine sends them through [`Provider::push_with_state`]
    /// and records the status a transition left.
    async fn push_store(
        &self,
        store: &mut Store,
        change: &LocalChange,
        _now: Timestamp,
    ) -> Option<StoreResult<RemoteAck>> {
        if let Err(e) = self.sites_from_registry(store).await {
            return Some(split(Err(e)));
        }
        match change.kind {
            ChangeKind::Worklog { .. } => Some(split(self.push_worklog_store(store, change).await)),
            _ => None,
        }
    }
}
