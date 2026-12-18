//! Lazy article readability extraction for the Feeds reader preview (SPEC §7.3).
//!
//! An article is fetched only when the user opens it (never prefetched), reduced to its main
//! content with a small readability-style heuristic (semantic `<article>` / `<main>` containers
//! first, otherwise the element holding the most paragraph text), and converted to a compact
//! markdown dialect the TUI renders: `#` headings, paragraphs, `- ` / `1. ` lists, `> ` quotes,
//! fenced code, `**bold**`, `*italic*`, `` `code` ``, `[text](url)` links and `![alt](url)` images.
//!
//! The result is cached in SQLite by [`cached_article`] / [`store_article`]
//! (`feed_readability_cache`: 7 days for unsaved items, forever for saved ones).

use std::collections::HashMap;
use std::time::Duration;

use ego_tree::NodeRef;
use jiff::Timestamp;
use muster_store::{CachedArticle, FeedsRepo};
use rusqlite::Connection;
use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

use crate::error::FeedError;
use crate::http::{HttpClient, HttpPolicy};

/// Largest article page read from the network.
pub const MAX_ARTICLE_BYTES: usize = 4 * 1024 * 1024;
/// Largest markdown kept per article.
pub const MAX_MARKDOWN_CHARS: usize = 200_000;
/// Accept header sent for article pages.
pub const ARTICLE_ACCEPT: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1";

/// Largest inline image read from the network (larger images keep the text placeholder).
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Accept header sent for inline article images.
pub const IMAGE_ACCEPT: &str = "image/png,image/jpeg,image/gif,image/webp;q=0.9,image/*;q=0.5";

/// HTTP policy for interactive article loads: a short timeout and a single retry, so the preview
/// pane reports a failure quickly instead of spinning.
#[must_use]
pub fn reader_policy() -> HttpPolicy {
    HttpPolicy {
        timeout: Duration::from_secs(15),
        retries: 1,
        retry_base: Duration::from_millis(300),
        retry_max: Duration::from_secs(1),
        host_min_interval: Duration::from_millis(250),
        ..HttpPolicy::default()
    }
}

/// An image referenced by the article (rendered inline when the terminal supports graphics,
/// otherwise as a text placeholder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleImage {
    pub alt: String,
    pub url: String,
}

/// A readability-extracted article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    pub title: Option<String>,
    /// Markdown body (starts with `# title` when a title was found).
    pub markdown: String,
    pub images: Vec<ArticleImage>,
}

/// Fetch `url` and extract its article. Non-HTML responses, HTTP errors, timeouts and pages
/// without readable content return an error (the reader shows it inline with the link).
pub async fn fetch_article(http: &HttpClient, url: &str) -> Result<Article, FeedError> {
    let doc = http
        .get_document(url, ARTICLE_ACCEPT, MAX_ARTICLE_BYTES)
        .await?;
    let ct = doc
        .content_type
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let looks_html = ct.contains("html")
        || (ct.is_empty()
            && String::from_utf8_lossy(&doc.body[..doc.body.len().min(512)])
                .trim_start()
                .starts_with('<'));
    if !looks_html {
        let kind = ct.split(';').next().unwrap_or("").trim();
        return Err(FeedError::Unreadable(format!(
            "not an HTML page ({})",
            if kind.is_empty() {
                "unknown type"
            } else {
                kind
            }
        )));
    }
    let html = String::from_utf8_lossy(&doc.body);
    extract_article(&html, Some(&doc.final_url))
}

/// Fetch the bytes of one inline article image (only for an article the user opened; never
/// prefetched). Responses that are not `image/*` (when a type is sent) or exceed
/// [`MAX_IMAGE_BYTES`] are rejected, so the reader keeps the text placeholder. Decoding is the
/// caller's job (the TUI owns the image decoders).
pub async fn fetch_image(http: &HttpClient, url: &str) -> Result<Vec<u8>, FeedError> {
    // Read one byte past the cap to tell "exactly at the cap" from "truncated".
    let doc = http
        .get_document(url, IMAGE_ACCEPT, MAX_IMAGE_BYTES + 1)
        .await?;
    let ct = doc
        .content_type
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind = ct.split(';').next().unwrap_or("").trim();
    if !kind.is_empty() && !kind.starts_with("image/") {
        return Err(FeedError::Unreadable(format!("not an image ({kind})")));
    }
    if doc.body.len() > MAX_IMAGE_BYTES {
        return Err(FeedError::Unreadable(format!(
            "image larger than {} KiB",
            MAX_IMAGE_BYTES / 1024
        )));
    }
    if doc.body.is_empty() {
        return Err(FeedError::Unreadable("empty image".to_owned()));
    }
    Ok(doc.body)
}

/// The cached article for `item_id` if still servable at `now` (fresh, or the item is saved).
pub fn cached_article(
    conn: &Connection,
    item_id: &str,
    now: Timestamp,
) -> Result<Option<CachedArticle>, FeedError> {
    Ok(FeedsRepo::get_readability(conn, item_id, now)?)
}

/// Cache an extracted article for `item_id` (`ttl_days` for unsaved items; saved items keep it).
pub fn store_article(
    conn: &Connection,
    item_id: &str,
    markdown: &str,
    now: Timestamp,
    ttl_days: u64,
) -> Result<(), FeedError> {
    let ttl = i64::try_from(ttl_days).unwrap_or(i64::MAX / 48);
    Ok(FeedsRepo::put_readability(
        conn, item_id, markdown, now, ttl,
    )?)
}

const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "nav", "header", "footer", "aside", "form",
    "button", "input", "select", "textarea", "iframe", "svg", "canvas", "object", "embed", "head",
    "menu", "dialog",
];

const UNLIKELY: &[&str] = &[
    "comment",
    "share",
    "social",
    "sidebar",
    "related",
    "promo",
    "advert",
    "newsletter",
    "subscribe",
    "cookie",
    "banner",
    "breadcrumb",
    "masthead",
    "footer",
    "navbar",
    "popup",
    "modal",
];

fn is_unlikely(el: &ElementRef<'_>) -> bool {
    let v = el.value();
    let tag = v.name();
    if matches!(tag, "article" | "main" | "body" | "html") {
        return false;
    }
    let mut hay = String::new();
    if let Some(c) = v.attr("class") {
        hay.push_str(c);
    }
    hay.push(' ');
    if let Some(i) = v.attr("id") {
        hay.push_str(i);
    }
    let hay = hay.to_ascii_lowercase();
    UNLIKELY.iter().any(|w| hay.contains(w))
        || v.attr("aria-hidden") == Some("true")
        || v.attr("hidden").is_some()
}

fn text_len(el: ElementRef<'_>) -> usize {
    el.text().map(|t| t.trim().chars().count()).sum()
}

/// Extract the main article from an HTML document. `base` resolves relative links and images.
pub fn extract_article(html: &str, base: Option<&str>) -> Result<Article, FeedError> {
    let doc = Html::parse_document(html);
    let base = base.and_then(|b| Url::parse(b).ok());
    let title = find_title(&doc);
    let root = find_root(&doc).ok_or_else(|| {
        FeedError::Unreadable("no readable article content found on this page".to_owned())
    })?;

    let mut md = Md {
        base,
        ..Md::default()
    };
    md.walk_children(*root);
    md.blank();
    let mut body = md.out.trim().to_owned();
    let words = body
        .lines()
        .filter(|l| !l.starts_with("![") && !l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .count();
    if words < 5 {
        return Err(FeedError::Unreadable(
            "no readable article content found on this page".to_owned(),
        ));
    }
    if let Some(t) = &title {
        let first = body
            .lines()
            .next()
            .unwrap_or("")
            .trim_start_matches('#')
            .trim();
        if !first.eq_ignore_ascii_case(t) {
            body = format!("# {t}\n\n{body}");
        }
    }
    if body.chars().count() > MAX_MARKDOWN_CHARS {
        body = body.chars().take(MAX_MARKDOWN_CHARS).collect();
        body.push_str("\n\n…");
    }
    Ok(Article {
        title,
        markdown: body,
        images: md.images,
    })
}

fn find_title(doc: &Html) -> Option<String> {
    let clean = |s: &str| {
        let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
        (!t.is_empty()).then_some(t)
    };
    for sel in [
        r#"meta[property="og:title"]"#,
        r#"meta[name="twitter:title"]"#,
    ] {
        let s = Selector::parse(sel).ok()?;
        if let Some(t) = doc
            .select(&s)
            .find_map(|e| e.value().attr("content").and_then(clean))
        {
            return Some(t);
        }
    }
    let h1 = Selector::parse("article h1, main h1, h1").ok()?;
    if let Some(t) = doc
        .select(&h1)
        .find_map(|e| clean(&e.text().collect::<String>()))
    {
        return Some(t);
    }
    let title = Selector::parse("title").ok()?;
    doc.select(&title)
        .find_map(|e| clean(&e.text().collect::<String>()))
}

fn find_root(doc: &Html) -> Option<ElementRef<'_>> {
    // 1. Semantic containers with real text.
    for sel in [
        "article",
        "main",
        "[role=main]",
        "#content",
        ".post-content",
        ".entry-content",
        ".article-body",
        ".post",
    ] {
        let Ok(s) = Selector::parse(sel) else {
            continue;
        };
        if let Some(best) = doc
            .select(&s)
            .filter(|e| text_len(*e) >= 140)
            .max_by_key(|e| text_len(*e))
        {
            return Some(best);
        }
    }
    // 2. The element holding the most paragraph text (parent full, grandparent half).
    let p = Selector::parse("p, pre").ok()?;
    let mut scores: HashMap<ego_tree::NodeId, usize> = HashMap::new();
    for para in doc.select(&p) {
        let len = text_len(para);
        if len < 25 {
            continue;
        }
        if let Some(parent) = para.parent().and_then(ElementRef::wrap) {
            *scores.entry(parent.id()).or_default() += len;
            if let Some(gp) = parent.parent().and_then(ElementRef::wrap) {
                *scores.entry(gp.id()).or_default() += len / 2;
            }
        }
    }
    if let Some((id, _)) = scores.into_iter().max_by_key(|(id, s)| (*s, *id)) {
        return doc.tree.get(id).and_then(ElementRef::wrap);
    }
    // 3. The whole body.
    let body = Selector::parse("body").ok()?;
    doc.select(&body).next().filter(|b| text_len(*b) > 0)
}

#[derive(Default)]
struct Md {
    out: String,
    line: String,
    base: Option<Url>,
    images: Vec<ArticleImage>,
    /// One entry per open list: `None` = bulleted, `Some(n)` = next ordered number.
    lists: Vec<Option<usize>>,
    item_prefix: Option<String>,
    quote: usize,
    in_pre: bool,
}

impl Md {
    fn abs(&self, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("javascript:") {
            return None;
        }
        let u = match &self.base {
            Some(b) => b.join(raw).ok()?,
            None => Url::parse(raw).ok()?,
        };
        matches!(u.scheme(), "http" | "https").then(|| u.to_string())
    }

    fn push_text(&mut self, t: &str) {
        for c in t.chars() {
            if c.is_whitespace() {
                if !self.line.is_empty() && !self.line.ends_with(' ') {
                    self.line.push(' ');
                }
            } else {
                self.line.push(c);
            }
        }
    }

    fn quote_prefix(&self) -> String {
        "> ".repeat(self.quote)
    }

    fn end_line(&mut self) {
        let text = self.line.trim().to_owned();
        self.line.clear();
        if text.is_empty() {
            return;
        }
        let prefix = format!(
            "{}{}",
            self.quote_prefix(),
            self.item_prefix.take().unwrap_or_default()
        );
        self.out.push_str(&prefix);
        self.out.push_str(&text);
        self.out.push('\n');
    }

    fn blank(&mut self) {
        self.end_line();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn walk_children(&mut self, node: NodeRef<'_, Node>) {
        for child in node.children() {
            self.walk(child);
        }
    }

    fn walk(&mut self, node: NodeRef<'_, Node>) {
        match node.value() {
            Node::Text(t) => {
                if self.in_pre {
                    self.out.push_str(t);
                } else {
                    self.push_text(t);
                }
            }
            Node::Element(_) => {
                if let Some(el) = ElementRef::wrap(node) {
                    self.element(el);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_lines)]
    fn element(&mut self, el: ElementRef<'_>) {
        let tag = el.value().name().to_ascii_lowercase();
        if SKIP_TAGS.contains(&tag.as_str()) || is_unlikely(&el) {
            return;
        }
        match tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.blank();
                let level = usize::from(tag.as_bytes()[1] - b'0');
                self.line.push_str(&"#".repeat(level));
                self.line.push(' ');
                self.walk_children(*el);
                self.blank();
            }
            "p" | "div" | "section" | "article" | "main" | "figure" | "dl" | "details" => {
                self.blank();
                self.walk_children(*el);
                self.blank();
            }
            "figcaption" | "dt" | "dd" | "summary" => {
                self.end_line();
                self.walk_children(*el);
                self.end_line();
            }
            "br" => self.end_line(),
            "hr" => {
                self.blank();
                self.out.push_str("---\n");
                self.blank();
            }
            "ul" | "ol" => {
                self.end_line();
                if self.lists.is_empty() {
                    self.blank();
                }
                self.lists.push((tag == "ol").then_some(1));
                self.walk_children(*el);
                self.end_line();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            "li" => {
                self.end_line();
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "- ".to_owned(),
                };
                self.item_prefix = Some(format!("{}{marker}", "  ".repeat(depth)));
                self.walk_children(*el);
                self.end_line();
                self.item_prefix = None;
            }
            "blockquote" => {
                self.blank();
                self.quote += 1;
                self.walk_children(*el);
                self.end_line();
                self.quote -= 1;
                self.blank();
            }
            "pre" => {
                self.blank();
                self.out.push_str("```\n");
                self.in_pre = true;
                self.walk_children(*el);
                self.in_pre = false;
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.out.push_str("```\n");
                self.blank();
            }
            "code" | "kbd" | "samp" if !self.in_pre => {
                let t: String = el.text().collect();
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !t.is_empty() {
                    self.push_text(" ");
                    self.line.push('`');
                    self.line.push_str(&t);
                    self.line.push('`');
                }
            }
            "strong" | "b" => self.wrap_inline(el, "**"),
            "em" | "i" => self.wrap_inline(el, "*"),
            "a" => {
                let href = el.value().attr("href").and_then(|h| self.abs(h));
                let text: String = el.text().collect();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if text.is_empty() {
                    // Image-only links: render the image.
                    self.walk_children(*el);
                    return;
                }
                match href {
                    Some(h) if !self.in_pre => {
                        if !self.line.is_empty() && !self.line.ends_with([' ', '(', '[']) {
                            self.line.push(' ');
                        }
                        self.line.push_str(&format!("[{text}]({h})"));
                    }
                    _ => self.push_text(&text),
                }
            }
            "img" => {
                let src = el
                    .value()
                    .attr("src")
                    .or_else(|| el.value().attr("data-src"))
                    .and_then(|s| self.abs(s));
                if let Some(url) = src {
                    let alt = el
                        .value()
                        .attr("alt")
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.end_line();
                    self.out
                        .push_str(&format!("{}![{alt}]({url})\n", self.quote_prefix()));
                    self.images.push(ArticleImage { alt, url });
                }
            }
            "tr" => {
                self.end_line();
                let mut first = true;
                for cell in el.children().filter_map(ElementRef::wrap) {
                    if !matches!(cell.value().name(), "td" | "th") {
                        continue;
                    }
                    if !first {
                        self.line.push_str(" | ");
                    }
                    first = false;
                    let t: String = cell.text().collect();
                    self.push_text(&t);
                }
                self.end_line();
            }
            "table" => {
                self.blank();
                self.walk_children(*el);
                self.blank();
            }
            _ => self.walk_children(*el),
        }
    }

    fn wrap_inline(&mut self, el: ElementRef<'_>, mark: &str) {
        let t: String = el.text().collect();
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            return;
        }
        if !self.line.is_empty() && !self.line.ends_with([' ', '(', '[']) {
            let leading_ws = el
                .text()
                .next()
                .is_some_and(|s| s.starts_with(char::is_whitespace));
            if leading_ws {
                self.line.push(' ');
            }
        }
        self.line.push_str(mark);
        self.line.push_str(&t);
        self.line.push_str(mark);
    }
}

/// Plain text of an HTML fragment (comment bodies): paragraphs become blank-line separated,
/// `<br>` a newline, links keep their text, everything else is stripped.
#[must_use]
pub fn html_fragment_to_text(html: &str) -> String {
    let frag = Html::parse_fragment(html);
    let mut out = String::new();
    let mut line = String::new();
    fn walk(node: NodeRef<'_, Node>, out: &mut String, line: &mut String) {
        for child in node.children() {
            match child.value() {
                Node::Text(t) => {
                    for c in t.chars() {
                        if c.is_whitespace() {
                            if !line.is_empty() && !line.ends_with(' ') {
                                line.push(' ');
                            }
                        } else {
                            line.push(c);
                        }
                    }
                }
                Node::Element(e) => {
                    let name = e.name();
                    let block = matches!(name, "p" | "pre" | "blockquote" | "div" | "li");
                    if name == "br" || block {
                        flush(out, line);
                        if block && !out.is_empty() && !out.ends_with("\n\n") {
                            out.push('\n');
                        }
                    }
                    if name == "li" {
                        line.push_str("- ");
                    }
                    if name == "blockquote" {
                        line.push_str("> ");
                    }
                    walk(child, out, line);
                    if block {
                        flush(out, line);
                    }
                }
                _ => {}
            }
        }
    }
    fn flush(out: &mut String, line: &mut String) {
        let t = line.trim();
        if !t.is_empty() {
            out.push_str(t);
            out.push('\n');
        }
        line.clear();
    }
    walk(frag.tree.root(), &mut out, &mut line);
    flush(&mut out, &mut line);
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head><title>Ignored | Site</title>
<meta property="og:title" content="Building a  Tiny Parser">
<script>var x = 1;</script></head><body>
<nav><a href="/">Home</a> <a href="/about">About</a></nav>
<div class="sidebar"><p>Subscribe to our newsletter for weekly updates and more stuff.</p></div>
<article>
<h1>Building a Tiny Parser</h1>
<p>Parsers turn <strong>text</strong> into <em>structure</em>. This post walks through a
small one, written in an afternoon, with <a href="/docs/intro">the intro docs</a> nearby.</p>
<h2>Steps</h2>
<ul><li>Tokenise the input</li><li>Build the tree<ol><li>nodes</li><li>edges</li></ol></li></ul>
<blockquote><p>Keep it small.</p></blockquote>
<pre><code>fn main() {
    parse("1 + 2");
}</code></pre>
<p>Use <code>cargo run</code> to try it.</p>
<img src="/img/tree.png" alt="A parse tree">
<div class="share-buttons"><p>Share this on social media please, it helps a lot really.</p></div>
</article>
<footer><p>Copyright notice and other boilerplate text lives here.</p></footer>
</body></html>"#;

    #[test]
    fn article_is_reduced_to_markdown() {
        let a = extract_article(PAGE, Some("https://blog.example/posts/parser")).unwrap();
        assert_eq!(a.title.as_deref(), Some("Building a Tiny Parser"));
        let md = &a.markdown;
        assert!(md.starts_with("# Building a Tiny Parser\n\n"), "{md}");
        assert_eq!(md.matches("# Building a Tiny Parser").count(), 1, "{md}");
        assert!(
            md.contains("Parsers turn **text** into *structure*."),
            "{md}"
        );
        assert!(
            md.contains("[the intro docs](https://blog.example/docs/intro)"),
            "{md}"
        );
        assert!(md.contains("## Steps"), "{md}");
        assert!(
            md.contains("- Tokenise the input\n- Build the tree\n  1. nodes\n  2. edges"),
            "{md}"
        );
        assert!(md.contains("> Keep it small."), "{md}");
        assert!(
            md.contains("```\nfn main() {\n    parse(\"1 + 2\");\n}\n```"),
            "{md}"
        );
        assert!(md.contains("Use `cargo run` to try it."), "{md}");
        assert!(
            md.contains("![A parse tree](https://blog.example/img/tree.png)"),
            "{md}"
        );
        assert_eq!(a.images.len(), 1);
        for junk in ["var x", "Subscribe", "Share this", "Copyright", "About"] {
            assert!(!md.contains(junk), "`{junk}` leaked into {md}");
        }
    }

    #[test]
    fn paragraph_density_fallback_without_semantic_tags() {
        let html = "<html><body><div id='menu'><p>Menu</p></div><div class='x'>\
            <p>The first paragraph of a long story about terminals and their history.</p>\
            <p>A second paragraph continues the story with more detail and colour.</p></div>\
            </body></html>";
        let a = extract_article(html, None).unwrap();
        assert!(a.markdown.contains("The first paragraph"));
        assert!(a.markdown.contains("A second paragraph"));
        assert!(!a.markdown.contains("Menu"));
    }

    #[test]
    fn empty_pages_are_unreadable() {
        for html in [
            "",
            "<html><body><nav>Home</nav></body></html>",
            "%PDF-1.4 binary",
        ] {
            assert!(
                matches!(extract_article(html, None), Err(FeedError::Unreadable(_))),
                "{html}"
            );
        }
    }

    #[test]
    fn fragments_become_plain_paragraphs() {
        let t = html_fragment_to_text(
            "First line &amp; more<p>Second <a href=\"https://x.example\">link</a></p><p>Third<br>line</p>",
        );
        assert_eq!(t, "First line & more\n\nSecond link\n\nThird\nline");
    }
}
