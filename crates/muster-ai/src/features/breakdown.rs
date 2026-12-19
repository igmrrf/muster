//! Task breakdown (`breakdown`, `medium` effort, JSON schema; SPEC §10.1).
//!
//! `B` on a task sends that one task (title + redacted, truncated notes through the privacy
//! payload) and asks for 2–8 concrete subtasks with estimates. The reply is validated here; the
//! user then picks which suggestions to create (one undoable transaction, created by the
//! caller). Tasks of excluded workspaces are declined before anything is prepared.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{clean_line, require_stop};
use crate::AiError;
use crate::json::parse_structured;
use crate::session::Prompt;
use crate::wire::ChatResponse;

/// Schema name sent with the request.
pub const SCHEMA_NAME: &str = "muster_breakdown";
/// Most suggestions kept from a reply.
pub const MAX_SUBTASKS: usize = 12;

/// One suggested subtask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtask {
    pub title: String,
    pub estimate_min: Option<u32>,
}

/// JSON schema of the reply (all fields required; `0` = no estimate).
#[must_use]
pub fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["subtasks"],
        "properties": {
            "subtasks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "estimate_min"],
                    "properties": {
                        "title": { "type": "string" },
                        "estimate_min": { "type": "integer", "description": "Minutes, 0 if unknown" }
                    }
                }
            }
        }
    })
}

/// Stable prompt part (question added with [`question`]).
#[must_use]
pub fn prompt() -> Prompt {
    Prompt {
        system: format!("{} JSON shape: {}", SYSTEM, schema()),
        question: String::new(),
        schema: Some((SCHEMA_NAME.to_owned(), schema())),
        max_tokens: 800,
    }
}

const SYSTEM: &str = "You are Muster's task breakdown assistant. Split the given task into 2 to 8 \
                 concrete, independently doable subtasks in a sensible order. Each title is a \
                 short imperative phrase (no numbering, no metadata). Give a realistic estimate \
                 in minutes, or 0 when unsure. Reply with JSON only.";

/// The volatile request (the task itself is the only task in the context payload).
#[must_use]
pub fn question(display_id: u64) -> String {
    format!(
        "Break task #{display_id} from the context above into subtasks. Use its title and \
         notes; do not repeat the parent title as a subtask."
    )
}

#[derive(Debug, Deserialize)]
struct RawReply {
    subtasks: Vec<RawSubtask>,
}

#[derive(Debug, Deserialize)]
struct RawSubtask {
    title: String,
    #[serde(default)]
    estimate_min: i64,
}

/// Drop a leading list marker (`1. `, `2) `, `- `, `* `) but keep titles such as `2FA setup`.
fn strip_list_marker(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
        return rest.trim_start();
    }
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = s[digits..]
            .strip_prefix(". ")
            .or_else(|| s[digits..].strip_prefix(") "))
    {
        return rest.trim_start();
    }
    s
}

/// Decode and validate a reply: blank, duplicate and over-long titles are dropped, estimates
/// outside `1..=1440` become "none", and an empty result is an error.
pub fn decode(resp: &ChatResponse) -> Result<Vec<Subtask>, AiError> {
    let raw: RawReply = parse_structured(require_stop(resp)?)?;
    let mut out: Vec<Subtask> = Vec::new();
    for s in raw.subtasks {
        let title = strip_list_marker(&clean_line(&s.title)).to_owned();
        if title.is_empty()
            || title.chars().count() > 200
            || out.iter().any(|o| o.title.eq_ignore_ascii_case(&title))
        {
            continue;
        }
        let estimate_min = u32::try_from(s.estimate_min)
            .ok()
            .filter(|m| (1..=1440).contains(m));
        out.push(Subtask {
            title,
            estimate_min,
        });
        if out.len() == MAX_SUBTASKS {
            break;
        }
    }
    if out.is_empty() {
        return Err(AiError::Parse(
            "the model suggested no usable subtasks".to_owned(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{FinishReason, Usage};

    fn resp(text: &str, finish: FinishReason) -> ChatResponse {
        ChatResponse {
            text: text.into(),
            finish,
            usage: Usage::default(),
        }
    }

    #[test]
    fn decodes_cleans_and_dedupes() {
        let r = resp(
            r#"{"subtasks":[{"title":"1. Book  photo slot","estimate_min":20},
                {"title":"book photo slot","estimate_min":5},
                {"title":"  ","estimate_min":5},
                {"title":"Fill form","estimate_min":0},
                {"title":"Mail it","estimate_min":99999},
                {"title":"2FA setup","estimate_min":10}]}"#,
            FinishReason::Stop,
        );
        let s = decode(&r).unwrap();
        assert_eq!(
            s,
            vec![
                Subtask {
                    title: "Book photo slot".into(),
                    estimate_min: Some(20)
                },
                Subtask {
                    title: "Fill form".into(),
                    estimate_min: None
                },
                Subtask {
                    title: "Mail it".into(),
                    estimate_min: None
                },
                Subtask {
                    title: "2FA setup".into(),
                    estimate_min: Some(10)
                },
            ]
        );
    }

    #[test]
    fn rejects_empty_refused_or_invalid() {
        assert!(decode(&resp(r#"{"subtasks":[]}"#, FinishReason::Stop)).is_err());
        assert!(decode(&resp(r#"{"steps":[]}"#, FinishReason::Stop)).is_err());
        let ok = r#"{"subtasks":[{"title":"a","estimate_min":1}]}"#;
        assert!(decode(&resp(ok, FinishReason::Refusal)).is_err());
        assert!(decode(&resp(ok, FinishReason::Stop)).is_ok());
    }
}
