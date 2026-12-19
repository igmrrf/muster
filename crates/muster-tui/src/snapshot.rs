//! Snapshot-test support: a style digest for rendered buffers (P-35).
//!
//! insta snapshots of the TUI store the screen's symbols. On their own they cannot tell the
//! `dusk` and `light` themes apart, so a theme or highlight regression would pass. Test render
//! helpers call [`remember`] with the buffer they drew, and snapshot assertions wrap the text
//! in [`styled`], which appends the buffer's [`style_digest`]: every distinct
//! foreground / background / modifier combination with the number of cells drawn in it, and a
//! hash of where each style is drawn (per-row runs), so a highlight that moves to other cells of
//! the same count still changes the snapshot (t28c R1-3).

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

fn style_key(cell: &ratatui::buffer::Cell) -> String {
    format!(
        "fg {} bg {} {}",
        color(cell.fg),
        color(cell.bg),
        modifiers(cell.modifier)
    )
}

/// 64-bit FNV-1a: stable across Rust versions and platforms (unlike `DefaultHasher`).
fn fnv1a(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash ^= u64::from(*b);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

/// Hash of every row's style runs: `(row, first column, last column, style)` for each maximal
/// run of cells with the same style.
#[must_use]
pub fn style_layout_hash(buf: &Buffer) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let width = usize::from(buf.area.width).max(1);
    for (y, row) in buf.content.chunks(width).enumerate() {
        let mut start = 0;
        for x in 1..=row.len() {
            let ends = x == row.len() || style_key(&row[x]) != style_key(&row[start]);
            if ends {
                let run = format!("{y}:{start}-{}:{};", x - 1, style_key(&row[start]));
                fnv1a(&mut hash, run.as_bytes());
                start = x;
            }
        }
    }
    hash
}

/// Distinct `fg bg modifiers` combinations of `buf` with their cell counts, most used first,
/// then the [`style_layout_hash`] of where they are drawn.
#[must_use]
pub fn style_digest(buf: &Buffer) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for cell in &buf.content {
        *counts.entry(style_key(cell)).or_default() += 1;
    }
    let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = String::from("-- styles (cells) --");
    for (key, n) in rows {
        let _ = write!(out, "\n{n:>5} {key}");
    }
    let _ = write!(
        out,
        "\n-- style runs (row, columns, style) hash {:016x} --",
        style_layout_hash(buf)
    );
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
        assert!(
            style_digest(&dark).starts_with(
                "-- styles (cells) --\n    2 fg #ff0000 bg #000000 bold\n    2 fg reset bg reset -\n\
                 -- style runs (row, columns, style) hash "
            ),
            "{}",
            style_digest(&dark)
        );
        assert_ne!(style_digest(&dark), style_digest(&light));
        remember(&dark);
        assert!(styled("ab".to_owned()).contains("2 fg reset bg reset -\n-- style runs"));
        assert_eq!(styled("ab".to_owned()), "ab", "taken once");
    }

    /// t28c R1-3: a highlight of the same size on another row or column changes the digest,
    /// while the same drawing gives the same digest.
    #[test]
    fn r1_3_moved_highlight_changes_the_digest() {
        let area = Rect::new(0, 0, 6, 3);
        let hl = Style::new()
            .fg(Color::Rgb(0, 0, 0))
            .bg(Color::Rgb(255, 255, 0));
        let draw = |x: u16, y: u16| {
            let mut buf = Buffer::empty(area);
            buf.set_string(0, 0, "row one", Style::new());
            buf.set_string(x, y, "sel", hl);
            buf
        };
        let base = style_digest(&draw(0, 1));
        assert_eq!(base, style_digest(&draw(0, 1)), "deterministic");
        assert_ne!(base, style_digest(&draw(0, 2)), "moved to another row");
        assert_ne!(base, style_digest(&draw(2, 1)), "moved along the row");
        // Same counts in all three: only the position differs.
        let counts = |d: &str| d.lines().filter(|l| !l.starts_with("--")).count();
        assert_eq!(counts(&base), counts(&style_digest(&draw(0, 2))));
    }
}
