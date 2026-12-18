//! Lobsters (`/hottest.json`, `/newest.json`, `/t/{tag}.json`). No documented rate limit: the
//! engine enforces a 5-minute polling floor and requests carry a generic User-Agent.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{
    FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, parse_json, parse_ts, plain_text,
};
use crate::error::FeedError;
use crate::http::{Conditional, HttpClient};

/// Lobsters list fetcher.
#[derive(Debug, Clone)]
pub struct LobstersFetcher {
    pub url: String,
}

impl LobstersFetcher {
    /// URL for `hottest`, `newest` or `tag/<tag>` against `base` (e.g. `https://lobste.rs`).
    pub fn list_url(base: &str, list: &str) -> Result<String, FeedError> {
        let base = base.trim_end_matches('/');
        match list {
            "hottest" => Ok(format!("{base}/hottest.json")),
            "newest" => Ok(format!("{base}/newest.json")),
            other => match other.strip_prefix("tag/") {
                Some(tag)
                    if !tag.is_empty()
                        && tag
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') =>
                {
                    Ok(format!("{base}/t/{tag}.json"))
                }
                _ => Err(FeedError::Config(format!(
                    "unknown Lobsters list `lobsters:{other}` (expected lobsters:hottest, lobsters:newest or lobsters:tag/<tag>)"
                ))),
            },
        }
    }
}

#[derive(Debug, Deserialize)]
struct Story {
    short_id: String,
    #[serde(default)]
    short_id_url: Option<String>,
    #[serde(default)]
    comments_url: Option<String>,
    created_at: Option<String>,
    title: String,
    #[serde(default)]
    url: Option<String>,
    score: Option<i64>,
    comment_count: Option<i64>,
    #[serde(default)]
    description_plain: Option<String>,
    #[serde(default)]
    description: Option<String>,
    /// A username string in current API versions, an object `{username}` in older ones.
    #[serde(default)]
    submitter_user: Value,
    #[serde(default)]
    tags: Vec<String>,
}

/// Parse a Lobsters story list.
pub fn parse_lobsters(body: &[u8], max_items: usize) -> Result<Vec<FetchedItem>, FeedError> {
    let stories: Vec<Story> = parse_json(body, "lobsters")?;
    Ok(stories
        .into_iter()
        .take(max_items)
        .map(|s| {
            let author = match &s.submitter_user {
                Value::String(name) => Some(name.clone()),
                Value::Object(o) => o.get("username").and_then(Value::as_str).map(str::to_owned),
                _ => None,
            };
            let summary = s
                .description_plain
                .filter(|d| !d.trim().is_empty())
                .or_else(|| s.description.map(|d| plain_text(&d, 400)))
                .filter(|d| !d.trim().is_empty());
            FetchedItem {
                url: s.url.filter(|u| !u.trim().is_empty()),
                discussion_url: s.comments_url.or(s.short_id_url),
                title: s.title,
                author,
                published_at: s.created_at.as_deref().and_then(parse_ts),
                summary,
                tags: s.tags,
                external_id: Some(s.short_id),
                score: s.score,
                comments_count: s.comment_count,
            }
        })
        .collect())
}

#[async_trait]
impl FeedFetcher for LobstersFetcher {
    fn describe(&self) -> String {
        format!("lobsters {}", self.url)
    }

    async fn fetch(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
    ) -> Result<FetchOutcome, FeedError> {
        match http
            .get(&self.url, &req.validators, Some("application/json"))
            .await?
        {
            Conditional::NotModified => Ok(FetchOutcome::NotModified),
            Conditional::Fresh(body) => Ok(FetchOutcome::Fetched {
                items: parse_lobsters(&body.body, req.max_items)?,
                validators: body.validators,
                note: None,
            }),
        }
    }
}
