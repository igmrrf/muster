//! HTTP transport shared by every adapter (SPEC §10.2): `10 s` connect / `60 s` (`90 s` for a
//! `high`-effort `plan`) idle timeouts, a single jittered retry on `429` / `529` / `5xx`
//! (honouring `retry-after`, never on `400` / `401` / `403` or other `4xx`), SSE streaming with
//! progressive deltas, and immediate cancellation (`esc`) at every await point.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use muster_core::SecretString;
use muster_sync::provider::{parse_retry_after, scrub};
use muster_sync::retry::{Jitter, SystemJitter};
use serde_json::Value;
use tokio::sync::watch;

use crate::AiError;
use crate::preset::ProviderSpec;
use crate::route::{Route, Timeouts};
use crate::sse::SseParser;
use crate::wire::{
    AiProvider, ChatRequest, ChatResponse, FinishReason, StreamAcc, adapter, request_body,
    request_url,
};

/// User-Agent sent with every AI request (no personal data).
pub const USER_AGENT: &str = concat!("muster/", env!("CARGO_PKG_VERSION"));

/// Cancellation handle shared between the UI (`esc`) and an in-flight request.
#[derive(Debug, Clone)]
pub struct CancelToken(Arc<watch::Sender<bool>>);

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// New, not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    /// Cancel every request holding a clone.
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    /// Whether [`cancel`](Self::cancel) was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
}

/// `true` for statuses that get the single retry.
#[must_use]
pub fn is_retryable(status: u16) -> bool {
    status == 429 || status == 529 || (500..=599).contains(&status)
}

/// HTTP client plus retry jitter.
pub struct Transport {
    client: reqwest::Client,
    jitter: Mutex<Box<dyn Jitter>>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transport")
    }
}

impl Transport {
    /// Production transport (`10 s` connect timeout, system jitter).
    pub fn new() -> Result<Self, AiError> {
        Self::with(Duration::from_secs(10), Box::new(SystemJitter::default()))
    }

    /// Transport with an explicit connect timeout and jitter source (tests).
    pub fn with(connect: Duration, jitter: Box<dyn Jitter>) -> Result<Self, AiError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(connect)
            .build()
            .map_err(|e| AiError::Network(e.to_string()))?;
        Ok(Self {
            client,
            jitter: Mutex::new(jitter),
        })
    }

    fn retry_delay(&self, t: &Timeouts) -> Duration {
        let j = self.jitter.lock().map(|mut j| j.sample()).unwrap_or(0.5);
        t.retry_base.mul_f64(1.0 + j.clamp(0.0, 1.0))
    }

    /// Send `req` along `route`; `on_delta` receives streamed text as it arrives.
    pub async fn chat(
        &self,
        route: &Route,
        req: &ChatRequest,
        on_delta: &mut (dyn FnMut(&str) + Send),
        cancel: &CancelToken,
    ) -> Result<ChatResponse, AiError> {
        let provider = adapter(route.spec.kind);
        let body = request_body(route, req);
        let url = request_url(route, req);
        let headers = provider.headers(&route.spec, route.key.as_ref());
        let key = route.key.as_ref();
        let t = route.timeouts;
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let send = self
                .client
                .post(&url)
                .headers(headers.clone())
                .json(&body)
                .send();
            let resp = guarded(cancel, t.idle, "response", send)
                .await?
                .map_err(|e| net_error(&e, key))?;
            let status = resp.status();
            if status.is_success() {
                break resp;
            }
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| parse_retry_after(v, Timestamp::now()));
            let message = read_error(resp, cancel, t.idle, key).await?;
            let code = status.as_u16();
            if attempt == 1 && is_retryable(code) {
                let delay = match retry_after {
                    Some(d) if d > t.retry_cap => {
                        return Err(AiError::Http {
                            status: code,
                            message: format!(
                                "{message} (retry-after {}s exceeds the {}s cap)",
                                d.as_secs(),
                                t.retry_cap.as_secs()
                            ),
                        });
                    }
                    Some(d) => d,
                    None => self.retry_delay(&t),
                };
                tracing::debug!(status = code, delay_ms = delay.as_millis(), "ai retry");
                tokio::select! {
                    () = cancel.cancelled() => return Err(AiError::Cancelled),
                    () = tokio::time::sleep(delay) => {}
                }
                continue;
            }
            return Err(AiError::Http {
                status: code,
                message,
            });
        };
        if req.stream {
            consume_stream(provider, resp, on_delta, cancel, t.idle, key).await
        } else {
            let bytes = guarded(cancel, t.idle, "body", resp.bytes())
                .await?
                .map_err(|e| net_error(&e, key))?;
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|e| AiError::Parse(format!("reply is not JSON: {e}")))?;
            provider
                .parse_response(&v)
                .map_err(|e| scrub_provider(e, key))
        }
    }

    /// Verify a key with the provider's model-list endpoint (no tokens are spent).
    pub async fn verify(
        &self,
        spec: &ProviderSpec,
        key: Option<&SecretString>,
        cancel: &CancelToken,
    ) -> Result<(), AiError> {
        let provider = adapter(spec.kind);
        let url = provider.verify_url(&spec.base_url);
        let headers = provider.headers(spec, key);
        let send = self.client.get(&url).headers(headers).send();
        let resp = guarded(cancel, Duration::from_secs(30), "response", send)
            .await?
            .map_err(|e| net_error(&e, key))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let message = read_error(resp, cancel, Duration::from_secs(30), key).await?;
        Err(AiError::Http {
            status: status.as_u16(),
            message,
        })
    }
}

/// Await `fut` unless cancelled or idle for `idle`.
async fn guarded<F: std::future::Future>(
    cancel: &CancelToken,
    idle: Duration,
    phase: &'static str,
    fut: F,
) -> Result<F::Output, AiError> {
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    tokio::select! {
        () = cancel.cancelled() => Err(AiError::Cancelled),
        r = tokio::time::timeout(idle, fut) => r.map_err(|_| AiError::Timeout(phase)),
    }
}

fn net_error(e: &reqwest::Error, key: Option<&SecretString>) -> AiError {
    if e.is_timeout() {
        AiError::Timeout("connect")
    } else {
        AiError::Network(scrub(&e.to_string(), key))
    }
}

/// Provider messages that arrive inside a 200 reply (a mid-stream `error` event or an
/// `{"error":...}` chunk) may echo the key, like HTTP error bodies: scrub them too.
fn scrub_provider(e: AiError, key: Option<&SecretString>) -> AiError {
    match e {
        AiError::Provider(m) => AiError::Provider(scrub(&m, key)),
        other => other,
    }
}

async fn read_error(
    resp: reqwest::Response,
    cancel: &CancelToken,
    idle: Duration,
    key: Option<&SecretString>,
) -> Result<String, AiError> {
    let status = resp.status();
    let text = guarded(cancel, idle, "body", resp.text())
        .await?
        .unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| crate::wire::provider_error(&v))
        .unwrap_or(text);
    let reason = status
        .canonical_reason()
        .unwrap_or(if status.as_u16() == 529 {
            "Overloaded"
        } else {
            ""
        });
    let msg = if detail.trim().is_empty() {
        format!("HTTP {} {reason}", status.as_u16())
    } else {
        format!("HTTP {} {reason}: {}", status.as_u16(), detail.trim())
    };
    Ok(scrub(&msg, key))
}

async fn consume_stream(
    provider: &dyn AiProvider,
    mut resp: reqwest::Response,
    on_delta: &mut (dyn FnMut(&str) + Send),
    cancel: &CancelToken,
    idle: Duration,
    key: Option<&SecretString>,
) -> Result<ChatResponse, AiError> {
    let mut parser = SseParser::new();
    let mut acc = StreamAcc::default();
    loop {
        let chunk = guarded(cancel, idle, "stream", resp.chunk())
            .await?
            .map_err(|e| net_error(&e, key))?;
        let eof = chunk.is_none();
        let events = match chunk {
            Some(bytes) => parser.push(&bytes),
            None => parser.finish(),
        };
        for ev in &events {
            let delta = provider
                .on_event(ev, &mut acc)
                .map_err(|e| scrub_provider(e, key))?;
            if let Some(delta) = delta {
                on_delta(&delta);
            }
        }
        if eof || acc.done {
            break;
        }
    }
    Ok(ChatResponse {
        finish: acc.finish.unwrap_or(if acc.done {
            FinishReason::Stop
        } else {
            FinishReason::Other
        }),
        text: acc.text,
        usage: acc.usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::{Effort, Feature};
    use muster_sync::retry::FixedJitter;

    #[test]
    fn retry_delay_is_jittered_between_one_and_two_times_the_base() {
        let t = Timeouts::for_feature(Feature::Brief, Effort::Low);
        for (j, expect) in [(0.0, 1000), (0.5, 1500), (0.999, 1999)] {
            let tr = Transport::with(Duration::from_secs(1), Box::new(FixedJitter(j))).unwrap();
            assert_eq!(tr.retry_delay(&t).as_millis(), expect);
        }
        assert!(is_retryable(429) && is_retryable(529) && is_retryable(500) && is_retryable(503));
        for s in [400, 401, 403, 404, 409, 422] {
            assert!(!is_retryable(s));
        }
    }

    #[test]
    fn cancel_token_is_shared_across_clones() {
        let a = CancelToken::new();
        let b = a.clone();
        assert!(!b.is_cancelled());
        a.cancel();
        assert!(b.is_cancelled());
    }
}
