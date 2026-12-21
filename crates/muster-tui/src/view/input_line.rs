//! Single-line text inputs that scroll horizontally (B21): the end of the text and the cursor
//! stay visible once the value is wider than its field, like Quick-add.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

/// Columns to scroll so the last of `cols` columns (text plus cursor) is inside `width`.
#[must_use]
pub fn tail_scroll(cols: usize, width: u16) -> u16 {
    u16::try_from(cols.saturating_sub(usize::from(width))).unwrap_or(u16::MAX)
}

/// Draw `line` (the editable text with its cursor glyph last) into `area`, scrolled so the
/// cursor stays visible.
pub fn render_scrolled(frame: &mut Frame<'_>, line: Line<'static>, area: Rect) {
    let cols: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
    let scroll = tail_scroll(cols, area.width);
    frame.render_widget(Paragraph::new(line).scroll((0, scroll)), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_scroll_keeps_end_and_cursor_visible() {
        assert_eq!(tail_scroll(10, 20), 0);
        assert_eq!(tail_scroll(20, 20), 0);
        assert_eq!(tail_scroll(21, 20), 1);
        assert_eq!(tail_scroll(101, 20), 81);
    }

    fn screen(model: &crate::model::Model, w: u16, h: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| crate::view::render(f, model)).unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn model() -> (crate::model::Model, std::time::Instant) {
        let now = std::time::Instant::now();
        (
            crate::model::Model::new(
                muster_core::MusterConfig::default(),
                None,
                crate::theme::ColorCapability::TrueColor,
                now,
            ),
            now,
        )
    }

    fn type_str(model: &mut crate::model::Model, text: &str, now: std::time::Instant) {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for c in text.chars() {
            model.update(
                crate::model::Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
                now,
            );
        }
    }

    /// AC-S5: a palette query wider than the field keeps its end (where typing happens)
    /// visible at 80x24 and 120x40.
    #[test]
    fn b21_palette_query_scrolls_horizontally() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for (w, h) in [(80, 24), (120, 40)] {
            let (mut model, now) = model();
            model.update(
                crate::model::Message::Key(KeyEvent::new(
                    KeyCode::Char('k'),
                    KeyModifiers::CONTROL,
                )),
                now,
            );
            let query = format!("{}TAIL", "x".repeat(90));
            type_str(&mut model, &query, now);
            let out = screen(&model, w, h);
            assert!(
                out.contains("xxxTAIL_"),
                "{w}x{h}: query end hidden:\n{out}"
            );
        }
    }

    /// AC-S5: the Settings prompt line scrolls a long value instead of cutting it off.
    #[test]
    fn b21_settings_prompt_scrolls_horizontally() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (mut model, now) = model();
        let ws = muster_core::Workspace::new(
            "Side Gig",
            "side-gig",
            muster_core::WorkspaceKind::Personal,
            None,
            model.now_timestamp(),
        )
        .unwrap();
        model.home.settings.ws_selected = Some(ws.id);
        model.workspaces = vec![ws];
        model.screen = crate::model::Screen::Settings;
        model.home.settings.tab = crate::home::settings::SettingsTab::Workspaces;
        model.home.settings.ws_field = Some(3);
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        let value = format!("{}END", "9".repeat(55));
        type_str(&mut model, &value, now);
        let out = screen(&model, 80, 24);
        assert!(out.contains("Work hours"), "label missing:\n{out}");
        assert!(out.contains("999END_"), "input end hidden:\n{out}");

        // A short value still shows the key hint beside it at a wide terminal.
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            now,
        );
        type_str(&mut model, "09:00-17:00", now);
        let out = screen(&model, 120, 40);
        assert!(out.contains("09:00-17:00_"), "{out}");
        assert!(out.contains("enter save  esc cancel"), "{out}");
    }
}
