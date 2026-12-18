//! Generic RSS / Atom / JSON Feed via `feed-rs`, also used for GitHub `releases.atom` (watched
//! repositories) and the opt-in arXiv RSS preset.

use super::{FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, plain_text};
use crate::error::FeedError;
use crate::http::{Conditional, HttpClient};
use async_trait::async_trait;

/// Flavour of a feed-rs source (affects titles and tags only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RssFlavor {
    /// Plain blog / news feed.
    Generic,
    /// `github.com/{owner}/{repo}/releases.atom`: titles are prefixed with the repo.
    Releases { repo: String },
    /// arXiv category feed: the category is added as a tag.
    Arxiv { category: String },
}

/// feed-rs based fetcher.
#[derive(Debug, Clone)]
pub struct RssFetcher {
    pub url: String,
    pub flavor: RssFlavor,
}

const ACCEPT_FEEDS: &str = "application/rss+xml, application/atom+xml, application/feed+json, application/json;q=0.9, application/xml;q=0.8, text/xml;q=0.8, */*;q=0.5";

/// Parse any feed-rs supported document into items.
pub fn parse_feed(
    body: &[u8],
    flavor: &RssFlavor,
    max_items: usize,
) -> Result<Vec<FetchedItem>, FeedError> {
    let feed = feed_rs::parser::parse(body).map_err(|e| FeedError::Parse(format!("feed: {e}")))?;
    Ok(feed
        .entries
        .into_iter()
        .take(max_items)
        .filter_map(|entry| {
            let link = entry
                .links
                .iter()
                .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
                .or_else(|| entry.links.first())
                .map(|l| l.href.clone());
            let title = entry.title.map(|t| plain_text(&t.content, 300))?;
            let mut tags: Vec<String> = entry
                .categories
                .iter()
                .map(|c| c.label.clone().unwrap_or_else(|| c.term.clone()))
                .collect();
            let title = match flavor {
                RssFlavor::Generic => title,
                RssFlavor::Releases { repo } => {
                    tags.push("release".to_owned());
                    format!("{repo} {title}")
                }
                RssFlavor::Arxiv { category } => {
                    tags.push(category.clone());
                    title
                }
            };
            let summary = entry
                .summary
                .map(|s| plain_text(&s.content, 400))
                .or_else(|| {
                    entry
                        .content
                        .and_then(|c| c.body)
                        .map(|b| plain_text(&b, 400))
                });
            Some(FetchedItem {
                url: link,
                discussion_url: None,
                title,
                author: entry.authors.first().and_then(|a| a.name.clone()),
                published_at: entry.published.or(entry.updated).map(|z| z.timestamp()),
                summary,
                tags,
                external_id: Some(entry.id),
                score: None,
                comments_count: None,
            })
        })
        .collect())
}

#[async_trait]
impl FeedFetcher for RssFetcher {
    fn describe(&self) -> String {
        format!("feed {}", self.url)
    }

    async fn fetch(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
    ) -> Result<FetchOutcome, FeedError> {
        match http
            .get(&self.url, &req.validators, Some(ACCEPT_FEEDS))
            .await?
        {
            Conditional::NotModified => Ok(FetchOutcome::NotModified),
            Conditional::Fresh(body) => Ok(FetchOutcome::Fetched {
                items: parse_feed(&body.body, &self.flavor, req.max_items)?,
                validators: body.validators,
                note: None,
            }),
        }
    }
}
