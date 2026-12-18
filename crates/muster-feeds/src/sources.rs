//! `feeds.toml` entries → SQLite source specs, fetcher construction, and source lookup.
//!
//! Source keys (stable identities shared by SQLite, mutes and the CLI):
//!
//! | `feeds.toml` | key | fetcher |
//! |---|---|---|
//! | `aggregators = ["hn:top"]` (`hn:show`, `hn:ask`, `hn:new`) | `hn:top` | `hn` |
//! | `"lobsters:hottest"` (`lobsters:newest`, `lobsters:tag/<tag>`) | `lobsters:hottest` | `lobsters` |
//! | `"devto:top"` (`devto:latest`, `devto:tag/<tag>`) | `devto:top` | `devto` |
//! | `[github_trending]` | `github_trending:daily` or `github_trending:<lang>:daily` | `github_trending` |
//! | `[[oss_news]]` / `[[custom]]` | `rss:<url>` | `rss` |
//! | `releases = ["owner/repo"]` | `releases:owner/repo` | `releases` |
//! | `arxiv_enabled` + `arxiv_categories` | `arxiv:cs.AI` | `arxiv` |

use muster_core::FeedsConfig;
use muster_core::config::FeedEndpoints;
use muster_store::{FeedSource, FeedSourceKind, FeedSourceSpec};

use crate::error::FeedError;
use crate::fetch::FeedFetcher;
use crate::fetch::devto::DevtoFetcher;
use crate::fetch::hn::HnFetcher;
use crate::fetch::lobsters::LobstersFetcher;
use crate::fetch::rss::{RssFetcher, RssFlavor};
use crate::fetch::trending::{BoxRowScraper, TrendingFetcher};

/// Resolved API base URLs (public defaults, overridable in `[endpoints]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub hn_algolia: String,
    pub hn_firebase: String,
    pub lobsters: String,
    pub devto: String,
    pub github_web: String,
    pub github_api: String,
    pub arxiv: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self::from_config(&FeedEndpoints::default())
    }
}

impl Endpoints {
    /// Apply `[endpoints]` overrides over the public defaults.
    #[must_use]
    pub fn from_config(cfg: &FeedEndpoints) -> Self {
        let pick = |v: &Option<String>, d: &str| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(d)
                .trim_end_matches('/')
                .to_owned()
        };
        Self {
            hn_algolia: pick(&cfg.hn_algolia, "https://hn.algolia.com"),
            hn_firebase: pick(&cfg.hn_firebase, "https://hacker-news.firebaseio.com"),
            lobsters: pick(&cfg.lobsters, "https://lobste.rs"),
            devto: pick(&cfg.devto, "https://dev.to"),
            github_web: pick(&cfg.github_web, "https://github.com"),
            github_api: pick(&cfg.github_api, "https://api.github.com"),
            arxiv: pick(&cfg.arxiv, "https://rss.arxiv.org"),
        }
    }
}

fn check_http_url(raw: &str) -> Result<String, FeedError> {
    let trimmed = raw.trim();
    match url::Url::parse(trimmed) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => {
            Ok(trimmed.to_owned())
        }
        _ => Err(FeedError::Config(format!(
            "`{trimmed}` is not an http(s) feed URL"
        ))),
    }
}

fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// Every source described by `cfg`, deduplicated by key, in file order.
pub fn source_specs(cfg: &FeedsConfig) -> Result<Vec<FeedSourceSpec>, FeedError> {
    let ep = Endpoints::from_config(&cfg.endpoints);
    let mut out: Vec<FeedSourceSpec> = Vec::new();
    let mut push = |spec: FeedSourceSpec| {
        if !out.iter().any(|s| s.key == spec.key) {
            out.push(spec);
        }
    };

    for raw in &cfg.aggregators {
        let key = raw.trim().to_lowercase();
        let (provider, list) = key.split_once(':').ok_or_else(|| {
            FeedError::Config(format!("aggregator `{raw}` must look like `hn:top`"))
        })?;
        let (name, url) = match provider {
            "hn" => (
                match list {
                    "top" => "Hacker News".to_owned(),
                    other => format!("Hacker News ({other})"),
                },
                HnFetcher::list_url(&ep.hn_algolia, list)?,
            ),
            "lobsters" => (
                match list {
                    "hottest" => "Lobsters".to_owned(),
                    other => format!("Lobsters ({other})"),
                },
                LobstersFetcher::list_url(&ep.lobsters, list)?,
            ),
            "devto" => (
                match list {
                    "top" => "dev.to".to_owned(),
                    other => format!("dev.to ({other})"),
                },
                DevtoFetcher::list_url(&ep.devto, list)?,
            ),
            other => {
                return Err(FeedError::Config(format!(
                    "unknown aggregator `{other}` in `{raw}` (expected hn, lobsters or devto)"
                )));
            }
        };
        push(FeedSourceSpec {
            key: key.clone(),
            name,
            kind: FeedSourceKind::Aggregator,
            fetcher: provider.to_owned(),
            url,
            enabled: true,
            refresh_interval_sec: None,
        });
    }

    let gt = &cfg.github_trending;
    let languages: Vec<Option<String>> = if gt.languages.is_empty() {
        vec![None]
    } else {
        gt.languages
            .iter()
            .map(|l| Some(l.trim().to_lowercase()))
            .collect()
    };
    for lang in languages {
        let (key, name) = match &lang {
            None => (
                format!("github_trending:{}", gt.since),
                "GitHub Trending".to_owned(),
            ),
            Some(l) => (
                format!("github_trending:{l}:{}", gt.since),
                format!("GitHub Trending ({l})"),
            ),
        };
        push(FeedSourceSpec {
            key,
            name,
            kind: FeedSourceKind::GithubTrending,
            fetcher: "github_trending".to_owned(),
            url: TrendingFetcher::page_url(&ep.github_web, lang.as_deref(), &gt.since),
            enabled: gt.enabled,
            refresh_interval_sec: None,
        });
    }

    for entry in cfg.oss_news.iter().chain(&cfg.custom) {
        let url = check_http_url(&entry.url)?;
        let name = if entry.name.trim().is_empty() {
            crate::canonical::host_of(&url).unwrap_or_else(|| url.clone())
        } else {
            entry.name.trim().to_owned()
        };
        push(FeedSourceSpec {
            key: format!("rss:{url}"),
            name,
            kind: FeedSourceKind::Rss,
            fetcher: "rss".to_owned(),
            url,
            enabled: entry.enabled,
            refresh_interval_sec: entry
                .refresh_minutes
                .and_then(|m| i64::try_from(m.saturating_mul(60)).ok())
                .filter(|s| *s > 0),
        });
    }

    for raw in &cfg.releases {
        let repo = raw.trim();
        if !valid_repo(repo) {
            return Err(FeedError::Config(format!(
                "releases entry `{raw}` must be `owner/repo`"
            )));
        }
        push(FeedSourceSpec {
            key: format!("releases:{}", repo.to_lowercase()),
            name: format!("{repo} releases"),
            kind: FeedSourceKind::GithubReleases,
            fetcher: "releases".to_owned(),
            url: format!("{}/{repo}/releases.atom", ep.github_web),
            enabled: true,
            refresh_interval_sec: None,
        });
    }

    if cfg.arxiv_enabled {
        for cat in &cfg.arxiv_categories {
            let cat = cat.trim();
            if cat.is_empty()
                || !cat
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            {
                return Err(FeedError::Config(format!("invalid arXiv category `{cat}`")));
            }
            push(FeedSourceSpec {
                key: format!("arxiv:{cat}"),
                name: format!("arXiv {cat}"),
                kind: FeedSourceKind::Rss,
                fetcher: "arxiv".to_owned(),
                url: format!("{}/rss/{cat}", ep.arxiv),
                enabled: true,
                refresh_interval_sec: None,
            });
        }
    }
    reject_duplicate_urls(&out)?;
    Ok(out)
}

/// `feed_sources.url` is unique, so two different keys must never resolve to the same feed (for
/// example a `[[custom]]` entry repeating a `releases` or arXiv URL). Compared canonically so a
/// `www.` / trailing-slash / `http` variant is caught too; the error names both entries.
fn reject_duplicate_urls(specs: &[FeedSourceSpec]) -> Result<(), FeedError> {
    let mut seen: std::collections::HashMap<String, &FeedSourceSpec> =
        std::collections::HashMap::new();
    for spec in specs {
        let canon = url_identity(&spec.url);
        if let Some(first) = seen.insert(canon, spec) {
            return Err(FeedError::Config(format!(
                "feed URL `{}` is configured twice (as `{}` and `{}`); remove one of the entries",
                spec.url, first.key, spec.key
            )));
        }
    }
    Ok(())
}

/// The identity used to compare feed URLs across `feeds.toml` sections and OPML imports.
#[must_use]
pub fn url_identity(raw: &str) -> String {
    crate::canonical::canonicalize_url(raw).unwrap_or_else(|_| raw.trim().to_owned())
}

/// Build the fetcher for a stored source.
pub fn build_fetcher(
    source: &FeedSource,
    endpoints: &Endpoints,
) -> Result<Box<dyn FeedFetcher>, FeedError> {
    let rest = source.key.split_once(':').map_or("", |(_, r)| r);
    Ok(match source.fetcher.as_str() {
        "hn" => Box::new(HnFetcher {
            url: source.url.clone(),
        }),
        "lobsters" => Box::new(LobstersFetcher {
            url: source.url.clone(),
        }),
        "devto" => Box::new(DevtoFetcher {
            url: source.url.clone(),
        }),
        "github_trending" => {
            let mut parts: Vec<&str> = rest.split(':').collect();
            let since = parts.pop().unwrap_or("daily").to_owned();
            let language = parts.first().map(|l| (*l).to_owned());
            Box::new(TrendingFetcher {
                page_url: source.url.clone(),
                api_base: endpoints.github_api.clone(),
                language,
                since,
                scraper: Box::new(BoxRowScraper),
            })
        }
        "releases" => Box::new(RssFetcher {
            url: source.url.clone(),
            flavor: RssFlavor::Releases {
                repo: source.name.trim_end_matches(" releases").to_owned(),
            },
        }),
        "arxiv" => Box::new(RssFetcher {
            url: source.url.clone(),
            flavor: RssFlavor::Arxiv {
                category: rest.to_owned(),
            },
        }),
        "rss" => Box::new(RssFetcher {
            url: source.url.clone(),
            flavor: RssFlavor::Generic,
        }),
        other => {
            return Err(FeedError::Config(format!(
                "unknown fetcher `{other}` for `{}`",
                source.key
            )));
        }
    })
}

/// Short badge label for a source (`HN`, `Lobsters`, `GH Trending`, `dev.to`, or the feed name).
#[must_use]
pub fn source_label(fetcher: &str, name: &str) -> String {
    match fetcher {
        "hn" => "HN".to_owned(),
        "lobsters" => "Lobsters".to_owned(),
        "devto" => "dev.to".to_owned(),
        "github_trending" => "GH Trending".to_owned(),
        "arxiv" => "arXiv".to_owned(),
        _ => name.to_owned(),
    }
}

/// Sources selected by a CLI filter: an exact key (`hn:top`), a provider (`hn`, `rss`,
/// `releases`), or a display name (case-insensitive). `Err` carries the closest suggestion.
pub fn resolve_source_filter<'a>(
    sources: &'a [FeedSource],
    needle: &str,
) -> Result<Vec<&'a FeedSource>, Option<String>> {
    let n = needle.trim().to_lowercase();
    let by_key: Vec<&FeedSource> = sources
        .iter()
        .filter(|s| s.key.to_lowercase() == n)
        .collect();
    if !by_key.is_empty() {
        return Ok(by_key);
    }
    let by_provider: Vec<&FeedSource> = sources
        .iter()
        .filter(|s| s.fetcher == n || s.key.split(':').next().is_some_and(|p| p == n))
        .collect();
    if !by_provider.is_empty() {
        return Ok(by_provider);
    }
    let by_name: Vec<&FeedSource> = sources
        .iter()
        .filter(|s| s.name.to_lowercase() == n)
        .collect();
    if !by_name.is_empty() {
        return Ok(by_name);
    }
    let suggestion = sources
        .iter()
        .flat_map(|s| [s.key.clone(), s.fetcher.clone(), s.name.clone()])
        .filter(|c| {
            let c = c.to_lowercase();
            c.starts_with(&n) || n.starts_with(&c) || c.contains(&n)
        })
        .min_by_key(String::len);
    Err(suggestion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_yields_public_presets() {
        let specs = source_specs(&FeedsConfig::default()).unwrap();
        let keys: Vec<&str> = specs.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(
            &keys[..4],
            &[
                "hn:top",
                "lobsters:hottest",
                "devto:top",
                "github_trending:daily"
            ]
        );
        assert_eq!(
            specs.len(),
            4 + 6,
            "4 aggregators/trending + 6 oss_news feeds"
        );
        assert!(specs.iter().all(|s| s.url.starts_with("https://")));
        assert_eq!(
            specs[0].url,
            "https://hn.algolia.com/api/v1/search?tags=front_page"
        );
        assert_eq!(specs[1].url, "https://lobste.rs/hottest.json");
        assert_eq!(specs[3].url, "https://github.com/trending?since=daily");
        assert!(
            !keys.iter().any(|k| k.starts_with("arxiv:")),
            "arxiv is opt-in"
        );
    }

    #[test]
    fn endpoints_releases_arxiv_and_validation() {
        let mut cfg = FeedsConfig::default();
        cfg.endpoints.lobsters = Some("http://127.0.0.1:9/".into());
        cfg.endpoints.github_web = Some("http://127.0.0.1:9".into());
        cfg.releases = vec!["acme/widget".into()];
        cfg.arxiv_enabled = true;
        cfg.aggregators.push("lobsters:tag/rust".into());
        let specs = source_specs(&cfg).unwrap();
        let get = |k: &str| specs.iter().find(|s| s.key == k).unwrap();
        assert_eq!(
            get("lobsters:hottest").url,
            "http://127.0.0.1:9/hottest.json"
        );
        assert_eq!(
            get("lobsters:tag/rust").url,
            "http://127.0.0.1:9/t/rust.json"
        );
        assert_eq!(
            get("releases:acme/widget").url,
            "http://127.0.0.1:9/acme/widget/releases.atom"
        );
        assert_eq!(get("arxiv:cs.AI").url, "https://rss.arxiv.org/rss/cs.AI");

        for bad in [
            |c: &mut FeedsConfig| c.aggregators = vec!["reddit:top".into()],
            |c: &mut FeedsConfig| c.aggregators = vec!["hn".into()],
            |c: &mut FeedsConfig| c.aggregators = vec!["hn:jobs".into()],
            |c: &mut FeedsConfig| c.releases = vec!["not a repo".into()],
            |c: &mut FeedsConfig| {
                c.custom = vec![muster_core::config::FeedSourceConfig::new("x", "ftp://x")]
            },
        ] {
            let mut c = FeedsConfig::default();
            bad(&mut c);
            assert!(matches!(source_specs(&c), Err(FeedError::Config(_))));
        }
    }

    #[test]
    fn two_entries_resolving_to_one_url_are_a_config_error() {
        use muster_core::config::FeedSourceConfig;
        // A [[custom]] entry repeating the releases.atom URL (what a naive OPML re-import did).
        let cfg = FeedsConfig {
            releases: vec!["acme/widget".into()],
            custom: vec![FeedSourceConfig::new(
                "acme/widget releases",
                "https://github.com/acme/widget/releases.atom",
            )],
            ..FeedsConfig::default()
        };
        let err = source_specs(&cfg).unwrap_err().to_string();
        assert!(err.contains("configured twice"), "{err}");
        assert!(
            err.contains("rss:https://github.com/acme/widget/releases.atom"),
            "{err}"
        );
        assert!(err.contains("releases:acme/widget"), "{err}");

        // Same for arXiv, and for a canonical (www. / trailing slash) variant of an oss_news URL.
        let cfg = FeedsConfig {
            arxiv_enabled: true,
            custom: vec![FeedSourceConfig::new(
                "arXiv",
                "https://rss.arxiv.org/rss/cs.AI",
            )],
            ..FeedsConfig::default()
        };
        assert!(matches!(source_specs(&cfg), Err(FeedError::Config(_))));
        let first = FeedsConfig::default().oss_news[0].url.clone();
        let variant = first.replacen("https://", "http://www.", 1) + "/";
        let cfg = FeedsConfig {
            custom: vec![FeedSourceConfig::new("dup", variant)],
            ..FeedsConfig::default()
        };
        assert!(matches!(source_specs(&cfg), Err(FeedError::Config(_))));

        // The exact same `rss:` entry in oss_news and custom is still one source (same key).
        let cfg = FeedsConfig {
            custom: vec![FeedSourceConfig::new("same", first)],
            ..FeedsConfig::default()
        };
        assert_eq!(source_specs(&cfg).unwrap().len(), 4 + 6);
    }
}
