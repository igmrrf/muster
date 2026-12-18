//! Reversible mute rules (SPEC §7.3): `source`, `domain`, `keyword`.
//!
//! Mutes never delete anything: they are evaluated when items are listed, so removing a rule
//! restores the hidden items (within retention). Saved items are always exempt.
//!
//! - `source`: matches a source by key (`hn:top`), provider (`hn`, `rss`, `releases`) or display
//!   name (case-insensitive). A source-muted source is also skipped by refresh (polling paused).
//!   An item is hidden only when every source that reported it is muted.
//! - `domain`: matches the item host and its subdomains (`example.com` hides `blog.example.com`).
//! - `keyword`: whole-word / phrase match on the title and the tags.

use std::fmt;

use muster_store::{FeedItemRecord, FeedMuteRecord};

use crate::canonical::host_of;
use crate::error::FeedError;
use crate::interests::{normalize, phrase_matches};

/// Mute rule type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuteKind {
    Source,
    Domain,
    Keyword,
}

impl MuteKind {
    /// Stable name (`source`, `domain`, `keyword`) used in `feeds.toml` and SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Domain => "domain",
            Self::Keyword => "keyword",
        }
    }

    /// Parse a rule type name.
    pub fn parse(raw: &str) -> Result<Self, FeedError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "source" => Ok(Self::Source),
            "domain" => Ok(Self::Domain),
            "keyword" => Ok(Self::Keyword),
            other => Err(FeedError::Config(format!(
                "unknown mute kind `{other}` (expected source, domain or keyword)"
            ))),
        }
    }
}

/// One normalised mute rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MuteRule {
    pub kind: MuteKind,
    /// Normalised pattern (lowercase; domains without scheme / `www.` / path).
    pub pattern: String,
}

impl fmt::Display for MuteRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind.as_str(), self.pattern)
    }
}

impl MuteRule {
    /// Build and normalise a rule; rejects empty patterns.
    pub fn new(kind: MuteKind, raw: &str) -> Result<Self, FeedError> {
        let pattern = match kind {
            MuteKind::Domain => {
                let t = raw.trim().to_ascii_lowercase();
                let host = if t.contains("://") {
                    host_of(&t).unwrap_or_default()
                } else {
                    t.split(['/', '?', '#'])
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                };
                host.trim_start_matches("www.").trim_matches('.').to_owned()
            }
            MuteKind::Keyword => normalize(raw),
            MuteKind::Source => raw.trim().to_lowercase(),
        };
        if pattern.is_empty() {
            return Err(FeedError::Config(format!(
                "empty {} mute pattern",
                kind.as_str()
            )));
        }
        Ok(Self { kind, pattern })
    }

    /// Parse `(kind, value)` strings, as stored in `feeds.toml` / SQLite.
    pub fn parse(kind: &str, value: &str) -> Result<Self, FeedError> {
        Self::new(MuteKind::parse(kind)?, value)
    }

    fn matches_source(&self, key: &str, fetcher: &str, name: &str) -> bool {
        let key = key.to_lowercase();
        let provider = key.split(':').next().unwrap_or_default();
        self.pattern == key
            || self.pattern == fetcher
            || self.pattern == provider
            || self.pattern == name.to_lowercase()
    }
}

/// A compiled set of mute rules.
#[derive(Debug, Clone, Default)]
pub struct MuteSet {
    rules: Vec<MuteRule>,
}

impl MuteSet {
    /// Build from rules.
    #[must_use]
    pub fn new(rules: Vec<MuteRule>) -> Self {
        Self { rules }
    }

    /// Build from SQLite rows, skipping rows that no longer parse.
    #[must_use]
    pub fn from_records(records: &[FeedMuteRecord]) -> Self {
        Self::new(
            records
                .iter()
                .filter_map(|r| MuteRule::parse(&r.kind, &r.pattern).ok())
                .collect(),
        )
    }

    /// All rules.
    #[must_use]
    pub fn rules(&self) -> &[MuteRule] {
        &self.rules
    }

    /// The `source` rule pausing a source, if any.
    #[must_use]
    pub fn source_rule(&self, key: &str, fetcher: &str, name: &str) -> Option<&MuteRule> {
        self.rules
            .iter()
            .find(|r| r.kind == MuteKind::Source && r.matches_source(key, fetcher, name))
    }

    /// The first rule hiding `item`, or `None` (always `None` for saved items).
    #[must_use]
    pub fn item_rule(&self, item: &FeedItemRecord) -> Option<&MuteRule> {
        if item.saved {
            return None;
        }
        let host = host_of(&item.canonical_url);
        let title = normalize(&item.title);
        let tags: Vec<String> = item
            .tags
            .iter()
            .map(|t| normalize(t.trim_start_matches('#')))
            .collect();
        self.rules.iter().find(|rule| match rule.kind {
            MuteKind::Domain => host
                .as_deref()
                .is_some_and(|h| h == rule.pattern || h.ends_with(&format!(".{}", rule.pattern))),
            MuteKind::Keyword => {
                phrase_matches(&title, &rule.pattern)
                    || tags.iter().any(|t| phrase_matches(t, &rule.pattern))
            }
            MuteKind::Source => {
                !item.sources.is_empty()
                    && item
                        .sources
                        .iter()
                        .all(|s| rule.matches_source(&s.source_key, &s.fetcher, &s.source_name))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use muster_store::FeedItemSourceRecord;

    fn src(key: &str, name: &str) -> FeedItemSourceRecord {
        FeedItemSourceRecord {
            source_id: key.into(),
            source_key: key.into(),
            source_name: name.into(),
            fetcher: key.split(':').next().unwrap().into(),
            external_id: None,
            score: None,
            comments_count: None,
            discussion_url: None,
            seen_at: Timestamp::UNIX_EPOCH,
            position: None,
        }
    }

    fn item(
        url: &str,
        title: &str,
        tags: &[&str],
        sources: Vec<FeedItemSourceRecord>,
    ) -> FeedItemRecord {
        FeedItemRecord {
            id: "i".into(),
            canonical_url: url.into(),
            title: title.into(),
            author: None,
            published_at: None,
            fetched_at: Timestamp::UNIX_EPOCH,
            summary: None,
            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
            read: false,
            saved: false,
            sources,
        }
    }

    fn set(rules: &[(&str, &str)]) -> MuteSet {
        MuteSet::new(
            rules
                .iter()
                .map(|(k, v)| MuteRule::parse(k, v).unwrap())
                .collect(),
        )
    }

    #[test]
    fn domain_matches_host_and_subdomains_only() {
        let s = set(&[("domain", "https://www.Example.com/path")]);
        assert_eq!(s.rules()[0].pattern, "example.com");
        let hn = || vec![src("hn:top", "Hacker News")];
        assert!(
            s.item_rule(&item("https://example.com/a", "t", &[], hn()))
                .is_some()
        );
        assert!(
            s.item_rule(&item("https://blog.example.com/a", "t", &[], hn()))
                .is_some()
        );
        assert!(
            s.item_rule(&item("https://notexample.com/a", "t", &[], hn()))
                .is_none()
        );
        assert!(
            s.item_rule(&item("https://example.com.evil.io/a", "t", &[], hn()))
                .is_none()
        );
    }

    #[test]
    fn keyword_is_whole_word_on_title_and_tags() {
        let s = set(&[("keyword", "Crypto"), ("keyword", "hiring  now")]);
        let hn = || vec![src("hn:top", "Hacker News")];
        assert!(
            s.item_rule(&item("https://a.io", "Crypto winter", &[], hn()))
                .is_some()
        );
        assert!(
            s.item_rule(&item("https://a.io", "Cryptography basics", &[], hn()))
                .is_none()
        );
        assert!(
            s.item_rule(&item("https://a.io", "x", &["crypto"], hn()))
                .is_some()
        );
        assert!(
            s.item_rule(&item("https://a.io", "We are Hiring now!", &[], hn()))
                .is_some()
        );
    }

    #[test]
    fn source_mute_needs_every_source_and_saved_is_exempt() {
        let s = set(&[("source", "hn")]);
        let only_hn = item("https://a.io", "t", &[], vec![src("hn:top", "Hacker News")]);
        let both = item(
            "https://a.io",
            "t",
            &[],
            vec![
                src("hn:top", "Hacker News"),
                src("lobsters:hottest", "Lobsters"),
            ],
        );
        assert!(s.item_rule(&only_hn).is_some());
        assert!(s.item_rule(&both).is_none());
        let mut saved = only_hn.clone();
        saved.saved = true;
        assert!(s.item_rule(&saved).is_none());
        assert!(s.source_rule("hn:top", "hn", "Hacker News").is_some());
        assert!(
            set(&[("source", "hacker news")])
                .source_rule("hn:top", "hn", "Hacker News")
                .is_some()
        );
        assert!(
            s.source_rule("lobsters:hottest", "lobsters", "Lobsters")
                .is_none()
        );
    }

    #[test]
    fn invalid_rules_are_rejected() {
        assert!(MuteRule::parse("author", "x").is_err());
        assert!(MuteRule::parse("keyword", "   ").is_err());
        assert!(MuteRule::parse("domain", "https://").is_err());
    }
}
