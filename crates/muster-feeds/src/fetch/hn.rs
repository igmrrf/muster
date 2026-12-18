//! Hacker News: list via Algolia (`/api/v1/search?tags=front_page`, one call for the whole list)
//! and item / comment-tree detail via the Firebase API (`/v0/item/{id}.json`).

use std::collections::{HashMap, VecDeque};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::Deserialize;

use super::{FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, parse_json, parse_ts};
use crate::error::FeedError;
use crate::fetch::Validators;
use crate::http::{Conditional, HttpClient};

/// Public discussion page base used for self-posts and comment links.
pub const HN_ITEM_URL: &str = "https://news.ycombinator.com/item?id=";

/// Algolia list fetcher (`hn:top`, `hn:show`, `hn:ask`, `hn:new`).
#[derive(Debug, Clone)]
pub struct HnFetcher {
    /// Fully resolved Algolia search URL (without `hitsPerPage`).
    pub url: String,
}

impl HnFetcher {
    /// Algolia URL for a list name, against `base` (e.g. `https://hn.algolia.com`).
    pub fn list_url(base: &str, list: &str) -> Result<String, FeedError> {
        let base = base.trim_end_matches('/');
        let path = match list {
            "top" | "front_page" => "search?tags=front_page",
            "show" => "search?tags=show_hn",
            "ask" => "search?tags=ask_hn",
            "new" => "search_by_date?tags=story",
            other => {
                return Err(FeedError::Config(format!(
                    "unknown Hacker News list `hn:{other}` (expected hn:top, hn:show, hn:ask or hn:new)"
                )));
            }
        };
        Ok(format!("{base}/api/v1/{path}"))
    }
}

#[derive(Debug, Deserialize)]
struct AlgoliaResponse {
    hits: Vec<AlgoliaHit>,
}

#[derive(Debug, Deserialize)]
struct AlgoliaHit {
    #[serde(rename = "objectID")]
    object_id: String,
    title: Option<String>,
    url: Option<String>,
    author: Option<String>,
    points: Option<i64>,
    num_comments: Option<i64>,
    created_at: Option<String>,
    created_at_i: Option<i64>,
    #[serde(default, rename = "_tags")]
    tags: Vec<String>,
}

/// Parse an Algolia search response body.
pub fn parse_algolia(body: &[u8], max_items: usize) -> Result<Vec<FetchedItem>, FeedError> {
    let resp: AlgoliaResponse = parse_json(body, "hn algolia")?;
    Ok(resp
        .hits
        .into_iter()
        .filter_map(|h| {
            let title = h.title?;
            let published = h
                .created_at
                .as_deref()
                .and_then(parse_ts)
                .or_else(|| h.created_at_i.and_then(|s| Timestamp::from_second(s).ok()));
            let tags = h
                .tags
                .iter()
                .filter_map(|t| match t.as_str() {
                    "show_hn" => Some("show".to_owned()),
                    "ask_hn" => Some("ask".to_owned()),
                    _ => None,
                })
                .collect();
            Some(FetchedItem {
                url: h.url.filter(|u| !u.trim().is_empty()),
                discussion_url: Some(format!("{HN_ITEM_URL}{}", h.object_id)),
                title,
                author: h.author,
                published_at: published,
                summary: None,
                tags,
                external_id: Some(h.object_id),
                score: h.points,
                comments_count: h.num_comments,
            })
        })
        .take(max_items)
        .collect())
}

#[async_trait]
impl FeedFetcher for HnFetcher {
    fn describe(&self) -> String {
        format!("hn {}", self.url)
    }

    async fn fetch(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
    ) -> Result<FetchOutcome, FeedError> {
        let url = format!("{}&hitsPerPage={}", self.url, req.max_items.max(1));
        match http
            .get(&url, &req.validators, Some("application/json"))
            .await?
        {
            Conditional::NotModified => Ok(FetchOutcome::NotModified),
            Conditional::Fresh(body) => Ok(FetchOutcome::Fetched {
                items: parse_algolia(&body.body, req.max_items)?,
                validators: body.validators,
                note: None,
            }),
        }
    }
}

/// A Firebase item (story, comment, job, poll).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HnItem {
    pub id: u64,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub by: Option<String>,
    pub time: Option<i64>,
    /// HTML body (comments, Ask HN text).
    pub text: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
    pub score: Option<i64>,
    pub descendants: Option<i64>,
    #[serde(default)]
    pub kids: Vec<u64>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub dead: bool,
}

/// A comment with its replies (deleted / dead comments are dropped with their subtrees).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HnComment {
    pub id: u64,
    pub by: Option<String>,
    pub text: String,
    pub time: Option<Timestamp>,
    pub children: Vec<HnComment>,
}

/// Bounds for a comment-tree fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentLimits {
    /// Maximum reply depth (1 = top-level comments only).
    pub max_depth: usize,
    /// Maximum number of comments fetched in total.
    pub max_comments: usize,
}

impl Default for CommentLimits {
    fn default() -> Self {
        Self {
            max_depth: 6,
            max_comments: 200,
        }
    }
}

/// Firebase item / comment-tree client (for the reader's `c` comments view).
#[derive(Debug, Clone)]
pub struct HnClient {
    base: String,
}

impl HnClient {
    /// Client against `base` (default `https://hacker-news.firebaseio.com`).
    #[must_use]
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
        }
    }

    /// Fetch one item.
    pub async fn item(&self, http: &HttpClient, id: u64) -> Result<HnItem, FeedError> {
        let url = format!("{}/v0/item/{id}.json", self.base);
        match http
            .get(&url, &Validators::default(), Some("application/json"))
            .await?
        {
            Conditional::Fresh(body) => {
                let item: Option<HnItem> = parse_json(&body.body, "hn item")?;
                item.ok_or_else(|| FeedError::Parse(format!("hn item {id} does not exist")))
            }
            Conditional::NotModified => Err(FeedError::Parse("unexpected 304 for hn item".into())),
        }
    }

    /// Fetch a story and its comment tree breadth-first within `limits`.
    pub async fn comment_tree(
        &self,
        http: &HttpClient,
        story_id: u64,
        limits: CommentLimits,
    ) -> Result<(HnItem, Vec<HnComment>), FeedError> {
        let story = self.item(http, story_id).await?;
        let mut fetched: HashMap<u64, HnItem> = HashMap::new();
        let mut queue: VecDeque<(u64, usize)> = story.kids.iter().map(|k| (*k, 1)).collect();
        while let Some((id, depth)) = queue.pop_front() {
            if fetched.len() >= limits.max_comments {
                break;
            }
            let item = match self.item(http, id).await {
                Ok(item) => item,
                Err(err) => {
                    tracing::debug!(id, error = %err, "skipping unavailable hn comment");
                    continue;
                }
            };
            if item.deleted || item.dead {
                continue;
            }
            if depth < limits.max_depth {
                queue.extend(item.kids.iter().map(|k| (*k, depth + 1)));
            }
            fetched.insert(id, item);
        }
        let children = build_tree(&story.kids, &fetched);
        Ok((story, children))
    }
}

fn build_tree(ids: &[u64], fetched: &HashMap<u64, HnItem>) -> Vec<HnComment> {
    ids.iter()
        .filter_map(|id| fetched.get(id))
        .map(|item| HnComment {
            id: item.id,
            by: item.by.clone(),
            text: item.text.clone().unwrap_or_default(),
            time: item.time.and_then(|s| Timestamp::from_second(s).ok()),
            children: build_tree(&item.kids, fetched),
        })
        .collect()
}
