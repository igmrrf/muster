//! Ask Muster (`ask`, `medium` effort, SSE stream, TUI-only in v1; SPEC §10.1, §10.2).
//!
//! Retrieval is local: the caller collects candidate tasks / events with FTS5
//! ([`fts_query`]) plus the active-context filter, and the privacy guard then drops every
//! excluded workspace before anything is sent. The model answers from that context only and
//! cites tasks as `#<id>`; [`task_refs`] extracts the references so the UI can jump to them.
//! The Q&A history lives in the caller's memory only (never SQLite); the last few turns are
//! repeated in the question so follow-ups work.

use crate::privacy::redact_text;
use crate::session::Prompt;

/// Turns of history repeated in a follow-up question.
pub const HISTORY_TURNS: usize = 3;

/// Stable prompt part (question added with [`question`]).
#[must_use]
pub fn prompt() -> Prompt {
    Prompt {
        system: "You are Ask Muster, the assistant inside a terminal task manager. Answer the \
                 user's question using only the tasks and events in the context; say so when \
                 the context does not contain the answer. Be brief (at most 8 short lines of \
                 plain text, no markdown tables). Cite tasks by their id as #<id> (for example \
                 #12) whenever you mention one."
            .to_owned(),
        question: String::new(),
        schema: None,
        max_tokens: 700,
    }
}

/// The volatile request: recent history (oldest first) and the new question, both redacted.
#[must_use]
pub fn question(q: &str, history: &[(String, String)]) -> String {
    let mut out = String::new();
    let skip = history.len().saturating_sub(HISTORY_TURNS);
    if history.len() > skip {
        out.push_str("Earlier in this conversation:\n");
        for (hq, ha) in &history[skip..] {
            out.push_str(&format!(
                "Q: {}\nA: {}\n",
                redact_text(hq.trim()),
                redact_text(ha.trim())
            ));
        }
        out.push('\n');
    }
    out.push_str(&format!("Question: {}", redact_text(q.trim())));
    out
}

const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "all",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "by",
    "can",
    "did",
    "do",
    "does",
    "for",
    "from",
    "had",
    "has",
    "have",
    "how",
    "i",
    "in",
    "is",
    "it",
    "last",
    "me",
    "my",
    "next",
    "of",
    "on",
    "or",
    "should",
    "that",
    "the",
    "this",
    "to",
    "was",
    "week",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "will",
    "with",
    "work",
    "worked",
    "yesterday",
    "you",
    "today",
    "tomorrow",
];

/// FTS5 `OR` query of the question's content words as prefixes (`"word"* OR "other"*`), or
/// `None` when nothing searchable remains. Quoting makes any input safe.
#[must_use]
pub fn fts_query(question: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in question.split(|c: char| !c.is_alphanumeric()) {
        let w = raw.to_lowercase();
        if w.chars().count() < 2 || STOPWORDS.contains(&w.as_str()) || terms.contains(&w) {
            continue;
        }
        terms.push(w);
        if terms.len() == 8 {
            break;
        }
    }
    (!terms.is_empty()).then(|| {
        terms
            .iter()
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ")
    })
}

/// `#<id>` task references in an answer, deduplicated, in order of appearance. A `#` must
/// start a word (so `C#1` or `a#2` do not count) and the digits must end the reference.
#[must_use]
pub fn task_refs(text: &str) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    let mut prev: Option<char> = None;
    for (i, c) in text.char_indices() {
        if c == '#' && prev.is_none_or(|p| !p.is_alphanumeric() && p != '_' && p != '#') {
            let digits: String = text[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let after = text[i + 1 + digits.len()..].chars().next();
            if !digits.is_empty()
                && digits.len() <= 12
                && after.is_none_or(|a| !a.is_alphanumeric() && a != '_')
                && let Ok(n) = digits.parse::<u64>()
                && n > 0
                && !out.contains(&n)
            {
                out.push(n);
            }
        }
        prev = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_are_word_initial_and_deduped() {
        assert_eq!(
            task_refs("See #12 and #3, then #12 again (#7). C#1 a#2 #x #0 #44th"),
            vec![12, 3, 7]
        );
        assert_eq!(task_refs("ends with #9"), vec![9]);
        assert!(task_refs("no refs").is_empty());
    }

    #[test]
    fn fts_query_drops_stopwords_and_quotes() {
        assert_eq!(
            fts_query("What did I do for Personal last week?").as_deref(),
            Some("\"personal\"*")
        );
        assert_eq!(
            fts_query("passport \"renewal\" passport").as_deref(),
            Some("\"passport\"* OR \"renewal\"*")
        );
        assert_eq!(fts_query("what is the?"), None);
    }

    #[test]
    fn question_keeps_last_turns_and_redacts() {
        let h: Vec<(String, String)> = (0..5)
            .map(|i| (format!("q{i}"), format!("a{i} see ~/x/y")))
            .collect();
        let q = question("mail bob@example.com?", &h);
        assert!(!q.contains("q1\n") && q.contains("Q: q2") && q.contains("Q: q4"));
        assert!(q.contains("[path]") && q.contains("[email]"));
        assert!(q.ends_with("Question: mail [email]?") || q.contains("Question: mail [email]"));
        assert_eq!(question("hi", &[]), "Question: hi");
    }
}
