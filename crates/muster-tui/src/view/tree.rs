//! Collapsible Tree layout for the Tasks screen (SPEC §6.4): project → task → subtasks outline
//! with vim folds (`za` / `zo` / `zc`), 3 levels expanded by default.

use muster_core::config::IconSet;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::Model;
use crate::task_views::TreeRowKind;
use crate::tasks_state::format_relative_due;
use crate::view::board::truncate;
use crate::view::screens::status_color_style;

/// Fold marker glyphs `(expanded, collapsed)` for the active icon set.
#[must_use]
pub const fn fold_glyphs(icons: IconSet) -> (&'static str, &'static str) {
    match icons {
        IconSet::Ascii => ("-", "+"),
        IconSet::Nerd | IconSet::Unicode => ("▾", "▸"),
    }
}

/// Render the Tree outline into `area`.
pub fn render_tree(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let rows = model.tree_rows();
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "No tasks in this view.",
                    model.theme.muted_style(),
                )),
                Line::from(vec![
                    Span::styled("a", model.theme.accent_style()),
                    Span::styled(" add task  ", model.theme.muted_style()),
                    Span::styled("/", model.theme.accent_style()),
                    Span::styled(" filter", model.theme.muted_style()),
                ]),
            ]),
            area,
        );
        return;
    }
    let ascii = model.glyphs.icon_set == IconSet::Ascii;
    let (open_g, closed_g) = fold_glyphs(model.glyphs.icon_set);
    let open_ids = model.open_ids();
    let now = model.now_timestamp();
    let height = usize::from(area.height).max(1);
    let scroll = (model.selected_index + 1).saturating_sub(height);
    let width = usize::from(area.width);

    let mut lines = Vec::new();
    for (idx, row) in rows.iter().enumerate().skip(scroll).take(height) {
        let selected = idx == model.selected_index;
        let indent = "  ".repeat(row.depth);
        let fold = if row.child_count == 0 {
            " "
        } else if row.expanded {
            open_g
        } else {
            closed_g
        };
        match &row.kind {
            TreeRowKind::Project { id, label, count } => {
                let sigil = if id.is_some() { "+" } else { "" };
                let style = if selected {
                    model.theme.selected_style()
                } else {
                    model.theme.accent_style().add_modifier(Modifier::BOLD)
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("{indent}{fold} "), model.theme.accent_style()),
                    Span::styled(
                        truncate(&format!("{sigil}{label}"), width.saturating_sub(10), ascii),
                        style,
                    ),
                    Span::styled(format!("  ({count})"), model.theme.muted_style()),
                ]));
            }
            TreeRowKind::Task(task) => {
                let blocked = model.is_task_blocked(task, &open_ids);
                let glyph = model.glyphs.status(task.status, blocked);
                let visual = model.visual_selected.contains(&task.id);
                let title_style = if selected {
                    model.theme.selected_style()
                } else if visual {
                    model.theme.info_style().add_modifier(Modifier::BOLD)
                } else if task.status.is_terminal() {
                    model.theme.muted_style()
                } else {
                    model.theme.base_style()
                };
                let prefix = format!("{indent}{fold} ");
                let room = width.saturating_sub(prefix.chars().count() + 18);
                let mut spans = vec![
                    Span::styled(prefix, model.theme.muted_style()),
                    Span::styled(
                        format!("{glyph} "),
                        status_color_style(model, task.status, blocked),
                    ),
                    Span::styled(
                        truncate(&model.display_text(&task.title), room.max(8), ascii),
                        title_style,
                    ),
                    Span::styled(
                        format!("  #{}", task.display_id.get()),
                        model.theme.muted_style(),
                    ),
                ];
                if let Some((due, overdue)) = format_relative_due(task, now) {
                    spans.push(Span::styled(
                        format!(" {due}"),
                        if overdue {
                            model.theme.danger_style()
                        } else {
                            model.theme.warn_style()
                        },
                    ));
                }
                if row.child_count > 0 && !row.expanded {
                    spans.push(Span::styled(
                        format!(" [+{}]", row.child_count),
                        model.theme.info_style(),
                    ));
                }
                lines.push(Line::from(spans));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}
