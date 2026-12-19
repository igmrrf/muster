//! HTTP plumbing shared by the Jira provider and `muster auth atlassian`: injectable endpoints,
//! the three auth modes, error mapping (rate-limit hints, secret scrubbing) and site discovery
//! (`_edge/tenant_info`, `/oauth/token/accessible-resources`, `/rest/api/3/myself`).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use muster_core::SecretString;
use muster_core::atlassian_config::{AtlassianSettings, AuthMode, site_name};
use reqwest::Method;
use serde_json::Value;

use super::oauth::{API_BASE, AUTH_URL, TOKEN_URL};
use crate::provider::{ProviderError, parse_rate_limit_reset, parse_retry_after, scrub};

/// Base URLs (injectable for wiremock and the local runtime fixture server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// API gateway: `/ex/jira/{cloudId}` and `/oauth/token/accessible-resources`.
    pub api_base: String,
    pub auth_url: String,
    pub token_url: String,
    /// Replaces `https://<site>` for site-direct calls (`classic_api_token`, `tenant_info`);
    /// `None` in production.
    pub site_base: Option<String>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            api_base: API_BASE.to_owned(),
            auth_url: AUTH_URL.to_owned(),
            token_url: TOKEN_URL.to_owned(),
            site_base: None,
        }
    }
}

impl Endpoints {
    /// Base URL for site-direct requests to `host`.
    #[must_use]
    pub fn site_root(&self, host: &str) -> String {
        self.site_base.as_deref().map_or_else(
            || format!("https://{host}"),
            |b| b.trim_end_matches('/').to_owned(),
        )
    }

    /// Base URL of the Jira REST API for a site under `mode`.
    #[must_use]
    pub fn jira_base(&self, mode: AuthMode, site: &Site) -> String {
        match mode {
            AuthMode::ClassicApiToken => self.site_root(&site.host),
            _ => format!(
                "{}/ex/jira/{}",
                self.api_base.trim_end_matches('/'),
                site.cloud_id
            ),
        }
    }
}

/// Endpoints for an account. `base_url` (API gateway), `site_base_url`, `auth_url` and
/// `token_url` overrides are honoured only in `dev-fixtures` builds; release builds always talk
/// to Atlassian.
#[must_use]
pub fn endpoints_for(cfg: &muster_core::AccountConfig, settings: &AtlassianSettings) -> Endpoints {
    #[cfg(any(test, feature = "dev-fixtures"))]
    {
        let d = Endpoints::default();
        Endpoints {
            api_base: cfg.base_url.clone().unwrap_or(d.api_base),
            auth_url: settings.auth_url.clone().unwrap_or(d.auth_url),
            token_url: settings.token_url.clone().unwrap_or(d.token_url),
            site_base: settings.site_base_url.clone(),
        }
    }
    #[cfg(not(any(test, feature = "dev-fixtures")))]
    {
        let _ = (cfg, settings);
        Endpoints::default()
    }
}

/// One Jira site an account syncs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub cloud_id: String,
    /// Host (`acme.atlassian.net`).
    pub host: String,
    /// Short name used in routing scopes (`acme`).
    pub name: String,
    /// Browse URL root (`https://acme.atlassian.net`).
    pub url: String,
    pub products: Vec<String>,
    pub scopes: Vec<String>,
    pub self_account_id: Option<String>,
    pub time_zone: Option<String>,
    /// Sprint custom field (`Some("")` = none on this site).
    pub sprint_field: Option<String>,
}

impl Site {
    /// A site known by host and cloud id.
    #[must_use]
    pub fn new(host: &str, cloud_id: &str) -> Self {
        Self {
            cloud_id: cloud_id.to_owned(),
            host: host.to_owned(),
            name: site_name(host),
            url: format!("https://{host}"),
            products: vec!["jira".to_owned()],
            scopes: Vec::new(),
            self_account_id: None,
            time_zone: None,
            sprint_field: None,
        }
    }
}

/// `Authorization` header value; never printed.
#[derive(Clone)]
pub struct AuthHeader(pub SecretString);

impl std::fmt::Debug for AuthHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthHeader([REDACTED])")
    }
}

impl AuthHeader {
    /// HTTP Basic `email:token`.
    #[must_use]
    pub fn basic(email: &str, token: &SecretString) -> Self {
        let raw = format!("{email}:{}", token.expose());
        Self(SecretString::new(format!("Basic {}", STANDARD.encode(raw))))
    }

    /// OAuth bearer token.
    #[must_use]
    pub fn bearer(token: &SecretString) -> Self {
        Self(SecretString::new(format!("Bearer {}", token.expose())))
    }

    /// The encoded credential part (scrubbed from error bodies too).
    #[must_use]
    pub fn credential_part(&self) -> &str {
        self.0
            .expose()
            .split_once(' ')
            .map_or(self.0.expose(), |(_, c)| c)
    }
}

/// Shared HTTP client (30 s timeout).
pub fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("muster/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// `X-RateLimit-Reset`: Jira sends ISO 8601; epoch seconds are accepted too.
#[must_use]
pub fn parse_reset(raw: &str) -> Option<Timestamp> {
    parse_rate_limit_reset(raw).or_else(|| {
        let t = raw.trim();
        t.parse::<Timestamp>().ok().or_else(|| {
            // `2026-12-18T10:00Z` style without seconds.
            jiff::fmt::temporal::DateTimeParser::new()
                .parse_timestamp(t)
                .ok()
        })
    })
}

/// Human message from a Jira error body (`errorMessages` / `errors`), else the raw text.
#[must_use]
pub fn error_message(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return body.trim().to_owned();
    };
    let mut parts: Vec<String> = v["errorMessages"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(errors) = v["errors"].as_object() {
        parts.extend(
            errors
                .iter()
                .map(|(k, e)| format!("{k}: {}", e.as_str().unwrap_or_default())),
        );
    }
    for k in ["message", "error_description", "error"] {
        if parts.is_empty()
            && let Some(m) = v[k].as_str()
        {
            parts.push(m.to_owned());
        }
    }
    if parts.is_empty() {
        body.trim().to_owned()
    } else {
        parts.join("; ")
    }
}

/// One HTTP request with Jira error mapping. `secrets` are scrubbed from every message.
///
/// Returns the parsed JSON body (`Null` when empty) for 2xx answers.
pub async fn send(
    http: &reqwest::Client,
    method: Method,
    url: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
    auth: Option<&AuthHeader>,
    secrets: &[String],
) -> Result<Value, ProviderError> {
    let scrubbed = |text: &str| {
        let mut out = text.to_owned();
        for s in secrets {
            if !s.is_empty() {
                out = out.replace(s.as_str(), muster_core::secret::REDACTED);
            }
        }
        scrub(&out, None)
    };
    let mut parsed =
        url::Url::parse(url).map_err(|e| ProviderError::Unsupported(format!("bad URL: {e}")))?;
    if !query.is_empty() {
        parsed
            .query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
    }
    let mut req = http
        .request(method, parsed)
        .header("accept", "application/json");
    if let Some(a) = auth {
        req = req.header("authorization", a.0.expose());
    }
    if let Some(b) = body {
        req = req
            .header("content-type", "application/json")
            .body(b.to_string());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ProviderError::Network(scrubbed(&e.without_url().to_string())))?;
    let status = resp.status().as_u16();
    let header = |n: &str| -> Option<String> {
        resp.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string)
    };
    let retry_after = header("retry-after").and_then(|v| parse_retry_after(&v, Timestamp::now()));
    let reset = header("x-ratelimit-reset").and_then(|v| parse_reset(&v));
    let reason = header("ratelimit-reason");
    let text = resp.text().await.unwrap_or_default();
    if (200..300).contains(&status) {
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        return serde_json::from_str(&text)
            .map_err(|_| ProviderError::InvalidResponse("Jira answered with non-JSON".into()));
    }
    let mut message = scrubbed(&error_message(&text));
    if message.is_empty() {
        message = format!("HTTP {status}");
    }
    if let Some(r) = reason {
        message = format!("{message} ({r})");
    }
    Err(ProviderError::Http {
        status,
        message,
        retry_after,
        rate_limit_reset: reset,
    })
}

/// `GET https://<site>/_edge/tenant_info` → cloud id (no auth).
pub async fn tenant_info(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    host: &str,
) -> Result<String, ProviderError> {
    let url = format!("{}/_edge/tenant_info", endpoints.site_root(host));
    let v = send(http, Method::GET, &url, &[], None, None, &[]).await?;
    v["cloudId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            ProviderError::InvalidResponse(format!("{host}: tenant_info carries no cloudId"))
        })
}

/// `GET /oauth/token/accessible-resources` → Jira sites the 3LO token can reach.
pub async fn accessible_resources(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    auth: &AuthHeader,
    secrets: &[String],
) -> Result<Vec<Site>, ProviderError> {
    let url = format!(
        "{}/oauth/token/accessible-resources",
        endpoints.api_base.trim_end_matches('/')
    );
    let v = send(http, Method::GET, &url, &[], None, Some(auth), secrets).await?;
    let arr = v.as_array().ok_or_else(|| {
        ProviderError::InvalidResponse("accessible-resources is not a list".into())
    })?;
    let mut out = Vec::new();
    for r in arr {
        let (Some(id), Some(url)) = (r["id"].as_str(), r["url"].as_str()) else {
            continue;
        };
        let scopes: Vec<String> = r["scopes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut products = Vec::new();
        if scopes.iter().any(|s| s.contains("jira")) {
            products.push("jira".to_owned());
        }
        if scopes.iter().any(|s| s.contains("confluence")) {
            products.push("confluence".to_owned());
        }
        let host =
            muster_core::atlassian_config::normalize_site(url).unwrap_or_else(|| url.to_owned());
        let mut site = Site::new(&host, id);
        site.url = url.trim_end_matches('/').to_owned();
        if let Some(n) = r["name"].as_str() {
            site.name = n.to_owned();
        }
        site.products = products;
        site.scopes = scopes;
        out.push(site);
    }
    Ok(out)
}

/// `GET /rest/api/3/myself` → `(accountId, timeZone, emailAddress)`.
pub async fn myself(
    http: &reqwest::Client,
    base: &str,
    auth: &AuthHeader,
    secrets: &[String],
) -> Result<(Option<String>, Option<String>, Option<String>), ProviderError> {
    let url = format!("{base}/rest/api/3/myself");
    let v = send(http, Method::GET, &url, &[], None, Some(auth), secrets).await?;
    let s = |k: &str| v[k].as_str().map(str::to_owned);
    Ok((s("accountId"), s("timeZone"), s("emailAddress")))
}

/// Sprint custom field id from `GET /rest/api/3/field` (`""` when the site has none).
pub async fn sprint_field(
    http: &reqwest::Client,
    base: &str,
    auth: &AuthHeader,
    secrets: &[String],
) -> Result<String, ProviderError> {
    let url = format!("{base}/rest/api/3/field");
    let v = send(http, Method::GET, &url, &[], None, Some(auth), secrets).await?;
    let fields = v.as_array().cloned().unwrap_or_default();
    let by_schema = fields
        .iter()
        .find(|f| f["schema"]["custom"].as_str() == Some("com.pyxis.greenhopper.jira:gh-sprint"));
    let by_name = fields.iter().find(|f| f["name"].as_str() == Some("Sprint"));
    Ok(by_schema
        .or(by_name)
        .and_then(|f| f["id"].as_str())
        .unwrap_or_default()
        .to_owned())
}
