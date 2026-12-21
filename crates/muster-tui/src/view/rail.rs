//! `rail` preset (default — borderless, calm, collapsible left navigation & workspace rail; SPEC §12.1).

use muster_core::Context;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::{FocusPane, Model, Screen};
use crate::view::{Breakpoint, screens, status_bar_line};

pub fn render(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let rail_width = if model.rail_collapsed || bp == Breakpoint::Narrow {
        5
    } else if bp == Breakpoint::Wide {
        26
    } else {
        22
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(rail_width),
            Constraint::Length(1),
            Constraint::Min(10),
        ])
        .split(area);

    render_rail(frame, model, cols[0], rail_width == 5);
    render_vertical_rule(frame, model, cols[1]);
    render_main(frame, model, cols[2], bp);
}

fn render_rail(frame: &mut Frame<'_>, model: &Model, area: Rect, icon_only: bool) {
    let g = model.glyphs;
    let rail_focused = model.focus == FocusPane::Rail;
    let mut lines: Vec<Line<'static>> = Vec::new();

    if icon_only {
        lines.push(Line::from(Span::styled(" M", model.theme.accent_style())));
        lines.push(Line::from(Span::styled(
            g.h_rule().repeat(area.width as usize),
            model.theme.border_style(rail_focused),
        )));
        for screen in Screen::PRIMARY {
            let active = model.screen == screen;
            let style = if active {
                model.theme.reversed_accent_style()
            } else {
                model.theme.muted_style()
            };
            lines.push(Line::from(Span::styled(
                format!(" {} {}", screen.key_label(), g.screen_icon(screen.index())),
                style,
            )));
        }
        let settings_style = if model.screen == Screen::Settings {
            model.theme.reversed_accent_style()
        } else {
            model.theme.muted_style()
        };
        lines.push(Line::from(Span::styled(
            format!(" , {}", g.screen_icon(8)),
            settings_style,
        )));
    } else {
        let title_style = if rail_focused {
            model.theme.accent_style()
        } else {
            model.theme.base_style().add_modifier(Modifier::BOLD)
        };
        lines.push(Line::from(vec![
            Span::styled(" Muster", title_style),
            Span::styled("  [rail]", model.theme.muted_style()),
        ]));
        lines.push(Line::from(Span::styled(
            g.h_rule().repeat(area.width as usize),
            model.theme.border_style(rail_focused),
        )));

        let inbox_count = model.inbox_count();
        for screen in Screen::PRIMARY {
            let active = model.screen == screen;
            let badge = if screen == Screen::Inbox && inbox_count > 0 {
                format!(" ({inbox_count})")
            } else {
                String::new()
            };
            let label = format!(" {} {}{badge}", screen.key_label(), screen.title());
            let style = if active {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            lines.push(Line::from(Span::styled(label, style)));
        }
        let settings_style = if model.screen == Screen::Settings {
            model.theme.selected_style()
        } else {
            model.theme.muted_style()
        };
        lines.push(Line::from(Span::styled(" , Settings", settings_style)));

        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " WORKSPACES",
            model.theme.muted_style().add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(
            g.h_rule().repeat(area.width as usize),
            model.theme.border_style(false),
        )));

        let all_active = model.active_context == Context::All;
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", g.context_dot()),
                if all_active {
                    model.theme.accent_style()
                } else {
                    model.theme.muted_style()
                },
            ),
            Span::styled(
                "All",
                if all_active {
                    model.theme.selected_style()
                } else {
                    model.theme.base_style()
                },
            ),
        ]));

        for ws in &model.workspaces {
            let is_active = model.active_context == Context::Workspace(ws.id);
            let indent = if ws.parent_id.is_some() { "   " } else { " " };
            let dot_color = model
                .theme
                .resolve_color(ws.color.as_deref(), model.theme.tokens.accent);
            let dot_style = if model.theme.capability == crate::theme::ColorCapability::NoColor {
                model.theme.base_style()
            } else {
                ratatui::style::Style::default().fg(dot_color)
            };
            let name_style = if is_active {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            lines.push(Line::from(vec![
                Span::raw(indent),
                Span::styled(format!("{} ", g.workspace_dot()), dot_style),
                Span::styled(model.display_text(&ws.name), name_style),
            ]));
        }
    }

    frame.render_widget(
        Paragraph::new(lines).style(model.theme.surface_style()),
        area,
    );
}

fn render_vertical_rule(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let ch = model.glyphs.v_rule();
    let lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled(ch, model.theme.border_style(false))))
        .collect();
    frame.render_widget(Paragraph::new(lines).style(model.theme.base_style()), area);
}

fn render_main(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    let g = model.glyphs;
    let sep = format!(" {} ", g.sep_dot());
    let header_left = format!(" {}", model.screen.title());
    let header_right = format!(
        "{} {}{sep}{} {}{sep}{} ",
        g.context_dot(),
        model.active_context_label(),
        g.sync(),
        model.sync_status,
        model.clock_label,
    );
    let pad = (rows[0].width as usize)
        .saturating_sub(header_left.chars().count() + header_right.chars().count());
    let header = Line::from(vec![
        Span::styled(header_left, model.theme.accent_style()),
        Span::raw(" ".repeat(pad)),
        Span::styled(header_right, model.theme.muted_style()),
    ]);
    frame.render_widget(
        Paragraph::new(header).style(model.theme.base_style()),
        rows[0],
    );

    let rule = g.h_rule().repeat(rows[1].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            rule.clone(),
            model.theme.border_style(false),
        ))),
        rows[1],
    );

    screens::render_active_screen(frame, model, rows[2], bp);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            rule,
            model.theme.border_style(false),
        ))),
        rows[3],
    );

    let footer_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(26)])
        .split(rows[4]);
    frame.render_widget(
        Paragraph::new(status_bar_line(model)).style(model.theme.base_style()),
        footer_cols[0],
    );
    let hints = Line::from(vec![
        Span::styled("ctrl-k", model.theme.accent_style()),
        Span::styled(" cmd  ", model.theme.muted_style()),
        Span::styled(
            super::global_key_label(model, crate::keymap::Action::OpenHelp)
                .unwrap_or_else(|| "?".to_owned()),
            model.theme.accent_style(),
        ),
        Span::styled(" help  ", model.theme.muted_style()),
        Span::styled("q", model.theme.accent_style()),
        Span::styled(" quit", model.theme.muted_style()),
    ]);
    frame.render_widget(
        Paragraph::new(hints)
            .alignment(ratatui::layout::Alignment::Right)
            .style(model.theme.base_style()),
        footer_cols[1],
    );
}
