//! Settings screen renderer (`,`): Appearance, Workspaces, and Home layout presets with a live
//! preview built from the real widget renderers (SPEC §4.1, §11 #17, §12.1).

use muster_core::TaskStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::home::grid::{Cell, layout_grid};
use crate::home::presets::presets;
use crate::home::settings::{
    APPEARANCE_ROWS, InputPurpose, SettingsTab, WORKSPACE_FIELDS, icons_name, preset_name,
    work_hours_label,
};
use crate::model::{FocusPane, Model};
use crate::view::Breakpoint;
use crate::view::home::render_widget;
use crate::view::screens::panel_block;

/// Render the Settings screen.
pub fn render_settings(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let block = panel_block(
        model,
        "Settings".to_owned(),
        model.focus == FocusPane::Primary,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 3 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);
    render_tabs(frame, model, rows[0]);
    let st = &model.home.settings;
    match st.tab {
        SettingsTab::Appearance => render_appearance(frame, model, rows[2]),
        SettingsTab::Workspaces => render_workspaces(frame, model, rows[2], bp),
        SettingsTab::HomeLayout => render_layouts(frame, model, rows[2], bp),
        SettingsTab::Sync => crate::view::sync_panel::render_sync_tab(frame, model, rows[2], bp),
        SettingsTab::Ai => crate::view::ai_panel::render_ai_tab(frame, model, rows[2], bp),
    }
    render_prompt(frame, model, rows[3]);
}

fn render_tabs(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let mut spans = Vec::new();
    for tab in SettingsTab::ALL {
        let style = if tab == model.home.settings.tab {
            model.theme.reversed_accent_style()
        } else {
            model.theme.muted_style()
        };
        let mark = model.glyphs.marker_or_space(tab == model.home.settings.tab);
        spans.push(Span::styled(format!("{mark}{} ", tab.title()), style));
        spans.push(Span::raw(" "));
    }
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    // Shorter hint when the full one would be clipped (five tabs at 80 columns).
    let hint = if used + 23 <= area.width as usize {
        "  h/l or [ ] switch tab"
    } else {
        "  h/l switch"
    };
    spans.push(Span::styled(hint, model.theme.muted_style()));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_prompt(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let st = &model.home.settings;
    let line = if let Some(input) = &st.input {
        let label = match input.purpose {
            InputPurpose::NewWorkspace => "New workspace name",
            InputPurpose::RenameWorkspace => "Rename workspace",
            InputPurpose::WorkHours => "Work hours Mon-Fri HH:MM-HH:MM (empty = inherit)",
        };
        Line::from(vec![
            Span::styled(format!(" {label}: "), model.theme.accent_style()),
            Span::styled(format!("{}_", input.buffer), model.theme.base_style()),
            Span::styled("  enter save  esc cancel", model.theme.muted_style()),
        ])
    } else if st.confirm_delete {
        Line::from(Span::styled(
            " Delete the selected workspace? y confirm  any other key cancels",
            model.theme.warn_style(),
        ))
    } else if st.confirm_preset {
        Line::from(Span::styled(
            " Replace all Home pages with this preset? (home.toml backed up to home.toml.bak) y/n",
            model.theme.warn_style(),
        ))
    } else {
        let hint = match st.tab {
            SettingsTab::Appearance => {
                " j/k select  enter/space cycle (live, saved to config.toml)"
            }
            SettingsTab::Workspaces if st.ws_field.is_some() => {
                " j/k field  enter edit/cycle  esc back to list"
            }
            SettingsTab::Workspaces => " j/k select  enter edit fields  a add  r rename  # delete",
            SettingsTab::HomeLayout => " j/k preview preset  enter apply  e open layout editor",
            SettingsTab::Sync => {
                " r retry  R retry all  d discard  enter inspect  1 local  2 remote"
            }
            SettingsTab::Ai => " t test request  + / - budget 1M  p always preview  r refresh",
        };
        Line::from(Span::styled(hint, model.theme.muted_style()))
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn row_style(model: &Model, selected: bool) -> ratatui::style::Style {
    if selected {
        model.theme.selected_style()
    } else {
        model.theme.base_style()
    }
}

fn render_appearance(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let st = &model.home.settings;
    let values = [
        preset_name(model.preset).to_owned(),
        model.theme.name.clone(),
        icons_name(model.glyphs.icon_set).to_owned(),
        if model.config.config.ui.animations {
            "on"
        } else {
            "off"
        }
        .to_owned(),
        if model.scramble { "on" } else { "off" }.to_owned(),
    ];
    let notes = [
        "rail / bento / cockpit",
        "dusk, light, catppuccin, tokyo-night, ...",
        "nerd / unicode / ascii",
        "subtle transitions (NO_MOTION also disables)",
        "mask titles for screen sharing (session only)",
    ];
    let mut lines = Vec::new();
    for (i, label) in APPEARANCE_ROWS.iter().enumerate() {
        let selected = i == st.appearance_row;
        lines.push(Line::from(vec![
            Span::styled(
                format!("{}{label:<12} ", model.glyphs.marker_or_space(selected)),
                row_style(model, selected),
            ),
            Span::styled(format!("[{}]", values[i]), model.theme.accent_style()),
            Span::styled(format!("  {}", notes[i]), model.theme.muted_style()),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Status glyphs (8 stored + derived blocked):",
        model.theme.muted_style(),
    )));
    let g = model.glyphs;
    // P-22: the legend wraps between entries instead of being cut at 80 columns.
    let legend: Vec<String> = [
        (g.status(TaskStatus::Inbox, false), "inbox"),
        (g.status(TaskStatus::Todo, false), "todo"),
        (g.status(TaskStatus::Next, false), "next"),
        (g.status(TaskStatus::InProgress, false), "active"),
        (g.status(TaskStatus::Waiting, false), "waiting"),
        (g.status(TaskStatus::Someday, false), "someday"),
        (g.status(TaskStatus::Done, false), "done"),
        (g.status(TaskStatus::Cancelled, false), "cancelled"),
        (g.status(TaskStatus::Todo, true), "blocked"),
    ]
    .iter()
    .map(|(glyph, name)| format!("{glyph} {name}"))
    .collect();
    for row in super::fit::wrap_items(&legend, "  ", usize::from(area.width).saturating_sub(1)) {
        lines.push(Line::from(Span::styled(
            format!(" {row}"),
            model.theme.base_style(),
        )));
    }
    let lines = super::fit::fit_lines(lines, usize::from(area.width));
    frame.render_widget(Paragraph::new(lines), area);
}

fn split_side(area: Rect, bp: Breakpoint, left_pct: u16) -> (Rect, Rect) {
    if bp == Breakpoint::Narrow || bp == Breakpoint::Compact || area.width < 70 {
        let top = (area.height / 2).max(3).min(area.height);
        (
            Rect::new(area.x, area.y, area.width, top),
            Rect::new(area.x, area.y + top, area.width, area.height - top),
        )
    } else {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(left_pct),
                Constraint::Length(1),
                Constraint::Min(10),
            ])
            .split(area);
        (cols[0], cols[2])
    }
}

fn render_workspaces(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let st = &model.home.settings;
    let list = model.settings_workspaces();
    let (left, right) = split_side(area, bp, 40);
    let mut lines = vec![Line::from(Span::styled(
        format!(" Workspaces ({})", list.len()),
        model.theme.muted_style().add_modifier(Modifier::BOLD),
    ))];
    if list.is_empty() {
        lines.push(Line::from(Span::styled(
            " No workspaces yet - press a to add one.",
            model.theme.muted_style(),
        )));
    }
    for (i, ws) in list.iter().enumerate() {
        let selected = i == st.ws_row;
        let mark = model
            .glyphs
            .marker_or_space(selected && st.ws_field.is_none());
        let indent = if ws.parent_id.is_some() {
            format!("{mark}  ")
        } else {
            mark.to_owned()
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{indent}{} ", model.glyphs.workspace_dot()),
                model.theme.base_style().fg(model
                    .theme
                    .resolve_color(ws.color.as_deref(), model.theme.tokens.accent)),
            ),
            Span::styled(
                model.display_text(&ws.name),
                row_style(model, selected && st.ws_field.is_none()),
            ),
            Span::styled(
                format!("  @{}", model.display_text(&ws.slug)),
                model.theme.muted_style(),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), left);

    let Some(ws) = list.get(st.ws_row) else {
        return;
    };
    let parent = ws.parent_id.map_or_else(
        || "none (top level)".to_owned(),
        |p| model.workspace_name(p),
    );
    // `inherit (…)` shows the resolved value: a child inherits from its parent (P-26).
    let resolved = ws
        .resolve_settings_in(&model.workspaces)
        .unwrap_or_else(|_| ws.resolve_settings(None));
    let ai = match ws.ai_enabled {
        None => format!(
            "inherit ({})",
            if resolved.ai_enabled { "on" } else { "off" }
        ),
        Some(true) => "on".to_owned(),
        Some(false) => "off".to_owned(),
    };
    let hours = match ws.work_hours.as_ref() {
        None => format!("inherit ({})", work_hours_label(Some(&resolved.work_hours))),
        Some(h) => work_hours_label(Some(h)),
    };
    let values = [
        model.display_text(&ws.name),
        format!("{:?}", ws.kind).to_lowercase(),
        parent,
        hours,
        ai,
    ];
    let tasks = model
        .tasks
        .iter()
        .filter(|t| t.workspace_id == ws.id && !t.is_deleted())
        .count();
    let mut detail = vec![Line::from(Span::styled(
        format!(" {} - {tasks} task(s)", model.display_text(&ws.name)),
        model.theme.accent_style(),
    ))];
    for (i, label) in WORKSPACE_FIELDS.iter().enumerate() {
        let selected = st.ws_field == Some(i);
        detail.push(Line::from(vec![
            Span::styled(
                format!("{}{label:<11} ", model.glyphs.marker_or_space(selected)),
                row_style(model, selected),
            ),
            Span::styled(values[i].clone(), model.theme.base_style()),
        ]));
    }
    frame.render_widget(Paragraph::new(detail), right);
}

fn render_layouts(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let st = &model.home.settings;
    let all = presets();
    let (left, right) = split_side(area, bp, 34);
    let mut lines = vec![Line::from(Span::styled(
        " Layout presets",
        model.theme.muted_style().add_modifier(Modifier::BOLD),
    ))];
    for (i, p) in all.iter().enumerate() {
        let selected = i == st.preset_row;
        lines.push(Line::from(Span::styled(
            format!("{}{} ", model.glyphs.marker_or_space(selected), p.name),
            row_style(model, selected),
        )));
        if left.width >= 30 {
            lines.push(Line::from(Span::styled(
                format!("   {}", p.description),
                model.theme.muted_style(),
            )));
        }
    }
    let lines = super::fit::fit_lines(lines, usize::from(left.width));
    frame.render_widget(Paragraph::new(lines), left);

    let Some(preset) = all.get(st.preset_row) else {
        return;
    };
    let Some(page) = preset.home.page.first() else {
        return;
    };
    if right.height < 3 {
        return;
    }
    let header = Rect::new(right.x, right.y, right.width, 1);
    let pages: Vec<&str> = preset.home.page.iter().map(|p| p.name.as_str()).collect();
    frame.render_widget(
        Paragraph::new(super::fit::fit_line(
            Line::from(vec![
                Span::styled(" Live preview ", model.theme.reversed_accent_style()),
                Span::styled(
                    format!(" pages: {}", pages.join(", ")),
                    model.theme.muted_style(),
                ),
            ]),
            usize::from(header.width),
        )),
        header,
    );
    let canvas = Rect::new(right.x, right.y + 1, right.width, right.height - 1);
    frame.render_widget(Clear, canvas);
    let cells: Vec<Cell> = page
        .widget
        .iter()
        .map(|w| Cell::new(w.col, w.row, w.w, w.h))
        .collect();
    let rects = layout_grid(&cells, canvas, 1);
    for (i, w) in page.widget.iter().enumerate() {
        if rects[i].width >= 4 && rects[i].height >= 1 {
            render_widget(frame, model, rects[i], w, false);
        }
    }
}
