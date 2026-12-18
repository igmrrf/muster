//! Structured-output helpers: markdown fence stripping before `serde_json` parsing (SPEC §10.2).

use serde::de::DeserializeOwned;

use crate::AiError;

/// Strip an accidental markdown code fence (```` ```json ... ``` ````) and surrounding prose
/// whitespace from a model reply.
#[must_use]
pub fn strip_fences(text: &str) -> &str {
    let t = text.trim();
    let Some(rest) = t.strip_prefix("```") else {
        return t;
    };
    // Drop the info string (`json`, `JSON`, ...) up to the first newline.
    let body = rest.split_once('\n').map_or("", |(_, b)| b);
    let body = body.trim_end();
    body.strip_suffix("```").unwrap_or(body).trim()
}

/// Parse a structured reply into `T` after stripping fences.
pub fn parse_structured<T: DeserializeOwned>(text: &str) -> Result<T, AiError> {
    serde_json::from_str(strip_fences(text))
        .map_err(|e| AiError::Parse(format!("model output is not the expected JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, serde::Deserialize, PartialEq)]
    struct T {
        title: String,
    }

    #[test]
    fn strips_common_fence_shapes() {
        assert_eq!(strip_fences("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(strip_fences("  ```\n{\"a\":1}\n```  \n"), "{\"a\":1}");
        assert_eq!(strip_fences("```JSON\r\n{\"a\":1}\r\n```"), "{\"a\":1}");
        assert_eq!(strip_fences("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(strip_fences("```json\n{\"a\":1}"), "{\"a\":1}");
        let t: T = parse_structured("```json\n{\"title\":\"x\"}\n```").unwrap();
        assert_eq!(t.title, "x");
        assert!(matches!(
            parse_structured::<T>("not json"),
            Err(AiError::Parse(_))
        ));
    }
}
