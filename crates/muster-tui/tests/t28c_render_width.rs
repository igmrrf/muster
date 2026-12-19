//! Ticket 28 batch c fix-1 (R1-1): VS16 emoji and Devanagari text drawn through the full
//! `view::render` path (the `normalize_emoji` pass and grapheme-aware fitting), not only the
//! helpers' unit tests.

use std::time::Instant;

use muster_core::MusterConfig;
use muster_tui::{ColorCapability, Model, ToastLevel, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn rendered(text: &str, w: u16, h: u16) -> Buffer {
    let mut m = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::NoColor,
        Instant::now(),
    );
    m.push_toast(ToastLevel::Warn, text, Instant::now());
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::render(f, &m)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn find_row(buf: &Buffer, needle: &str) -> Option<u16> {
    (0..buf.area.height).find(|y| row_text(buf, *y).contains(needle))
}

/// `⚠️` (U+26A0 U+FE0F) is drawn as the bare 1-cell `⚠` plus the blank cell ratatui reserved, so
/// no cell carries VS16 (terminals disagree on its width). Fails if `view::render` stops
/// calling `fit::normalize_emoji`.
#[test]
fn r1_1_vs16_emoji_is_drawn_bare_through_view_render() {
    for (w, h) in [(80, 24), (120, 40)] {
        let buf = rendered("\u{26a0}\u{fe0f} deploy check", w, h);
        let y = find_row(&buf, "deploy check").unwrap_or_else(|| panic!("{w}x{h}: toast row"));
        assert!(
            buf.content.iter().all(|c| !c.symbol().contains('\u{fe0f}')),
            "{w}x{h}: a cell still carries VS16: {:?}",
            row_text(&buf, y)
        );
        let x = (0..w)
            .find(|x| buf[(*x, y)].symbol() == "\u{26a0}")
            .unwrap_or_else(|| panic!("{w}x{h}: bare warning sign: {:?}", row_text(&buf, y)));
        assert_eq!(
            buf[(x + 1, y)].symbol(),
            " ",
            "{w}x{h}: reserved blank cell"
        );
    }
}

/// A Devanagari conjunct is measured per grapheme cluster: the text after it stays on the same
/// row, intact, and the row is no wider than the screen.
#[test]
fn r1_1_devanagari_toast_text_keeps_its_tail() {
    let buf = rendered(
        "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940} \u{92a}\u{93e}\u{920} done",
        80,
        24,
    );
    let y = find_row(&buf, "done").expect("tail on screen");
    let row = row_text(&buf, y);
    assert!(row.contains("\u{928}\u{94d}\u{926}\u{940}"), "{row:?}");
    assert!(
        row.find("\u{939}\u{93f}").unwrap() < row.find("done").unwrap(),
        "{row:?}"
    );
}
