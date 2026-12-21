//! `bento` preset (rounded card borders, 1-col gaps, top tab bar + bottom status bar; SPEC §12.1).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::model::{Model, Screen};
use crate::view::{Breakpoint, screens, status_bar_line};

pub fn render(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, model, rows[0]);
    screens::render_active_screen(frame, model, rows[1], bp);
    render_footer(frame, model, rows[2]);
}

fn render_header(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let g = model.glyphs;
    let sep = format!(" {} ", g.sep_dot());
    let title = format!(
        " Muster{sep}{}{sep}{} {}{sep}{} {} ",
        model.clock_label,
        g.context_dot(),
        model.active_context_label(),
        g.sync(),
        model.sync_status,
    );

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(g.rounded_borders())
        .border_style(model.theme.border_style(false))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.base_style());

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inbox_count = model.inbox_count();
    let mut tabs: Vec<Span<'static>> = Vec::new();
    for screen in Screen::PRIMARY {
        let active = model.screen == screen;
        let badge = if screen == Screen::Inbox && inbox_count > 0 {
            format!("({inbox_count})")
        } else {
            String::new()
        };
        let label = format!(" {} {}{} ", screen.key_label(), screen.title(), badge);
        let style = if active {
            model.theme.reversed_accent_style()
        } else {
            model.theme.muted_style()
        };
        tabs.push(Span::styled(label, style));
        tabs.push(Span::raw(" "));
    }
    let settings_style = if model.screen == Screen::Settings {
        model.theme.reversed_accent_style()
    } else {
        model.theme.muted_style()
    };
    tabs.push(Span::styled(" , Settings ", settings_style));

    frame.render_widget(Paragraph::new(Line::from(tabs)), inner);
}

fn render_footer(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(34)])
        .split(area);

    frame.render_widget(
        Paragraph::new(status_bar_line(model)).style(model.theme.surface_style()),
        cols[0],
    );
    let hints = Line::from(vec![
        Span::styled(" @", model.theme.accent_style()),
        Span::styled(" ctx ", model.theme.muted_style()),
        Span::styled("ctrl-k", model.theme.accent_style()),
        Span::styled(" cmd ", model.theme.muted_style()),
        Span::styled(
            super::global_key_label(model, crate::keymap::Action::OpenHelp)
                .unwrap_or_else(|| "?".to_owned()),
            model.theme.accent_style(),
        ),
        Span::styled(" help ", model.theme.muted_style()),
        Span::styled("q", model.theme.accent_style()),
        Span::styled(" quit ", model.theme.muted_style()),
    ]);
    frame.render_widget(
        Paragraph::new(hints)
            .alignment(ratatui::layout::Alignment::Right)
            .style(model.theme.surface_style()),
        cols[1],
    );
}
