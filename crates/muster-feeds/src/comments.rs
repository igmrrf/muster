//! Discussion threads for the Feeds reader `c` key: Hacker News (Firebase, via [`HnClient`]) and
//! Lobsters (`/s/{short_id}.json`), flattened into one depth-annotated comment list.

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::error::FeedError;
use crate::fetch::hn::{CommentLimits, HnClient, HnComment, HnItem};
use crate::fetch::{Validators, parse_json, parse_ts};
use crate::http::{Conditional, HttpClient};
use crate::readability::html_fragment_to_text;
use crate::sources::Endpoints;
use crate::view::FeedItemView;

/// Where a discussion lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscussionKind {
    Hn,
    Lobsters,
}

impl DiscussionKind {
    /// Badge label (`HN`, `Lobsters`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hn => "HN",
            Self::Lobsters => "Lobsters",
        }
    }
}

/// One discussion source of an item (an item seen on HN and Lobsters has two).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discussion {
    pub kind: DiscussionKind,
    /// HN story id / Lobsters short id.
    pub id: String,
    /// Web URL of the thread, when known.
    pub url: Option<String>,
    pub comments_count: Option<i64>,
}

impl Discussion {
    /// Picker label, e.g. `HN · 128 comments`.
    #[must_use]
    pub fn label(&self) -> String {
        self.label_with("·")
    }

    /// [`Self::label`] with another separator glyph (e.g. `|` for ASCII displays).
    #[must_use]
    pub fn label_with(&self, sep: &str) -> String {
        match self.comments_count {
            Some(n) => format!("{} {sep} {n} comments", self.kind.label()),
            None => self.kind.label().to_owned(),
        }
    }
}

/// The HN / Lobsters discussions an item has, in badge order, one per kind.
#[must_use]
pub fn discussions(view: &FeedItemView) -> Vec<Discussion> {
    let mut out: Vec<Discussion> = Vec::new();
    for b in &view.badges {
        let kind = match b.source_key.split(':').next().unwrap_or("") {
            "hn" => DiscussionKind::Hn,
            "lobsters" => DiscussionKind::Lobsters,
            _ => continue,
        };
        let Some(id) = b.external_id.clone().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if out.iter().any(|d| d.kind == kind) {
            continue;
        }
        out.push(Discussion {
            kind,
            id,
            url: b.discussion_url.clone(),
            comments_count: b.comments_count,
        });
    }
    out
}

/// One comment in a flattened thread (pre-order; `depth` 0 = top level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentNode {
    pub author: Option<String>,
    /// Plain text (paragraphs separated by blank lines).
    pub text: String,
    pub depth: usize,
    pub score: Option<i64>,
    pub time: Option<Timestamp>,
}

/// A fetched discussion thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentThread {
    pub kind: DiscussionKind,
    pub title: String,
    pub url: Option<String>,
    pub comments: Vec<CommentNode>,
}

/// Flatten an HN Firebase comment tree (from [`HnClient::comment_tree`]).
#[must_use]
pub fn flatten_hn(story: &HnItem, tree: &[HnComment]) -> CommentThread {
    fn rec(nodes: &[HnComment], depth: usize, out: &mut Vec<CommentNode>) {
        for c in nodes {
            out.push(CommentNode {
                author: c.by.clone(),
                text: html_fragment_to_text(&c.text),
                depth,
                score: None,
                time: c.time,
            });
            rec(&c.children, depth + 1, out);
        }
    }
    let mut comments = Vec::new();
    rec(tree, 0, &mut comments);
    CommentThread {
        kind: DiscussionKind::Hn,
        title: story.title.clone().unwrap_or_default(),
        url: Some(format!("https://news.ycombinator.com/item?id={}", story.id)),
        comments,
    }
}

#[derive(Debug, Deserialize)]
struct LobstersStory {
    #[serde(default)]
    title: String,
    #[serde(default)]
    comments_url: Option<String>,
    #[serde(default)]
    short_id_url: Option<String>,
    #[serde(default)]
    comments: Vec<LobstersComment>,
}

#[derive(Debug, Deserialize)]
struct LobstersComment {
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    comment_plain: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    score: Option<i64>,
    /// 0-based in current API versions.
    #[serde(default)]
    depth: Option<usize>,
    /// 1-based in older API versions.
    #[serde(default)]
    indent_level: Option<usize>,
    #[serde(default)]
    is_deleted: bool,
    #[serde(default)]
    is_moderated: bool,
    /// A username string, or an object `{username}` in older API versions.
    #[serde(default)]
    commenting_user: Value,
}

/// Parse a Lobsters story JSON (`/s/{short_id}.json`) into a flattened thread. Comments arrive
/// already in thread order; deleted / moderated ones keep a placeholder so replies stay nested.
pub fn parse_lobsters_thread(body: &[u8]) -> Result<CommentThread, FeedError> {
    let story: LobstersStory = parse_json(body, "lobsters story")?;
    let comments = story
        .comments
        .into_iter()
        .map(|c| {
            let author = match &c.commenting_user {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => o.get("username").and_then(Value::as_str).map(str::to_owned),
                _ => None,
            };
            let text = if c.is_deleted || c.is_moderated {
                "[removed]".to_owned()
            } else {
                c.comment_plain
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| t.trim().to_owned())
                    .or_else(|| c.comment.as_deref().map(html_fragment_to_text))
                    .unwrap_or_default()
            };
            CommentNode {
                author,
                text,
                depth: c
                    .depth
                    .or_else(|| c.indent_level.map(|l| l.saturating_sub(1)))
                    .unwrap_or(0),
                score: c.score,
                time: c.created_at.as_deref().and_then(parse_ts),
            }
        })
        .collect();
    Ok(CommentThread {
        kind: DiscussionKind::Lobsters,
        title: story.title,
        url: story.comments_url.or(story.short_id_url),
        comments,
    })
}

/// Lobsters story / comment client (`{base}/s/{short_id}.json`).
#[derive(Debug, Clone)]
pub struct LobstersClient {
    base: String,
}

impl LobstersClient {
    /// Client against `base` (default `https://lobste.rs`).
    #[must_use]
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
        }
    }

    /// Fetch a story's comment thread.
    pub async fn comment_tree(
        &self,
        http: &HttpClient,
        short_id: &str,
    ) -> Result<CommentThread, FeedError> {
        if short_id.is_empty()
            || !short_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(FeedError::InvalidUrl(format!(
                "lobsters story `{short_id}`"
            )));
        }
        let url = format!("{}/s/{short_id}.json", self.base);
        match http
            .get(&url, &Validators::default(), Some("application/json"))
            .await?
        {
            Conditional::Fresh(body) => parse_lobsters_thread(&body.body),
            Conditional::NotModified => {
                Err(FeedError::Parse("unexpected 304 for lobsters story".into()))
            }
        }
    }
}

/// Fetch the thread for `discussion` against `endpoints` (HN Firebase or Lobsters).
pub async fn fetch_thread(
    http: &HttpClient,
    endpoints: &Endpoints,
    discussion: &Discussion,
) -> Result<CommentThread, FeedError> {
    match discussion.kind {
        DiscussionKind::Hn => {
            let id: u64 = discussion
                .id
                .parse()
                .map_err(|_| FeedError::Parse(format!("bad hn story id `{}`", discussion.id)))?;
            let (story, tree) = HnClient::new(endpoints.hn_firebase.clone())
                .comment_tree(http, id, CommentLimits::default())
                .await?;
            let mut thread = flatten_hn(&story, &tree);
            if discussion.url.is_some() {
                thread.url.clone_from(&discussion.url);
            }
            Ok(thread)
        }
        DiscussionKind::Lobsters => {
            let mut thread = LobstersClient::new(endpoints.lobsters.clone())
                .comment_tree(http, &discussion.id)
                .await?;
            if thread.url.is_none() {
                thread.url.clone_from(&discussion.url);
            }
            Ok(thread)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobsters_thread_handles_both_api_shapes() {
        let body = br#"{"short_id":"ab12cd","title":"A story","comments_url":"https://lobsters.example/s/ab12cd/a_story",
          "comments":[
            {"short_id":"c1","comment":"<p>Top &amp; level</p>","comment_plain":"Top & level","depth":0,"score":4,"commenting_user":"quiet_otter","created_at":"2025-12-15T08:00:00.000-06:00"},
            {"short_id":"c2","comment":"<p>Reply</p>","indent_level":2,"score":1,"commenting_user":{"username":"amber_finch"}},
            {"short_id":"c3","comment":"<p>gone</p>","depth":1,"is_deleted":true,"commenting_user":"x"}
          ]}"#;
        let t = parse_lobsters_thread(body).unwrap();
        assert_eq!(t.title, "A story");
        assert_eq!(t.comments.len(), 3);
        assert_eq!(t.comments[0].author.as_deref(), Some("quiet_otter"));
        assert_eq!(t.comments[0].text, "Top & level");
        assert_eq!(t.comments[0].depth, 0);
        assert!(t.comments[0].time.is_some());
        assert_eq!(t.comments[1].author.as_deref(), Some("amber_finch"));
        assert_eq!(t.comments[1].depth, 1);
        assert_eq!(t.comments[1].text, "Reply");
        assert_eq!(t.comments[2].text, "[removed]");
        assert!(parse_lobsters_thread(b"{").is_err());
        assert!(parse_lobsters_thread(b"42").is_err());
    }
}
