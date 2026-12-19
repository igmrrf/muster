//! Interactive AI views (ticket 24): the Breakdown checklist modal, the Ask Muster modal, the
//! Quick-add AI badge / note and the palette's `?` row. Plain ASCII markers (`[x]`, `>`) keep
//! every icon set readable.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::ai_interactive_ui::{AskModal, BreakdownModal, QuickAddNote, TurnState};
use crate::model::Model;
use crate::quick_add::QuickAddState;
use crate::tasks_state::format_estimate;

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('~');
        out
    }
}

fn hints(model: &Model, keys: &[(&str, &str)], width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (i, (k, label)) in keys.iter().enumerate() {
        let add = k.chars().count() + label.chars().count() + 1 + usize::from(i > 0) * 2;
        if used + add > width {
            break;
        }
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled((*k).to_owned(), model.theme.accent_style()));
        spans.push(Span::styled(format!(" {label}"), model.theme.muted_style()));
        used += add;
    }
    Line::from(spans)
}

fn framed<'a>(model: &Model, title: String) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.surface_style())
}

/// Render the Breakdown / Ask modals (below the shared AI dialog, above other overlays).
pub fn render(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    if let Some(m) = &model.interactive.breakdown {
        render_breakdown(frame, model, area, m);
    }
    if let Some(m) = &model.interactive.ask {
        render_ask(frame, model, area, m);
    }
}

fn render_breakdown(frame: &mut Frame<'_>, model: &Model, area: Rect, m: &BreakdownModal) {
    let w = area.width.saturating_sub(4).clamp(36, 84);
    let rows = u16::try_from(m.items.len()).unwrap_or(12);
    let h = (rows + 7).min(area.height.saturating_sub(2)).max(8);
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let inner_w = usize::from(w.saturating_sub(2));
    let block = framed(
        model,
        format!(
            " {} ",
            trunc(
                &format!("Breakdown #{} · {}", m.display_id, m.pill),
                inner_w.saturating_sub(2)
            )
        ),
    );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            trunc(&format!("Suggested subtasks for: {}", m.title), inner_w),
            model.theme.base_style().add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "Tick the ones to create; nothing is saved until enter.",
            model.theme.muted_style(),
        )),
        Line::from(""),
    ];
    let body_rows = usize::from(inner.height.saturating_sub(4)).max(1);
    let skip = m.selected.saturating_sub(body_rows.saturating_sub(1));
    for (i, it) in m.items.iter().enumerate().skip(skip).take(body_rows) {
        let sel = i == m.selected;
        let mark = if it.accepted { "[x]" } else { "[ ]" };
        let est = it
            .subtask
            .estimate_min
            .map(|e| format!("  {}", format_estimate(e)))
            .unwrap_or_default();
        let text = trunc(
            &format!(
                "{} {mark} {}",
                if sel { ">" } else { " " },
                it.subtask.title
            ),
            inner_w.saturating_sub(est.chars().count()),
        );
        let style = if sel {
            model.theme.selected_style()
        } else if it.accepted {
            model.theme.ok_style()
        } else {
            model.theme.base_style()
        };
        lines.push(Line::from(vec![
            Span::styled(text, style),
            Span::styled(est, model.theme.muted_style()),
        ]));
    }
    let foot_y = inner.y + inner.height.saturating_sub(1);
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    frame.render_widget(Paragraph::new(lines), body);
    let accepted = m.items.iter().filter(|i| i.accepted).count();
    let enter = format!("create {accepted}");
    frame.render_widget(
        Paragraph::new(hints(
            model,
            &[
                ("space", "toggle"),
                ("a", "all"),
                ("enter", &enter),
                ("j/k", "move"),
                ("esc", "cancel"),
            ],
            inner_w,
        )),
        Rect::new(inner.x, foot_y, inner.width, 1),
    );
}

fn render_ask(frame: &mut Frame<'_>, model: &Model, area: Rect, m: &AskModal) {
    let w = area.width.saturating_sub(4).clamp(40, 100);
    let h = area.height.saturating_sub(4).clamp(10, 30);
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let inner_w = usize::from(w.saturating_sub(2));
    let title = match &m.pill {
        Some(p) => format!(" Ask Muster · {p} "),
        None => " Ask Muster ".to_owned(),
    };
    let block = framed(model, trunc(&title, inner_w));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let refs = m.refs(&model.tasks);
    let last = m.turns.len().saturating_sub(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if m.turns.is_empty() {
        lines.push(Line::from(Span::styled(
            "Ask about your tasks and events, e.g. \"what is due this week for Personal?\"",
            model.theme.muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "Answers use AI-enabled workspaces only; history is kept in memory until you close this.",
            model.theme.muted_style(),
        )));
    }
    for (i, t) in m.turns.iter().enumerate() {
        if i > 0 {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(vec![
            Span::styled("Q ", model.theme.accent_style()),
            Span::styled(
                t.question.clone(),
                model.theme.base_style().add_modifier(Modifier::BOLD),
            ),
        ]));
        let streaming = (i == last).then(|| model.ask_streaming_text()).flatten();
        match (&t.state, streaming) {
            (TurnState::Waiting, Some(text)) => {
                for l in text.lines() {
                    lines.push(Line::from(Span::styled(
                        l.to_owned(),
                        model.theme.base_style(),
                    )));
                }
                lines.push(Line::from(Span::styled(
                    "... streaming (esc cancels)",
                    model.theme.muted_style(),
                )));
            }
            (TurnState::Waiting, None) => lines.push(Line::from(Span::styled(
                "... looking up local tasks and events",
                model.theme.muted_style(),
            ))),
            (TurnState::Done, _) => {
                for l in t.answer.lines() {
                    lines.push(Line::from(Span::styled(
                        l.to_owned(),
                        model.theme.base_style(),
                    )));
                }
            }
            (TurnState::Failed(msg), _) => lines.push(Line::from(Span::styled(
                msg.clone(),
                model.theme.warn_style(),
            ))),
        }
    }
    if !refs.is_empty() {
        let mut spans = vec![Span::styled("Tasks: ", model.theme.muted_style())];
        for (i, n) in refs.iter().enumerate() {
            let style = if m.selected_ref == Some(i) {
                model.theme.selected_style()
            } else {
                model.theme.info_style()
            };
            spans.push(Span::styled(format!("#{n}"), style));
            spans.push(Span::raw(" "));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(spans));
    }

    // Layout: body (scrolled to the end), input line, hints.
    let body_h = inner.height.saturating_sub(2);
    let body = Rect::new(inner.x, inner.y, inner.width, body_h);
    let wrapped: usize = lines
        .iter()
        .map(|l| l.width().max(1).div_ceil(inner_w.max(1)))
        .sum();
    let scroll = u16::try_from(wrapped.saturating_sub(usize::from(body_h))).unwrap_or(0);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        body,
    );
    let input = trunc(&m.input, inner_w.saturating_sub(4));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("? ", model.theme.accent_style()),
            Span::styled(input, model.theme.base_style()),
            Span::styled("_", model.theme.reversed_accent_style()),
        ])),
        Rect::new(inner.x, inner.y + body_h, inner.width, 1),
    );
    let mut keys = vec![("enter", "ask")];
    if !refs.is_empty() {
        keys.push(("tab", "pick #id"));
        keys.push(("enter", "jump (empty input)"));
    }
    keys.push(("esc", "close & forget"));
    frame.render_widget(
        Paragraph::new(hints(model, &keys, inner_w)),
        Rect::new(inner.x, inner.y + body_h + 1, inner.width, 1),
    );
}

/// Right-aligned Quick-add border badge: running / parsed / `AI off` indicator.
#[must_use]
pub fn quick_add_badge(model: &Model, qa: &QuickAddState) -> Option<Line<'static>> {
    let running = model
        .interactive
        .pending
        .as_ref()
        .is_some_and(|(_, p)| matches!(p, crate::ai_interactive_ui::Purpose::Parse { .. }))
        || model
            .interactive
            .loading
            .as_ref()
            .is_some_and(|(_, p)| matches!(p, crate::ai_interactive_ui::Purpose::Parse { .. }));
    if running {
        return Some(
            Line::from(Span::styled(" AI parsing... ", model.theme.info_style())).right_aligned(),
        );
    }
    if let Some(QuickAddNote::Parsed { input, .. }) = &model.interactive.quick_add_note
        && *input == qa.input
    {
        return Some(
            Line::from(Span::styled(" AI parsed ", model.theme.ok_style())).right_aligned(),
        );
    }
    model.quick_add_ai_block(qa).map(|reason| {
        Line::from(Span::styled(
            format!(" {reason} "),
            model.theme.warn_style(),
        ))
        .right_aligned()
    })
}

/// Inline Quick-add note line for the last `ctrl-a` (while the input is unchanged).
#[must_use]
pub fn quick_add_note(model: &Model, qa: &QuickAddState) -> Option<Line<'static>> {
    match model.interactive.quick_add_note.as_ref()? {
        QuickAddNote::Parsed { input, pill } if *input == qa.input => Some(Line::from(vec![
            Span::styled("AI parsed: ", model.theme.ok_style()),
            Span::styled(
                format!("review the chips; enter saves, esc discards ({pill})"),
                model.theme.muted_style(),
            ),
        ])),
        QuickAddNote::Notice { input, text } if *input == qa.input => Some(Line::from(
            Span::styled(format!("! {text}"), model.theme.warn_style()),
        )),
        _ => None,
    }
}

/// Palette rows while the query starts with `?` (Ask Muster).
#[must_use]
pub fn palette_ask_lines(model: &Model, query: &str) -> Vec<Line<'static>> {
    let q = query.trim_start_matches('?').trim();
    let mut out = vec![Line::from(vec![
        Span::styled("[AI     ] ", model.theme.muted_style()),
        Span::styled(
            if q.is_empty() {
                "Ask Muster".to_owned()
            } else {
                format!("Ask Muster: {q}")
            },
            model.theme.selected_style(),
        ),
    ])];
    out.push(Line::from(Span::styled(
        "enter opens Ask Muster (answers from AI-enabled workspaces; not saved)",
        model.theme.muted_style(),
    )));
    out
}
