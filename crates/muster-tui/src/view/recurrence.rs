//! Recurrence & rollover view pieces (§6.7): next-5-dates preview line, `↻ rolled n×` badge,
//! the "this instance / this and following" scope prompt, and the Detail "Repeat" editor.

use jiff::civil::Date;
use muster_core::{Task, needs_rollover_review};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::model::Model;
use crate::recurrence_ui::{SeriesScopeState, format_preview_date};
use crate::tasks_state::InlinePromptState;

/// `Next: Thu 31 Dec · Sun 31 Jan '27 · Sun 28 Feb · …` preview line (unwrapped).
#[must_use]
pub fn preview_line(model: &Model, label: &str, dates: &[Date]) -> Line<'static> {
    preview_lines(model, label, dates, u16::MAX)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// The preview wrapped to `width` columns with a hanging indent under the first date, breaking
/// only between dates (P-16), so a continuation never starts at column 0 or splits a date.
#[must_use]
pub fn preview_lines(model: &Model, label: &str, dates: &[Date], width: u16) -> Vec<Line<'static>> {
    let today = model.today_date();
    let sep = format!(" {} ", model.glyphs.sep_dot());
    let items: Vec<String> = if dates.is_empty() {
        vec!["no further occurrences".to_owned()]
    } else {
        // Show the year suffix only when it changes (from today, then from the previous date).
        let mut prev = today;
        dates
            .iter()
            .map(|d| {
                let label = format_preview_date(*d, prev);
                prev = *d;
                label
            })
            .collect()
    };
    let cols = |s: &str| Span::raw(s.to_owned()).width();
    let indent = cols(label);
    let width = usize::from(width);
    let mut rows: Vec<String> = vec![String::new()];
    for item in items {
        let row = rows.last_mut().expect("one row");
        if row.is_empty() {
            row.push_str(&item);
            continue;
        }
        if indent + cols(row) + cols(&sep) + cols(&item) <= width {
            row.push_str(&sep);
            row.push_str(&item);
        } else {
            rows.push(item);
        }
    }
    rows.into_iter()
        .enumerate()
        .map(|(i, text)| {
            let head = if i == 0 {
                label.to_owned()
            } else {
                " ".repeat(indent)
            };
            Line::from(vec![
                Span::styled(head, model.theme.muted_style()),
                Span::styled(text, model.theme.info_style()),
            ])
        })
        .collect()
}

/// Style for a rollover badge: warning once the task is flagged for Shutdown review.
#[must_use]
pub fn rollover_style(model: &Model, task: &Task) -> Style {
    if needs_rollover_review(task) {
        model.theme.warn_style()
    } else {
        model.theme.muted_style()
    }
}

/// ` ↻ rolled n×` span for tasks that have rolled over at least once.
#[must_use]
pub fn rollover_badge_span(model: &Model, task: &Task) -> Option<Span<'static>> {
    (task.rollover_count > 0 && task.status.is_open()).then(|| {
        Span::styled(
            format!(" {}", model.glyphs.rollover_badge(task.rollover_count)),
            rollover_style(model, task),
        )
    })
}

/// ` ⟳` marker span for open recurring instances.
#[must_use]
pub fn recurring_marker_span(model: &Model, task: &Task) -> Option<Span<'static>> {
    task.series_id.map(|_| {
        Span::styled(
            format!(" {}", model.glyphs.recurring()),
            model.theme.info_style(),
        )
    })
}

/// Detail-pane lines for recurrence ("Repeat" + next dates) and rollover state.
#[must_use]
pub fn detail_lines(
    model: &Model,
    task: &Task,
    repeat_style: Style,
    width: u16,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    match model.series_preview(task) {
        Some((label, dates, active)) => {
            let suffix = if active { "" } else { " (ended)" };
            lines.push(Line::from(Span::styled(
                format!("Repeat:    {label}{suffix}"),
                repeat_style,
            )));
            if active {
                lines.extend(preview_lines(model, "  Next 5:  ", &dates, width));
            }
        }
        None => lines.push(Line::from(Span::styled(
            "Repeat:    - (enter to set)",
            repeat_style,
        ))),
    }
    if task.rollover_count > 0 {
        let flag = if needs_rollover_review(task) {
            " - flagged for Shutdown review"
        } else {
            ""
        };
        lines.push(Line::from(Span::styled(
            format!(
                "Rollover:  {}{flag}",
                model.glyphs.rollover_badge(task.rollover_count)
            ),
            rollover_style(model, task),
        )));
    }
    lines
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn popup_block(model: &Model, title: String) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.surface_style())
}

/// "Edit recurring task" scope prompt.
pub fn render_series_scope(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &SeriesScopeState,
) {
    let popup = centered(area, 58.min(area.width.saturating_sub(4)).max(36), 9);
    frame.render_widget(Clear, popup);
    let block = popup_block(model, " Edit recurring task ".to_owned());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let title = state
        .tasks
        .first()
        .map(|t| format!("#{} {}", t.display_id.get(), model.display_text(&t.title)))
        .unwrap_or_default();
    let option = |idx: usize, key: &str, label: &str, detail: &str| {
        let style = if state.selected == idx {
            model.theme.selected_style()
        } else {
            model.theme.base_style()
        };
        Line::from(vec![
            Span::styled(format!(" [{key}] {label:<20}"), style),
            Span::styled(format!("  {detail}"), model.theme.muted_style()),
        ])
    };
    let lines = vec![
        Line::from(Span::styled(title, model.theme.accent_style())),
        Line::from(Span::styled(
            format!("Apply \"{}\" to:", state.summary),
            model.theme.muted_style(),
        )),
        Line::from(""),
        option(0, "i", "This instance", "override only this one"),
        option(1, "f", "This and following", "split the series here"),
        Line::from(""),
        Line::from(Span::styled(
            "j/k select  enter confirm  esc cancel",
            model.theme.muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Detail "Repeat" editor with a live next-5-dates preview.
pub fn render_recurrence_prompt(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &InlinePromptState,
) {
    let popup = centered(area, 72.min(area.width.saturating_sub(4)).max(36), 9);
    frame.render_widget(Clear, popup);
    let block = popup_block(model, format!(" {} ", state.kind.title()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("> ", model.theme.accent_style()),
            Span::styled(state.input.clone(), model.theme.base_style()),
            Span::styled("_", model.theme.reversed_accent_style()),
        ]),
        Line::from(""),
    ];
    match model.recurrence_prompt_preview(state) {
        Ok((label, dates)) => {
            lines.push(Line::from(Span::styled(label, model.theme.ok_style())));
            if !dates.is_empty() {
                lines.extend(preview_lines(model, "Next: ", &dates, inner.width));
            }
        }
        Err(err) => lines.push(Line::from(Span::styled(err, model.theme.warn_style()))),
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "e.g. weekday, 2w, mon,wed,fri, month on last, month on 1st mon",
        model.theme.muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}
