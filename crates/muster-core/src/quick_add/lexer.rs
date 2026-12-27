//! Whitespace-bounded lexer for Muster quick-add input (§6.1).
//!
//! Splits input at the verbatim `//` description boundary (respecting whitespace
//! boundaries, quotes, and escapes), then tokenizes the command prefix into
//! whitespace-delimited words with exact byte spans into the original input.

/// A single whitespace-delimited word with its exact UTF-8 byte span in the source input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawWord<'a> {
    pub text: &'a str,
    pub start: usize,
    pub end: usize,
}

/// Result of splitting the raw input at the `//` description boundary and lexing words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LexedInput<'a> {
    pub words: Vec<RawWord<'a>>,
    pub description: Option<(&'a str, usize, usize)>,
}

/// Lex `input` into words and an optional verbatim `//` description.
///
/// Guarantees every returned `(start, end)` satisfies `start <= end <= input.len()`
/// and lies on valid UTF-8 character boundaries.
pub(crate) fn lex(input: &str) -> LexedInput<'_> {
    let (head, description) = split_description(input);
    let words = split_words(head);
    LexedInput { words, description }
}

/// Locate the first `//` preceded by start-of-input or whitespace (outside double quotes)
/// and split `input` into `(head, Some((trimmed_desc, slash_start, input.len())))`.
fn split_description(input: &str) -> (&str, Option<(&str, usize, usize)>) {
    let bytes = input.as_bytes();
    let mut in_quotes = false;
    let mut prev_is_ws_or_start = true;
    let mut i = 0;

    while i < bytes.len() {
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        let ch_len = ch.len_utf8();

        if ch == '"' {
            in_quotes = !in_quotes;
            prev_is_ws_or_start = false;
            i += ch_len;
            continue;
        }

        if !in_quotes && prev_is_ws_or_start && ch == '/' && input[i..].starts_with("//") {
            let desc = input[i + 2..].trim();
            return (&input[..i], Some((desc, i, input.len())));
        }

        prev_is_ws_or_start = ch.is_whitespace();
        i += ch_len;
    }

    (input, None)
}

/// Split `head` into whitespace-delimited words, keeping double-quoted segments intact
/// (e.g. `+"Q1 Plan"` and `wait:"Ada Lovelace"` stay single words).
fn split_words(head: &str) -> Vec<RawWord<'_>> {
    let mut words = Vec::new();
    let mut chars = head.char_indices().peekable();

    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        let mut end = start;
        let mut in_quotes = false;

        while let Some(&(idx, c)) = chars.peek() {
            if !in_quotes && c.is_whitespace() {
                break;
            }
            if c == '"' {
                in_quotes = !in_quotes;
            }
            end = idx + c.len_utf8();
            chars.next();
        }

        words.push(RawWord {
            text: &head[start..end],
            start,
            end,
        });
    }

    words
}

/// Returns `true` if `word` begins with a backslash escape targeting a sigil,
/// `//`, or known prefix token. Returns the unescaped literal text when true.
pub(crate) fn strip_leading_escape(word: &str) -> Option<&str> {
    let rest = word.strip_prefix('\\')?;
    let first = rest.chars().next()?;
    if matches!(first, '@' | '+' | '#' | '^' | '!' | '~' | '/') {
        return Some(rest);
    }
    if is_prefix_token_start(rest) || parse_priority_word(rest).is_some() {
        return Some(rest);
    }
    None
}

/// Returns `true` if `word` starts with a known quick-add prefix (`due:`, `sched:`, etc.).
pub(crate) fn is_prefix_token_start(word: &str) -> bool {
    let Some((prefix, _)) = word.split_once(':') else {
        return false;
    };
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "due" | "sched" | "on" | "est" | "every" | "every!" | "energy" | "wait" | "dep" | "defer"
    )
}

/// Returns `true` if `word` would be recognized as a standalone quick-add token boundary
/// (used by greedy `due:` / `sched:` / `defer:` / `every:` consumers to know when to stop).
pub(crate) fn is_token_boundary(word: &str) -> bool {
    if word.starts_with('\\') && strip_leading_escape(word).is_some() {
        return true;
    }
    if is_prefix_token_start(word) {
        return true;
    }
    if parse_priority_word(word).is_some() {
        return true;
    }
    if let Some(first) = word.chars().next() {
        match first {
            '@' | '+' | '^' | '~' => return word.len() > 1,
            '#' => {
                // Only a tag boundary if it contains at least one letter (not #482).
                let rest = &word[1..];
                return !rest.is_empty() && rest.chars().any(char::is_alphabetic);
            }
            _ => {}
        }
    }
    false
}

/// Parse an identifier value that may be either `"quoted text"` or unquoted `[A-Za-z0-9_/-]+`.
pub(crate) fn parse_identifier_value(raw: &str) -> Option<&str> {
    if raw.is_empty() {
        return None;
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let trimmed = inner.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(trimmed);
    }
    if raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'))
    {
        return Some(raw);
    }
    None
}

/// Parse a priority token (`p0`–`p4`, `!0`–`!4`, `!`–`!!!!`, `!none`/`!low`/`!med`/`!medium`/`!high`/`!urgent`).
///
/// `p0`–`p4` are lowercase only, so titles such as "Review P2 incident" keep `P2`.
pub(crate) fn parse_priority_word(word: &str) -> Option<crate::task::Priority> {
    use crate::task::Priority;

    if let Some(rest) = word.strip_prefix('p') {
        return match rest {
            "0" => Some(Priority::None),
            "1" => Some(Priority::Low),
            "2" => Some(Priority::Medium),
            "3" => Some(Priority::High),
            "4" => Some(Priority::Urgent),
            _ => None,
        };
    }

    let rest = word.strip_prefix('!')?;
    if rest.is_empty() {
        return Some(Priority::Low);
    }
    if rest.bytes().all(|b| b == b'!') {
        return match rest.len() {
            1 => Some(Priority::Medium),
            2 => Some(Priority::High),
            3 => Some(Priority::Urgent),
            _ => None,
        };
    }
    match rest.to_ascii_lowercase().as_str() {
        "0" | "none" => Some(Priority::None),
        "1" | "low" => Some(Priority::Low),
        "2" | "med" | "medium" => Some(Priority::Medium),
        "3" | "high" => Some(Priority::High),
        "4" | "urgent" => Some(Priority::Urgent),
        _ => None,
    }
}
