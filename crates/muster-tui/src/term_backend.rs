//! A ratatui backend wrapper that keeps complex grapheme clusters from shifting a row (t28a
//! R3-O1, t28b R2-2).
//!
//! ratatui measures each grapheme cluster with `unicode-width` and prints the next cell without
//! moving the cursor when it is the cell right after the previous one. Terminals do not agree on
//! the width of complex clusters: for `हिन्दी` (Devanagari with a virama conjunct) ratatui counts
//! 5 cells, Rex draws 4, tmux 3 and GNU screen 5. When the terminal advances a different
//! number of columns, the rest of the row is printed shifted, and cells that the next frame
//! leaves unchanged keep stale glyphs.
//!
//! [`AnchoredBackend`] keeps any such difference inside the cluster's own cells: before a cell
//! whose symbol is a multi-codepoint cluster or wider than one cell, it blanks the cells the
//! cluster covers, and the cell after it always starts with an explicit cursor move. A cell
//! whose producer forced its width (an inline image carrying an escape sequence) covers only
//! that width.

use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::{Cell, CellDiffOption};
use ratatui::layout::{Position, Size};

/// Wraps a backend so complex clusters cannot shift the rest of a row (see the module docs).
#[derive(Debug)]
pub struct AnchoredBackend<B> {
    inner: B,
}

impl<B> AnchoredBackend<B> {
    /// Wrap `inner`.
    pub const fn new(inner: B) -> Self {
        Self { inner }
    }

    /// The wrapped backend.
    pub const fn inner(&self) -> &B {
        &self.inner
    }
}

/// A cell the terminal may draw with a width other than ratatui's: more than one code point
/// (combining marks, a virama conjunct, ZWJ / VS16 emoji) or more than one cell wide.
fn is_complex(cell: &Cell) -> bool {
    cell.symbol().chars().nth(1).is_some() || covered_width(cell) > 1
}

/// Cells `cell` covers on screen. A producer that puts an escape sequence in a symbol (an
/// inline image: the Kitty transmit sequence plus its placeholder) forces the cell's width, as
/// the text width of such a symbol counts every byte of the payload; ratatui honours the forced
/// width, and so must the blanking below (ticket 26: it wrote thousands of spaces, which
/// wrapped and scrolled the screen).
fn covered_width(cell: &Cell) -> usize {
    match cell.diff_option {
        CellDiffOption::ForcedWidth(w) => usize::from(w.get()),
        _ => unicode_width::UnicodeWidthStr::width(cell.symbol()),
    }
}

impl<B: Backend> Backend for AnchoredBackend<B> {
    type Error = B::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<(u16, u16, &'a Cell)> = content.collect();
        let mut run: Vec<(u16, u16, &'a Cell)> = Vec::new();
        for (x, y, cell) in cells {
            if !is_complex(cell) {
                run.push((x, y, cell));
                continue;
            }
            // Flush the plain run, blank the cells the cluster covers (no stale glyph where the
            // terminal draws it narrower), draw the cluster, and start a new run (each `draw`
            // call begins with a cursor move).
            self.inner.draw(std::mem::take(&mut run).into_iter())?;
            let width = covered_width(cell).max(1);
            let mut blank = cell.clone();
            blank.set_symbol(" ");
            let blanks: Vec<(u16, u16, &Cell)> = (0..width)
                .filter_map(|i| u16::try_from(i).ok().and_then(|i| x.checked_add(i)))
                .map(|bx| (bx, y, &blank))
                .collect();
            self.inner.draw(blanks.into_iter())?;
            self.inner.draw(std::iter::once((x, y, cell)))?;
        }
        self.inner.draw(run.into_iter())
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

impl<B: Write> Write for AnchoredBackend<B> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::CrosstermBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    /// A writer whose bytes the test can read back.
    #[derive(Clone, Default)]
    struct Sink(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Bytes written to draw `next` over `prev` on one row.
    fn output(prev: &str, next: &str) -> String {
        let area = Rect::new(0, 0, 20, 1);
        let mut a = Buffer::empty(area);
        a.set_string(0, 0, prev, Style::new());
        let mut b = Buffer::empty(area);
        b.set_string(0, 0, next, Style::new());
        let sink = Sink::default();
        let mut backend = AnchoredBackend::new(CrosstermBackend::new(sink.clone()));
        backend.draw(a.diff(&b).into_iter()).unwrap();
        Write::flush(&mut backend).unwrap();
        let bytes = sink.0.borrow().clone();
        String::from_utf8(bytes).unwrap()
    }

    /// t28a R3-O1: after a Devanagari conjunct (ratatui: 3 cells; Rex draws 2, tmux 1) the
    /// following text is placed with an explicit cursor move, and the cells the cluster covers
    /// are blanked first, so no glyph of the previous frame survives next to it.
    #[test]
    fn r3_o1_text_after_a_complex_cluster_is_anchored_and_its_cells_blanked() {
        let out = output("Купить йогурт", "ab\u{928}\u{94d}\u{926}\u{940}cd");
        // `न्दी` sits at x = 2..=4 (0-based); `c` is at x = 5 (1-based column 6).
        let cluster = out
            .find("\u{928}\u{94d}\u{926}\u{940}")
            .expect("cluster drawn");
        let c = out.rfind('c').expect("c drawn");
        assert!(
            out[cluster..c].contains("\u{1b}[1;6H"),
            "cursor move to column 6 before `c`: {out:?}"
        );
        assert!(
            out[..cluster].contains("\u{1b}[1;3H   "),
            "cells blanked: {out:?}"
        );
    }

    /// Ticket 26 (terminal QA, Rex): an inline-image cell carries the Kitty transmit escape
    /// sequence in its symbol, with a forced width of one cell (ratatui-image). Its text width
    /// is thousands of "cells", and blanking that many cells wrote a screenful of spaces that
    /// wrapped and scrolled the terminal, so the reader showed a blank screen with text holes
    /// the first time an article image was drawn. The cell must cover only its forced width.
    #[test]
    fn t26_escape_carrier_cell_blanks_only_its_forced_width() {
        use std::num::NonZeroU16;

        use ratatui::buffer::CellDiffOption;

        let area = Rect::new(0, 0, 20, 2);
        let prev = Buffer::empty(area);
        let mut next = Buffer::empty(area);
        next.set_string(0, 1, "after", Style::new());
        let payload = "A".repeat(4000);
        let symbol =
            format!("\u{1b}_Gq=2,i=7,a=T,U=1,f=32,m=0;{payload}\u{1b}\\\u{10EEEE}\u{305}\u{305}");
        next[(3, 0)]
            .set_symbol(&symbol)
            .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::new(1).unwrap()));
        let sink = Sink::default();
        let mut backend = AnchoredBackend::new(CrosstermBackend::new(sink.clone()));
        backend.draw(prev.diff(&next).into_iter()).unwrap();
        Write::flush(&mut backend).unwrap();
        let out = String::from_utf8(sink.0.borrow().clone()).unwrap();
        let longest_blank_run = out.split(|c| c != ' ').map(str::len).max().unwrap_or(0);
        assert!(
            longest_blank_run <= 20,
            "no run of spaces wider than the row: {longest_blank_run}"
        );
        assert!(out.contains(&symbol), "the image cell is drawn as is");
        assert!(out.contains("after"));
    }

    /// Plain text is drawn in one contiguous run (no extra cursor moves).
    #[test]
    fn plain_rows_are_unchanged() {
        let out = output("xxxx", "abcd");
        assert_eq!(out.matches("\u{1b}[1;").count(), 1, "{out:?}");
    }
}
