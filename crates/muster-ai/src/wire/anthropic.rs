//! Anthropic Messages API (`POST /v1/messages`, `x-api-key`, `anthropic-version`, SSE
//! `content_block_delta`; SPEC §10, §10.2).
//!
//! Effort maps to `output_config.effort` with adaptive thinking (the `thinking` parameter is
//! omitted); structured output uses `output_config.format`; the stable system prompt carries
//! an ephemeral `cache_control` breakpoint.

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::AiError;
use crate::preset::{ProviderSpec, WireKind};
use crate::sse::SseEvent;
use crate::wire::{
    AiProvider, BodyCtx, ChatRequest, ChatResponse, FinishReason, StreamAcc, Usage, provider_error,
    sensitive, u64_at,
};

/// `anthropic-version` header value.
pub const API_VERSION: &str = "2023-06-01";

/// Adapter.
#[derive(Debug, Clone, Copy)]
pub struct Anthropic;

fn finish(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("end_turn" | "stop_sequence" | "tool_use") => FinishReason::Stop,
        Some("max_tokens" | "model_context_window_exceeded") => FinishReason::MaxTokens,
        Some("refusal") => FinishReason::Refusal,
        _ => FinishReason::Other,
    }
}

fn usage(u: &Value) -> Usage {
    Usage {
        input_tokens: u64_at(u, &["input_tokens"]) + u64_at(u, &["cache_creation_input_tokens"]),
        output_tokens: u64_at(u, &["output_tokens"]),
        cache_read_tokens: u64_at(u, &["cache_read_input_tokens"]),
    }
}

impl AiProvider for Anthropic {
    fn kind(&self) -> WireKind {
        WireKind::Anthropic
    }

    fn url(&self, base: &str, _model: &str, _stream: bool) -> String {
        format!("{base}/v1/messages")
    }

    fn headers(&self, _spec: &ProviderSpec, key: Option<&muster_core::SecretString>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        h.insert("anthropic-version", HeaderValue::from_static(API_VERSION));
        if let Some(k) = key {
            h.insert("x-api-key", sensitive(k.expose()));
        }
        h
    }

    fn body(&self, req: &ChatRequest, ctx: BodyCtx<'_>) -> Value {
        let mut output_config = json!({ "effort": ctx.effort.as_str() });
        if let Some((_, schema)) = &req.schema {
            output_config["format"] = json!({ "type": "json_schema", "schema": schema });
        }
        let mut body = json!({
            "model": ctx.model,
            "max_tokens": req.max_tokens,
            "system": [{
                "type": "text",
                "text": req.system,
                "cache_control": { "type": "ephemeral" }
            }],
            "messages": [{ "role": "user", "content": req.user }],
            "output_config": output_config,
        });
        if req.stream {
            body["stream"] = json!(true);
        }
        body
    }

    fn parse_response(&self, v: &Value) -> Result<ChatResponse, AiError> {
        if let Some(msg) = provider_error(v) {
            return Err(AiError::Provider(msg));
        }
        let text = v
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<String>()
            })
            .ok_or_else(|| AiError::Parse("anthropic reply has no content".into()))?;
        Ok(ChatResponse {
            text,
            finish: finish(v.get("stop_reason").and_then(Value::as_str)),
            usage: v.get("usage").map(usage).unwrap_or_default(),
        })
    }

    fn on_event(&self, ev: &SseEvent, acc: &mut StreamAcc) -> Result<Option<String>, AiError> {
        let v: Value = serde_json::from_str(&ev.data)
            .map_err(|e| AiError::Parse(format!("bad anthropic stream event: {e}")))?;
        let kind = v
            .get("type")
            .and_then(Value::as_str)
            .or(ev.event.as_deref())
            .unwrap_or_default();
        match kind {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    let u = usage(u);
                    acc.usage.input_tokens = u.input_tokens;
                    acc.usage.cache_read_tokens = u.cache_read_tokens;
                    acc.usage.output_tokens = u.output_tokens;
                }
            }
            "content_block_delta" => {
                if v.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                    && let Some(t) = v.pointer("/delta/text").and_then(Value::as_str)
                {
                    acc.text.push_str(t);
                    return Ok(Some(t.to_owned()));
                }
            }
            "message_delta" => {
                if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    acc.finish = Some(finish(Some(r)));
                }
                if let Some(out) = v.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    acc.usage.output_tokens = out;
                }
            }
            "message_stop" => acc.done = true,
            "error" => {
                return Err(AiError::Provider(
                    provider_error(&v).unwrap_or_else(|| "stream error".into()),
                ));
            }
            _ => {}
        }
        Ok(None)
    }

    fn verify_url(&self, base: &str) -> String {
        format!("{base}/v1/models")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::builtin;
    use crate::route::Effort;

    #[test]
    fn body_maps_effort_schema_and_cache_breakpoint() {
        let spec = builtin("anthropic").unwrap();
        let req = ChatRequest {
            system: "sys".into(),
            user: "u".into(),
            max_tokens: 100,
            schema: Some(("task".into(), json!({"type":"object"}))),
            stream: false,
        };
        let b = Anthropic.body(
            &req,
            BodyCtx {
                spec: &spec,
                model: "claude-opus-5-5",
                effort: Effort::High,
            },
        );
        assert_eq!(b["output_config"]["effort"], "high");
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(b.get("thinking").is_none());
        assert!(b.get("stream").is_none());
        assert_eq!(finish(Some("refusal")), FinishReason::Refusal);
        assert_eq!(finish(Some("max_tokens")), FinishReason::MaxTokens);
        assert_eq!(finish(Some("weird")), FinishReason::Other);
    }
}
