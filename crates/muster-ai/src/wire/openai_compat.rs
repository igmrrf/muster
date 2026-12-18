//! OpenAI Chat Completions API and compatible servers (`POST /chat/completions`, `Bearer` or
//! `auth = "none"`, SSE `data: {...}` ending with `data: [DONE]`; SPEC §10, §10.2).
//!
//! `reasoning_effort` is only sent when the provider declares `supports_reasoning_effort`
//! (unknown fields make some compat servers answer HTTP 400). Structured output uses
//! `response_format` `json_schema` or `json_object` per provider.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::AiError;
use crate::preset::{ProviderSpec, StructuredMode, WireKind};
use crate::sse::SseEvent;
use crate::wire::{
    AiProvider, BodyCtx, ChatRequest, ChatResponse, FinishReason, StreamAcc, Usage, provider_error,
    sensitive, u64_at,
};

/// Adapter.
#[derive(Debug, Clone, Copy)]
pub struct OpenAiCompat;

fn finish(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("stop" | "tool_calls" | "function_call") => FinishReason::Stop,
        Some("length") => FinishReason::MaxTokens,
        Some("content_filter") => FinishReason::Refusal,
        _ => FinishReason::Other,
    }
}

/// OpenAI reports cached tokens inside `prompt_tokens`; DeepSeek reports
/// `prompt_cache_hit_tokens`. `input_tokens` is normalized to exclude cache reads.
fn usage(u: &Value) -> Usage {
    let prompt = u64_at(u, &["prompt_tokens"]);
    let cached = u64_at(u, &["prompt_tokens_details", "cached_tokens"])
        .max(u64_at(u, &["prompt_cache_hit_tokens"]));
    Usage {
        input_tokens: prompt.saturating_sub(cached),
        output_tokens: u64_at(u, &["completion_tokens"]),
        cache_read_tokens: cached,
    }
}

impl AiProvider for OpenAiCompat {
    fn kind(&self) -> WireKind {
        WireKind::OpenAiCompat
    }

    fn url(&self, base: &str, _model: &str, _stream: bool) -> String {
        format!("{base}/chat/completions")
    }

    fn headers(&self, _spec: &ProviderSpec, key: Option<&muster_core::SecretString>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(k) = key {
            h.insert(AUTHORIZATION, sensitive(&format!("Bearer {}", k.expose())));
        }
        h
    }

    fn body(&self, req: &ChatRequest, ctx: BodyCtx<'_>) -> Value {
        let mut body = json!({
            "model": ctx.model,
            "messages": [
                { "role": "system", "content": req.system },
                { "role": "user", "content": req.user },
            ],
        });
        // Reasoning models reject `max_tokens`; endpoints declaring reasoning support take
        // `max_completion_tokens`, generic compat servers the classic field.
        if ctx.spec.supports_reasoning_effort {
            body["max_completion_tokens"] = json!(req.max_tokens);
            body["reasoning_effort"] = json!(ctx.effort.as_str());
        } else {
            body["max_tokens"] = json!(req.max_tokens);
        }
        if let Some((name, schema)) = &req.schema {
            body["response_format"] = match ctx.spec.structured {
                StructuredMode::JsonSchema => json!({
                    "type": "json_schema",
                    "json_schema": { "name": name, "schema": schema, "strict": true }
                }),
                StructuredMode::JsonObject => json!({ "type": "json_object" }),
            };
        }
        if req.stream {
            body["stream"] = json!(true);
            body["stream_options"] = json!({ "include_usage": true });
        }
        body
    }

    fn parse_response(&self, v: &Value) -> Result<ChatResponse, AiError> {
        if let Some(msg) = provider_error(v) {
            return Err(AiError::Provider(msg));
        }
        let choice = v
            .pointer("/choices/0")
            .ok_or_else(|| AiError::Parse("compat reply has no choices".into()))?;
        let refusal = choice
            .pointer("/message/refusal")
            .and_then(Value::as_str)
            .is_some_and(|r| !r.is_empty());
        let text = choice
            .pointer("/message/content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(ChatResponse {
            text,
            finish: if refusal {
                FinishReason::Refusal
            } else {
                finish(choice.get("finish_reason").and_then(Value::as_str))
            },
            usage: v.get("usage").map(usage).unwrap_or_default(),
        })
    }

    fn on_event(&self, ev: &SseEvent, acc: &mut StreamAcc) -> Result<Option<String>, AiError> {
        if ev.data.trim() == "[DONE]" {
            acc.done = true;
            return Ok(None);
        }
        let v: Value = serde_json::from_str(&ev.data)
            .map_err(|e| AiError::Parse(format!("bad compat stream chunk: {e}")))?;
        if let Some(msg) = provider_error(&v) {
            return Err(AiError::Provider(msg));
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            acc.usage = usage(u);
        }
        let mut delta = None;
        if let Some(choice) = v.pointer("/choices/0") {
            if let Some(t) = choice.pointer("/delta/content").and_then(Value::as_str)
                && !t.is_empty()
            {
                acc.text.push_str(t);
                delta = Some(t.to_owned());
            }
            if choice
                .pointer("/delta/refusal")
                .and_then(Value::as_str)
                .is_some_and(|r| !r.is_empty())
            {
                acc.finish = Some(FinishReason::Refusal);
            }
            if let Some(r) = choice.get("finish_reason").and_then(Value::as_str)
                && acc.finish != Some(FinishReason::Refusal)
            {
                acc.finish = Some(finish(Some(r)));
            }
        }
        Ok(delta)
    }

    fn verify_url(&self, base: &str) -> String {
        format!("{base}/models")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::builtin;
    use crate::route::Effort;

    fn req(schema: bool) -> ChatRequest {
        ChatRequest {
            system: "sys".into(),
            user: "u".into(),
            max_tokens: 50,
            schema: schema.then(|| ("task".to_owned(), json!({"type":"object"}))),
            stream: true,
        }
    }

    #[test]
    fn reasoning_effort_is_capability_gated() {
        for (id, expect) in [
            ("openai", true),
            ("deepseek", false),
            ("ollama", false),
            ("xai", false),
            ("openrouter", false),
        ] {
            let spec = builtin(id).unwrap();
            let b = OpenAiCompat.body(
                &req(false),
                BodyCtx {
                    spec: &spec,
                    model: "m",
                    effort: Effort::Low,
                },
            );
            assert_eq!(b.get("reasoning_effort").is_some(), expect, "{id}");
            assert_eq!(b.get("max_tokens").is_none(), expect, "{id}");
            assert_eq!(b["stream_options"]["include_usage"], true);
        }
    }

    #[test]
    fn structured_mode_per_provider() {
        let spec = builtin("openai").unwrap();
        let ctx = BodyCtx {
            spec: &spec,
            model: "m",
            effort: Effort::Low,
        };
        let b = OpenAiCompat.body(&req(true), ctx);
        assert_eq!(b["response_format"]["type"], "json_schema");
        assert_eq!(b["response_format"]["json_schema"]["name"], "task");
        let spec = builtin("deepseek").unwrap();
        let b = OpenAiCompat.body(
            &req(true),
            BodyCtx {
                spec: &spec,
                model: "m",
                effort: Effort::Low,
            },
        );
        assert_eq!(b["response_format"], json!({"type":"json_object"}));
    }

    #[test]
    fn usage_normalization() {
        let u = usage(&json!({"prompt_tokens": 100, "completion_tokens": 7,
            "prompt_tokens_details": {"cached_tokens": 60}}));
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.cache_read_tokens),
            (40, 7, 60)
        );
        let u = usage(&json!({"prompt_tokens": 10, "completion_tokens": 2,
            "prompt_cache_hit_tokens": 4}));
        assert_eq!((u.input_tokens, u.cache_read_tokens), (6, 4));
        assert_eq!(finish(Some("length")), FinishReason::MaxTokens);
        assert_eq!(finish(Some("content_filter")), FinishReason::Refusal);
    }
}
