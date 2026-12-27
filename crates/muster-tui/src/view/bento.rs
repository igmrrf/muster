//! `bento` preset (rounded card borders, 1-col gaps, top tab bar + bottom status bar; SPEC §12.1).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::model::{Model, Screen};
use crate::view::{BarFit, Breakpoint, fitting_bar, nav_key, screens, spans_width};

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
    let build = |fit: BarFit| {
        let mut tabs: Vec<Span<'static>> = Vec::new();
        for screen in Screen::PRIMARY {
            let active = model.screen == screen;
            let badge = if screen == Screen::Inbox && inbox_count > 0 && fit != BarFit::TitlesOnly {
                format!("({inbox_count})")
            } else {
                String::new()
            };
            let label = format!(
                " {}{}{badge} ",
                nav_key(model, screen, " ", fit),
                screen.title()
            );
            let style = if active {
                model.theme.reversed_accent_style()
            } else {
                model.theme.muted_style()
            };
            tabs.push(Span::styled(label, style));
            if fit < BarFit::Tight {
                tabs.push(Span::raw(" "));
            }
        }
        let settings_style = if model.screen == Screen::Settings {
            model.theme.reversed_accent_style()
        } else {
            model.theme.muted_style()
        };
        let title = if fit < BarFit::Tight {
            "Settings"
        } else {
            "Set"
        };
        let settings = format!(" {}{title} ", nav_key(model, Screen::Settings, " ", fit));
        tabs.push(Span::styled(settings, settings_style));
        tabs
    };
    let tabs = fitting_bar(usize::from(inner.width), build);

    frame.render_widget(Paragraph::new(Line::from(tabs)), inner);
}

fn render_footer(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    // One hint line: the screen's keys merged with the global keys, right of the status, with
    // a right margin of one cell.
    let (status, hints) = super::hints::status_and_hints(
        model,
        super::hints::GlobalSet::Bento,
        usize::from(area.width.saturating_sub(1)),
        frame.area().width,
    );
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(u16::try_from(spans_width(&hints.spans) + 1).unwrap_or(u16::MAX)),
        ])
        .split(area);

    frame.render_widget(
        Paragraph::new(status).style(model.theme.surface_style()),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(hints).style(model.theme.surface_style()),
        cols[1],
    );
}
