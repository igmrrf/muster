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
        render_input_prompt(frame, model, area, label, &input.buffer);
        return;
    } else if st.confirm_delete {
        let prompt = if let Some(ws) = model.settings_workspaces().get(st.ws_row) {
            let tasks = model
                .tasks
                .iter()
                .filter(|t| t.workspace_id == ws.id && !t.is_deleted())
                .count();
            format!(
                " Delete '{}' ({tasks} task(s))? y confirm  any other key cancels",
                model.display_text(&ws.name)
            )
        } else {
            " Delete the selected workspace? y confirm  any other key cancels".to_owned()
        };
        Line::from(Span::styled(prompt, model.theme.warn_style()))
    } else if st.confirm_preset {
        Line::from(Span::styled(
            " Replace all Home pages with this preset? (home.toml backed up to home.toml.bak) y/n",
            model.theme.warn_style(),
        ))
    } else if st.search.is_visible() {
        st.search.render_bar(&model.theme)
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

/// Settings text prompt: label, then the input scrolled to keep its end and cursor visible
/// (B21), then the key hint when there is room for it next to a usable input field.
fn render_input_prompt(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    label: &str,
    buffer: &str,
) {
    const HINT: &str = "  enter save  esc cancel";
    const MIN_INPUT: u16 = 12;
    let label = format!(" {label}: ");
    let label_w = u16::try_from(label.chars().count()).unwrap_or(u16::MAX);
    let hint_w = u16::try_from(HINT.len()).unwrap_or(u16::MAX);
    let hint_w = if area.width >= label_w + MIN_INPUT + hint_w {
        hint_w
    } else {
        0
    };
    let label_w = label_w.min(area.width.saturating_sub(MIN_INPUT.min(area.width)));
    let [label_area, input_area, hint_area] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(label_w),
            Constraint::Min(1),
            Constraint::Length(hint_w),
        ])
        .areas(area);
    frame.render_widget(
        Paragraph::new(Span::styled(label, model.theme.accent_style())),
        label_area,
    );
    crate::view::input_line::render_scrolled(
        frame,
        Line::from(vec![
            Span::styled(buffer.to_owned(), model.theme.base_style()),
            Span::styled("_", model.theme.base_style()),
        ]),
        input_area,
    );
    if hint_w > 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(HINT, model.theme.muted_style())),
            hint_area,
        );
    }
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
    // The legend wraps between entries instead of being cut at 80 columns.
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
    // `inherit (…)` shows the resolved value: a child inherits from its parent.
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
    let (left, right) = if area.width >= 70 && bp == Breakpoint::Narrow {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(34),
                Constraint::Length(1),
                Constraint::Min(10),
            ])
            .split(area);
        (cols[0], cols[2])
    } else if area.width < 70 || bp == Breakpoint::Compact {
        let needed = (1 + all.len() * 2) as u16;
        let top = needed.min(area.height.saturating_sub(4)).max(3);
        (
            Rect::new(area.x, area.y, area.width, top),
            Rect::new(area.x, area.y + top, area.width, area.height - top),
        )
    } else {
        split_side(area, bp, 34)
    };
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
    let gap = u16::from(canvas.height >= 12);
    let rects = layout_grid(&cells, canvas, gap);
    for (i, w) in page.widget.iter().enumerate() {
        if rects[i].width >= 4 && rects[i].height >= 1 {
            render_widget(frame, model, rects[i], w, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use muster_core::{DisplayId, MusterConfig, Task, Workspace};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::model::{Model, Screen};
    use crate::theme::ColorCapability;

    fn render_screen_text(model: &Model, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::view::render(f, model)).unwrap();
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn b33_delete_confirmation_names_workspace_and_task_count() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let ws = Workspace::new(
            "Acme Corp",
            "acme",
            muster_core::WorkspaceKind::Company,
            None,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let ws_id = ws.id;
        model.workspaces = vec![ws];
        let mut t1 = Task::new(
            DisplayId::new(1).unwrap(),
            "Active task 1",
            ws_id,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let t2 = Task::new(
            DisplayId::new(2).unwrap(),
            "Active task 2",
            ws_id,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let mut t3 = Task::new(
            DisplayId::new(3).unwrap(),
            "Deleted task",
            ws_id,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        t3.deleted_at = Some(jiff::Timestamp::UNIX_EPOCH);
        t1.status = TaskStatus::Todo;
        model.tasks = vec![t1, t2, t3];
        model.screen = Screen::Settings;
        model.home.settings.tab = SettingsTab::Workspaces;
        model.home.settings.ws_row = 0;
        model.home.settings.confirm_delete = true;

        let out = render_screen_text(&model, 120, 40);
        assert!(
            out.contains("Delete 'Acme Corp' (2 task(s))?"),
            "delete confirmation must name workspace and active task count; got:\n{out}"
        );
    }

    #[test]
    fn b33_home_layout_80x24_fits_minimal_and_renders_preview() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let ws = Workspace::new(
            "Personal",
            "personal",
            muster_core::WorkspaceKind::Personal,
            None,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let ws_id = ws.id;
        model.workspaces = vec![ws];
        let mut task = Task::new(
            DisplayId::new(1).unwrap(),
            "Ship B33 fix",
            ws_id,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        task.status = TaskStatus::Next;
        model.tasks = vec![task];
        model.screen = Screen::Settings;
        model.home.settings.tab = SettingsTab::HomeLayout;
        model.home.settings.preset_row = 0;

        let out = render_screen_text(&model, 80, 24);
        assert!(
            out.contains("Brief and Next up"),
            "Minimal preset description should fit at 80x24; got:\n{out}"
        );
        assert!(
            out.contains("Ship B33 fix"),
            "Next up preview widget should render task content at 80x24; got:\n{out}"
        );
        assert!(
            out.contains("Good "),
            "Daily Brief preview widget should render greeting at 80x24; got:\n{out}"
        );
    }
}
