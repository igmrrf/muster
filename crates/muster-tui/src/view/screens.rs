//! Screen content renderers for screens `1`–`7`, Projects (`gp`), and Settings `,`,
//! adapted to `UiPreset` and [`Breakpoint`] (SPEC §4.1, §4.3, §6.2, §12.1).

use std::collections::{BTreeMap, HashSet};

use muster_core::config::{IconSet, UiPreset};
use muster_core::{Priority, Project, Task, TaskId, TaskStatus};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};

use crate::detail::DetailField;
use crate::keymap::{Action, KeyScope};
use crate::model::{FocusPane, Model, Screen};
use crate::task_views::TaskLayout;
use crate::tasks_state::{GroupBy, format_estimate, format_relative_due};
use crate::view::Breakpoint;

pub fn render_active_screen(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    // Planner Proposal mode replaces the Today / Calendar content.
    if model.proposal_active() && matches!(model.screen, Screen::Today | Screen::Calendar) {
        super::proposal::render_proposal(frame, model, area, bp);
        return;
    }
    match model.screen {
        Screen::Home => super::home::render_home(frame, model, area, bp),
        Screen::Today => super::today::render_today(frame, model, area, bp),
        Screen::Inbox => render_inbox(frame, model, area, bp),
        Screen::Tasks => render_tasks(frame, model, area, bp),
        Screen::Projects => render_projects(frame, model, area),
        Screen::Calendar => super::calendar::render_calendar(frame, model, area, bp),
        Screen::Feeds => super::feeds::render_feeds(frame, model, area, bp),
        Screen::Review => super::review::render_review(frame, model, area, bp),
        Screen::Settings => super::settings::render_settings(frame, model, area, bp),
    }
}

pub fn panel_block<'a>(model: &Model, title: String, focused: bool) -> Block<'a> {
    let g = model.glyphs;
    match model.preset {
        UiPreset::Rail => Block::default()
            .title(Span::styled(
                format!(" {title} "),
                if focused {
                    model.theme.accent_style()
                } else {
                    model.theme.muted_style().add_modifier(Modifier::BOLD)
                },
            ))
            .style(model.theme.surface_style()),
        UiPreset::Bento => Block::default()
            .borders(Borders::ALL)
            .border_set(g.rounded_borders())
            .border_style(model.theme.border_style(focused))
            .title(Span::styled(
                format!(" {title} "),
                if focused {
                    model.theme.accent_style()
                } else {
                    model.theme.base_style()
                },
            ))
            .style(model.theme.base_style()),
        UiPreset::Cockpit => Block::default()
            .borders(Borders::ALL)
            .border_set(g.plain_borders())
            .border_style(model.theme.border_style(focused))
            .title(Span::styled(
                format!(" {} ", title.to_uppercase()),
                if focused {
                    model.theme.reversed_accent_style()
                } else {
                    model.theme.surface_style().add_modifier(Modifier::BOLD)
                },
            ))
            .style(model.theme.base_style()),
    }
}

fn render_inbox(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let mut title = format!("Inbox ({})", model.inbox_count());
    // The `T triage` key is in the bottom hint line (one hint line per screen).
    if model.triage_active() {
        title.push_str(" - Triage");
    }
    if !model.text_filter.is_empty() {
        title.push_str(&format!(" [/{}]", model.text_filter));
    }
    let block = panel_block(model, title, model.focus == FocusPane::Primary);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if model.triage_active() {
        crate::view::triage::render_triage(frame, model, inner);
    } else if !model.show_trash && model.text_filter.is_empty() && model.inbox_count() == 0 {
        crate::view::triage::render_inbox_zero(frame, model, inner);
    } else {
        render_task_list(frame, model, inner, bp);
    }
}

fn render_tasks(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let count = model.ordered_visible_tasks().len();
    let mut title = if model.show_trash {
        {
            let exit = model
                .scoped_key(KeyScope::Lists, Action::ToggleTrash)
                .map_or_else(String::new, |k| format!(", {k} exit"));
            format!("Trash ({count}) [r restore{exit}]")
        }
    } else if let Some(view) = model.active_view() {
        format!("{} ({count})", view.name)
    } else {
        format!("Tasks ({count})")
    };
    if !model.show_trash && model.views.layout != TaskLayout::List {
        title.push_str(&format!(" [{}]", model.views.layout.label()));
    }
    if let Some(pid) = model.project_filter {
        title.push_str(&format!(" +{}", model.project_name(pid)));
    }
    if model.group_by != GroupBy::None {
        title.push_str(&format!(" [by {}]", model.group_by.label()));
    }
    if !model.text_filter.is_empty() {
        title.push_str(&format!(" [/{}]", model.text_filter));
    }
    if model.views.filter_error.is_some() {
        // The list shows the filter from before `/` while the text is invalid.
        title.push_str(" [query error: previous filter]");
    }
    if !model.visual_selected.is_empty() {
        title.push_str(&format!(" [VISUAL {}]", model.visual_selected.len()));
    }

    // The Board uses the full width until a detail pane is opened.
    let board_full = model.layout_active(TaskLayout::Board) && model.detail.is_none();
    if bp == Breakpoint::Wide && !board_full {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);
        let list_block = panel_block(model, title, model.focus == FocusPane::Primary);
        let inner = list_block.inner(cols[0]);
        frame.render_widget(list_block, cols[0]);
        render_tasks_body(frame, model, inner, bp);
        render_task_detail_pane(frame, model, cols[1], model.focus == FocusPane::Secondary);
    } else {
        let list_block = panel_block(model, title, model.focus == FocusPane::Primary);
        let inner = list_block.inner(area);
        frame.render_widget(list_block, area);
        render_tasks_body(frame, model, inner, bp);
    }
}

/// Projects screen (`gp`) grouped by workspace with task counts, progress bars, and drill-down.
/// Render the Tasks screen body in the active layout (List / Board / Tree, SPEC §6.4).
fn render_tasks_body(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    if model.layout_active(TaskLayout::Board) {
        crate::view::board::render_board(frame, model, area);
    } else if model.layout_active(TaskLayout::Tree) {
        crate::view::tree::render_tree(frame, model, area);
    } else {
        render_task_list(frame, model, area, bp);
    }
}

fn render_projects(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let projects = model.visible_projects();
    let block = panel_block(
        model,
        format!("Projects ({})", projects.len()),
        model.focus == FocusPane::Primary,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if projects.is_empty() {
        let empty = vec![
            Line::from(Span::styled(
                "No projects in the current context.",
                model.theme.muted_style(),
            )),
            Line::from(Span::styled(
                model.global_key(Action::QuickAdd).map_or_else(
                    || "Quick-add a task with +project to create one.".to_owned(),
                    |k| format!("Press `{k}` and include +project to create one."),
                ),
                model.theme.muted_style(),
            )),
        ];
        frame.render_widget(Paragraph::new(empty), inner);
        return;
    }

    let ascii = model.glyphs.icon_set == IconSet::Ascii;
    let fill_ch = if ascii { '#' } else { '█' };
    let empty_ch = if ascii { '-' } else { '░' };

    // Group projects by workspace name preserving visible_projects() order.
    let mut by_ws: BTreeMap<String, Vec<(usize, &Project)>> = BTreeMap::new();
    for (idx, proj) in projects.iter().enumerate() {
        let ws_name = model.workspace_name(proj.workspace_id);
        by_ws.entry(ws_name).or_default().push((idx, proj));
    }

    let now = model.now_timestamp();
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (ws_name, group) in by_ws {
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", model.glyphs.workspace_dot()),
                model.theme.accent_style(),
            ),
            Span::styled(
                ws_name,
                model.theme.accent_style().add_modifier(Modifier::BOLD),
            ),
        ]));
        for (idx, proj) in group {
            let selected = idx == model.project_selected_index;
            let row_style = if selected {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            let proj_tasks: Vec<&Task> = model
                .tasks
                .iter()
                .filter(|t| {
                    !t.is_deleted() && !t.is_deferred_at(now) && t.project_id == Some(proj.id)
                })
                .collect();
            // `open` matches what the drill-down (Tasks filtered to this project) lists:
            // non-deleted, not snoozed, open status. Progress is done / (open + done);
            // cancelled tasks are neither work left nor work finished.
            let open = proj_tasks.iter().filter(|t| t.status.is_open()).count();
            let done = proj_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Done)
                .count();
            let total = open + done;
            let pct = (done * 100).checked_div(total).unwrap_or(0);
            let bar_width = 12usize;
            let filled = (done * bar_width).checked_div(total).unwrap_or(0);
            let bar = format!(
                "[{}{}]",
                fill_ch.to_string().repeat(filled),
                empty_ch
                    .to_string()
                    .repeat(bar_width.saturating_sub(filled))
            );
            let marker = if selected { "> " } else { "  " };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {marker}+{}", model.display_text(&proj.name)),
                    row_style,
                ),
                Span::styled(
                    format!("  {open} open  {bar} {done}/{total} done ({pct}%)"),
                    model.theme.muted_style(),
                ),
            ]));
        }
        lines.push(Line::from(""));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Render the editable Task Detail pane (inline on Wide screens using preset `panel_block`).
pub fn render_task_detail_pane(frame: &mut Frame<'_>, model: &Model, area: Rect, focused: bool) {
    let title = if model.detail.as_ref().is_some_and(|d| d.editing_description) {
        "Detail [EDITING DESC - ctrl-s/Esc save]".to_owned()
    } else if focused {
        "Detail [j/k field, enter edit, a subtask, i urgency, E $EDITOR]".to_owned()
    } else {
        "Detail".to_owned()
    };

    let block = panel_block(model, title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    render_task_detail_inner(frame, model, inner, focused);
}

/// Render the inner content of the editable Task Detail pane (shared by inline pane & modal overlay).
pub fn render_task_detail_inner(frame: &mut Frame<'_>, model: &Model, inner: Rect, focused: bool) {
    let task_opt = model
        .detail
        .as_ref()
        .and_then(|d| model.task_by_id(d.task_id))
        .or_else(|| model.selected_task());

    let Some(task) = task_opt else {
        frame.render_widget(
            Paragraph::new("Select a task to inspect details.").style(model.theme.muted_style()),
            inner,
        );
        return;
    };

    // If actively editing description with tui-textarea-2, split top metadata + textarea.
    if let Some(detail) = &model.detail
        && detail.editing_description
    {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(4)])
            .split(inner);
        let header = vec![
            Line::from(vec![
                Span::styled(
                    format!("#{} ", task.display_id.get()),
                    model.theme.muted_style(),
                ),
                Span::styled(model.display_text(&task.title), model.theme.accent_style()),
            ]),
            Line::from(Span::styled(
                "Editing Markdown Description (ctrl-s or Esc to save):",
                model.theme.info_style(),
            )),
        ];
        frame.render_widget(Paragraph::new(header), chunks[0]);
        frame.render_widget(&detail.textarea, chunks[1]);
        return;
    }

    let open_ids = model.open_ids();
    let blocked = model.is_task_blocked(task, &open_ids);
    let glyph = model.glyphs.status(task.status, blocked);
    let status_label = if blocked && task.status.is_open() {
        format!("{} [BLOCKED]", task.status.as_str())
    } else {
        task.status.as_str().to_owned()
    };
    let active_field = model
        .detail
        .as_ref()
        .filter(|_| focused)
        .map(|d| d.current_field());

    let field_style = |f: DetailField| {
        if active_field == Some(f) {
            model.theme.selected_style()
        } else {
            model.theme.base_style()
        }
    };
    let marker_span = |f: DetailField| -> Span<'static> {
        let on = active_field == Some(f);
        let style = if on {
            model.theme.accent_style()
        } else {
            model.theme.base_style()
        };
        Span::styled(format!("{} ", model.glyphs.marker_or_space(on)), style)
    };

    let ws_slug = model.workspace_slug(task.workspace_id);
    let proj_label = task
        .project_id
        .map(|pid| format!("+{}", model.project_name(pid)))
        .unwrap_or_else(|| "-".to_owned());
    let cat_label = task
        .category_id
        .map(|cid| format!("^{}", model.category_name(cid)))
        .unwrap_or_else(|| "-".to_owned());
    let due_label = task
        .due_at
        .map(|ts| detail_due_label(task, ts, model.now_timestamp()))
        .unwrap_or_else(|| "-".to_owned());
    let sched_label = task
        .scheduled_for
        .map(format_detail_date)
        .unwrap_or_else(|| "-".to_owned());
    let est_label = task
        .estimate_min
        .map(format_estimate)
        .unwrap_or_else(|| "-".to_owned());
    let tag_names = model.tag_names_for(task);
    let tags_label = if tag_names.is_empty() {
        "-".to_owned()
    } else {
        tag_names
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut active_logical_range: Option<(usize, usize)> = None;
    let push_field = |lines: &mut Vec<Line<'static>>,
                      range: &mut Option<(usize, usize)>,
                      field: DetailField,
                      line: Line<'static>| {
        let start = lines.len();
        lines.push(line);
        if active_field == Some(field) {
            *range = Some((start, lines.len()));
        }
    };

    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Title,
        Line::from(vec![
            marker_span(DetailField::Title),
            Span::styled(
                format!("#{} ", task.display_id.get()),
                model.theme.muted_style(),
            ),
            Span::styled(
                model.display_text(&task.title),
                if active_field == Some(DetailField::Title) {
                    model.theme.selected_style()
                } else {
                    model.theme.accent_style()
                },
            ),
        ]),
    );
    lines.push(Line::from(""));
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Status,
        Line::from(vec![
            marker_span(DetailField::Status),
            Span::styled(
                format!("Status:    {glyph} {status_label}"),
                if active_field == Some(DetailField::Status) {
                    model.theme.selected_style()
                } else {
                    status_color_style(model, task.status, blocked)
                },
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Priority,
        Line::from(vec![
            marker_span(DetailField::Priority),
            Span::styled(
                format!("Priority:  {}", task.priority),
                field_style(DetailField::Priority),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Workspace,
        Line::from(vec![
            marker_span(DetailField::Workspace),
            Span::styled(
                format!("Workspace: @{ws_slug}"),
                field_style(DetailField::Workspace),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Project,
        Line::from(vec![
            marker_span(DetailField::Project),
            Span::styled(
                format!("Project:   {proj_label}"),
                field_style(DetailField::Project),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Category,
        Line::from(vec![
            marker_span(DetailField::Category),
            Span::styled(
                format!("Category:  {cat_label}"),
                field_style(DetailField::Category),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Due,
        Line::from(vec![
            marker_span(DetailField::Due),
            Span::styled(
                format!("Due:       {due_label}"),
                field_style(DetailField::Due),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Scheduled,
        Line::from(vec![
            marker_span(DetailField::Scheduled),
            Span::styled(
                format!("Scheduled: {sched_label}"),
                field_style(DetailField::Scheduled),
            ),
        ]),
    );
    if let Some(block_label) = crate::detail::format_block_label(task, model.now_timestamp()) {
        lines.push(Line::from(Span::styled(
            format!("  Block:     {block_label}"),
            model.theme.info_style(),
        )));
    }
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Estimate,
        Line::from(vec![
            marker_span(DetailField::Estimate),
            Span::styled(
                format!("Estimate:  {est_label}"),
                field_style(DetailField::Estimate),
            ),
        ]),
    );
    push_field(
        &mut lines,
        &mut active_logical_range,
        DetailField::Tags,
        Line::from(vec![
            marker_span(DetailField::Tags),
            Span::styled(
                format!("Tags:      {tags_label}"),
                field_style(DetailField::Tags),
            ),
        ]),
    );
    lines.push(Line::from(Span::styled(
        format!("  Urgency:   {:.1} (press i for breakdown)", task.urgency),
        model.theme.muted_style(),
    )));

    if let Some(line) = tracked_detail_line(model, task) {
        lines.push(line);
    }
    // Recurrence ("Repeat" + next 5 dates) and `↻ rolled n×` rollover state (§6.7).
    let repeat_start = lines.len();
    let mut repeat_lines = crate::view::recurrence::detail_lines(
        model,
        task,
        if active_field == Some(DetailField::Repeat) {
            model.theme.selected_style()
        } else {
            model.theme.info_style()
        },
        inner.width.saturating_sub(2),
    );
    if let Some(first) = repeat_lines.first_mut() {
        first.spans.insert(0, marker_span(DetailField::Repeat));
    }
    for line in repeat_lines.iter_mut().skip(1) {
        line.spans.insert(0, Span::raw("  "));
    }
    lines.extend(repeat_lines);
    if active_field == Some(DetailField::Repeat) && lines.len() > repeat_start {
        active_logical_range = Some((repeat_start, lines.len()));
    }
    if let Some(ext) = &task.external_ref {
        let url_hint = ext.url.as_deref().unwrap_or("-");
        lines.push(Line::from(Span::styled(
            format!(
                "  External:  {} {} ({url_hint}) [o open]",
                ext.provider, ext.id
            ),
            model.theme.info_style(),
        )));
    }

    // Description (markdown rendered)
    lines.push(Line::from(""));
    let desc_start = lines.len();
    lines.push(Line::from(vec![
        marker_span(DetailField::Description),
        Span::styled(
            "Description (enter to edit):",
            if active_field == Some(DetailField::Description) {
                model.theme.selected_style()
            } else {
                model.theme.muted_style().add_modifier(Modifier::BOLD)
            },
        ),
    ]));
    if task.description.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "  (empty)",
            model.theme.muted_style(),
        )));
    } else {
        for md_line in
            render_markdown_lines(model, &model.display_text(&task.description), inner.width)
        {
            lines.push(md_line);
        }
    }
    if active_field == Some(DetailField::Description) {
        active_logical_range = Some((desc_start, lines.len()));
    }

    // Subtasks
    let subtasks = model.subtasks_of(task.id);
    lines.push(Line::from(""));
    let sub_start = lines.len();
    lines.push(Line::from(vec![
        marker_span(DetailField::Subtasks),
        Span::styled(
            format!("Subtasks ({}) [a add]:", subtasks.len()),
            if active_field == Some(DetailField::Subtasks) {
                model.theme.selected_style()
            } else {
                model.theme.muted_style().add_modifier(Modifier::BOLD)
            },
        ),
    ]));
    if subtasks.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (none)",
            model.theme.muted_style(),
        )));
    } else {
        for sub in subtasks {
            let sg = model.glyphs.status(sub.status, false);
            lines.push(Line::from(format!(
                "  {sg} #{} {}",
                sub.display_id.get(),
                model.display_text(&sub.title)
            )));
        }
    }
    if active_field == Some(DetailField::Subtasks) {
        active_logical_range = Some((sub_start, lines.len()));
    }

    // Dependencies
    lines.push(Line::from(""));
    let dep_start = lines.len();
    lines.push(Line::from(vec![
        marker_span(DetailField::Dependencies),
        Span::styled(
            format!(
                "Dependencies ({}){}:",
                task.depends_on.len(),
                if blocked { " [BLOCKED]" } else { "" }
            ),
            if active_field == Some(DetailField::Dependencies) {
                model.theme.selected_style()
            } else if blocked {
                model.theme.danger_style()
            } else {
                model.theme.muted_style().add_modifier(Modifier::BOLD)
            },
        ),
    ]));
    if task.depends_on.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (none)",
            model.theme.muted_style(),
        )));
    } else {
        for dep_id in &task.depends_on {
            if let Some(dep) = model.task_by_id(*dep_id) {
                let dg = model.glyphs.status(dep.status, false);
                lines.push(Line::from(format!(
                    "  {dg} #{} {} ({})",
                    dep.display_id.get(),
                    model.display_text(&dep.title),
                    dep.status.as_str()
                )));
            }
        }
    }
    if active_field == Some(DetailField::Dependencies) {
        active_logical_range = Some((dep_start, lines.len()));
    }

    // Activity / Audit timeline
    if let Some(detail) = &model.detail
        && !detail.audit_records.is_empty()
    {
        lines.push(Line::from(""));
        let act_start = lines.len();
        lines.push(Line::from(vec![
            marker_span(DetailField::Activity),
            Span::styled(
                format!("Activity ({}):", detail.audit_records.len()),
                if active_field == Some(DetailField::Activity) {
                    model.theme.selected_style()
                } else {
                    model.theme.muted_style().add_modifier(Modifier::BOLD)
                },
            ),
        ]));
        for rec in detail.audit_records.iter().rev().take(6) {
            let formatted = crate::detail::format_activity_line(rec, model.glyphs.ellipsis());
            lines.push(Line::from(Span::styled(
                format!("  {formatted}"),
                model.theme.muted_style(),
            )));
        }
        if active_field == Some(DetailField::Activity) {
            active_logical_range = Some((act_start, lines.len()));
        }
    }

    let scroll_y = detail_scroll_offset(&lines, active_logical_range, inner.width, inner.height);
    frame.render_widget(
        Paragraph::new(lines)
            .style(model.theme.base_style())
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        inner,
    );
}

/// Shared date format for Detail `Due:` and `Scheduled:` rows.
fn format_detail_date(d: jiff::civil::Date) -> String {
    d.strftime("%a %-d %b %Y").to_string()
}

/// Detail `Due:` value: the local date, plus the local time only for a timed due, then
/// the relative label when it adds something (beyond a week it is the same date).
fn detail_due_label(task: &Task, ts: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let local = crate::tasks_state::ts_to_local_zoned(ts);
    let mut out = format_detail_date(local.date());
    if task.due_has_time {
        out.push_str(&local.strftime(" %H:%M").to_string());
    }
    let iso = local.date().to_string();
    if let Some((rel, _)) = format_relative_due(task, now)
        && rel != iso
    {
        out.push_str(&format!(" ({rel})"));
    }
    out
}

/// Detail-pane planned vs actual line; shown once time is tracked on the task.
fn tracked_detail_line(model: &Model, task: &Task) -> Option<Line<'static>> {
    let running = model
        .running_timer
        .as_ref()
        .is_some_and(|r| r.task_id == task.id);
    let tracked = model.tracked_secs_for(task.id);
    if tracked == 0 && !running {
        return None;
    }
    let mut text = format!("  Tracked:   {}", crate::focus::format_tracked(tracked));
    let mut style = model.theme.info_style();
    if let Some(est) = task.estimate_min {
        let diff = tracked - i64::from(est) * 60;
        text.push_str(&format!(" of {}", format_estimate(est)));
        if diff > 0 {
            text.push_str(&format!(" (+{} over)", crate::focus::format_tracked(diff)));
            style = model.theme.warn_style();
        }
    }
    if running {
        text.push_str(&format!(" {} running", model.glyphs.timer_play()));
    }
    text.push_str(" [T log]");
    Some(Line::from(Span::styled(text, style)))
}

fn detail_scroll_offset(
    lines: &[Line<'static>],
    active_logical_range: Option<(usize, usize)>,
    width: u16,
    height: u16,
) -> u16 {
    let Some((log_start, log_end)) = active_logical_range else {
        return 0;
    };
    let h = usize::from(height);
    if h == 0 || width == 0 {
        return 0;
    }
    let visual_rows = |slice: &[Line<'static>]| -> usize {
        slice
            .iter()
            .map(|l| {
                Paragraph::new(vec![l.clone()])
                    .wrap(Wrap { trim: false })
                    .line_count(width)
                    .max(1)
            })
            .sum()
    };
    let vis_start = visual_rows(&lines[..log_start]);
    let vis_end = vis_start + visual_rows(&lines[log_start..log_end]);
    if vis_end <= h {
        return 0;
    }
    vis_end
        .saturating_sub(h)
        .min(vis_start)
        .min(u16::MAX as usize) as u16
}

fn render_markdown_lines(model: &Model, md: &str, width: u16) -> Vec<Line<'static>> {
    let bullet = if model.glyphs.icon_set == IconSet::Ascii {
        "  - "
    } else {
        "  • "
    };
    let max_w = usize::from(width.max(4));
    let mut out = Vec::new();
    let push_wrapped = |out: &mut Vec<Line<'static>>,
                        first: &str,
                        cont: &str,
                        text: &str,
                        style: ratatui::style::Style| {
        for row in crate::detail::wrap_indented_text(first, cont, text, max_w) {
            out.push(Line::from(Span::styled(row, style)));
        }
    };
    for raw in md.lines() {
        let trimmed = raw.trim_start();
        if let Some(h) = trimmed.strip_prefix("# ") {
            push_wrapped(
                &mut out,
                "  ",
                "  ",
                h,
                model.theme.accent_style().add_modifier(Modifier::BOLD),
            );
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            push_wrapped(
                &mut out,
                "  ",
                "  ",
                h,
                model.theme.info_style().add_modifier(Modifier::BOLD),
            );
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            push_wrapped(&mut out, bullet, "    ", item, model.theme.base_style());
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            push_wrapped(&mut out, "  | ", "  | ", q, model.theme.muted_style());
        } else if raw.is_empty() {
            out.push(Line::from(""));
        } else {
            push_wrapped(&mut out, "  ", "  ", raw, model.theme.base_style());
        }
    }
    out
}

/// Render tasks using the preset-specific row layout (`rail` 2-line, `bento` 1-line, `cockpit` table),
/// supporting grouping (`ctrl-g`), visual multi-select, relative due dates, estimates, and tags.
pub fn render_task_list(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let grouped = model.grouped_visible_tasks();
    let total_tasks: usize = grouped.iter().map(|(_, list)| list.len()).sum();
    if total_tasks == 0 {
        let empty = if model.show_trash {
            let mut lines = vec![Line::from(Span::styled(
                "Trash is empty.",
                model.theme.muted_style(),
            ))];
            if let Some(k) = model.scoped_key(KeyScope::Lists, Action::ToggleTrash) {
                lines.push(Line::from(Span::styled(
                    format!("Press {k} to return to active tasks."),
                    model.theme.muted_style(),
                )));
            }
            lines
        } else {
            vec![
                Line::from(Span::styled(
                    "No tasks in this view.",
                    model.theme.muted_style(),
                )),
                crate::view::key_legend(
                    model,
                    &[
                        (Action::QuickAdd, "add task"),
                        (Action::OpenContextSwitcher, "switch context"),
                    ],
                ),
            ]
        };
        frame.render_widget(Paragraph::new(empty), area);
        return;
    }

    let open_ids = model.open_ids();
    let now = model.now_timestamp();

    if model.preset == UiPreset::Cockpit && bp != Breakpoint::Compact {
        let flat: Vec<&Task> = grouped.into_iter().flat_map(|(_, list)| list).collect();
        render_cockpit_table(frame, model, &flat, &open_ids, now, area);
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut flat_idx = 0usize;
    let mut selected_line_range: Option<(usize, usize)> = None;

    for (group_name, group_tasks) in grouped {
        if !group_name.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(
                    "-- {} ({}) --",
                    group_name.to_uppercase(),
                    group_tasks.len()
                ),
                model.theme.accent_style().add_modifier(Modifier::BOLD),
            )));
        }

        for task in group_tasks {
            let selected = flat_idx == model.selected_index;
            let visual = model.visual_selected.contains(&task.id);
            flat_idx += 1;
            let task_start_line = lines.len();

            let blocked = model.is_task_blocked(task, &open_ids);
            let glyph = model.glyphs.status(task.status, blocked);
            let row_style = if selected {
                model.theme.selected_style()
            } else if visual {
                model.theme.info_style().add_modifier(Modifier::BOLD)
            } else {
                model.theme.base_style()
            };
            let status_style = status_color_style(model, task.status, blocked);
            let title = model.display_text(&task.title);
            let ws_slug = model.workspace_slug(task.workspace_id);
            let due_info = format_relative_due(task, now);
            // Planned vs actual: `~45m`, or `30m/~45m` once time is tracked.
            let est_str = model.planned_actual_label(task);
            let ext_tag = task
                .external_ref
                .as_ref()
                .map(|r| external_provider_badge(&r.provider));

            if model.preset == UiPreset::Rail && bp != Breakpoint::Compact {
                // 2-line calm task row (SPEC §12.1)
                let pri_bar = model.glyphs.priority_bar(task.priority);
                let sel_mark = if visual { "*" } else { " " };
                let mut line1 = vec![
                    Span::styled(
                        format!("{pri_bar}{sel_mark}"),
                        priority_style(model, task.priority),
                    ),
                    Span::styled(format!("{glyph} "), status_style),
                    Span::styled(title, row_style),
                ];
                line1.extend(crate::view::recurrence::recurring_marker_span(model, task));
                line1.extend(crate::view::recurrence::rollover_badge_span(model, task));
                if let Some((due_lbl, overdue)) = &due_info {
                    let due_style = if *overdue {
                        model.theme.danger_style()
                    } else {
                        model.theme.warn_style()
                    };
                    line1.push(Span::styled(format!("  {due_lbl}"), due_style));
                }
                if let Some(est) = &est_str {
                    line1.push(Span::styled(format!(" {est}"), model.theme.muted_style()));
                }
                if let Some(ext) = ext_tag {
                    line1.push(Span::styled(format!(" [{ext}]"), model.theme.info_style()));
                }
                lines.push(Line::from(line1));

                let mut meta_parts =
                    vec![format!("@{ws_slug}"), format!("#{}", task.display_id.get())];
                if let Some(pid) = task.project_id {
                    meta_parts.push(format!("+{}", model.project_name(pid)));
                }
                if let Some(cid) = task.category_id {
                    meta_parts.push(format!("^{}", model.category_name(cid)));
                }
                for tag_name in model.tag_names_for(task).into_iter().take(3) {
                    meta_parts.push(format!("#{tag_name}"));
                }
                let st_text = if blocked && task.status.is_open() {
                    "blocked"
                } else {
                    task.status.as_str()
                };
                meta_parts.push(st_text.to_owned());
                let sep = format!(" {} ", model.glyphs.sep_dot());
                lines.push(Line::from(Span::styled(
                    format!("    {}", meta_parts.join(&sep)),
                    model.theme.muted_style(),
                )));
            } else {
                // 1-line row (`bento` / compact) — drops chips first on narrow widths
                let sel_mark = if visual { "*" } else { " " };
                let mut spans = vec![
                    Span::styled(format!("{sel_mark}{glyph} "), status_style),
                    Span::styled(title, row_style),
                ];
                spans.extend(crate::view::recurrence::recurring_marker_span(model, task));
                spans.extend(crate::view::recurrence::rollover_badge_span(model, task));
                if area.width >= 48 {
                    spans.push(Span::styled(
                        format!("  @{ws_slug}"),
                        model.theme.info_style(),
                    ));
                    if task.priority != Priority::None {
                        spans.push(Span::styled(
                            format!(" !{}", task.priority.level()),
                            priority_style(model, task.priority),
                        ));
                    }
                }
                if area.width >= 68 {
                    if let Some(pid) = task.project_id {
                        spans.push(Span::styled(
                            format!(" +{}", model.project_name(pid)),
                            model.theme.muted_style(),
                        ));
                    }
                    if let Some(cid) = task.category_id {
                        spans.push(Span::styled(
                            format!(" ^{}", model.category_name(cid)),
                            model.theme.muted_style(),
                        ));
                    }
                    if let Some((due_lbl, overdue)) = &due_info {
                        let due_style = if *overdue {
                            model.theme.danger_style()
                        } else {
                            model.theme.warn_style()
                        };
                        spans.push(Span::styled(format!(" {due_lbl}"), due_style));
                    }
                }
                if area.width >= 88 {
                    if let Some(est) = &est_str {
                        spans.push(Span::styled(format!(" {est}"), model.theme.muted_style()));
                    }
                    if let Some(ext) = ext_tag {
                        spans.push(Span::styled(format!(" [{ext}]"), model.theme.info_style()));
                    }
                }
                lines.push(Line::from(spans));
            }
            if selected {
                selected_line_range = Some((task_start_line, lines.len()));
            }
        }
    }

    let height = usize::from(area.height);
    let scroll_y = match selected_line_range {
        Some((start, end)) if height > 0 && end > height => {
            end.saturating_sub(height).min(start).min(u16::MAX as usize) as u16
        }
        _ => 0,
    };
    frame.render_widget(Paragraph::new(lines).scroll((scroll_y, 0)), area);
}

fn render_cockpit_table(
    frame: &mut Frame<'_>,
    model: &Model,
    tasks: &[&Task],
    open_ids: &HashSet<TaskId>,
    now: jiff::Timestamp,
    area: Rect,
) {
    let ultra = area.width >= 135;
    let wide = area.width >= 90;

    let header_cells: Vec<&str> = if ultra {
        vec![
            "ID", "ST", "PRI", "TITLE", "WS", "PROJ", "CAT", "TAGS", "DUE", "EST", "EXT", "URG",
        ]
    } else if wide {
        vec!["ID", "ST", "PRI", "TITLE", "WS", "URG"]
    } else {
        vec!["ID", "ST", "TITLE", "WS"]
    };
    let header = Row::new(header_cells).style(model.theme.reversed_accent_style());

    let rows: Vec<Row<'static>> = tasks
        .iter()
        .enumerate()
        .map(|(idx, task)| {
            let blocked = model.is_task_blocked(task, open_ids);
            let glyph = model.glyphs.status(task.status, blocked);
            let mut title = model.display_text(&task.title);
            if task.rollover_count > 0 && task.status.is_open() {
                title = format!("{title} {}{}", model.glyphs.rollover(), task.rollover_count);
            }
            let ws = model.workspace_slug(task.workspace_id);
            let style = if idx == model.selected_index {
                model.theme.selected_style()
            } else if model.visual_selected.contains(&task.id) {
                model.theme.info_style().add_modifier(Modifier::BOLD)
            } else {
                model.theme.base_style()
            };

            if ultra {
                let proj = task
                    .project_id
                    .map(|pid| format!("+{}", model.project_name(pid)))
                    .unwrap_or_else(|| "-".to_owned());
                let cat = task
                    .category_id
                    .map(|cid| format!("^{}", model.category_name(cid)))
                    .unwrap_or_else(|| "-".to_owned());
                let tags = model
                    .tag_names_for(task)
                    .into_iter()
                    .take(2)
                    .map(|t| format!("#{t}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let due = format_relative_due(task, now)
                    .map(|(l, _)| l)
                    .unwrap_or_else(|| "-".to_owned());
                let est = task
                    .estimate_min
                    .map(format_estimate)
                    .unwrap_or_else(|| "-".to_owned());
                let ext = task
                    .external_ref
                    .as_ref()
                    .map(|r| external_provider_badge(&r.provider).to_owned())
                    .unwrap_or_else(|| "-".to_owned());
                Row::new(vec![
                    Cell::from(format!("#{}", task.display_id.get())),
                    Cell::from(glyph.to_owned()),
                    Cell::from(format!("!{}", task.priority.level())),
                    Cell::from(title),
                    Cell::from(format!("@{ws}")),
                    Cell::from(proj),
                    Cell::from(cat),
                    Cell::from(if tags.is_empty() {
                        "-".to_owned()
                    } else {
                        tags
                    }),
                    Cell::from(due),
                    Cell::from(est),
                    Cell::from(ext),
                    Cell::from(format!("{:.1}", task.urgency)),
                ])
                .style(style)
            } else if wide {
                Row::new(vec![
                    Cell::from(format!("#{}", task.display_id.get())),
                    Cell::from(glyph.to_owned()),
                    Cell::from(format!("!{}", task.priority.level())),
                    Cell::from(title),
                    Cell::from(format!("@{ws}")),
                    Cell::from(format!("{:.1}", task.urgency)),
                ])
                .style(style)
            } else {
                Row::new(vec![
                    Cell::from(format!("#{}", task.display_id.get())),
                    Cell::from(glyph.to_owned()),
                    Cell::from(title),
                    Cell::from(format!("@{ws}")),
                ])
                .style(style)
            }
        })
        .collect();

    let widths: Vec<Constraint> = if ultra {
        vec![
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Length(4),
            Constraint::Min(18),
            Constraint::Length(12),
            Constraint::Length(12),
            Constraint::Length(10),
            Constraint::Length(14),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(4),
            Constraint::Length(6),
        ]
    } else if wide {
        vec![
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Length(4),
            Constraint::Min(16),
            Constraint::Length(14),
            Constraint::Length(6),
        ]
    } else {
        vec![
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Min(14),
            Constraint::Length(12),
        ]
    };

    let table = Table::new(rows, widths).header(header);
    let mut table_state = TableState::default().with_selected(
        (!tasks.is_empty()).then_some(model.selected_index.min(tasks.len().saturating_sub(1))),
    );
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn external_provider_badge(provider: &str) -> &'static str {
    match provider.to_ascii_lowercase().as_str() {
        "github" => "GH",
        "linear" => "LN",
        // Jira issues are stored under the `atlassian` provider id.
        "jira" | "atlassian" => "JR",
        _ => "EXT",
    }
}

pub(crate) fn status_color_style(
    model: &Model,
    status: TaskStatus,
    blocked: bool,
) -> ratatui::style::Style {
    if blocked && status.is_open() {
        return model.theme.danger_style();
    }
    match status {
        TaskStatus::Done => model.theme.ok_style(),
        TaskStatus::Waiting => model.theme.info_style(),
        TaskStatus::InProgress => model.theme.accent_style(),
        TaskStatus::Next => model.theme.warn_style(),
        TaskStatus::Cancelled | TaskStatus::Someday => model.theme.muted_style(),
        TaskStatus::Inbox | TaskStatus::Todo => model.theme.base_style(),
    }
}

pub(crate) fn priority_style(model: &Model, priority: Priority) -> ratatui::style::Style {
    match priority {
        Priority::Urgent => model.theme.danger_style(),
        Priority::High => model.theme.warn_style(),
        Priority::Medium => model.theme.info_style(),
        Priority::Low | Priority::None => model.theme.muted_style(),
    }
}

#[cfg(test)]
mod badge_tests {
    /// Jira tasks carry the provider id `atlassian` and get the `JR` badge.
    #[test]
    fn p104_atlassian_tasks_get_the_jira_badge() {
        assert_eq!(super::external_provider_badge("atlassian"), "JR");
        assert_eq!(super::external_provider_badge("jira"), "JR");
        assert_eq!(super::external_provider_badge("linear"), "LN");
        assert_eq!(super::external_provider_badge("github"), "GH");
        assert_eq!(super::external_provider_badge("ics"), "EXT");
    }
}
