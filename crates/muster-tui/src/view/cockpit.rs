//! `cockpit` preset (high-density shared-wall grid, reversed tile labels, powerline header,
//! 2-row key-hint + vim-style `NORMAL` status line; SPEC §12.1).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::{Model, Screen};
use crate::view::{Breakpoint, screens, status_bar_line};

pub fn render(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    render_powerline_header(frame, model, rows[0]);
    screens::render_active_screen(frame, model, rows[1], bp);
    render_key_hint_row(frame, model, rows[2]);
    render_status_line(frame, model, rows[3]);
}

fn render_powerline_header(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let g = model.glyphs;
    let mut spans = vec![
        Span::styled(" MUSTER ", model.theme.reversed_accent_style()),
        Span::styled(" ", model.theme.surface_style()),
    ];

    for screen in Screen::PRIMARY {
        let active = model.screen == screen;
        let label = format!(" {}:{} ", screen.key_label(), screen.title().to_uppercase());
        let style = if active {
            model.theme.accent_style()
        } else {
            model.theme.muted_style()
        };
        spans.push(Span::styled(label, style));
    }

    let settings_label = if area.width >= 128 {
        " ,:SETTINGS "
    } else {
        " ,:SET "
    };
    let settings_style = if model.screen == Screen::Settings {
        model.theme.accent_style()
    } else {
        model.theme.muted_style()
    };
    spans.push(Span::styled(settings_label, settings_style));

    spans.push(Span::styled(
        format!(
            " | {} {} | {} {} | {} ",
            g.context_dot(),
            model.active_context_label(),
            g.sync(),
            model.sync_status,
            model.clock_label,
        ),
        model.theme.muted_style(),
    ));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(model.theme.surface_style()),
        area,
    );
}

fn render_key_hint_row(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let hints = Line::from(vec![
        Span::styled(" 1-7", model.theme.accent_style()),
        Span::styled(" screens  ", model.theme.muted_style()),
        Span::styled(",", model.theme.accent_style()),
        Span::styled(" settings  ", model.theme.muted_style()),
        Span::styled("@", model.theme.accent_style()),
        Span::styled(" context  ", model.theme.muted_style()),
        Span::styled("ctrl-k", model.theme.accent_style()),
        Span::styled(" palette  ", model.theme.muted_style()),
        Span::styled("ctrl-s", model.theme.accent_style()),
        Span::styled(" scramble  ", model.theme.muted_style()),
        Span::styled(
            super::global_key_label(model, crate::keymap::Action::OpenHelp)
                .unwrap_or_else(|| "?".to_owned()),
            model.theme.accent_style(),
        ),
        Span::styled(" help  ", model.theme.muted_style()),
        Span::styled("q/Q", model.theme.accent_style()),
        Span::styled(" quit", model.theme.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(hints).style(model.theme.base_style()), area);
}

fn render_status_line(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let mode = if model.scramble { "SCRAMBLE" } else { "NORMAL" };
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(10),
            Constraint::Min(10),
            Constraint::Length(18),
        ])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {mode:<8} "),
            model.theme.reversed_accent_style(),
        ))),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(status_bar_line(model)).style(model.theme.surface_style()),
        cols[1],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {} ", model.theme.name),
            model.theme.muted_style(),
        )))
        .alignment(ratatui::layout::Alignment::Right)
        .style(model.theme.surface_style()),
        cols[2],
    );
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use muster_core::MusterConfig;
    use muster_core::config::UiPreset;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::model::{Model, Screen};
    use crate::theme::ColorCapability;

    #[test]
    fn b33_cockpit_top_bar_exposes_settings() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        model.preset = UiPreset::Cockpit;
        model.screen = Screen::Settings;

        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| crate::view::render(f, &model)).unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..120).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(
            top_row.contains(",:SET"),
            "Cockpit top bar should expose Settings entry; got:\n{top_row}"
        );
        let hint_row: String = (0..120).map(|x| buf[(x, 38)].symbol()).collect();
        assert!(
            hint_row.contains(", settings"),
            "Cockpit key hint row should mention ', settings'; got:\n{hint_row}"
        );
    }
}
