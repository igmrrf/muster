//! dev.to (Forem) articles API (`/api/articles?top=N&per_page=N`, `?tag=`, `/api/articles/latest`).

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, parse_json, parse_ts};
use crate::error::FeedError;
use crate::http::{Conditional, HttpClient};

/// dev.to article list fetcher.
#[derive(Debug, Clone)]
pub struct DevtoFetcher {
    /// Resolved URL without `per_page`.
    pub url: String,
}

impl DevtoFetcher {
    /// URL for `top`, `latest` or `tag/<tag>` against `base` (e.g. `https://dev.to`).
    pub fn list_url(base: &str, list: &str) -> Result<String, FeedError> {
        let base = base.trim_end_matches('/');
        match list {
            "top" => Ok(format!("{base}/api/articles?top=7")),
            "latest" => Ok(format!("{base}/api/articles/latest?page=1")),
            other => match other.strip_prefix("tag/") {
                Some(tag) if !tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric()) => {
                    Ok(format!("{base}/api/articles?top=7&tag={tag}"))
                }
                _ => Err(FeedError::Config(format!(
                    "unknown dev.to list `devto:{other}` (expected devto:top, devto:latest or devto:tag/<tag>)"
                ))),
            },
        }
    }
}

#[derive(Debug, Deserialize)]
struct Article {
    id: i64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    url: String,
    #[serde(default)]
    canonical_url: Option<String>,
    #[serde(default)]
    comments_count: Option<i64>,
    #[serde(default)]
    positive_reactions_count: Option<i64>,
    #[serde(default)]
    published_at: Option<String>,
    /// An array in list responses (a comma-separated string in some endpoints).
    #[serde(default)]
    tag_list: Value,
    #[serde(default)]
    user: Option<User>,
}

#[derive(Debug, Deserialize)]
struct User {
    #[serde(default)]
    username: Option<String>,
}

/// Parse a dev.to article list.
pub fn parse_devto(body: &[u8], max_items: usize) -> Result<Vec<FetchedItem>, FeedError> {
    let articles: Vec<Article> = parse_json(body, "dev.to")?;
    Ok(articles
        .into_iter()
        .take(max_items)
        .map(|a| {
            let tags = match &a.tag_list {
                Value::Array(v) => v
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                Value::String(s) => s
                    .split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
                    .collect(),
                _ => Vec::new(),
            };
            FetchedItem {
                // Cross-posts link to the original article so they dedupe with other sources.
                url: Some(
                    a.canonical_url
                        .clone()
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| a.url.clone()),
                ),
                discussion_url: Some(a.url),
                title: a.title,
                author: a.user.and_then(|u| u.username),
                published_at: a.published_at.as_deref().and_then(parse_ts),
                summary: a.description,
                tags,
                external_id: Some(a.id.to_string()),
                score: a.positive_reactions_count,
                comments_count: a.comments_count,
            }
        })
        .collect())
}

#[async_trait]
impl FeedFetcher for DevtoFetcher {
    fn describe(&self) -> String {
        format!("devto {}", self.url)
    }

    async fn fetch(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
    ) -> Result<FetchOutcome, FeedError> {
        let url = format!("{}&per_page={}", self.url, req.max_items.max(1));
        match http
            .get(&url, &req.validators, Some("application/json"))
            .await?
        {
            Conditional::NotModified => Ok(FetchOutcome::NotModified),
            Conditional::Fresh(body) => Ok(FetchOutcome::Fetched {
                items: parse_devto(&body.body, req.max_items)?,
                validators: body.validators,
                note: None,
            }),
        }
    }
}
