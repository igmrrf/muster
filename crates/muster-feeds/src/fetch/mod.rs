//! The [`FeedFetcher`] trait, its request / outcome types, and the v1 fetchers.

pub mod devto;
pub mod hn;
pub mod lobsters;
pub mod rss;
pub mod trending;

use async_trait::async_trait;
use jiff::Timestamp;
use muster_store::NewFeedItem;

use crate::canonical::canonicalize_url;
use crate::error::FeedError;
use crate::http::HttpClient;

/// HTTP cache validators kept per source for conditional GET.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    /// Last `ETag`, sent back as `If-None-Match`.
    pub etag: Option<String>,
    /// Last `Last-Modified`, sent back as `If-Modified-Since`.
    pub last_modified: Option<String>,
}

/// Parameters of one poll.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub validators: Validators,
    /// Per-poll cap (SPEC default 50); fetchers return at most this many items.
    pub max_items: usize,
}

/// One item as reported by a source, before canonicalisation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchedItem {
    /// Linked article URL; `None` (or empty) for self-posts.
    pub url: Option<String>,
    /// Discussion thread on the source (HN item, Lobsters story, dev.to article).
    pub discussion_url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<Timestamp>,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub external_id: Option<String>,
    pub score: Option<i64>,
    pub comments_count: Option<i64>,
}

impl FetchedItem {
    /// Canonicalise into a storable item. Self-posts (no article URL) use their discussion URL so
    /// they never collide with each other. Returns `None` when neither URL is usable.
    #[must_use]
    pub fn normalise(&self, position: usize) -> Option<NewFeedItem> {
        let article = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .and_then(|u| canonicalize_url(u).ok());
        let canonical = article.or_else(|| {
            self.discussion_url
                .as_deref()
                .and_then(|u| canonicalize_url(u).ok())
        })?;
        let title = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return None;
        }
        Some(NewFeedItem {
            canonical_url: canonical,
            title,
            author: self.author.clone().filter(|a| !a.trim().is_empty()),
            published_at: self.published_at,
            summary: self.summary.clone().filter(|s| !s.trim().is_empty()),
            tags: self.tags.clone(),
            external_id: self.external_id.clone(),
            score: self.score,
            comments_count: self.comments_count,
            discussion_url: self.discussion_url.clone(),
            position: i64::try_from(position).ok(),
        })
    }
}

/// Result of one poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// `304 Not Modified`: nothing changed since the stored validators.
    NotModified,
    /// New content (already capped to `max_items`).
    Fetched {
        items: Vec<FetchedItem>,
        validators: Validators,
        /// Non-fatal note, e.g. "used GitHub Search API fallback".
        note: Option<String>,
    },
}

/// A feed source fetcher. Implementations must not touch SQLite; the engine persists results.
#[async_trait]
pub trait FeedFetcher: Send + Sync {
    /// Short description for logs (`hn:top`, `rss https://…`).
    fn describe(&self) -> String;

    /// Poll the source once.
    async fn fetch(&self, http: &HttpClient, req: &FetchRequest)
    -> Result<FetchOutcome, FeedError>;
}

/// Parse an RFC 3339 / ISO 8601 timestamp leniently (offsets allowed).
pub(crate) fn parse_ts(raw: &str) -> Option<Timestamp> {
    raw.parse::<Timestamp>().ok()
}

/// Strip HTML tags and collapse whitespace; truncate to `max` characters.
pub(crate) fn plain_text(html: &str, max: usize) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let text = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max {
        let mut t: String = collapsed.chars().take(max).collect();
        t.push('…');
        t
    } else {
        collapsed
    }
}

/// Parse a JSON body into `T`, mapping errors to [`FeedError::Parse`] with `what` context.
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(
    body: &[u8],
    what: &str,
) -> Result<T, FeedError> {
    serde_json::from_slice(body).map_err(|e| FeedError::Parse(format!("{what}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_posts_use_discussion_url_and_blank_items_are_dropped() {
        let ask = FetchedItem {
            url: Some(String::new()),
            discussion_url: Some("https://news.ycombinator.com/item?id=9".into()),
            title: "Ask HN:  what  do you use?".into(),
            ..FetchedItem::default()
        };
        let n = ask.normalise(3).unwrap();
        assert_eq!(n.canonical_url, "https://news.ycombinator.com/item?id=9");
        assert_eq!(n.title, "Ask HN: what do you use?");
        assert_eq!(n.position, Some(3));

        let none = FetchedItem {
            title: "x".into(),
            ..FetchedItem::default()
        };
        assert!(none.normalise(0).is_none());
        let untitled = FetchedItem {
            url: Some("https://a.io".into()),
            ..FetchedItem::default()
        };
        assert!(untitled.normalise(0).is_none());
    }

    #[test]
    fn plain_text_strips_tags() {
        assert_eq!(
            plain_text("<p>Hello <b>world</b> &amp; co</p>", 100),
            "Hello world & co"
        );
        assert_eq!(plain_text("abcdef", 3), "abc…");
    }
}
