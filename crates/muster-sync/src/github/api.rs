//! Thin GitHub REST / GraphQL client over `reqwest`: auth headers, conditional requests
//! (`If-None-Match` / `If-Modified-Since`, where `304` means "unchanged"), and mapping of
//! failures onto [`ProviderError`] with the token scrubbed from every stored message.

use std::time::Duration;

use jiff::Timestamp;
use muster_core::SecretString;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::provider::{ProviderError, parse_rate_limit_reset, parse_retry_after, scrub};

/// Production REST base.
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = concat!("muster/", env!("CARGO_PKG_VERSION"));

/// Validators sent with a conditional request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conditional {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// A successful (`2xx`) or not-modified (`304`) answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Fetched<T> {
    NotModified,
    Ok {
        body: T,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// REST + GraphQL client for one account.
#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
    graphql: String,
    token: Option<SecretString>,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base)
            .field("graphql", &self.graphql)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// GraphQL endpoint for a REST base: `https://api.github.com` → `/graphql`; a GitHub
/// Enterprise `https://host/api/v3` → `https://host/api/graphql`.
#[must_use]
pub fn graphql_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    match base.strip_suffix("/api/v3") {
        Some(host) => format!("{host}/api/graphql"),
        None => format!("{base}/graphql"),
    }
}

/// Hostname of a REST base (`api.github.com` → `github.com`, used for `gh auth token`).
#[must_use]
pub fn gh_host(base: &str) -> String {
    let rest = base
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    match host {
        "" | "api.github.com" => "github.com".to_owned(),
        h => h.to_owned(),
    }
}

impl Api {
    /// Client for `base` (`None` = api.github.com).
    #[must_use]
    pub fn new(base: Option<&str>, graphql: Option<&str>, token: Option<SecretString>) -> Self {
        let base = base
            .unwrap_or(DEFAULT_API_BASE)
            .trim_end_matches('/')
            .to_owned();
        let graphql = graphql.map_or_else(|| graphql_url(&base), str::to_owned);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        Self {
            http,
            base,
            graphql,
            token,
        }
    }

    /// REST base URL.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    fn headers(&self, cond: Option<&Conditional>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            "accept",
            HeaderValue::from_static("application/vnd.github+json"),
        );
        h.insert(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        );
        h.insert("user-agent", HeaderValue::from_static(USER_AGENT));
        if let Some(t) = &self.token
            && !t.is_empty()
            && let Ok(mut v) = HeaderValue::from_str(&format!("Bearer {}", t.expose()))
        {
            v.set_sensitive(true);
            h.insert("authorization", v);
        }
        if let Some(c) = cond {
            if let Some(e) = c
                .etag
                .as_deref()
                .and_then(|e| HeaderValue::from_str(e).ok())
            {
                h.insert("if-none-match", e);
            }
            if let Some(m) = c
                .last_modified
                .as_deref()
                .and_then(|m| HeaderValue::from_str(m).ok())
            {
                h.insert("if-modified-since", m);
            }
        }
        h
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}{path}", self.base)
        }
    }

    fn network(&self, e: &reqwest::Error) -> ProviderError {
        ProviderError::Network(scrub(&e.to_string(), self.token.as_ref()))
    }

    async fn error(&self, resp: reqwest::Response) -> ProviderError {
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let retry_after =
            header("retry-after").and_then(|v| parse_retry_after(v, Timestamp::now()));
        let rate_limit_reset = header("x-ratelimit-reset").and_then(parse_rate_limit_reset);
        // GitHub answers an exhausted primary or a secondary rate limit with `403`: treat it as
        // the `429` it is so the account pauses instead of being marked auth-expired.
        let limited = status == 403
            && (header("x-ratelimit-remaining") == Some("0") || retry_after.is_some());
        let body = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or(body);
        ProviderError::Http {
            status: if limited { 429 } else { status },
            message: scrub(&message, self.token.as_ref()),
            retry_after,
            rate_limit_reset,
        }
    }

    /// `GET` with optional validators.
    pub async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        cond: Option<&Conditional>,
    ) -> Result<Fetched<T>, ProviderError> {
        let resp = self
            .http
            .get(self.url(path))
            .headers(self.headers(cond))
            .send()
            .await
            .map_err(|e| self.network(&e))?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(Fetched::NotModified);
        }
        if !resp.status().is_success() {
            return Err(self.error(resp).await);
        }
        let header = |n: &str| {
            resp.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let etag = header("etag");
        let last_modified = header("last-modified");
        let body = resp
            .json::<T>()
            .await
            .map_err(|e| ProviderError::InvalidResponse(scrub(&e.to_string(), None)))?;
        Ok(Fetched::Ok {
            body,
            etag,
            last_modified,
        })
    }

    /// Unconditional `GET` returning the body.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ProviderError> {
        match self.get(path, None).await? {
            Fetched::Ok { body, .. } => Ok(body),
            Fetched::NotModified => Err(ProviderError::InvalidResponse(
                "unexpected 304 without validators".to_owned(),
            )),
        }
    }

    /// `PATCH` / `POST` with a JSON body; the response body is ignored.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(), ProviderError> {
        let mut req = self
            .http
            .request(method, self.url(path))
            .headers(self.headers(None));
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await.map_err(|e| self.network(&e))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(self.error(resp).await)
        }
    }

    /// GraphQL query; returns `data` (GraphQL `errors` with no `data` are an invalid response;
    /// partial data, e.g. `nodes` with a deleted id, is returned as-is).
    pub async fn graphql(&self, query: &str, variables: Value) -> Result<Value, ProviderError> {
        self.graphql_with_errors(query, variables)
            .await
            .map(|(data, _)| data)
    }

    /// [`Self::graphql`] that also returns the `errors` of a partial result (each with its
    /// `type` and `path`), so callers can tell `NOT_FOUND` from `FORBIDDEN` per node.
    pub async fn graphql_with_errors(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<(Value, Vec<Value>), ProviderError> {
        let resp = self
            .http
            .post(&self.graphql)
            .headers(self.headers(None))
            .json(&serde_json::json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|e| self.network(&e))?;
        if !resp.status().is_success() {
            return Err(self.error(resp).await);
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::InvalidResponse(e.to_string()))?;
        match v.get("data") {
            Some(d) if !d.is_null() => Ok((
                d.clone(),
                v["errors"].as_array().cloned().unwrap_or_default(),
            )),
            _ => Err(ProviderError::InvalidResponse(scrub(
                &v["errors"].to_string(),
                self.token.as_ref(),
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphql_and_host_derivation() {
        assert_eq!(
            graphql_url("https://api.github.com"),
            "https://api.github.com/graphql"
        );
        assert_eq!(
            graphql_url("https://ghe.example.invalid/api/v3/"),
            "https://ghe.example.invalid/api/graphql"
        );
        assert_eq!(gh_host("https://api.github.com"), "github.com");
        assert_eq!(
            gh_host("https://ghe.example.invalid/api/v3"),
            "ghe.example.invalid"
        );
        assert_eq!(gh_host("http://127.0.0.1:8080"), "127.0.0.1");
    }

    #[test]
    fn debug_redacts_token() {
        let api = Api::new(None, None, Some(SecretString::new("ghp-secret-value")));
        assert!(!format!("{api:?}").contains("ghp-secret-value"));
    }
}
