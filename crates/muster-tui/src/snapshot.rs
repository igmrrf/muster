//! Snapshot-test support: a style digest for rendered buffers (P-35).
//!
//! insta snapshots of the TUI store the screen's symbols. On their own they cannot tell the
//! `dusk` and `light` themes apart, so a theme or highlight regression would pass. Test render
//! helpers call [`remember`] with the buffer they drew, and snapshot assertions wrap the text
//! in [`styled`], which appends the buffer's [`style_digest`]: every distinct
//! foreground / background / modifier combination with the number of cells drawn in it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

thread_local! {
    static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn color(c: Color) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(i) => format!("idx{i}"),
        other => format!("{other:?}").to_lowercase(),
    }
}

fn modifiers(m: Modifier) -> String {
    if m.is_empty() {
        return "-".to_owned();
    }
    let names = [
        (Modifier::BOLD, "bold"),
        (Modifier::DIM, "dim"),
        (Modifier::ITALIC, "italic"),
        (Modifier::UNDERLINED, "underlined"),
        (Modifier::SLOW_BLINK, "blink"),
        (Modifier::RAPID_BLINK, "rapid-blink"),
        (Modifier::REVERSED, "reversed"),
        (Modifier::HIDDEN, "hidden"),
        (Modifier::CROSSED_OUT, "crossed-out"),
    ];
    names
        .iter()
        .filter(|(flag, _)| m.contains(*flag))
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join("+")
}

/// Distinct `fg bg modifiers` combinations of `buf` with their cell counts, most used first.
#[must_use]
pub fn style_digest(buf: &Buffer) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for cell in &buf.content {
        let mods = cell.modifier;
        let key = format!(
            "fg {} bg {} {}",
            color(cell.fg),
            color(cell.bg),
            modifiers(mods)
        );
        *counts.entry(key).or_default() += 1;
    }
    let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = String::from("-- styles (cells) --");
    for (key, n) in rows {
        let _ = write!(out, "\n{n:>5} {key}");
    }
    out
}

/// Keep the style digest of the buffer a test helper just rendered (this thread only).
pub fn remember(buf: &Buffer) {
    let digest = style_digest(buf);
    LAST.with(|last| *last.borrow_mut() = Some(digest));
}

/// `text` followed by the digest kept by the last [`remember`] on this thread (taken, so it is
/// never appended twice). Text without a remembered render is returned unchanged.
#[must_use]
pub fn styled(text: String) -> String {
    match LAST.with(|last| last.borrow_mut().take()) {
        Some(digest) => format!("{text}\n{digest}"),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[test]
    fn digest_counts_styles_and_tells_themes_apart() {
        let area = Rect::new(0, 0, 4, 1);
        let mut dark = Buffer::empty(area);
        dark.set_string(
            0,
            0,
            "ab",
            Style::new()
                .fg(Color::Rgb(255, 0, 0))
                .bg(Color::Rgb(0, 0, 0))
                .bold(),
        );
        let mut light = Buffer::empty(area);
        light.set_string(
            0,
            0,
            "ab",
            Style::new()
                .fg(Color::Rgb(0, 0, 255))
                .bg(Color::Rgb(255, 255, 255))
                .bold(),
        );
        assert_eq!(
            style_digest(&dark),
            "-- styles (cells) --\n    2 fg #ff0000 bg #000000 bold\n    2 fg reset bg reset -"
        );
        assert_ne!(style_digest(&dark), style_digest(&light));
        remember(&dark);
        assert!(styled("ab".to_owned()).ends_with("2 fg reset bg reset -"));
        assert_eq!(styled("ab".to_owned()), "ab", "taken once");
    }
}
