//! Canonical URLs for cross-source deduplication (SPEC §7.3).
//!
//! Rules: lowercase the host, strip a leading `www.`, upgrade `http` to `https` (loopback hosts,
//! which rarely serve TLS, normalise to `http` instead so the reader can open them), drop the
//! `#fragment` and a trailing `/`, drop default ports, and strip only an explicit tracking-parameter
//! denylist (`utm_*`, `ref`, `source`, `fbclid`, `gclid`, `mc_cid`, `mc_eid`, `igshid`, `si`).
//! Every other query parameter (YouTube `?v=`, HN `?id=`, ...) is kept in its original order.
//! There is no fuzzy title matching.

use url::Url;

use crate::error::FeedError;

/// Tracking parameters removed during canonicalisation (plus any `utm_*`).
pub const TRACKING_PARAMS: &[&str] = &[
    "ref", "source", "fbclid", "gclid", "mc_cid", "mc_eid", "igshid", "si",
];

fn is_tracking(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("utm_") || TRACKING_PARAMS.contains(&lower.as_str())
}

/// Canonicalise an absolute `http(s)` URL.
pub fn canonicalize_url(raw: &str) -> Result<String, FeedError> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed).map_err(|_| FeedError::InvalidUrl(trimmed.to_owned()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FeedError::InvalidUrl(trimmed.to_owned()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| FeedError::InvalidUrl(trimmed.to_owned()))?
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    let port = url.port().filter(|p| *p != 80 && *p != 443);
    let path = url.path().trim_end_matches('/').to_owned();
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_tracking(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    // Scheme variants still collide; loopback hosts normalise to `http` instead of `https`.
    let scheme = if is_loopback(&url) { "http" } else { "https" };
    let mut out = format!("{scheme}://{host}");
    if let Some(port) = port {
        out.push_str(&format!(":{port}"));
    }
    out.push_str(&path);
    if !kept.is_empty() {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &kept {
            ser.append_pair(k, v);
        }
        out.push('?');
        out.push_str(&ser.finish());
    }
    Ok(out)
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Lowercased host without `www.` (used for domain badges and domain mutes).
#[must_use]
pub fn host_of(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts_normalise_to_plain_http() {
        assert_eq!(
            canonicalize_url("http://127.0.0.1:8080/a/?utm_source=x").unwrap(),
            "http://127.0.0.1:8080/a"
        );
        assert_eq!(
            canonicalize_url("http://LOCALHOST:9000/post#x").unwrap(),
            "http://localhost:9000/post"
        );
        assert_eq!(
            canonicalize_url("http://[::1]:9000/p").unwrap(),
            "http://[::1]:9000/p"
        );
        assert_eq!(
            canonicalize_url("https://127.0.0.1/p").unwrap(),
            "http://127.0.0.1/p",
            "scheme variants of a loopback URL still collide"
        );
        assert_eq!(
            canonicalize_url("http://localhost.example.com/p").unwrap(),
            "https://localhost.example.com/p"
        );
    }

    #[test]
    fn canonical_url_table() {
        let cases = [
            // host case, www., http->https, trailing slash, fragment
            (
                "http://WWW.GitHub.com/acme/widget/",
                "https://github.com/acme/widget",
            ),
            (
                "https://github.com/acme/widget#readme",
                "https://github.com/acme/widget",
            ),
            (
                "https://github.com/acme/widget",
                "https://github.com/acme/widget",
            ),
            // tracking denylist stripped, meaningful params kept in order
            (
                "https://example.com/post?utm_source=hn&utm_medium=x&id=7&ref=top",
                "https://example.com/post?id=7",
            ),
            (
                "https://www.youtube.com/watch?v=abc123&si=track&feature=share",
                "https://youtube.com/watch?v=abc123&feature=share",
            ),
            (
                "https://news.ycombinator.com/item?id=4242",
                "https://news.ycombinator.com/item?id=4242",
            ),
            (
                "https://example.com/a?fbclid=1&gclid=2&mc_cid=3&mc_eid=4&igshid=5&source=rss",
                "https://example.com/a",
            ),
            ("https://example.com/?UTM_Campaign=x", "https://example.com"),
            ("https://example.com:443/x/", "https://example.com/x"),
            ("http://example.com:8080/x", "https://example.com:8080/x"),
            // path case is preserved (only the host is case-insensitive)
            (
                "https://Example.com/CaseSensitive",
                "https://example.com/CaseSensitive",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(canonicalize_url(input).unwrap(), want, "input: {input}");
        }
    }

    #[test]
    fn same_repo_from_three_sources_collides() {
        let hn = canonicalize_url("https://github.com/acme/widget").unwrap();
        let lobsters =
            canonicalize_url("http://www.github.com/acme/widget/?utm_source=lobsters").unwrap();
        let trending = canonicalize_url("https://github.com/acme/widget#start").unwrap();
        assert_eq!(hn, lobsters);
        assert_eq!(hn, trending);
        // ...but different query ids never collide.
        assert_ne!(
            canonicalize_url("https://news.ycombinator.com/item?id=1").unwrap(),
            canonicalize_url("https://news.ycombinator.com/item?id=2").unwrap()
        );
    }

    #[test]
    fn rejects_non_http_and_relative() {
        assert!(canonicalize_url("ftp://example.com/x").is_err());
        assert!(canonicalize_url("/relative/path").is_err());
        assert!(canonicalize_url("").is_err());
        assert_eq!(
            host_of("https://www.Blog.Example.com/x").as_deref(),
            Some("blog.example.com")
        );
    }
}
