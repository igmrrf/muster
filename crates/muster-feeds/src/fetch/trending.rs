//! GitHub Trending. There is no official API: the HTML page is scraped (rows are
//! `article.Box-row`) behind the [`TrendingScraper`] trait so a markup change only breaks that
//! implementation, which is pinned by a snapshot fixture test. When the page cannot be fetched or
//! parsed, the fetcher falls back to the Search API (`q=created:>{date}&sort=stars&order=desc`),
//! which is "new and starred" rather than true trending; the outcome note says so.

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use scraper::{ElementRef, Html, Selector};
use serde::Deserialize;

use super::{FeedFetcher, FetchOutcome, FetchRequest, FetchedItem, parse_json, parse_ts};
use crate::error::FeedError;
use crate::fetch::Validators;
use crate::http::{Conditional, HttpClient};

/// Canonical GitHub web origin for repository URLs (independent of endpoint overrides, so repos
/// dedupe against HN / Lobsters links).
pub const GITHUB_ORIGIN: &str = "https://github.com";

/// One trending repository row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrendingRepo {
    /// `owner/repo`.
    pub full_name: String,
    pub description: Option<String>,
    pub language: Option<String>,
    pub stars: Option<i64>,
    /// "N stars today / this week / this month".
    pub stars_period: Option<i64>,
}

/// Extracts trending rows from the Trending page HTML.
pub trait TrendingScraper: Send + Sync {
    /// Parse rows; an error (or zero rows) means the markup is not what we expect.
    fn parse(&self, html: &str) -> Result<Vec<TrendingRepo>, FeedError>;
}

/// The `article.Box-row` scraper for the current github.com markup.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoxRowScraper;

fn sel(css: &str) -> Selector {
    // Selectors are compile-time constants; a parse failure is a programming error caught by tests.
    Selector::parse(css).unwrap_or_else(|_| Selector::parse("*").expect("universal selector"))
}

fn text_of(el: ElementRef<'_>) -> String {
    el.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_count(raw: &str) -> Option<i64> {
    let digits: String = raw
        .split_whitespace()
        .next()?
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

impl TrendingScraper for BoxRowScraper {
    fn parse(&self, html: &str) -> Result<Vec<TrendingRepo>, FeedError> {
        let doc = Html::parse_document(html);
        let row_sel = sel("article.Box-row");
        let link_sel = sel("h2 a[href]");
        let desc_sel = sel("p");
        let lang_sel = sel("[itemprop=\"programmingLanguage\"]");
        let stars_sel = sel("a[href$=\"/stargazers\"]");
        let period_sel = sel("span.float-sm-right");
        let mut out = Vec::new();
        for row in doc.select(&row_sel) {
            let Some(href) = row
                .select(&link_sel)
                .next()
                .and_then(|a| a.value().attr("href"))
            else {
                continue;
            };
            let full_name = href.trim().trim_matches('/').to_owned();
            if full_name.split('/').count() != 2 || full_name.contains(char::is_whitespace) {
                continue;
            }
            out.push(TrendingRepo {
                full_name,
                description: row
                    .select(&desc_sel)
                    .next()
                    .map(text_of)
                    .filter(|d| !d.is_empty()),
                language: row
                    .select(&lang_sel)
                    .next()
                    .map(text_of)
                    .filter(|l| !l.is_empty()),
                stars: row
                    .select(&stars_sel)
                    .next()
                    .and_then(|a| parse_count(&text_of(a))),
                stars_period: row
                    .select(&period_sel)
                    .next()
                    .and_then(|s| parse_count(&text_of(s))),
            });
        }
        if out.is_empty() {
            return Err(FeedError::Markup(
                "no `article.Box-row` repositories found on the GitHub Trending page".into(),
            ));
        }
        Ok(out)
    }
}

fn repo_item(repo: TrendingRepo, score: Option<i64>, published: Option<Timestamp>) -> FetchedItem {
    FetchedItem {
        url: Some(format!("{GITHUB_ORIGIN}/{}", repo.full_name)),
        discussion_url: None,
        title: repo.full_name.clone(),
        author: repo.full_name.split('/').next().map(str::to_owned),
        published_at: published,
        summary: repo.description,
        tags: repo
            .language
            .map(|l| vec![l.to_lowercase()])
            .unwrap_or_default(),
        external_id: Some(repo.full_name),
        score,
        comments_count: None,
    }
}

/// GitHub Trending fetcher.
pub struct TrendingFetcher {
    /// Trending page URL (`{web}/trending[/{lang}]?since=…`).
    pub page_url: String,
    /// Search API base for the fallback (`https://api.github.com`).
    pub api_base: String,
    pub language: Option<String>,
    /// `daily`, `weekly` or `monthly`.
    pub since: String,
    pub scraper: Box<dyn TrendingScraper>,
}

impl TrendingFetcher {
    /// Trending page URL against `web_base`.
    #[must_use]
    pub fn page_url(web_base: &str, language: Option<&str>, since: &str) -> String {
        let base = web_base.trim_end_matches('/');
        match language {
            Some(lang) => format!("{base}/trending/{lang}?since={since}"),
            None => format!("{base}/trending?since={since}"),
        }
    }

    /// Search API fallback URL for "created in the window, most stars".
    #[must_use]
    pub fn fallback_url(&self, now: Timestamp, max_items: usize) -> String {
        let days = match self.since.as_str() {
            "weekly" => 7,
            "monthly" => 30,
            _ => 1,
        };
        let date = (now - SignedDuration::from_hours(24 * days))
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let mut q = format!("created:>{date}");
        if let Some(lang) = &self.language {
            q.push_str(&format!("+language:{lang}"));
        }
        format!(
            "{}/search/repositories?q={q}&sort=stars&order=desc&per_page={}",
            self.api_base.trim_end_matches('/'),
            max_items.clamp(1, 100)
        )
    }

    async fn fallback(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
        why: &FeedError,
    ) -> Result<FetchOutcome, FeedError> {
        let url = self.fallback_url(Timestamp::now(), req.max_items);
        let body = match http
            .get(
                &url,
                &Validators::default(),
                Some("application/vnd.github+json"),
            )
            .await?
        {
            Conditional::Fresh(b) => b,
            Conditional::NotModified => return Ok(FetchOutcome::NotModified),
        };
        Ok(FetchOutcome::Fetched {
            items: parse_search(&body.body, req.max_items)?,
            // Validators belong to the Trending page, not the fallback: keep the stored ones.
            validators: req.validators.clone(),
            note: Some(format!(
                "Trending page unavailable ({why}); used GitHub Search API fallback (new and starred)"
            )),
        })
    }
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    items: Vec<SearchRepo>,
}

#[derive(Debug, Deserialize)]
struct SearchRepo {
    full_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    stargazers_count: Option<i64>,
    #[serde(default)]
    created_at: Option<String>,
}

/// Parse a GitHub Search API repositories response.
pub fn parse_search(body: &[u8], max_items: usize) -> Result<Vec<FetchedItem>, FeedError> {
    let resp: SearchResponse = parse_json(body, "github search")?;
    Ok(resp
        .items
        .into_iter()
        .take(max_items)
        .map(|r| {
            let published = r.created_at.as_deref().and_then(parse_ts);
            let stars = r.stargazers_count;
            repo_item(
                TrendingRepo {
                    full_name: r.full_name,
                    description: r.description,
                    language: r.language,
                    stars,
                    stars_period: None,
                },
                stars,
                published,
            )
        })
        .collect())
}

#[async_trait]
impl FeedFetcher for TrendingFetcher {
    fn describe(&self) -> String {
        format!("github_trending {}", self.page_url)
    }

    async fn fetch(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
    ) -> Result<FetchOutcome, FeedError> {
        let page = match http
            .get(&self.page_url, &req.validators, Some("text/html"))
            .await
        {
            Ok(Conditional::NotModified) => return Ok(FetchOutcome::NotModified),
            Ok(Conditional::Fresh(body)) => body,
            Err(err) => return self.fallback_or_combined(http, req, err).await,
        };
        let html = String::from_utf8_lossy(&page.body);
        match self.scraper.parse(&html) {
            Ok(repos) => Ok(FetchOutcome::Fetched {
                items: repos
                    .into_iter()
                    .take(req.max_items)
                    .map(|r| {
                        let score = r.stars_period.or(r.stars);
                        repo_item(r, score, None)
                    })
                    .collect(),
                validators: page.validators,
                note: None,
            }),
            Err(err) => self.fallback_or_combined(http, req, err).await,
        }
    }
}

impl TrendingFetcher {
    /// Try the Search API fallback; when it also fails, keep the scrape failure visible.
    async fn fallback_or_combined(
        &self,
        http: &HttpClient,
        req: &FetchRequest,
        err: FeedError,
    ) -> Result<FetchOutcome, FeedError> {
        match self.fallback(http, req, &err).await {
            Ok(outcome) => Ok(outcome),
            Err(fallback_err) if err.is_network() => Err(fallback_err),
            Err(fallback_err) => Err(FeedError::Markup(format!(
                "{err}; Search API fallback also failed: {fallback_err}"
            ))),
        }
    }
}
