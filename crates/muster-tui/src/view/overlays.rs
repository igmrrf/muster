//! Global modal overlays: Quick-add (`a`/`A`), Inline Edit Prompts, Urgency Breakdown (`i`),
//! Detail Overlay (`<160` cols), Command Palette (`ctrl-k`/`:`), Context Switcher (`@`/`gc`),
//! Help (`?`), Quit Confirmation (`q`), 300ms Which-Key popup, and Toast manager.

use muster_core::{Context, Priority, TaskId};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::keymap::Action;
use crate::model::{ContextSwitcherState, HelpState, Model, Overlay, PaletteState, ToastLevel};
use crate::quick_add::QuickAddState;
use crate::tasks_state::{InlinePromptState, format_estimate};
use crate::view::{ai_interactive, focus, notifications, recurrence, screens};

pub fn render_overlay(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    match &model.overlay {
        Overlay::None => {}
        Overlay::CommandPalette(state) => render_command_palette(frame, model, area, state),
        Overlay::ContextSwitcher(state) => render_context_switcher(frame, model, area, state),
        Overlay::Help(state) => render_help(frame, model, area, state),
        Overlay::QuitPrompt => render_quit_prompt(frame, model, area),
        Overlay::QuickAdd(state) => render_quick_add(frame, model, area, state),
        Overlay::InlinePrompt(state) => render_inline_prompt(frame, model, area, state),
        Overlay::UrgencyInfo(task_id) => render_urgency_info(frame, model, area, *task_id),
        Overlay::SeriesScope(state) => recurrence::render_series_scope(frame, model, area, state),
        Overlay::TimeEntries(state) => focus::render_time_entries(frame, model, area, state),
        Overlay::TimeReport(state) => focus::render_time_report(frame, model, area, state),
        Overlay::Notifications(state) => {
            notifications::render_notifications(frame, model, area, state)
        }
    }
}

/// Render Detail pane as a centered overlay when viewport width < 160 cols (SPEC §4.3).
pub fn render_detail_overlay(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let w = area.width.saturating_sub(6).clamp(32, 76);
    let h = area.height.saturating_sub(4).clamp(12, 28);
    let popup = centered_rect(area, w, h);
    frame.render_widget(Clear, popup);

    let title = if model.detail.as_ref().is_some_and(|d| d.editing_description) {
        " Detail [EDITING DESC - ctrl-s/Esc save] "
    } else {
        " Detail [j/k field, enter edit, a subtask, i urgency, E $EDITOR] "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    screens::render_task_detail_inner(frame, model, inner, true);
}

fn render_quick_add(frame: &mut Frame<'_>, model: &Model, area: Rect, state: &QuickAddState) {
    let w = 74.min(area.width.saturating_sub(4)).max(36);
    let h = 15.min(area.height.saturating_sub(2)).max(9);
    let popup = centered_rect(area, w, h);
    frame.render_widget(Clear, popup);

    let mode_label = if state.context_aware {
        if let Some(ws) = &state.context_workspace {
            format!(" Quick-Add (@{ws}) ")
        } else {
            " Quick-Add ".to_owned()
        }
    } else {
        " Quick-Add (Bare) ".to_owned()
    };

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(mode_label, model.theme.accent_style()))
        .style(model.theme.surface_style());
    // `ctrl-a` Parse with AI state / `AI off` privacy indicator.
    if let Some(badge) = ai_interactive::quick_add_badge(model, state) {
        block = block.title_top(badge);
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // input line
            Constraint::Length(1), // rule
            Constraint::Length(3), // live parsed token chips
            Constraint::Min(2),    // autocomplete / confirm / warnings
            Constraint::Length(1), // footer key hints
        ])
        .split(inner);

    // 1. Input line with cursor indicator (horizontally scrolled so cursor stays visible)
    let (before, after) = state.input.split_at(state.cursor.min(state.input.len()));
    let [prefix_area, input_area] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .areas(chunks[0]);
    frame.render_widget(
        Paragraph::new(Span::styled("+ ", model.theme.accent_style())),
        prefix_area,
    );
    let before_cols = before.chars().count();
    let avail = input_area.width as usize;
    let scroll_x = (before_cols + 1).saturating_sub(avail) as u16;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(before.to_owned(), model.theme.base_style()),
            Span::styled("_", model.theme.reversed_accent_style()),
            Span::styled(after.to_owned(), model.theme.base_style()),
        ]))
        .scroll((0, scroll_x)),
        input_area,
    );

    // 2. Separator rule
    frame.render_widget(
        Paragraph::new(model.glyphs.h_rule().repeat(chunks[1].width as usize))
            .style(model.theme.border_style(false)),
        chunks[1],
    );

    // 3. Live parsed token chips
    let mut chip_lines: Vec<Line<'static>> = Vec::new();
    if let Some(parsed) = &state.parsed {
        let mut chips: Vec<Span<'static>> = Vec::new();
        chips.push(Span::styled(
            format!("[@{}] ", parsed.workspace),
            if parsed.unresolved.workspace.is_some() {
                model.theme.warn_style()
            } else {
                model.theme.info_style()
            },
        ));
        if let Some(proj) = &parsed.project {
            chips.push(Span::styled(
                format!("[+{proj}] "),
                if parsed.unresolved.project.is_some() {
                    model.theme.warn_style()
                } else {
                    model.theme.accent_style()
                },
            ));
        }
        if let Some(cat) = &parsed.category {
            chips.push(Span::styled(
                format!("[^{cat}] "),
                if parsed.unresolved.category.is_some() {
                    model.theme.warn_style()
                } else {
                    model.theme.base_style()
                },
            ));
        }
        if parsed.priority != Priority::None {
            chips.push(Span::styled(
                format!("[!{}] ", parsed.priority.level()),
                model.theme.warn_style(),
            ));
        }
        if let Some(due) = &parsed.due_at {
            let d = due.date();
            let lbl = if parsed.due_has_time {
                format!("[due:{d} {:02}:{:02}] ", due.hour(), due.minute())
            } else {
                format!("[due:{d}] ")
            };
            chips.push(Span::styled(lbl, model.theme.warn_style()));
        }
        if let Some(sched) = &parsed.scheduled_for {
            chips.push(Span::styled(
                format!("[sched:{sched}] "),
                model.theme.info_style(),
            ));
        }
        if let Some(defer) = &parsed.defer_until {
            // Show the deferral the parse found before Enter.
            chips.push(Span::styled(
                format!("[defer:{}] ", defer.date()),
                model.theme.muted_style(),
            ));
        }
        if let Some(est) = parsed.estimate_min {
            chips.push(Span::styled(
                format!("[{}] ", format_estimate(est)),
                model.theme.muted_style(),
            ));
        }
        if let Some(rec) = &parsed.recurrence {
            chips.push(Span::styled(
                format!(
                    "[{}] ",
                    muster_core::recurrence_token_label(rec.mode, &rec.rrule)
                ),
                model.theme.info_style(),
            ));
        }
        for tag in &parsed.tags {
            let lbl = if tag.is_new {
                format!("[#{} +new] ", tag.name)
            } else {
                format!("[#{}] ", tag.name)
            };
            chips.push(Span::styled(
                lbl,
                if tag.is_new {
                    model.theme.ok_style()
                } else {
                    model.theme.muted_style()
                },
            ));
        }
        chip_lines.push(Line::from(vec![
            Span::styled("Title: ", model.theme.muted_style()),
            Span::styled(parsed.title.clone(), model.theme.base_style()),
        ]));
        chip_lines.push(Line::from(chips));
    } else if let Some(err) = &state.parse_error {
        chip_lines.push(Line::from(Span::styled(
            err.clone(),
            model.theme.danger_style(),
        )));
    } else {
        chip_lines.push(Line::from(Span::styled(
            "Syntax: Title @ws +proj #tag ^cat p0-p4/!1-!4 due:fri ~45m",
            model.theme.muted_style(),
        )));
    }
    frame.render_widget(
        Paragraph::new(chip_lines).wrap(Wrap { trim: false }),
        chunks[2],
    );

    // 4. Inline confirm prompt OR autocomplete list OR warnings
    let mut mid_lines: Vec<Line<'static>> = Vec::new();
    mid_lines.extend(ai_interactive::quick_add_note(model, state));
    // Next-5-dates preview whenever an `every:` / `every!:` token parsed (§6.7).
    if state.pending_confirm.is_none()
        && state.suggestions.is_empty()
        && let Some(parsed) = &state.parsed
        && let Some(preview) = model.quick_add_recurrence_preview(parsed)
    {
        match preview {
            Ok(dates) => mid_lines.extend(recurrence::preview_lines(
                model,
                "Next: ",
                &dates,
                chunks[3].width,
            )),
            Err(err) => mid_lines.push(Line::from(Span::styled(
                format!("! {err}"),
                model.theme.warn_style(),
            ))),
        }
    }
    if let Some(confirm) = &state.pending_confirm {
        let kind_lbl = format!("{}{}", confirm.kind.sigil(), confirm.name);
        let msg = if let Some(sug) = &confirm.suggestion {
            format!("Unknown {kind_lbl}. [y] Create  [s] Use '{sug}'  [n] Cancel")
        } else {
            format!("Unknown {kind_lbl}. [y] Create new  [n] Cancel")
        };
        mid_lines.push(Line::from(Span::styled(msg, model.theme.warn_style())));
    } else if !state.suggestions.is_empty() {
        for (idx, item) in state.suggestions.iter().enumerate() {
            let style = if idx == state.selected_suggestion {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            mid_lines.push(Line::from(vec![
                Span::styled(format!(" {} ", item.label), style),
                Span::styled(format!(" ({})", item.detail), model.theme.muted_style()),
            ]));
        }
    } else if let Some(parsed) = &state.parsed
        && !parsed.warnings.is_empty()
    {
        for w in parsed.warnings.iter().take(3) {
            mid_lines.push(Line::from(Span::styled(
                format!("! {w}"),
                model.theme.warn_style(),
            )));
        }
    }
    if state.pending_confirm.is_none() && state.suggestions.is_empty() && state.parsed.is_some() {
        mid_lines.push(Line::from(Span::styled(
            "Syntax: @ws +proj #tag ^cat p0-p4/!1-!4 due:fri ~45m every:weekday",
            model.theme.muted_style(),
        )));
    }
    frame.render_widget(
        Paragraph::new(mid_lines).wrap(Wrap { trim: false }),
        chunks[3],
    );

    // 5. Footer save mode hints (67 chars, fits cleanly inside 72-col inner width at 80x24+)
    let footer = Line::from(vec![
        Span::styled("enter", model.theme.accent_style()),
        Span::styled(" save  ", model.theme.muted_style()),
        Span::styled("S-enter", model.theme.accent_style()),
        Span::styled(" +detail  ", model.theme.muted_style()),
        Span::styled("C-enter", model.theme.accent_style()),
        Span::styled(" +next  ", model.theme.muted_style()),
        Span::styled("tab", model.theme.accent_style()),
        Span::styled(" complete  ", model.theme.muted_style()),
        Span::styled("esc", model.theme.accent_style()),
        Span::styled(" close", model.theme.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(footer), chunks[4]);
}

fn render_inline_prompt(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &InlinePromptState,
) {
    if state.kind == crate::tasks_state::InlinePromptKind::SetRecurrence {
        recurrence::render_recurrence_prompt(frame, model, area, state);
        return;
    }
    if matches!(
        state.kind,
        crate::tasks_state::InlinePromptKind::AddTimeEntry
            | crate::tasks_state::InlinePromptKind::EditTimeEntry(_)
    ) && let Some(backdrop) = &model.time.entries_backdrop
        && state.target_ids.first().copied() == Some(backdrop.task_id)
    {
        focus::render_time_entries_with_prompt(frame, model, area, backdrop, Some(state));
        return;
    }
    let w = 64.min(area.width.saturating_sub(4)).max(32);
    let inner_w = w.saturating_sub(2).max(1);
    let lines = if let Some(lines) = crate::entity_prompt::confirm_lines(model, &state.kind) {
        lines
    } else {
        let input_style = if model.inline_prompt_select_all && !state.input.is_empty() {
            model.theme.reversed_accent_style()
        } else {
            model.theme.base_style()
        };
        vec![
            Line::from(vec![
                Span::styled("> ", model.theme.accent_style()),
                Span::styled(state.input.clone(), input_style),
                Span::styled("_", model.theme.reversed_accent_style()),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                state.hint.clone(),
                if state.hint.starts_with("Error: ") {
                    model.theme.danger_style()
                } else {
                    model.theme.muted_style()
                },
            )),
        ]
    };
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
    let needed_inner = u16::try_from(paragraph.line_count(inner_w)).unwrap_or(u16::MAX);
    let max_h = area.height.saturating_sub(2).max(6);
    let h = needed_inner.saturating_add(2).clamp(6, max_h);
    let popup = centered_rect(area, w, h);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" {} ", state.kind.title(model)),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    frame.render_widget(paragraph, inner);
}

fn render_urgency_info(frame: &mut Frame<'_>, model: &Model, area: Rect, task_id: TaskId) {
    let Some(task) = model.task_by_id(task_id) else {
        return;
    };
    let bd = model.urgency_breakdown_for(task);
    let w = 52.min(area.width.saturating_sub(4)).max(34);
    let h = 16.min(area.height.saturating_sub(2)).max(10);
    let popup = centered_rect(area, w, h);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" Urgency Breakdown (#{}) ", task.display_id.get()),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![
        Line::from(format!("Priority:           {:+.2}", bd.priority)),
        Line::from(format!("Due proximity:      {:+.2}", bd.due_proximity)),
        Line::from(format!("Status is Next:     {:+.2}", bd.is_next)),
        Line::from(format!("Scheduled today:    {:+.2}", bd.is_scheduled_today)),
        Line::from(format!("Age:                {:+.2}", bd.age)),
        Line::from(format!("Has estimate:       {:+.2}", bd.has_estimate)),
        Line::from(format!("Is blocking:        {:+.2}", bd.is_blocking)),
        Line::from(format!("Is blocked:         {:+.2}", bd.is_blocked)),
        Line::from(format!("Is waiting:         {:+.2}", bd.is_waiting)),
        Line::from(format!("External assigned:  {:+.2}", bd.external_assigned)),
    ];
    for (tag, score) in &bd.tags {
        lines.push(Line::from(format!("Tag #{tag:<14} {score:+.2}")));
    }
    lines.push(Line::from(Span::styled(
        model.glyphs.h_rule().repeat(inner.width as usize),
        model.theme.border_style(false),
    )));
    lines.push(Line::from(Span::styled(
        format!("Total Urgency:      {:.2}", bd.total),
        model.theme.accent_style(),
    )));

    frame.render_widget(Paragraph::new(lines).style(model.theme.base_style()), inner);
}

fn render_command_palette(frame: &mut Frame<'_>, model: &Model, area: Rect, state: &PaletteState) {
    let popup = centered_rect(
        area,
        64.min(area.width.saturating_sub(4)),
        16.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            if state.in_search_mode() {
                " Search (FTS5: tasks, events, feeds) "
            } else {
                " Command Palette "
            },
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    // B21: a query wider than the field scrolls so its end and the cursor stay visible.
    let [prompt_area, query_area] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .areas(chunks[0]);
    frame.render_widget(
        Paragraph::new(Span::styled("> ", model.theme.accent_style())),
        prompt_area,
    );
    crate::view::input_line::render_scrolled(
        frame,
        Line::from(vec![
            Span::styled(state.query.clone(), model.theme.base_style()),
            Span::styled("_", model.theme.reversed_accent_style()),
        ]),
        query_area,
    );
    frame.render_widget(
        Paragraph::new(model.glyphs.h_rule().repeat(chunks[1].width as usize))
            .style(model.theme.border_style(false)),
        chunks[1],
    );

    if state.query.starts_with('?') {
        frame.render_widget(
            Paragraph::new(ai_interactive::palette_ask_lines(model, &state.query))
                .wrap(Wrap { trim: false }),
            chunks[2],
        );
        return;
    }
    let visible_rows = (chunks[2].height as usize).max(1);
    let scroll = state
        .selected
        .saturating_sub(visible_rows.saturating_sub(1));
    let mut lines = Vec::new();
    for (row_idx, &item_idx) in state
        .filtered
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
    {
        if let Some(item) = state.active_items().get(item_idx) {
            let selected = row_idx == state.selected;
            let style = if selected {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            let secondary = if selected {
                style
            } else {
                model.theme.muted_style()
            };
            let row = Line::from(vec![
                Span::styled(format!("[{:<7}] ", item.category), secondary),
                Span::styled(item.label.clone(), style),
                Span::styled(format!("  {}", item.hint), secondary),
            ]);
            lines.push(if selected { row.style(style) } else { row });
        }
    }
    if lines.is_empty() {
        let empty = if !state.in_search_mode() {
            "No matching commands."
        } else if state.query.len() <= 1 {
            "Type words to search tasks, events and feed items."
        } else {
            "No results."
        };
        lines.push(Line::from(Span::styled(empty, model.theme.muted_style())));
    }
    frame.render_widget(Paragraph::new(lines), chunks[2]);
}

fn render_context_switcher(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &ContextSwitcherState,
) {
    let popup = centered_rect(
        area,
        52.min(area.width.saturating_sub(4)),
        14.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            model.global_key(Action::OpenContextSwitcher).map_or_else(
                || " Switch Context ".to_owned(),
                |k| format!(" Switch Context ({k}) "),
            ),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("@ ", model.theme.accent_style()),
            Span::styled(state.query.clone(), model.theme.base_style()),
        ])),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(model.glyphs.h_rule().repeat(chunks[1].width as usize))
            .style(model.theme.border_style(false)),
        chunks[1],
    );

    let choices = model.filtered_contexts(&state.query);
    let visible_rows = (chunks[2].height as usize).max(1);
    let scroll = state
        .selected
        .saturating_sub(visible_rows.saturating_sub(1));
    let mut lines = Vec::new();
    for (idx, ctx) in choices.iter().enumerate().skip(scroll).take(visible_rows) {
        let selected = idx == state.selected;
        let style = if selected {
            model.theme.selected_style()
        } else {
            model.theme.base_style()
        };
        let label = match ctx {
            Context::All => format!("{} All workspaces (@all)", model.glyphs.context_dot()),
            Context::Workspace(id) => {
                let ws = model.workspaces.iter().find(|w| w.id == *id);
                let indent = if ws.is_some_and(|w| w.parent_id.is_some()) {
                    "  "
                } else {
                    ""
                };
                format!(
                    "{indent}{} {} (@{})",
                    model.glyphs.workspace_dot(),
                    model.workspace_name(*id),
                    model.workspace_slug(*id)
                )
            }
        };
        lines.push(Line::from(Span::styled(label, style)));
    }
    frame.render_widget(Paragraph::new(lines), chunks[2]);
}

fn render_help(frame: &mut Frame<'_>, model: &Model, area: Rect, state: &HelpState) {
    let popup = centered_rect(
        area,
        70.min(area.width.saturating_sub(4)),
        20.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);

    let close_hint = match model.global_key(Action::OpenHelp) {
        Some(chord) => format!("Esc/{chord} to close"),
        None => "Esc to close".to_owned(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" Help - {} ({close_hint}) ", model.screen.title()),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let (body_area, search_area) = if state.search.is_visible() && inner.height >= 2 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(inner);
        (chunks[0], Some(chunks[1]))
    } else {
        (inner, None)
    };

    let mut lines = Vec::new();
    for section in model.keymap.help_sections(model.screen) {
        if section.entries.is_empty() {
            continue;
        }
        let header_idx = lines.len();
        let header_style = if state.search.current_match() == Some(header_idx) {
            model.theme.selected_style()
        } else if state.search.is_match(header_idx) {
            model.theme.accent_style().add_modifier(Modifier::BOLD)
        } else {
            model.theme.accent_style()
        };
        lines.push(Line::from(Span::styled(
            format!("[{}]", section.title),
            header_style,
        )));
        for entry in section.entries {
            let idx = lines.len();
            if state.search.current_match() == Some(idx) {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {:<16}", entry.key), model.theme.selected_style()),
                    Span::styled(entry.description, model.theme.selected_style()),
                ]));
            } else if state.search.is_match(idx) {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {:<16}", entry.key),
                        model.theme.accent_style().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        entry.description,
                        model.theme.accent_style().add_modifier(Modifier::BOLD),
                    ),
                ]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {:<16}", entry.key), model.theme.info_style()),
                    Span::styled(entry.description, model.theme.base_style()),
                ]));
            }
        }
        lines.push(Line::from(""));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_lines = paragraph.line_count(body_area.width);
    let max_scroll = u16::try_from(total_lines.saturating_sub(usize::from(body_area.height)))
        .unwrap_or(u16::MAX);
    state.max_scroll.set(max_scroll);
    let scroll = state.scroll.min(max_scroll);

    frame.render_widget(paragraph.scroll((scroll, 0)), body_area);
    if let Some(bar_area) = search_area {
        frame.render_widget(
            Paragraph::new(state.search.render_bar(&model.theme)),
            bar_area,
        );
    }
}

fn render_quit_prompt(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let height = if model.timer_active() { 9 } else { 7 };
    let popup = centered_rect(area, 54.min(area.width.saturating_sub(4)), height);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(" Quit Muster? ", model.theme.warn_style()))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = Vec::new();
    if model.timer_active() {
        let (what, task_id) = match (&model.time.focus_session, &model.running_timer) {
            (Some(s), _) => (
                format!("A {} session is running", s.kind.label().to_lowercase()),
                Some(s.task_id),
            ),
            (None, Some(t)) => ("A task timer is running".to_owned(), Some(t.task_id)),
            (None, None) => ("A timer is running".to_owned(), None),
        };
        lines.push(Line::from(Span::styled(
            format!("{what}:"),
            model.theme.warn_style(),
        )));
        let title = task_id
            .and_then(|id| model.task_by_id(id))
            .map(|t| format!("#{} {}", t.display_id.get(), model.display_text(&t.title)))
            .unwrap_or_default();
        lines.push(Line::from(Span::styled(
            format!("  {title}"),
            model.theme.base_style(),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from("  [y] Quit (keep timer running)"));
        lines.push(Line::from("  [s] Stop timer & quit"));
        lines.push(Line::from("  [Esc] Cancel"));
    } else {
        let tip = model
            .global_key(Action::QuitImmediate)
            .map_or_else(String::new, |k| format!(" (Tip: `{k}` quits immediately)"));
        lines.push(Line::from(format!("Leave Muster?{tip}")));
        lines.push(Line::from(""));
        lines.push(Line::from("  [y] Quit"));
        lines.push(Line::from("  [Esc] Cancel"));
    }
    frame.render_widget(Paragraph::new(lines).style(model.theme.base_style()), inner);
}

pub fn render_which_key(frame: &mut Frame<'_>, model: &Model, area: Rect, prefix: char) {
    let mut entries = model
        .keymap
        .which_key_entries(model.dispatch_context(), prefix);
    if prefix == '!' {
        entries.retain(|e| {
            matches!(
                e.action,
                Action::ShellShortcut(slot)
                    if model
                        .config
                        .config
                        .shell_shortcuts
                        .contains_key(&slot.to_string())
            )
        });
    }
    if entries.is_empty() && prefix != '!' {
        return;
    }

    let row_count = entries.len().max(1);
    let h = (row_count as u16 + 2)
        .min(area.height.saturating_sub(3))
        .max(3);
    let w = 44.min(area.width.saturating_sub(2));
    let popup = Rect::new(
        area.x + area.width.saturating_sub(w + 1),
        area.y + area.height.saturating_sub(h + 2),
        w,
        h,
    );
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" which-key: {prefix}_ "),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines: Vec<Line<'static>> = if entries.is_empty() {
        vec![Line::from(Span::styled(
            " No shortcuts configured",
            model.theme.muted_style(),
        ))]
    } else {
        let cmd_max = usize::from(inner.width.saturating_sub(6));
        entries
            .into_iter()
            .take(inner.height as usize)
            .map(|e| {
                let desc = if prefix == '!'
                    && let Action::ShellShortcut(slot) = e.action
                    && let Some(cmd) = model.config.config.shell_shortcuts.get(&slot.to_string())
                {
                    super::fit::ellipsize_for(
                        cmd,
                        cmd_max,
                        model.glyphs.icon_set == muster_core::config::IconSet::Ascii,
                    )
                } else {
                    e.description.to_owned()
                };
                Line::from(vec![
                    Span::styled(
                        format!(" {:<4} ", e.chord.to_string()),
                        model.theme.accent_style(),
                    ),
                    Span::styled(desc, model.theme.base_style()),
                ])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines), inner);
}

pub fn render_toasts(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    if model.toasts.is_empty() || area.width < 6 || area.height < 5 {
        return;
    }

    // Reserve the bottom 2 rows so toasts sit above the status-bar separator and status bar.
    let mut bottom_y = area.y + area.height.saturating_sub(2);
    // Sit above a bottom mode bar (Proposal mode) instead of covering its key hints.
    if model.proposal_active()
        && let Some(bar) = model.calendar.hit.borrow().mode_bar
        && bar.y < bottom_y
    {
        bottom_y = bar.y;
    }
    // Sit above the Home layout editor's 2-row footer (key hints + `Cannot move` / `No room`
    // message) instead of covering it.
    if model.home.editor.is_some() {
        bottom_y = bottom_y.saturating_sub(2);
    }

    // Sit above the Settings text prompt (its row and the panel border below it), so an
    // error about the typed value never covers the value.
    if model.screen == crate::model::Screen::Settings && model.home.settings.input.is_some() {
        bottom_y = bottom_y.saturating_sub(2);
    }

    let max_box_w = area.width.saturating_sub(2);
    let min_box_w = 16u16.min(max_box_w);

    for toast in model.toasts.iter().rev() {
        let w = u16::try_from(super::fit::display_width(&toast.message))
            .unwrap_or(u16::MAX)
            .saturating_add(4)
            .min(max_box_w)
            .max(min_box_w);
        let inner_w = usize::from(w.saturating_sub(2)).max(1);
        let wrapped = wrap_toast_lines(&toast.message, inner_w);
        let box_h = u16::try_from(wrapped.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        if bottom_y < area.y.saturating_add(box_h) {
            break;
        }
        let rect = Rect::new(
            area.x + area.width.saturating_sub(w + 1),
            bottom_y - box_h,
            w,
            box_h,
        );
        bottom_y = rect.y;

        frame.render_widget(Clear, rect);
        let style = match toast.level {
            ToastLevel::Info => model.theme.info_style(),
            ToastLevel::Success => model.theme.ok_style(),
            ToastLevel::Warn => model.theme.warn_style(),
            ToastLevel::Error => model.theme.danger_style(),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(model.glyphs.rounded_borders())
            .border_style(style)
            .style(model.theme.surface_style());
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        frame.render_widget(Paragraph::new(wrapped).style(style), inner);
    }
}

fn wrap_toast_lines(text: &str, max_width: usize) -> Vec<Line<'static>> {
    use unicode_segmentation::UnicodeSegmentation as _;
    use unicode_width::UnicodeWidthStr;

    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in paragraph.split_whitespace() {
            let word_w = super::fit::display_width(word);
            if current_w > 0 {
                if current_w + 1 + word_w <= max_width {
                    current.push(' ');
                    current.push_str(word);
                    current_w += 1 + word_w;
                    continue;
                }
                lines.push(Line::from(std::mem::take(&mut current)));
                current_w = 0;
            }
            if word_w <= max_width {
                current.push_str(word);
                current_w = word_w;
            } else {
                for g in word.graphemes(true) {
                    let gw = g.width();
                    if current_w > 0 && current_w + gw > max_width {
                        lines.push(Line::from(std::mem::take(&mut current)));
                        current_w = 0;
                    }
                    current.push_str(g);
                    current_w += gw;
                }
            }
        }
        if !current.is_empty() || paragraph.is_empty() {
            lines.push(Line::from(current));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use muster_core::config::MusterConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use super::render_which_key;
    use crate::model::{Model, Screen};
    use crate::theme::ColorCapability;

    fn render_which_key_text(model: &Model, prefix: char) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                render_which_key(frame, model, Rect::new(0, 0, 80, 24), prefix);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn bang_which_key_empty_shows_no_shortcuts_configured() {
        let mut cfg = MusterConfig::default();
        cfg.config.shell_shortcuts.clear();
        let mut model = Model::new(cfg, None, ColorCapability::Ansi16, Instant::now());
        model.screen = Screen::Tasks;
        let text = render_which_key_text(&model, '!');
        assert!(
            text.contains("No shortcuts configured"),
            "expected empty-state hint, got:\n{text}"
        );
        assert!(!text.contains("!1"), "unexpected !1 in:\n{text}");
        assert!(!text.contains("!2"), "unexpected !2 in:\n{text}");
    }

    #[test]
    fn bang_which_key_lists_only_configured_shortcuts() {
        let mut cfg = MusterConfig::default();
        cfg.config.shell_shortcuts.clear();
        cfg.config
            .shell_shortcuts
            .insert("2".to_owned(), "git status".to_owned());
        cfg.config
            .shell_shortcuts
            .insert("5".to_owned(), "open $MR_TASK_URL".to_owned());
        let mut model = Model::new(cfg, None, ColorCapability::Ansi16, Instant::now());
        model.screen = Screen::Tasks;
        let text = render_which_key_text(&model, '!');
        assert!(text.contains("!2"), "expected !2 in:\n{text}");
        assert!(text.contains("git status"), "expected command in:\n{text}");
        assert!(text.contains("!5"), "expected !5 in:\n{text}");
        assert!(
            text.contains("open $MR_TASK_URL"),
            "expected command in:\n{text}"
        );
        assert!(!text.contains("!1"), "unexpected !1 in:\n{text}");
        assert!(!text.contains("!3"), "unexpected !3 in:\n{text}");
    }

    #[test]
    fn b21_quick_add_scrolls_horizontally_past_72_chars() {
        use super::render_quick_add;
        use crate::quick_add::QuickAddState;
        use muster_core::Context;

        let model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::Ansi16,
            Instant::now(),
        );
        let mut qa = QuickAddState::new(false, Context::All, &[]);
        let long = format!("{}TAIL", "a".repeat(80));
        qa.cursor = long.len();
        qa.input = long;

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                render_quick_add(frame, &model, Rect::new(0, 0, 80, 24), &qa);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        assert!(
            out.contains("TAIL"),
            "TAIL not visible in quick-add:\n{out}"
        );
        assert!(out.contains("+ "), "+ prompt prefix missing:\n{out}");
    }

    fn render_buffer(w: u16, h: u16, f: impl FnOnce(&mut ratatui::Frame<'_>)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(f).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn toasts_stack_all_active_warnings_in_order() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::NoColor,
            Instant::now(),
        );
        let now = Instant::now();
        model.push_toast(
            crate::model::ToastLevel::Warn,
            "keys.toml: unknown action `bogus`",
            now,
        );
        model.push_toast(
            crate::model::ToastLevel::Warn,
            "keys.toml: key `g x` collision",
            now,
        );
        let text = render_buffer(80, 24, |frame| {
            super::render_toasts(frame, &model, Rect::new(0, 0, 80, 24));
        });
        assert!(
            text.contains("unknown action"),
            "first warning missing:\n{text}"
        );
        assert!(
            text.contains("collision"),
            "second warning missing:\n{text}"
        );
        assert!(
            text.find("unknown action").unwrap() < text.find("collision").unwrap(),
            "older warning should stack above newer warning:\n{text}"
        );
    }

    #[test]
    fn long_toast_wraps_without_ellipsis_and_stays_above_status_separator() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::NoColor,
            Instant::now(),
        );
        let msg = "Exported 12 tasks to /Users/example/Documents/exports/muster-tasks-2026-12-21-full-backup.csv";
        model.push_toast(crate::model::ToastLevel::Success, msg, Instant::now());
        let text = render_buffer(80, 24, |frame| {
            crate::view::render(frame, &model);
        });
        assert!(
            !text.contains('…'),
            "toast should wrap, not ellipsize:\n{text}"
        );
        assert!(
            text.contains("full-backup.csv"),
            "wrapped toast tail missing:\n{text}"
        );
        let lines: Vec<&str> = text.lines().collect();
        let sep_row = lines[22];
        assert!(
            sep_row.ends_with(&"─".repeat(74)) && !sep_row.contains('╰'),
            "status-bar separator row 22 was overwritten by toast:\n{sep_row:?}\nfull:\n{text}"
        );
    }

    #[test]
    fn b29_quick_add_category_chip_has_no_extra_space_and_shows_syntax_hint() {
        use super::render_quick_add;
        use crate::quick_add::QuickAddState;
        use muster_core::Context;

        let model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::NoColor,
            Instant::now(),
        );
        let mut qa = QuickAddState::new(false, Context::All, &[]);
        qa.input = "Try quick add ^Hobby p1".to_owned();
        qa.cursor = qa.input.len();
        qa.reparse(
            &model.workspaces,
            &model.projects,
            &model.categories,
            &model.tags,
            &model.tasks,
            model.now_timestamp(),
        );

        let out = render_buffer(80, 24, |frame| {
            render_quick_add(frame, &model, Rect::new(0, 0, 80, 24), &qa);
        });
        assert!(
            out.contains("[^Hobby]"),
            "expected [^Hobby] chip without space:\n{out}"
        );
        assert!(
            !out.contains("[^ Hobby]"),
            "unexpected [^ Hobby] chip with extra space:\n{out}"
        );
        assert!(
            out.contains("[!1]"),
            "expected [!1] priority chip from p1:\n{out}"
        );
        assert!(
            out.contains("p0-p4"),
            "expected concise syntax hint mentioning p0-p4:\n{out}"
        );
    }

    #[test]
    fn b29_filter_error_popup_fits_full_error_text() {
        use super::render_inline_prompt;
        use crate::tasks_state::{InlinePromptKind, InlinePromptState};

        let model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::NoColor,
            Instant::now(),
        );
        let prompt = InlinePromptState {
            kind: InlinePromptKind::FilterTasks,
            target_ids: Vec::new(),
            input: "status:foo".to_owned(),
            hint: "Error: invalid value `foo` for `status` at column 1: expected todo|next|in_progress|waiting|someday|done|cancelled|active".to_owned(),
        };

        for (w, h) in [(80, 24), (50, 30)] {
            let out = render_buffer(w, h, |frame| {
                render_inline_prompt(frame, &model, Rect::new(0, 0, w, h), &prompt);
            });
            let inner_text: String = out
                .lines()
                .filter(|l| l.contains('│'))
                .map(|l| {
                    l.trim()
                        .trim_start_matches('│')
                        .trim_end_matches('│')
                        .trim()
                })
                .collect();
            assert!(
                inner_text.contains("todo|next|in_progress|waiting|someday|done|cancelled|active"),
                "filter error popup truncated valid values at {w}x{h}:\n{out}"
            );
        }
    }

    #[test]
    fn b34_palette_selected_row_has_visible_highlight_under_terminal_theme() {
        use crate::model::{Message, Overlay};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::style::{Color, Modifier};

        let mut cfg = MusterConfig::default();
        cfg.config.ui.theme = "terminal".to_owned();
        let now = Instant::now();
        let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        let Overlay::CommandPalette(ref state) = model.overlay else {
            panic!("expected CommandPalette overlay");
        };

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                super::render_command_palette(frame, &model, frame.area(), state);
            })
            .unwrap();
        let buf = terminal.backend().buffer();

        // Find the row containing the selected item's label and verify it has REVERSED or non-Black bg.
        let selected_label = &state.active_items()[state.filtered[state.selected]].label;
        let mut found_row = None;
        for y in 0..24 {
            let row_text: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(col) = row_text.find(selected_label.as_str()) {
                found_row = Some((y, col as u16));
                break;
            }
        }
        let (y, col) = found_row.expect("selected palette item should be rendered");
        let cell = &buf[(col, y)];
        assert!(
            cell.modifier.contains(Modifier::REVERSED)
                || (cell.bg != Color::Reset && cell.bg != Color::Black),
            "selected palette row under terminal theme must have visible highlight (not bold-only), got fg={:?} bg={:?} mod={:?}",
            cell.fg,
            cell.bg,
            cell.modifier
        );
    }
}
