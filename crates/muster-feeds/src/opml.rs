//! OPML import / export (SPEC §7.3). Both operate on `feeds.toml`: import appends new feeds to
//! `[[custom]]` (comment-preserving), export lists every RSS/Atom feed the config describes
//! (`oss_news`, `custom`, watched `releases.atom`, enabled arXiv categories). JSON aggregators
//! (HN, Lobsters, dev.to, GitHub Trending) have no feed URL and are not exported.

use std::collections::HashSet;

use muster_core::FeedsConfig;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::canonical::host_of;
use crate::error::FeedError;
use crate::sources::Endpoints;

/// One feed outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpmlOutline {
    pub title: String,
    pub xml_url: String,
    pub html_url: Option<String>,
}

fn attr(e: &BytesStart<'_>, name: &str) -> Result<Option<String>, FeedError> {
    for a in e.attributes() {
        let a = a.map_err(|err| FeedError::Opml(format!("bad attribute: {err}")))?;
        if a.key.as_ref().eq_ignore_ascii_case(name) {
            let v = a
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|err| FeedError::Opml(format!("bad attribute value: {err}")))?;
            return Ok(Some(v.trim().to_owned()));
        }
    }
    Ok(None)
}

/// Parse an OPML document into feed outlines (nested folders are flattened). Outlines without an
/// `xmlUrl` are folders and are skipped; a non-http(s) `xmlUrl` is rejected.
pub fn parse_opml(text: &str) -> Result<Vec<OpmlOutline>, FeedError> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut saw_opml = false;
    let mut saw_body = false;
    let mut depth = 0usize;
    let mut out = Vec::new();
    loop {
        let event = reader.read_event().map_err(|e| {
            FeedError::Opml(format!(
                "malformed XML at byte {}: {e}",
                reader.buffer_position()
            ))
        })?;
        let (start, empty) = match &event {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                (None, false)
            }
            Event::Eof => break,
            _ => (None, false),
        };
        let Some(e) = start else { continue };
        let name = e.local_name();
        let name = name.as_ref().to_ascii_lowercase();
        if depth == 0 && name != "opml" {
            return Err(FeedError::Opml(format!(
                "root element is <{name}>, expected <opml>"
            )));
        }
        match name.as_str() {
            "opml" => saw_opml = true,
            "body" => saw_body = true,
            "outline" => {
                if let Some(xml_url) = attr(&e, "xmlUrl")?.filter(|u| !u.is_empty()) {
                    let parsed = url::Url::parse(&xml_url)
                        .ok()
                        .filter(|u| matches!(u.scheme(), "http" | "https"));
                    if parsed.is_none() {
                        return Err(FeedError::Opml(format!(
                            "outline xmlUrl `{xml_url}` is not an http(s) URL"
                        )));
                    }
                    let title = attr(&e, "text")?
                        .filter(|t| !t.is_empty())
                        .or(attr(&e, "title")?.filter(|t| !t.is_empty()))
                        .or_else(|| host_of(&xml_url))
                        .unwrap_or_else(|| xml_url.clone());
                    out.push(OpmlOutline {
                        title,
                        html_url: attr(&e, "htmlUrl")?.filter(|u| !u.is_empty()),
                        xml_url,
                    });
                }
            }
            _ => {}
        }
        if !empty {
            depth += 1;
        }
    }
    if !saw_opml {
        return Err(FeedError::Opml("no <opml> root element".into()));
    }
    if depth > 0 {
        return Err(FeedError::Opml(
            "unexpected end of document (unclosed elements)".into(),
        ));
    }
    if !saw_body {
        return Err(FeedError::Opml("missing <body> element".into()));
    }
    Ok(out)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Render an OPML 2.0 document.
#[must_use]
pub fn render_opml(title: &str, outlines: &[OpmlOutline]) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n");
    out.push_str(&format!(
        "  <head>\n    <title>{}</title>\n  </head>\n  <body>\n",
        xml_escape(title)
    ));
    for o in outlines {
        out.push_str(&format!(
            "    <outline type=\"rss\" text=\"{0}\" title=\"{0}\" xmlUrl=\"{1}\"",
            xml_escape(&o.title),
            xml_escape(&o.xml_url)
        ));
        if let Some(h) = &o.html_url {
            out.push_str(&format!(" htmlUrl=\"{}\"", xml_escape(h)));
        }
        out.push_str("/>\n");
    }
    out.push_str("  </body>\n</opml>\n");
    out
}

/// Every feed URL described by `cfg` (enabled or not), for OPML export.
#[must_use]
pub fn config_outlines(cfg: &FeedsConfig) -> Vec<OpmlOutline> {
    let ep = Endpoints::from_config(&cfg.endpoints);
    let mut out: Vec<OpmlOutline> = cfg
        .oss_news
        .iter()
        .chain(&cfg.custom)
        .map(|s| OpmlOutline {
            title: if s.name.trim().is_empty() {
                host_of(&s.url).unwrap_or_else(|| s.url.clone())
            } else {
                s.name.trim().to_owned()
            },
            xml_url: s.url.trim().to_owned(),
            html_url: None,
        })
        .collect();
    for repo in &cfg.releases {
        let repo = repo.trim();
        out.push(OpmlOutline {
            title: format!("{repo} releases"),
            xml_url: format!("{}/{repo}/releases.atom", ep.github_web),
            html_url: Some(format!("{}/{repo}/releases", ep.github_web)),
        });
    }
    if cfg.arxiv_enabled {
        for cat in &cfg.arxiv_categories {
            out.push(OpmlOutline {
                title: format!("arXiv {cat}"),
                xml_url: format!("{}/rss/{cat}", ep.arxiv),
                html_url: None,
            });
        }
    }
    out
}

/// Outcome of [`import_into_config`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<OpmlOutline>,
    /// Outlines whose URL the config already polls (any section, canonical URL match) or repeated.
    pub skipped: Vec<OpmlOutline>,
}

/// Append `outlines` that are not already configured to `[[custom]]` in `existing` feeds.toml text
/// (comments and formatting preserved). Returns the new text and what was added / skipped.
pub fn import_into_config(
    existing: &str,
    outlines: &[OpmlOutline],
) -> Result<(String, ImportReport), FeedError> {
    let mut doc: DocumentMut = existing
        .parse()
        .map_err(|e| FeedError::Config(format!("cannot parse feeds.toml: {e}")))?;
    let key = crate::sources::url_identity;
    let mut known: HashSet<String> = HashSet::new();
    for section in ["oss_news", "custom"] {
        if let Some(tables) = doc.get(section).and_then(Item::as_array_of_tables) {
            for t in tables {
                if let Some(u) = t.get("url").and_then(Item::as_str) {
                    known.insert(key(u));
                }
            }
        }
    }
    // Every URL the config already resolves to, not just the RSS sections: watched `releases`
    // (releases.atom), enabled arXiv categories and the aggregator / trending endpoints. Without
    // this, re-importing our own `feed export` duplicated those URLs into `[[custom]]`.
    if let Ok(cfg) = FeedsConfig::parse_toml(existing, "feeds.toml") {
        known.extend(config_outlines(&cfg).iter().map(|o| key(&o.xml_url)));
        if let Ok(specs) = crate::sources::source_specs(&cfg) {
            known.extend(specs.iter().map(|s| key(&s.url)));
        }
    }
    let mut report = ImportReport::default();
    for o in outlines {
        if !known.insert(key(&o.xml_url)) {
            report.skipped.push(o.clone());
            continue;
        }
        let mut t = Table::new();
        t["name"] = value(o.title.as_str());
        t["url"] = value(o.xml_url.as_str());
        t["enabled"] = value(true);
        crate::config_sync::push_table(&mut doc, "custom", t)?;
        report.added.push(o.clone());
    }
    Ok((doc.to_string(), report))
}

/// Remove the `[[custom]]` feeds whose URL matches one of `urls` (canonical URL match) from
/// `existing` feeds.toml text, keeping every other comment and entry. The inverse of
/// [`import_into_config`], for removing a source from a library caller (the TUI source list).
/// Returns the new text and the removed entries. The comment above the first `[[custom]]` header
/// is kept (see [`crate::config_sync::remove_tables`]).
pub fn remove_from_config(
    existing: &str,
    urls: &[&str],
) -> Result<(String, Vec<OpmlOutline>), FeedError> {
    let mut doc: DocumentMut = existing
        .parse()
        .map_err(|e| FeedError::Config(format!("cannot parse feeds.toml: {e}")))?;
    let key = crate::sources::url_identity;
    let wanted: HashSet<String> = urls.iter().map(|u| key(u)).collect();
    let mut indices = Vec::new();
    let mut removed = Vec::new();
    if let Some(tables) = doc.get("custom").and_then(Item::as_array_of_tables) {
        for (idx, t) in tables.iter().enumerate() {
            let Some(url) = t.get("url").and_then(Item::as_str) else {
                continue;
            };
            if wanted.contains(&key(url)) {
                indices.push(idx);
                removed.push(OpmlOutline {
                    title: t
                        .get("name")
                        .and_then(Item::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    xml_url: url.trim().to_owned(),
                    html_url: None,
                });
            }
        }
    }
    crate::config_sync::remove_tables(&mut doc, "custom", &indices)?;
    Ok((doc.to_string(), removed))
}
