//! Global modal overlays: Quick-add (`a`/`A`), Inline Edit Prompts, Urgency Breakdown (`i`),
//! Detail Overlay (`<160` cols), Command Palette (`ctrl-k`/`:`), Context Switcher (`@`/`gc`),
//! Help (`?`), Quit Confirmation (`q`), 300ms Which-Key popup, and Toast manager.

use muster_core::{Context, Priority, TaskId};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::keymap::{Action, KeyScope};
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

    // 1. Input line with cursor indicator
    let (before, after) = state.input.split_at(state.cursor.min(state.input.len()));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("+ ", model.theme.accent_style()),
            Span::styled(before.to_owned(), model.theme.base_style()),
            Span::styled("_", model.theme.reversed_accent_style()),
            Span::styled(after.to_owned(), model.theme.base_style()),
        ])),
        chunks[0],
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
                format!("[^ {cat}] "),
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
                    "[{}{}] ",
                    rec.mode.token_prefix(),
                    muster_core::describe_rrule(&rec.rrule)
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
            "Syntax: Title @ws +proj #tag ^cat !3 due:fri ~45m every:weekday",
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
    let w = 64.min(area.width.saturating_sub(4)).max(32);
    let popup = centered_rect(area, w, 6);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" {} ", state.kind.title()),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if let Some(lines) = crate::entity_prompt::confirm_lines(model, &state.kind) {
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        return;
    }
    let lines = vec![
        Line::from(vec![
            Span::styled("> ", model.theme.accent_style()),
            Span::styled(state.input.clone(), model.theme.base_style()),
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
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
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

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("> ", model.theme.accent_style()),
            Span::styled(state.query.clone(), model.theme.base_style()),
        ])),
        chunks[0],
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
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[{:<7}] ", item.category),
                    model.theme.muted_style(),
                ),
                Span::styled(item.label.clone(), style),
                Span::styled(format!("  {}", item.hint), model.theme.muted_style()),
            ]));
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
            " Switch Context (@) ",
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

    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" Help - {} (Esc/? to close) ", model.screen.title()),
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = Vec::new();
    let mut scopes = vec![KeyScope::Global];
    if let Some(screen_scope) = model.screen.key_scope() {
        scopes.insert(0, screen_scope);
    }
    if model.screen.has_list_pane() {
        scopes.insert(0, KeyScope::Lists);
    }

    for scope in scopes {
        lines.push(Line::from(Span::styled(
            format!("[{}]", scope.as_str()),
            model.theme.accent_style(),
        )));
        for entry in model.keymap.bindings_for_scope(scope) {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<12}", entry.chord.to_string()),
                    model.theme.info_style(),
                ),
                Span::styled(entry.description, model.theme.base_style()),
            ]));
        }
        lines.push(Line::from(""));
    }

    frame.render_widget(
        Paragraph::new(lines)
            .scroll((state.scroll, 0))
            .wrap(Wrap { trim: false }),
        inner,
    );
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
        lines.push(Line::from("Leave Muster? (Tip: `Q` quits immediately)"));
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
                    super::fit::ellipsize(cmd, cmd_max)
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
    let Some(toast) = model.toasts.last() else {
        return;
    };
    let w = (u16::try_from(super::fit::display_width(&toast.message))
        .unwrap_or(u16::MAX)
        .saturating_add(4))
    .min(area.width.saturating_sub(2))
    .max(16);
    if area.height < 4 {
        return;
    }
    let mut rect = Rect::new(
        area.x + area.width.saturating_sub(w + 1),
        area.y + area.height.saturating_sub(4),
        w,
        3,
    );
    // Sit above a bottom mode bar (Proposal mode) instead of covering its key hints.
    if model.proposal_active()
        && let Some(bar) = model.calendar.hit.borrow().mode_bar
        && bar.intersects(rect)
        && bar.y >= area.y + 3
    {
        rect.y = bar.y - 3;
    }
    // Sit above the Home layout editor's 2-row footer (key hints + `Cannot move` / `No room`
    // message) instead of covering it.
    if model.home.editor.is_some() && rect.y >= area.y + 3 {
        rect.y -= 3;
    }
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
    // A message longer than the toast ends with `…` instead of being cut mid-word.
    let message = super::fit::ellipsize(&toast.message, usize::from(inner.width));
    frame.render_widget(Paragraph::new(message).style(style), inner);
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
}
