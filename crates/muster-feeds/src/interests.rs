//! Whole-word / punctuation-token interest matching (SPEC §7.3).
//!
//! A term matches a title when it occurs case-insensitively and the characters immediately around
//! the occurrence are not word characters. Word characters are Unicode alphanumerics plus `_`, `+`
//! and `#`, so `c++`, `c#`, `.net` and `node.js` match as tokens, `c` does not match `c++`, and
//! `ai` never matches `rails`, `email`, `main` or `daily`. Multi-word terms match as phrases with
//! any run of whitespace between words. Tags match exactly (case-insensitive, leading `#` ignored).

/// `true` for characters that continue a token.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '+' | '#')
}

/// Lowercase and collapse whitespace runs to single spaces.
#[must_use]
pub fn normalize(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `true` when `needle` occurs in `haystack` on token boundaries. Both must be [`normalize`]d.
#[must_use]
pub fn phrase_matches(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let first = needle.chars().next();
    let last = needle.chars().next_back();
    for (idx, _) in haystack.match_indices(needle) {
        let before = haystack[..idx].chars().next_back();
        let after = haystack[idx + needle.len()..].chars().next();
        // A boundary is only required where the needle itself starts/ends with a word char or
        // where the neighbour would extend the token (e.g. `c` followed by `++`).
        let start_ok = before.is_none_or(|b| {
            !is_word_char(b) || first.is_some_and(|f| !is_word_char(f) && !b.is_alphanumeric())
        });
        let end_ok = after.is_none_or(|a| {
            !is_word_char(a) || last.is_some_and(|l| !is_word_char(l) && !a.is_alphanumeric())
        });
        if start_ok && end_ok {
            return true;
        }
    }
    false
}

fn normalize_tag(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_lowercase()
}

/// Compiled interest list.
#[derive(Debug, Clone, Default)]
pub struct InterestMatcher {
    terms: Vec<(String, String)>,
}

impl InterestMatcher {
    /// Compile `interests` (blank entries are ignored).
    #[must_use]
    pub fn new(interests: &[String]) -> Self {
        let terms = interests
            .iter()
            .map(|t| (t.trim().to_owned(), normalize(t)))
            .filter(|(_, n)| !n.is_empty())
            .collect();
        Self { terms }
    }

    /// `true` when no interests are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Interests matching `title` (token match) or `tags` (exact), in configured order.
    #[must_use]
    pub fn matches(&self, title: &str, tags: &[String]) -> Vec<String> {
        let title = normalize(title);
        let tags: Vec<String> = tags.iter().map(|t| normalize_tag(t)).collect();
        self.terms
            .iter()
            .filter(|(_, term)| {
                phrase_matches(&title, term)
                    || tags.iter().any(|t| t == term.trim_start_matches('#'))
            })
            .map(|(orig, _)| orig.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(terms: &[&str]) -> InterestMatcher {
        InterestMatcher::new(&terms.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn ai_matches_whole_words_only() {
        let ai = m(&["ai"]);
        for title in [
            "AI agents in the terminal",
            "Local-first AI",
            "Why AI? A retrospective",
            "On-device ai, finally",
            "The (AI) hype cycle",
            "GenAI vs AI",
        ] {
            assert_eq!(ai.matches(title, &[]), vec!["ai"], "should match: {title}");
        }
        for title in [
            "Ruby on Rails 9 released",
            "Email is not dead",
            "Merging into main safely",
            "My daily notes setup",
            "Detailed paint guide",
            "Faith in tooling",
        ] {
            assert!(ai.matches(title, &[]).is_empty(), "false positive: {title}");
        }
    }

    #[test]
    fn punctuation_tokens() {
        let langs = m(&["c++", "c#", ".net", "node.js", "c"]);
        assert_eq!(langs.matches("Modern C++ tips", &[]), vec!["c++"]);
        assert_eq!(langs.matches("What's new in C# 14", &[]), vec!["c#"]);
        assert_eq!(langs.matches("Shipping .NET apps", &[]), vec![".net"]);
        assert_eq!(
            langs.matches("Node.js streams explained", &[]),
            vec!["node.js"]
        );
        assert_eq!(langs.matches("Writing C in 2026", &[]), vec!["c"]);
        // `c` does not match inside `c++` / `c#`; `.net` does not match `asp.netcore`.
        assert!(!langs.matches("C++ only", &[]).contains(&"c".to_owned()));
        assert!(!langs.matches("C# only", &[]).contains(&"c".to_owned()));
        assert!(langs.matches("asp.netcore internals", &[]).is_empty());
        assert!(langs.matches("Abc++ thing", &[]).is_empty());
    }

    #[test]
    fn phrases_unicode_and_tags() {
        let i = m(&["rust lang", "tui", "café"]);
        assert_eq!(i.matches("The  Rust\tLang roadmap", &[]), vec!["rust lang"]);
        assert_eq!(i.matches("Ein Café für Entwickler", &[]), vec!["café"]);
        assert!(i.matches("Cafés", &[]).is_empty());
        assert!(i.matches("Intuition", &[]).is_empty());
        assert_eq!(i.matches("Unrelated title", &["TUI".into()]), vec!["tui"]);
        assert_eq!(i.matches("Unrelated title", &["#tui".into()]), vec!["tui"]);
        // Tag match is exact, not substring.
        assert!(i.matches("Unrelated", &["tuis".into()]).is_empty());
        assert!(InterestMatcher::new(&[" ".into()]).is_empty());
    }
}
