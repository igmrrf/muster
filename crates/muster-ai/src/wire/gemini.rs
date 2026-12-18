//! Google Generative Language API (`POST /v1beta/models/{model}:generateContent` and
//! `:streamGenerateContent?alt=sse`, `x-goog-api-key`; SPEC §10, §10.2).
//!
//! Effort maps to `generationConfig.thinkingConfig.thinkingLevel` (`low` / `medium` / `high`);
//! structured output uses `responseMimeType = "application/json"` plus `responseSchema`.

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::AiError;
use crate::preset::{ProviderSpec, WireKind};
use crate::sse::SseEvent;
use crate::wire::{
    AiProvider, BodyCtx, ChatRequest, ChatResponse, FinishReason, StreamAcc, Usage, provider_error,
    sensitive, u64_at,
};

/// Adapter.
#[derive(Debug, Clone, Copy)]
pub struct Gemini;

fn finish(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("STOP") => FinishReason::Stop,
        Some("MAX_TOKENS") => FinishReason::MaxTokens,
        Some(
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "IMAGE_SAFETY",
        ) => FinishReason::Refusal,
        _ => FinishReason::Other,
    }
}

fn usage(u: &Value) -> Usage {
    let prompt = u64_at(u, &["promptTokenCount"]);
    let cached = u64_at(u, &["cachedContentTokenCount"]);
    Usage {
        input_tokens: prompt.saturating_sub(cached),
        output_tokens: u64_at(u, &["candidatesTokenCount"]) + u64_at(u, &["thoughtsTokenCount"]),
        cache_read_tokens: cached,
    }
}

/// Visible text of a candidate (thought summaries are skipped).
fn candidate_text(v: &Value) -> String {
    v.pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
}

impl AiProvider for Gemini {
    fn kind(&self) -> WireKind {
        WireKind::Gemini
    }

    fn url(&self, base: &str, model: &str, stream: bool) -> String {
        if stream {
            format!("{base}/v1beta/models/{model}:streamGenerateContent?alt=sse")
        } else {
            format!("{base}/v1beta/models/{model}:generateContent")
        }
    }

    fn headers(&self, _spec: &ProviderSpec, key: Option<&muster_core::SecretString>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(k) = key {
            h.insert("x-goog-api-key", sensitive(k.expose()));
        }
        h
    }

    fn body(&self, req: &ChatRequest, ctx: BodyCtx<'_>) -> Value {
        let mut generation = json!({
            "maxOutputTokens": req.max_tokens,
            "thinkingConfig": { "thinkingLevel": ctx.effort.as_str() },
        });
        if let Some((_, schema)) = &req.schema {
            generation["responseMimeType"] = json!("application/json");
            generation["responseSchema"] = schema.clone();
        }
        json!({
            "systemInstruction": { "parts": [{ "text": req.system }] },
            "contents": [{ "role": "user", "parts": [{ "text": req.user }] }],
            "generationConfig": generation,
        })
    }

    fn parse_response(&self, v: &Value) -> Result<ChatResponse, AiError> {
        if let Some(msg) = provider_error(v) {
            return Err(AiError::Provider(msg));
        }
        let blocked = v.pointer("/promptFeedback/blockReason").is_some();
        if v.get("candidates").is_none() && !blocked {
            return Err(AiError::Parse("gemini reply has no candidates".into()));
        }
        Ok(ChatResponse {
            text: candidate_text(v),
            finish: if blocked {
                FinishReason::Refusal
            } else {
                finish(
                    v.pointer("/candidates/0/finishReason")
                        .and_then(Value::as_str),
                )
            },
            usage: v.get("usageMetadata").map(usage).unwrap_or_default(),
        })
    }

    fn on_event(&self, ev: &SseEvent, acc: &mut StreamAcc) -> Result<Option<String>, AiError> {
        let v: Value = serde_json::from_str(&ev.data)
            .map_err(|e| AiError::Parse(format!("bad gemini stream chunk: {e}")))?;
        if let Some(msg) = provider_error(&v) {
            return Err(AiError::Provider(msg));
        }
        if v.pointer("/promptFeedback/blockReason").is_some() {
            acc.finish = Some(FinishReason::Refusal);
        }
        if let Some(u) = v.get("usageMetadata") {
            acc.usage = usage(u);
        }
        if let Some(r) = v
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str)
        {
            acc.finish = Some(finish(Some(r)));
            acc.done = true;
        }
        let t = candidate_text(&v);
        if t.is_empty() {
            Ok(None)
        } else {
            acc.text.push_str(&t);
            Ok(Some(t))
        }
    }

    fn verify_url(&self, base: &str) -> String {
        format!("{base}/v1beta/models")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::builtin;
    use crate::route::Effort;

    #[test]
    fn body_and_urls() {
        let spec = builtin("gemini").unwrap();
        let req = ChatRequest {
            system: "sys".into(),
            user: "u".into(),
            max_tokens: 64,
            schema: Some(("x".into(), json!({"type":"OBJECT"}))),
            stream: false,
        };
        let b = Gemini.body(
            &req,
            BodyCtx {
                spec: &spec,
                model: "m",
                effort: Effort::Medium,
            },
        );
        assert_eq!(
            b["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "medium"
        );
        assert_eq!(
            b["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "sys");
        assert_eq!(
            Gemini.url("https://h", "m", true),
            "https://h/v1beta/models/m:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            Gemini.url("https://h", "m", false),
            "https://h/v1beta/models/m:generateContent"
        );
        assert_eq!(finish(Some("SAFETY")), FinishReason::Refusal);
        let u = usage(
            &json!({"promptTokenCount": 50, "cachedContentTokenCount": 20,
            "candidatesTokenCount": 5, "thoughtsTokenCount": 3}),
        );
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.cache_read_tokens),
            (30, 8, 20)
        );
    }
}
