//! AI features built on the core (ticket 22) session: prompts, JSON schemas and result
//! validation (SPEC §10.1).
//!
//! Summaries (ticket 23): [`summary`], [`template`], [`gather`] and [`run`].
//!
//! Interactive features (ticket 24): [`parse`] (NL Quick-add fallback), [`plan`] (planner
//! re-roll), [`breakdown`] (subtask suggestions) and [`ask`] (Ask Muster). Every feature still
//! goes through [`crate::session::prepare`]: the privacy guard decides which workspaces may be
//! sent, and the feature only adds its question (built from the prepared scope) and decodes the
//! reply. Nothing here touches the database.

// Ticket 23: streaming summaries (brief, daily / standup, weekly, digest).
pub mod gather;
pub mod run;
pub mod summary;
pub mod template;

// Ticket 24: interactive features.
pub mod ask;
pub mod breakdown;
pub mod parse;
pub mod plan;

use crate::AiError;
use crate::session::{Prepared, user_message};
use crate::wire::{ChatResponse, FinishReason};

/// Replace the request question of a prepared call (the question can depend on the resolved
/// scope, so it is built after [`crate::session::prepare`]). The preview shows the new bytes.
pub fn set_question(prepared: &mut Prepared, question: &str) {
    prepared.request.user = user_message(&prepared.payload, question);
}

/// Structured features accept only a complete reply: a refusal, a truncated reply or an unknown
/// finish reason is an error (the caller falls back without mutating anything).
pub fn require_stop(resp: &ChatResponse) -> Result<&str, AiError> {
    match resp.finish {
        FinishReason::Stop => Ok(&resp.text),
        FinishReason::Refusal => Err(AiError::Parse("the model refused the request".to_owned())),
        FinishReason::MaxTokens => Err(AiError::Parse(
            "the reply was cut off (max tokens)".to_owned(),
        )),
        FinishReason::Other => Err(AiError::Parse(
            "the reply ended unexpectedly (finish reason: other)".to_owned(),
        )),
    }
}

/// Trim, collapse whitespace and drop control characters from model text.
#[must_use]
pub(crate) fn clean_line(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Usage;

    fn resp(finish: FinishReason) -> ChatResponse {
        ChatResponse {
            text: "{}".into(),
            finish,
            usage: Usage::default(),
        }
    }

    #[test]
    fn only_stop_is_accepted() {
        assert_eq!(require_stop(&resp(FinishReason::Stop)).unwrap(), "{}");
        for f in [
            FinishReason::Refusal,
            FinishReason::MaxTokens,
            FinishReason::Other,
        ] {
            assert!(matches!(require_stop(&resp(f)), Err(AiError::Parse(_))));
        }
    }

    #[test]
    fn clean_line_collapses_whitespace_and_controls() {
        assert_eq!(clean_line("  a\n b\t\u{7}c  "), "a b c");
    }
}
