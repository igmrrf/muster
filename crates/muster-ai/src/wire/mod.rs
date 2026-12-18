//! Provider-agnostic request/response types and the [`AiProvider`] wire-format trait
//! (ADR-0008). Each adapter only knows its JSON / SSE shapes; HTTP, retries, timeouts and
//! cancellation live in [`crate::transport`].

pub mod anthropic;
pub mod gemini;
pub mod openai_compat;

use reqwest::header::HeaderMap;
use serde_json::Value;

use crate::AiError;
use crate::preset::{ProviderSpec, WireKind};
use crate::route::{Effort, Route};
use crate::sse::SseEvent;

/// A provider-agnostic chat request (system prompt first for prompt caching, volatile data last).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    /// Stable instructions (cache prefix).
    pub system: String,
    /// Volatile user content (redacted context JSON + question).
    pub user: String,
    pub max_tokens: u32,
    /// `(name, JSON schema)` for structured output; `None` = free text.
    pub schema: Option<(String, Value)>,
    /// Stream SSE deltas.
    pub stream: bool,
}

/// Normalized termination reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    MaxTokens,
    Refusal,
    Other,
}

impl FinishReason {
    /// Lower-case label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::MaxTokens => "max_tokens",
            Self::Refusal => "refusal",
            Self::Other => "other",
        }
    }
}

/// Token usage normalized across providers (`input_tokens` excludes cache reads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

/// A completed reply.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    pub text: String,
    pub finish: FinishReason,
    pub usage: Usage,
}

/// Request-shaping context derived from the route.
#[derive(Debug, Clone, Copy)]
pub struct BodyCtx<'a> {
    pub spec: &'a ProviderSpec,
    pub model: &'a str,
    pub effort: Effort,
}

/// Running state while consuming a stream.
#[derive(Debug, Default, Clone)]
pub struct StreamAcc {
    pub text: String,
    pub finish: Option<FinishReason>,
    pub usage: Usage,
    /// Set by an adapter when the stream reported its terminal event.
    pub done: bool,
}

/// Wire format of one provider protocol.
pub trait AiProvider: Send + Sync {
    /// Protocol.
    fn kind(&self) -> WireKind;
    /// Request URL.
    fn url(&self, base: &str, model: &str, stream: bool) -> String;
    /// Auth and protocol headers (secret header values are marked sensitive).
    fn headers(&self, spec: &ProviderSpec, key: Option<&muster_core::SecretString>) -> HeaderMap;
    /// JSON body (the exact payload shown by the `ctrl-p` / `--preview` inspector).
    fn body(&self, req: &ChatRequest, ctx: BodyCtx<'_>) -> Value;
    /// Parse a non-streaming reply.
    fn parse_response(&self, v: &Value) -> Result<ChatResponse, AiError>;
    /// Apply one SSE event to `acc`; returns the text delta, if any.
    fn on_event(&self, ev: &SseEvent, acc: &mut StreamAcc) -> Result<Option<String>, AiError>;
    /// Cheap authenticated endpoint for key verification (model list; no tokens spent).
    fn verify_url(&self, base: &str) -> String;
}

/// The adapter for `kind`.
#[must_use]
pub fn adapter(kind: WireKind) -> &'static dyn AiProvider {
    match kind {
        WireKind::Anthropic => &anthropic::Anthropic,
        WireKind::OpenAiCompat => &openai_compat::OpenAiCompat,
        WireKind::Gemini => &gemini::Gemini,
    }
}

/// Exact request body for `route` (used by the transport and the preview inspector).
#[must_use]
pub fn request_body(route: &Route, req: &ChatRequest) -> Value {
    adapter(route.spec.kind).body(
        req,
        BodyCtx {
            spec: &route.spec,
            model: &route.model,
            effort: route.effort,
        },
    )
}

/// Request URL for `route`.
#[must_use]
pub fn request_url(route: &Route, req: &ChatRequest) -> String {
    adapter(route.spec.kind).url(&route.spec.base_url, &route.model, req.stream)
}

pub(crate) fn u64_at(v: &Value, path: &[&str]) -> u64 {
    let mut cur = v;
    for p in path {
        match cur.get(p) {
            Some(next) => cur = next,
            None => return 0,
        }
    }
    cur.as_u64().unwrap_or(0)
}

pub(crate) fn sensitive(value: &str) -> reqwest::header::HeaderValue {
    let mut v = reqwest::header::HeaderValue::from_str(value)
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("invalid"));
    v.set_sensitive(true);
    v
}

pub(crate) fn provider_error(v: &Value) -> Option<String> {
    let err = v.get("error")?;
    Some(
        err.get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string()),
    )
}
