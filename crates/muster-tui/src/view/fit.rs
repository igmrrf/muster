//! Fit text into a fixed number of terminal cells with a visible `…` when it is cut.
//!
//! Widths are measured per grapheme cluster, the way ratatui draws them, so emoji presentation
//! sequences (`⚠️` with VS16) and ZWJ emoji count as the 2 cells they occupy and are never split.

use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr;

/// The marker appended to cut text.
pub const ELLIPSIS: &str = "…";

/// Display width of `text` in cells (sum of its grapheme clusters' widths).
#[must_use]
pub fn display_width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// `text` unchanged when it fits in `max` cells, else cut at a cluster boundary and ended
/// with `…` so the result is at most `max` cells wide.
#[must_use]
pub fn ellipsize(text: &str, max: usize) -> String {
    ellipsize_with(text, max, ELLIPSIS)
}

/// [`ellipsize`] with another 1-cell `marker` (e.g. `~` for ASCII icon sets).
#[must_use]
pub fn ellipsize_with(text: &str, max: usize, marker: &str) -> String {
    if display_width(text) <= max {
        return text.to_owned();
    }
    cut_with(text, max, marker)
}

/// [`ellipsize`] choosing `~` in ASCII icon mode and `…` otherwise.
#[must_use]
pub fn ellipsize_for(text: &str, max: usize, ascii: bool) -> String {
    ellipsize_with(text, max, if ascii { "~" } else { ELLIPSIS })
}

/// The leading grapheme clusters of `text` that fit in `max` cells, with no marker.
#[must_use]
pub fn take_width(text: &str, max: usize) -> String {
    cut_with(text, max.saturating_add(1), "")
}

fn cut_with(text: &str, max: usize, marker: &str) -> String {
    if max == 0 {
        return String::new();
    }
    let room = max - 1;
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = g.width();
        if used + w > room {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push_str(marker);
    out
}

/// `line` unchanged when it fits in `max` cells; otherwise the spans that fit, the first one
/// that does not cut with `…` (in that span's style), and nothing after it.
#[must_use]
pub fn fit_line(line: Line<'static>, max: usize) -> Line<'static> {
    fit_line_with(line, max, ELLIPSIS)
}

/// [`fit_line`] choosing `~` in ASCII icon mode and `…` otherwise.
#[must_use]
pub fn fit_line_for(line: Line<'static>, max: usize, ascii: bool) -> Line<'static> {
    fit_line_with(line, max, if ascii { "~" } else { ELLIPSIS })
}

/// [`fit_line`] with a custom 1-cell `marker` (e.g. `~` for ASCII icon sets).
#[must_use]
pub fn fit_line_with(line: Line<'static>, max: usize, marker: &str) -> Line<'static> {
    let total: usize = line.spans.iter().map(|s| display_width(&s.content)).sum();
    if total <= max {
        return line;
    }
    let mut spans = Vec::with_capacity(line.spans.len());
    let mut used = 0;
    // Whole spans are kept while one cell is left for the marker that ends the line.
    for span in line.spans {
        let w = display_width(&span.content);
        if used + w < max {
            used += w;
            spans.push(span);
            continue;
        }
        spans.push(Span::styled(
            cut_with(&span.content, max - used, marker),
            span.style,
        ));
        break;
    }
    Line {
        spans,
        style: line.style,
        alignment: line.alignment,
    }
}

/// Draw symbols that carry VS16 without it: a text-default symbol (`⚠️` = U+26A0 U+FE0F, `✔️`,
/// `❤️`) in its bare 1-cell form followed by the blank cell ratatui already reserved, and a
/// 2-cell emoji (`😀️`) without the redundant selector.
///
/// ratatui measures such a sequence as 2 cells and, to help terminals that leave its trailing
/// cell dirty, re-emits that trailing cell right after the emoji without moving the cursor. The
/// terminal has already advanced 2 columns, so the blank lands one column too far right and the
/// rest of the row drifts, leaving stray glyphs (seen in Rex and tmux). GNU screen also draws
/// these sequences 1 cell wide. The bare symbol is 1 cell in every terminal, so all agree.
pub fn normalize_emoji(buf: &mut ratatui::buffer::Buffer) {
    for cell in &mut buf.content {
        let symbol = cell.symbol();
        if !symbol.contains('\u{fe0f}') {
            continue;
        }
        let bare: String = symbol.chars().filter(|c| *c != '\u{fe0f}').collect();
        // A 2-cell emoji (`😀️`) keeps its width; ratatui then skips its trailing cell as for CJK.
        if display_width(symbol) == 2 && matches!(display_width(&bare), 1 | 2) {
            cell.set_symbol(&bare);
        }
    }
}

/// Every line of `lines` fitted to `max` cells.
#[must_use]
pub fn fit_lines(lines: Vec<Line<'static>>, max: usize) -> Vec<Line<'static>> {
    lines.into_iter().map(|l| fit_line(l, max)).collect()
}

/// [`fit_lines`] choosing `~` in ASCII icon mode and `…` otherwise.
#[must_use]
pub fn fit_lines_for(lines: Vec<Line<'static>>, max: usize, ascii: bool) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|l| fit_line_for(l, max, ascii))
        .collect()
}

/// Greedy wrap of short items (e.g. a legend) into lines of at most `max` cells, joined by
/// `sep`; a single item wider than `max` is ellipsized.
#[must_use]
pub fn wrap_items(items: &[String], sep: &str, max: usize) -> Vec<String> {
    wrap_items_with(items, sep, max, ELLIPSIS)
}

/// [`wrap_items`] choosing `~` in ASCII icon mode and `…` otherwise.
#[must_use]
pub fn wrap_items_for(items: &[String], sep: &str, max: usize, ascii: bool) -> Vec<String> {
    wrap_items_with(items, sep, max, if ascii { "~" } else { ELLIPSIS })
}

fn wrap_items_with(items: &[String], sep: &str, max: usize, marker: &str) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for item in items {
        let candidate = if row.is_empty() {
            item.clone()
        } else {
            format!("{row}{sep}{item}")
        };
        if display_width(&candidate) <= max || row.is_empty() {
            row = candidate;
        } else {
            rows.push(std::mem::take(&mut row));
            row.clone_from(item);
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows.into_iter()
        .map(|r| ellipsize_with(&r, max, marker))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    #[test]
    fn ellipsize_marks_the_cut_and_fits() {
        assert_eq!(ellipsize("esc save & exit", 15), "esc save & exit");
        assert_eq!(ellipsize("esc save & exit", 14), "esc save & ex…");
        assert_eq!(ellipsize("abc", 1), "…");
        assert_eq!(ellipsize("abc", 0), "");
        // Wide clusters are never split and the result never overflows.
        assert_eq!(ellipsize("日本語", 4), "日…");
        assert_eq!(ellipsize("⚠\u{fe0f}⚠\u{fe0f}⚠\u{fe0f}", 4), "⚠\u{fe0f}…");
        assert_eq!(display_width("⚠\u{fe0f}"), 2);
        for max in 0..12 {
            assert!(display_width(&ellipsize("ab日⚠\u{fe0f}c👩\u{200d}💻d", max)) <= max);
        }
    }

    #[test]
    fn fit_line_keeps_styles_and_cuts_the_overflowing_span() {
        let line = Line::from(vec![
            Span::styled(" EDIT ", Style::new().reversed()),
            Span::styled(" hjkl move  esc save & exit", Style::new().dim()),
        ]);
        let fitted = fit_line(line.clone(), 20);
        assert_eq!(fitted.spans.len(), 2);
        assert_eq!(fitted.spans[0], line.spans[0]);
        assert_eq!(fitted.spans[1].content, " hjkl move  e…");
        assert_eq!(fitted.spans[1].style, Style::new().dim());
        assert_eq!(fit_line(line.clone(), 200), line);
        assert_eq!(fit_line(line, 6).spans[0].content, " EDIT…");
    }

    /// A text-default symbol with VS16 (`⚠️`) is drawn as its bare 1-cell form plus the blank
    /// cell after it, so ratatui never emits the hidden trailing cell right after the emoji
    /// (which terminals then print one column too far right, leaving stray glyphs).
    #[test]
    fn r2_2_vs16_text_symbols_become_one_cell_with_a_blank() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        let area = Rect::new(0, 0, 12, 1);
        let mut prev = Buffer::empty(area);
        prev.set_string(0, 0, "xxxxxxxxxxxx", Style::new());
        let mut next = Buffer::empty(area);
        next.set_string(0, 0, "a⚠\u{fe0f}b😀\u{fe0f}c", Style::new().bold());
        normalize_emoji(&mut next);
        assert_eq!(next[(1, 0)].symbol(), "⚠");
        assert_eq!(next[(2, 0)].symbol(), " ");
        assert_eq!(next[(3, 0)].symbol(), "b");
        // An emoji that is 2 cells on its own loses only the redundant selector.
        assert_eq!(next[(4, 0)].symbol(), "😀");
        assert_eq!(next[(6, 0)].symbol(), "c");
        // The diff now moves the cursor explicitly after every wide cell: no cell directly after
        // a 2-cell symbol is emitted.
        let diff = prev.diff(&next);
        for pair in diff.windows(2) {
            let (x, _, cell) = pair[0];
            let (nx, _, _) = pair[1];
            if display_width(cell.symbol()) > 1 {
                assert_ne!(nx, x + 1, "trailing cell of {:?} emitted", cell.symbol());
            }
        }
    }

    #[test]
    fn wrap_items_breaks_between_items() {
        let items: Vec<String> = ["◇ inbox", "○ todo", "● done", "× cancelled"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            wrap_items(&items, "  ", 20),
            vec!["◇ inbox  ○ todo", "● done  × cancelled"]
        );
        assert_eq!(wrap_items(&items, "  ", 5)[0], "◇ in…");
    }
}
