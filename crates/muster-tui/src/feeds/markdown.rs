//! Terminal rendering of the reader's readability markdown and comment threads: word-wrapped
//! lines with hanging indents (so scroll bounds are exact), inline `**bold**` / `*italic*` /
//! `` `code` `` / `[links](…)`, headings, lists, quotes, fenced code and text image placeholders.

use std::borrow::Cow;

use jiff::Timestamp;
use muster_feeds::CommentThread;
use ratatui::layout::Size;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::feeds::images::{ImageSlot, parse_image_line};
use crate::feeds::widgets::age_label;
use crate::model::Model;

/// A styled word (or run of spaces) before wrapping.
type Seg = (String, Style);

fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Split `text` into inline-styled segments (words and single spaces).
fn inline_segments(text: &str, base: Style, model: &Model) -> Vec<Seg> {
    let code = model.theme.accent_style();
    let mut out: Vec<Seg> = Vec::new();
    let push_words = |s: &str, style: Style, out: &mut Vec<Seg>| {
        for (i, w) in s.split(' ').enumerate() {
            if i > 0 {
                out.push((" ".to_owned(), style));
            }
            if !w.is_empty() {
                out.push((w.to_owned(), style));
            }
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut plain = String::new();
    let take_until = |from: usize, pat: &str| -> Option<usize> {
        let p: Vec<char> = pat.chars().collect();
        (from..chars.len()).find(|&j| chars[j..].starts_with(&p))
    };
    while i < chars.len() {
        let rest = &chars[i..];
        let styled = if rest.starts_with(&['*', '*']) {
            take_until(i + 2, "**").map(|end| {
                (
                    chars[i + 2..end].iter().collect::<String>(),
                    base.add_modifier(Modifier::BOLD),
                    end + 2,
                )
            })
        } else if rest.starts_with(&['*']) && rest.len() > 1 && rest[1] != ' ' {
            take_until(i + 1, "*").map(|end| {
                (
                    chars[i + 1..end].iter().collect::<String>(),
                    base.add_modifier(Modifier::ITALIC),
                    end + 1,
                )
            })
        } else if rest.starts_with(&['`']) {
            take_until(i + 1, "`")
                .map(|end| (chars[i + 1..end].iter().collect::<String>(), code, end + 1))
        } else if rest.starts_with(&['[']) {
            take_until(i + 1, "](").and_then(|mid| {
                take_until(mid + 2, ")").map(|end| {
                    (
                        chars[i + 1..mid].iter().collect::<String>(),
                        base.add_modifier(Modifier::UNDERLINED),
                        end + 1,
                    )
                })
            })
        } else {
            None
        };
        match styled {
            Some((inner, style, next)) if !inner.is_empty() => {
                push_words(&std::mem::take(&mut plain), base, &mut out);
                push_words(&inner, style, &mut out);
                i = next;
            }
            _ => {
                plain.push(chars[i]);
                i += 1;
            }
        }
    }
    push_words(&plain, base, &mut out);
    out
}

/// Greedy word wrap of `segs` into lines of `width` columns, with `first` / `cont` prefixes.
fn wrap(
    segs: &[Seg],
    width_cols: usize,
    first: &[Span<'static>],
    cont: &[Span<'static>],
) -> Vec<Line<'static>> {
    let prefix_w = |p: &[Span<'static>]| p.iter().map(Span::width).sum::<usize>();
    let mut lines = Vec::new();
    let mut cur: Vec<Span<'static>> = first.to_vec();
    let mut cur_w = prefix_w(first);
    let mut has_text = false;
    for (word, style) in segs {
        let w = width(word);
        if word == " " {
            if has_text && cur_w < width_cols {
                cur.push(Span::styled(" ", *style));
                cur_w += 1;
            }
            continue;
        }
        let avail = width_cols.max(prefix_w(cont) + 1);
        if has_text && cur_w + w > avail {
            // Drop a trailing space before breaking.
            if cur.last().is_some_and(|s| s.content == " ") {
                cur.pop();
            }
            lines.push(Line::from(std::mem::take(&mut cur)));
            cur = cont.to_vec();
            cur_w = prefix_w(cont);
        }
        // Hard-break words longer than a whole line.
        let mut word = word.clone();
        while cur_w + width(&word) > avail && word.chars().count() > 1 {
            let room = avail.saturating_sub(cur_w).max(1);
            let head: String = word.chars().take(room).collect();
            let tail: String = word.chars().skip(room).collect();
            cur.push(Span::styled(head, *style));
            lines.push(Line::from(std::mem::take(&mut cur)));
            cur = cont.to_vec();
            cur_w = prefix_w(cont);
            word = tail;
        }
        cur_w += width(&word);
        cur.push(Span::styled(word, *style));
        has_text = true;
    }
    if has_text || lines.is_empty() {
        lines.push(Line::from(cur));
    }
    lines
}

/// Word-wrap plain text (no inline markup) to `width_cols`.
#[must_use]
pub fn wrap_plain(text: &str, width_cols: u16, style: Style) -> Vec<Line<'static>> {
    let mut segs: Vec<Seg> = Vec::new();
    for (i, w) in text.split(' ').enumerate() {
        if i > 0 {
            segs.push((" ".to_owned(), style));
        }
        if !w.is_empty() {
            segs.push((w.to_owned(), style));
        }
    }
    wrap(&segs, usize::from(width_cols.max(4)), &[], &[])
}

/// Render readability markdown into wrapped terminal lines (images as text placeholders).
#[must_use]
pub fn render_markdown(md: &str, width_cols: u16, model: &Model) -> Vec<Line<'static>> {
    render_markdown_with_images(md, width_cols, model, &|_| None).0
}

/// Like [`render_markdown`], but reserves blank rows under an image's `[image: alt]` caption
/// when `image_size(url)` returns the cell size it will be drawn at, and reports where.
#[must_use]
pub fn render_markdown_with_images(
    md: &str,
    width_cols: u16,
    model: &Model,
    image_size: &dyn Fn(&str) -> Option<Size>,
) -> (Vec<Line<'static>>, Vec<ImageSlot>) {
    // The fetcher ends a cut-off excerpt or article with `…`; ASCII icon mode spells it out.
    let md = match md.strip_suffix('…') {
        Some(head) => Cow::Owned(format!("{head}{}", model.glyphs.ellipsis())),
        None => Cow::Borrowed(md),
    };
    let mut slots = Vec::new();
    let w = usize::from(width_cols.max(10));
    let t = &model.theme;
    let base = t.base_style();
    let muted = t.muted_style();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_code = false;
    for raw in md.lines() {
        if raw.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            let mut s: String = raw.replace('\t', "    ");
            if width(&s) + 2 > w {
                s = s.chars().take(w.saturating_sub(3)).collect::<String>()
                    + model.glyphs.ellipsis();
            }
            out.push(Line::from(vec![
                Span::styled("  ", muted),
                Span::styled(s, t.accent_style()),
            ]));
            continue;
        }
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if out.last().is_some_and(|l| !l.spans.is_empty()) {
                out.push(Line::default());
            }
            continue;
        }
        if let Some(h) = heading(line) {
            let (level, text) = h;
            let style = if level <= 1 {
                t.accent_style().add_modifier(Modifier::BOLD)
            } else {
                base.add_modifier(Modifier::BOLD)
            };
            out.extend(wrap(&inline_segments(text, style, model), w, &[], &[]));
            continue;
        }
        if line == "---" {
            out.push(Line::from(Span::styled(
                model.glyphs.h_rule().repeat(w.min(40)),
                muted,
            )));
            continue;
        }
        if let Some(rest) = line.strip_prefix("![") {
            let alt = rest.split("](").next().unwrap_or("").trim();
            let label = if alt.is_empty() {
                "[image]".to_owned()
            } else {
                format!("[image: {alt}]")
            };
            out.push(Line::from(Span::styled(
                label,
                muted.add_modifier(Modifier::ITALIC),
            )));
            if let Some((_, url)) = parse_image_line(line)
                && let Some(size) = image_size(&url)
            {
                slots.push(ImageSlot {
                    line: out.len(),
                    url,
                    size,
                });
                out.extend((0..size.height).map(|_| Line::default()));
            }
            continue;
        }
        // Quotes.
        let mut depth = 0;
        let mut body = line;
        while let Some(r) = body.strip_prefix("> ").or_else(|| body.strip_prefix('>')) {
            depth += 1;
            body = r;
        }
        let bar = Span::styled(format!("{} ", model.glyphs.v_rule()).repeat(depth), muted);
        let quote_style = if depth > 0 {
            muted.add_modifier(Modifier::ITALIC)
        } else {
            base
        };
        // Lists (with indentation).
        let indent = body.len() - body.trim_start().len();
        let trimmed = body.trim_start();
        let marker = if let Some(r) = trimmed.strip_prefix("- ") {
            Some((model.glyphs.bullet().to_owned(), r))
        } else {
            trimmed
                .split_once(". ")
                .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                .map(|(n, r)| (format!("{n}."), r))
        };
        let (first, cont, text): (Vec<Span<'static>>, Vec<Span<'static>>, &str) = match marker {
            Some((m, r)) => {
                let pad = " ".repeat(indent);
                let mw = width(&m) + 1;
                (
                    vec![
                        bar.clone(),
                        Span::raw(pad.clone()),
                        Span::styled(format!("{m} "), t.accent_style()),
                    ],
                    vec![bar.clone(), Span::raw(format!("{pad}{}", " ".repeat(mw)))],
                    r,
                )
            }
            None => (vec![bar.clone()], vec![bar], trimmed),
        };
        out.extend(wrap(
            &inline_segments(text, quote_style, model),
            w,
            &first,
            &cont,
        ));
    }
    // Trim trailing blank lines, but never the rows reserved for a trailing image.
    let keep = slots
        .last()
        .map_or(0, |s| s.line + usize::from(s.size.height));
    while out.len() > keep && out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    (out, slots)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        line[hashes..].strip_prefix(' ').map(|t| (hashes, t.trim()))
    } else {
        None
    }
}

/// Render a discussion thread as an indented tree with wrapped bodies.
#[must_use]
pub fn render_thread(
    thread: &CommentThread,
    width_cols: u16,
    model: &Model,
    now: Timestamp,
) -> Vec<Line<'static>> {
    let w = usize::from(width_cols.max(10));
    let t = &model.theme;
    let muted = t.muted_style();
    let mut out = Vec::new();
    out.extend(wrap(
        &inline_segments(
            &thread.title,
            t.accent_style().add_modifier(Modifier::BOLD),
            model,
        ),
        w,
        &[],
        &[],
    ));
    out.push(Line::from(Span::styled(
        format!(
            "{} {} {} comments",
            thread.kind.label(),
            model.glyphs.sep_dot(),
            thread.comments.len()
        ),
        muted,
    )));
    if thread.comments.is_empty() {
        out.push(Line::default());
        out.push(Line::from(Span::styled("No comments yet.", muted)));
        return out;
    }
    let guide = model.glyphs.v_rule();
    for c in &thread.comments {
        out.push(Line::default());
        let depth = c.depth.min(8);
        let indent: Vec<Span<'static>> = (0..depth)
            .map(|_| Span::styled(format!("{guide} "), muted))
            .collect();
        let mut header = indent.clone();
        header.push(Span::styled(
            c.author.clone().unwrap_or_else(|| "[deleted]".to_owned()),
            t.accent_style().add_modifier(Modifier::BOLD),
        ));
        let mut meta = Vec::new();
        if let Some(ts) = c.time {
            meta.push(age_label(ts, now));
        }
        if let Some(s) = c.score {
            meta.push(format!("{s} pts"));
        }
        if !meta.is_empty() {
            header.push(Span::styled(
                format!(
                    " {} {}",
                    model.glyphs.sep_dot(),
                    meta.join(&format!(" {} ", model.glyphs.sep_dot()))
                ),
                muted,
            ));
        }
        out.push(Line::from(header));
        for (pi, para) in c.text.split("\n\n").enumerate() {
            if pi > 0 {
                out.push(Line::from(indent.clone()));
            }
            for l in para.lines() {
                out.extend(wrap(
                    &inline_segments(l, t.base_style(), model),
                    w,
                    &indent,
                    &indent,
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::MusterConfig;

    fn model() -> Model {
        Model::new(
            MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            std::time::Instant::now(),
        )
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn image_rows_are_reserved_under_the_caption_only_when_sized() {
        let m = model();
        let md = "Intro.\n\n![Chart](https://x.example/c.png)\n\n![Other](https://x.example/o.png)";
        let size = |url: &str| (url.ends_with("c.png")).then_some(Size::new(12, 3));
        let (lines, slots) = render_markdown_with_images(md, 40, &m, &size);
        let t = text(&lines);
        assert_eq!(t[2], "[image: Chart]", "{t:?}");
        assert_eq!(
            slots,
            vec![ImageSlot {
                line: 3,
                url: "https://x.example/c.png".to_owned(),
                size: Size::new(12, 3),
            }]
        );
        assert!(t[3..6].iter().all(String::is_empty), "{t:?}");
        assert_eq!(t.last().map(String::as_str), Some("[image: Other]"));
        // A trailing image keeps its reserved rows.
        let (lines, slots) =
            render_markdown_with_images("![Chart](https://x.example/c.png)", 40, &m, &size);
        assert_eq!(lines.len(), 1 + 3);
        assert_eq!(slots[0].line, 1);
        // Without a size the caption is plain text (the fallback).
        assert_eq!(text(&render_markdown(md, 40, &m))[2], "[image: Chart]");
    }

    #[test]
    fn cut_off_marker_follows_the_icon_set_and_feed_text_is_kept() {
        use muster_core::config::IconSet;
        let mut m = model();
        for (icons, want) in [
            (IconSet::Unicode, "Caf\u{e9} opens\u{2026}"),
            (IconSet::Ascii, "Caf\u{e9} opens~"),
        ] {
            m.glyphs = crate::icons::Glyphs::new(icons);
            let t = text(&render_markdown("Caf\u{e9} opens\u{2026}", 40, &m));
            assert_eq!(t, [want]);
        }
    }

    #[test]
    fn wraps_with_hanging_indent_and_inline_styles() {
        let m = model();
        let md = "# Title here\n\nSome **bold** words and a [link](https://x.example) plus `code`.\n\n- a list item that is long enough to wrap around\n\n> quoted\n\n```\nfn x() {}\n```\n\n![alt text](https://x.example/i.png)";
        let lines = render_markdown(md, 24, &m);
        let t = text(&lines);
        assert_eq!(t[0], "Title here");
        assert!(
            t.iter().any(|l| l.contains("Some bold words and a")),
            "{t:?}"
        );
        assert!(t.iter().any(|l| l.starts_with("• a list item")), "{t:?}");
        assert!(
            t.iter().any(|l| l.starts_with("  ") && l.contains("wrap")),
            "{t:?}"
        );
        assert!(t.iter().any(|l| l.contains("quoted")), "{t:?}");
        assert!(t.iter().any(|l| l == "  fn x() {}"), "{t:?}");
        assert!(t.iter().any(|l| l == "[image: alt text]"), "{t:?}");
        assert!(
            t.iter().all(|l| Span::raw(l.as_str()).width() <= 24),
            "{t:?}"
        );
        let bold = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content == "bold")
            .unwrap();
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
    }
}
