//! Kanban Board layout for the Tasks screen (SPEC §6.4): one column per status, optional WIP
//! limits (amber header + `WIP!` marker when exceeded), `h`/`l` column focus, `H`/`L` moves, and
//! best-effort mouse hit-testing.

use muster_core::TaskStatus;
use muster_core::config::IconSet;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::Model;
use crate::task_views::{BOARD_COLUMNS, BoardHitMap};
use crate::tasks_state::format_relative_due;
use crate::view::screens::{priority_style, status_color_style};

/// Minimum width of one rendered column (narrow terminals show a sliding window of columns).
const MIN_COLUMN_WIDTH: u16 = 18;
/// Header rows above the cards (name, count / WIP, rule).
const HEADER_ROWS: u16 = 3;
/// Rows per card.
const CARD_HEIGHT: u16 = 2;

/// Human label for a Board column.
#[must_use]
pub fn column_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Inbox => "INBOX",
        TaskStatus::Todo => "TODO",
        TaskStatus::Next => "NEXT",
        TaskStatus::InProgress => "IN PROGRESS",
        TaskStatus::Waiting => "WAITING",
        TaskStatus::Someday => "SOMEDAY",
        TaskStatus::Done => "DONE",
        TaskStatus::Cancelled => "CANCELLED",
    }
}

/// Truncate `text` to `max` characters, appending an ellipsis when cut.
#[must_use]
pub fn truncate(text: &str, max: usize, ascii: bool) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return text.chars().take(max).collect();
    }
    let ellipsis = if ascii { "~" } else { "…" };
    let mut out: String = text.chars().take(max - 1).collect();
    out.push_str(ellipsis);
    out
}

/// Render the Board into `area` (inner area of the Tasks panel).
pub fn render_board(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let mut hits = BoardHitMap::default();
    if area.width < 4 || area.height < 3 {
        *model.views.board_hits.borrow_mut() = hits;
        return;
    }
    let ascii = model.glyphs.icon_set == IconSet::Ascii;
    let columns = model.board_columns();
    let total = columns.len();
    let fit = usize::from((area.width / MIN_COLUMN_WIDTH).max(1)).min(total);
    let focus = model.views.board.col.min(total - 1);
    let start = if focus < fit {
        0
    } else {
        (focus + 1 - fit).min(total - fit)
    };
    let shown = &columns[start..start + fit];

    let constraints: Vec<Constraint> = (0..fit).map(|_| Constraint::Ratio(1, fit as u32)).collect();
    let rects = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .spacing(1)
        .split(area);

    let open_ids = model.open_ids();
    let now = model.now_timestamp();

    for (offset, ((status, tasks), rect)) in shown.iter().zip(rects.iter()).enumerate() {
        let col_idx = start + offset;
        let focused = col_idx == focus;
        hits.columns.push((*rect, col_idx));
        let width = usize::from(rect.width);

        // Header: name, count, WIP limit; amber + `WIP!` when exceeded (never colour-only).
        let limit = model.config.config.board.wip_limit(*status);
        let count = tasks.len();
        let over = limit.is_some_and(|l| count > l as usize);
        let marker = if focused {
            if ascii { "> " } else { "▸ " }
        } else {
            "  "
        };
        let mut name = format!("{marker}{}", column_label(*status));
        if offset == 0 && start > 0 {
            name = format!("{}{name}", if ascii { "<" } else { "‹" });
        }
        if offset + 1 == fit && start + fit < total {
            name.push_str(if ascii { " >" } else { " ›" });
        }
        let mut stats = match limit {
            Some(l) => format!("  {count}/{l}"),
            None => format!("  {count}"),
        };
        if over {
            stats.push_str(" WIP!");
        }
        let header_style = if over {
            model.theme.warn_style().add_modifier(Modifier::BOLD)
        } else if focused {
            model.theme.accent_style().add_modifier(Modifier::BOLD)
        } else {
            model.theme.muted_style().add_modifier(Modifier::BOLD)
        };
        let mut lines = vec![
            Line::from(Span::styled(truncate(&name, width, ascii), header_style)),
            Line::from(Span::styled(
                truncate(&stats, width, ascii),
                if over {
                    model.theme.warn_style().add_modifier(Modifier::BOLD)
                } else {
                    model.theme.muted_style()
                },
            )),
            Line::from(Span::styled(
                model.glyphs.h_rule().repeat(width),
                if over {
                    model.theme.warn_style()
                } else {
                    model.theme.border_style(focused)
                },
            )),
        ];

        let body_height = rect.height.saturating_sub(HEADER_ROWS);
        let capacity = usize::from(body_height / CARD_HEIGHT).max(1);
        let selected_row = if focused {
            Some(model.views.board.row)
        } else {
            None
        };
        let needs_more = tasks.len() > capacity;
        let slots = if needs_more {
            capacity.saturating_sub(1).max(1)
        } else {
            capacity
        };
        let scroll = selected_row
            .map(|r| (r + 1).saturating_sub(slots))
            .unwrap_or(0);

        if tasks.is_empty() {
            lines.push(Line::from(Span::styled(
                truncate("  (empty)", width, ascii),
                model.theme.muted_style(),
            )));
        }
        let take = tasks.len().saturating_sub(scroll).min(slots);
        let remaining = tasks.len().saturating_sub(scroll + take);
        for (row_idx, task) in tasks.iter().enumerate().skip(scroll).take(take) {
            let selected = selected_row == Some(row_idx);
            let visual = model.visual_selected.contains(&task.id);
            let blocked = model.is_task_blocked(task, &open_ids);
            let glyph = model.glyphs.status(task.status, blocked);
            let title_style = if selected {
                model.theme.selected_style()
            } else if visual {
                model.theme.info_style().add_modifier(Modifier::BOLD)
            } else {
                model.theme.base_style()
            };
            let sel = if visual { "*" } else { " " };
            let title_room = width.saturating_sub(4);
            let line1 = Line::from(vec![
                Span::styled(sel.to_owned(), priority_style(model, task.priority)),
                Span::styled(
                    format!("{glyph} "),
                    status_color_style(model, task.status, blocked),
                ),
                Span::styled(
                    truncate(&model.display_text(&task.title), title_room, ascii),
                    title_style,
                ),
            ]);
            let mut meta = format!("   #{}", task.display_id.get());
            if task.priority.level() > 0 {
                meta.push_str(&format!(" !{}", task.priority.level()));
            }
            let mut spans = vec![Span::styled(meta.clone(), model.theme.muted_style())];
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
            lines.push(line1);
            lines.push(Line::from(spans));
            let card_y = rect
                .y
                .saturating_add(HEADER_ROWS)
                .saturating_add(((row_idx - scroll) as u16).saturating_mul(CARD_HEIGHT));
            hits.cards.push((
                Rect::new(rect.x, card_y, rect.width, CARD_HEIGHT),
                col_idx,
                row_idx,
            ));
        }
        if remaining > 0 {
            lines.push(Line::from(Span::styled(
                truncate(&format!("  +{remaining} more"), width, ascii),
                model.theme.muted_style(),
            )));
        }
        frame.render_widget(Paragraph::new(lines), *rect);
    }

    debug_assert_eq!(BOARD_COLUMNS.len(), total);
    *model.views.board_hits.borrow_mut() = hits;
}
