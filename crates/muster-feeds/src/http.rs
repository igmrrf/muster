//! HTTP plumbing shared by every fetcher: conditional GET, bounded retries with exponential
//! backoff, and a per-host rate limiter.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, ETAG, HeaderMap, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use tokio::time::Instant;

use crate::error::FeedError;
use crate::fetch::Validators;

/// Generic, non-identifying User-Agent (Lobsters asks for a descriptive generic agent).
pub const USER_AGENT: &str = concat!(
    "muster-feeds/",
    env!("CARGO_PKG_VERSION"),
    " (terminal feed reader)"
);

/// Retry, timeout and rate-limit policy.
#[derive(Debug, Clone)]
pub struct HttpPolicy {
    /// Whole-request timeout.
    pub timeout: Duration,
    /// Extra attempts after the first for transport errors, 429 and 5xx.
    pub retries: u32,
    /// First retry delay; doubles per attempt (`base`, `2·base`, `4·base`, ...).
    pub retry_base: Duration,
    /// Upper bound for one retry delay.
    pub retry_max: Duration,
    /// Minimum spacing between two requests to the same host.
    pub host_min_interval: Duration,
    /// Per-host spacing overrides (`(host, interval)`), e.g. a faster HN Firebase item API.
    pub host_overrides: Vec<(String, Duration)>,
}

impl Default for HttpPolicy {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            retries: 2,
            retry_base: Duration::from_millis(500),
            retry_max: Duration::from_secs(8),
            host_min_interval: Duration::from_millis(1000),
            host_overrides: vec![(
                "hacker-news.firebaseio.com".to_owned(),
                Duration::from_millis(50),
            )],
        }
    }
}

impl HttpPolicy {
    /// Delay before retry number `attempt` (0-based): `retry_base · 2^attempt`, capped.
    #[must_use]
    pub fn retry_delay(&self, attempt: u32) -> Duration {
        let factor = 2u32.saturating_pow(attempt);
        self.retry_base.saturating_mul(factor).min(self.retry_max)
    }

    fn interval_for(&self, host: &str) -> Duration {
        self.host_overrides
            .iter()
            .find(|(h, _)| h == host)
            .map_or(self.host_min_interval, |(_, d)| *d)
    }
}

/// Per-host request spacing. Each caller reserves the next free slot for its host, so concurrent
/// fetches to one host are serialised `interval` apart while other hosts proceed in parallel.
#[derive(Debug, Default)]
pub struct HostLimiter {
    next_slot: Mutex<HashMap<String, Instant>>,
}

impl HostLimiter {
    /// Wait until a request to `host` is allowed.
    pub async fn acquire(&self, host: &str, interval: Duration) {
        let wait = {
            let mut slots = self.next_slot.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let slot = slots.get(host).copied().map_or(now, |t| t.max(now));
            slots.insert(host.to_owned(), slot + interval);
            slot.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// A successful (`2xx`) response body with its cache validators.
#[derive(Debug, Clone)]
pub struct HttpBody {
    pub body: Vec<u8>,
    pub validators: Validators,
}

/// Result of a conditional GET.
#[derive(Debug, Clone)]
pub enum Conditional {
    /// `304 Not Modified`: the cached copy is current.
    NotModified,
    /// `2xx` with a body.
    Fresh(HttpBody),
}

/// Cloneable HTTP client (shared connection pool and rate limiter).
#[derive(Debug, Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    policy: Arc<HttpPolicy>,
    limiter: Arc<HostLimiter>,
}

impl HttpClient {
    /// Build a client with `policy` and the generic User-Agent.
    pub fn new(policy: HttpPolicy) -> Result<Self, FeedError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(policy.timeout)
            .connect_timeout(policy.timeout.min(Duration::from_secs(10)))
            .build()?;
        Ok(Self {
            client,
            policy: Arc::new(policy),
            limiter: Arc::new(HostLimiter::default()),
        })
    }

    /// The active policy.
    #[must_use]
    pub fn policy(&self) -> &HttpPolicy {
        &self.policy
    }

    /// Conditional GET: sends `If-None-Match` / `If-Modified-Since` from `validators`, returns
    /// [`Conditional::NotModified`] on `304`. Transport errors, `429` and `5xx` are retried with
    /// exponential backoff; other statuses fail immediately with [`FeedError::Status`].
    pub async fn get(
        &self,
        url: &str,
        validators: &Validators,
        accept: Option<&str>,
    ) -> Result<Conditional, FeedError> {
        let parsed = url::Url::parse(url).map_err(|_| FeedError::InvalidUrl(url.to_owned()))?;
        let host = parsed.host_str().unwrap_or_default().to_owned();
        let interval = self.policy.interval_for(&host);
        let mut attempt = 0;
        loop {
            self.limiter.acquire(&host, interval).await;
            let mut req = self.client.get(url);
            if let Some(etag) = &validators.etag {
                req = req.header(IF_NONE_MATCH, etag);
            }
            if let Some(lm) = &validators.last_modified {
                req = req.header(IF_MODIFIED_SINCE, lm);
            }
            if let Some(accept) = accept {
                req = req.header(ACCEPT, accept);
            }
            let err = match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status == StatusCode::NOT_MODIFIED {
                        return Ok(Conditional::NotModified);
                    }
                    if status.is_success() {
                        let validators = validators_from(resp.headers());
                        let body = resp.bytes().await?.to_vec();
                        return Ok(Conditional::Fresh(HttpBody { body, validators }));
                    }
                    FeedError::Status {
                        status: status.as_u16(),
                        url: url.to_owned(),
                    }
                }
                Err(err) => FeedError::Http(err),
            };
            if !err.is_network() || attempt >= self.policy.retries {
                return Err(err);
            }
            let delay = self.policy.retry_delay(attempt);
            tracing::debug!(url, attempt, ?delay, error = %err, "feed fetch retry");
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }
}

/// A fetched document (article page) with its media type, for the readability reader.
#[derive(Debug, Clone)]
pub struct HttpDocument {
    /// `Content-Type` header value, when sent.
    pub content_type: Option<String>,
    /// URL after redirects (base for relative links).
    pub final_url: String,
    /// Body, truncated to the requested byte cap.
    pub body: Vec<u8>,
}

impl HttpClient {
    /// Plain GET for a document (no validators), keeping its `Content-Type` and final URL and
    /// reading at most `max_bytes` of the body. Retries like [`HttpClient::get`].
    pub async fn get_document(
        &self,
        url: &str,
        accept: &str,
        max_bytes: usize,
    ) -> Result<HttpDocument, FeedError> {
        let parsed = url::Url::parse(url).map_err(|_| FeedError::InvalidUrl(url.to_owned()))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(FeedError::InvalidUrl(url.to_owned()));
        }
        let host = parsed.host_str().unwrap_or_default().to_owned();
        let interval = self.policy.interval_for(&host);
        let mut attempt = 0;
        loop {
            self.limiter.acquire(&host, interval).await;
            let err = match self.client.get(url).header(ACCEPT, accept).send().await {
                Ok(mut resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        let content_type = resp
                            .headers()
                            .get(CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let final_url = resp.url().to_string();
                        let mut body = Vec::new();
                        while let Some(chunk) = resp.chunk().await? {
                            let room = max_bytes.saturating_sub(body.len());
                            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                            if body.len() >= max_bytes {
                                break;
                            }
                        }
                        return Ok(HttpDocument {
                            content_type,
                            final_url,
                            body,
                        });
                    }
                    FeedError::Status {
                        status: status.as_u16(),
                        url: url.to_owned(),
                    }
                }
                Err(err) => FeedError::Http(err),
            };
            if !err.is_network() || attempt >= self.policy.retries {
                return Err(err);
            }
            tokio::time::sleep(self.policy.retry_delay(attempt)).await;
            attempt += 1;
        }
    }
}

fn validators_from(headers: &HeaderMap) -> Validators {
    let get = |name| {
        headers
            .get(name)
            .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
            .map(str::to_owned)
    };
    Validators {
        etag: get(ETAG),
        last_modified: get(LAST_MODIFIED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_doubles_and_caps() {
        let p = HttpPolicy {
            retry_base: Duration::from_millis(100),
            retry_max: Duration::from_millis(500),
            ..HttpPolicy::default()
        };
        assert_eq!(p.retry_delay(0), Duration::from_millis(100));
        assert_eq!(p.retry_delay(1), Duration::from_millis(200));
        assert_eq!(p.retry_delay(2), Duration::from_millis(400));
        assert_eq!(p.retry_delay(3), Duration::from_millis(500));
        assert_eq!(p.retry_delay(40), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn limiter_spaces_same_host_and_not_other_hosts() {
        let limiter = Arc::new(HostLimiter::default());
        let start = Instant::now();
        let interval = Duration::from_secs(2);
        let mut handles = Vec::new();
        for host in ["a.example", "a.example", "a.example", "b.example"] {
            let l = limiter.clone();
            handles.push(tokio::spawn(async move {
                l.acquire(host, interval).await;
                (host, Instant::now().duration_since(start))
            }));
        }
        let mut a_times = Vec::new();
        for h in handles {
            let (host, at) = h.await.unwrap();
            if host == "a.example" {
                a_times.push(at);
            } else {
                assert_eq!(at, Duration::ZERO, "other hosts are not delayed");
            }
        }
        a_times.sort();
        assert_eq!(
            a_times,
            vec![
                Duration::ZERO,
                Duration::from_secs(2),
                Duration::from_secs(4)
            ]
        );
    }
}
