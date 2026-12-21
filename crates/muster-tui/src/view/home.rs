//! Home dashboard renderer (`1`): page strip, responsive 12-column widget grid (true grid at
//! `>= 100` cols, and at `60..=99` widget tabs in `bento`, big
//! KPIs + tabs in `cockpit`, borderless rules in `rail`), the 14 Productivity / Ambient widget
//! tiles, the News widgets (rendered by [`super::feeds`]), and the Layout Editor modal (SPEC §4.3, §7.1, §7.2, §12.1).
//!
//! Every widget renders only from in-memory state; failures render inline inside their tile.

use ansi_to_tui::IntoText as _;
use muster_core::config::UiPreset;
use muster_core::config::WidgetConfig;
use muster_core::timeblock::format_duration_min;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Sparkline, Wrap};
use tui_big_text::{BigText, PixelSize};

use crate::home::data::{self, TIPS};
use crate::home::editor::catalog;
use crate::home::grid::{Cell, layout_grid, narrow_stack, reading_order};
use crate::home::weather::{WeatherSource, describe_code};
use crate::home::worker::CommandStatus;
use crate::home::{HomeFileStatus, weather_query, widget_request_key};
use crate::model::Model;
use crate::view::Breakpoint;
use crate::view::screens::panel_block;

/// Default tile title for a widget kind.
#[must_use]
pub fn default_title(kind: &str) -> &str {
    match kind {
        "brief" => "Daily Brief",
        "agenda" => "Agenda",
        "tasks" => "Tasks",
        "inbox" => "Inbox",
        "focus" => "Focus",
        "capacity" => "Capacity",
        "stats" => "Stats",
        "countdown" => "Countdown",
        "clock" => "Clock",
        "weather" => "Weather",
        "system" => "System",
        "quote" => "Quote",
        "tip" => "Tip of the day",
        "command" => "Command",
        "markdown" => "Notes",
        "feed" => "Feed",
        "github_trending" => "GitHub Trending",
        "oss_news" => "OSS News",
        "digest" => "Digest",
        super::linear_widget::KIND => super::linear_widget::TITLE,
        "jira" => "Jira",
        other => super::github_widgets::title(other).unwrap_or(other),
    }
}

fn widget_title(model: &Model, w: &WidgetConfig) -> String {
    if let Some(t) = &w.title {
        return t.clone();
    }
    match w.kind.as_str() {
        "tasks" => data::resolve_view(model, w.view.as_deref()).0,
        "inbox" => format!("Inbox ({})", data::inbox(model).count),
        "command" => w
            .command
            .as_deref()
            .map_or_else(|| "Command".to_owned(), |c| format!("$ {c}")),
        _ => default_title(&w.kind).to_owned(),
    }
}

/// Top-level Home renderer.
pub fn render_home(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    if area.height < 2 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    render_page_strip(frame, model, rows[0]);
    let content = rows[1];

    if model.home.editor.is_some() {
        render_layout_editor(frame, model, content);
        return;
    }
    let Some(page) = model.current_home_page() else {
        let msg = Paragraph::new(vec![
            Line::from(Span::styled(
                "No Home pages configured.",
                model.theme.base_style(),
            )),
            Line::from(Span::styled(
                "Press `e` to add widgets, or pick a preset in Settings (`,`).",
                model.theme.muted_style(),
            )),
        ]);
        frame.render_widget(msg, content);
        return;
    };
    if page.widget.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(
                    "Page `{}` has no widgets - press `e` then `a` to add one.",
                    page.name
                ),
                model.theme.muted_style(),
            ))),
            content,
        );
        return;
    }
    let focused = model.home.focused.min(page.widget.len() - 1);
    if model.home.expanded {
        render_widget(frame, model, content, &page.widget[focused], true);
        return;
    }
    let cells: Vec<Cell> = page
        .widget
        .iter()
        .map(|w| Cell::new(w.col, w.row, w.w, w.h))
        .collect();
    let gap = u16::from(model.preset != UiPreset::Cockpit);
    match bp {
        Breakpoint::Wide | Breakpoint::Medium => {
            let rects = layout_grid(&cells, content, gap);
            // Focused tile drawn last so its highlight wins on shared cockpit walls.
            let mut order: Vec<usize> = (0..page.widget.len()).collect();
            order.sort_by_key(|&i| i == focused);
            for i in order {
                if rects[i].width >= 3 && rects[i].height >= 1 {
                    render_widget(frame, model, rects[i], &page.widget[i], i == focused);
                }
            }
        }
        Breakpoint::Narrow | Breakpoint::Compact => match model.preset {
            UiPreset::Bento => {
                let parts = split_top(content, 1);
                render_widget_tabs(frame, model, parts.0, &page.widget, &cells, focused);
                render_widget(frame, model, parts.1, &page.widget[focused], true);
            }
            UiPreset::Cockpit => {
                let kpi_h = if content.height >= 14 { 6 } else { 3 };
                let parts = split_top(content, kpi_h);
                render_kpi_band(frame, model, parts.0);
                let rest = split_top(parts.1, 1);
                render_widget_tabs(frame, model, rest.0, &page.widget, &cells, focused);
                render_widget(frame, model, rest.1, &page.widget[focused], true);
            }
            UiPreset::Rail => {
                for (i, r) in narrow_stack(&cells, focused, content) {
                    if i == focused {
                        render_widget(frame, model, r, &page.widget[i], true);
                    } else {
                        render_collapsed(frame, model, r, &page.widget[i]);
                    }
                }
            }
        },
    }
}

fn split_top(area: Rect, h: u16) -> (Rect, Rect) {
    let h = h.min(area.height);
    (
        Rect::new(area.x, area.y, area.width, h),
        Rect::new(area.x, area.y + h, area.width, area.height - h),
    )
}

fn render_page_strip(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let g = model.glyphs;
    let mut spans = vec![Span::styled(" ", model.theme.base_style())];
    for (idx, p) in model.config.home.page.iter().enumerate() {
        let active = idx == model.home_page_idx.min(model.config.home.page.len() - 1);
        let style = if active {
            model.theme.reversed_accent_style()
        } else {
            model.theme.muted_style()
        };
        let ctx = p
            .context
            .as_deref()
            .map(|c| format!(" @{}", c.trim_start_matches('@')))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!("{}{}{ctx} ", g.marker_or_space(active), p.name),
            style,
        ));
        spans.push(Span::raw(" "));
    }
    let hint = if model.home.editor.is_some() {
        " LAYOUT EDITOR".to_owned()
    } else if model.home.expanded {
        format!(" {} expanded - enter/esc collapse", g.sep_dot())
    } else {
        format!(" {} [ ] pages  tab focus  enter open  e edit", g.sep_dot())
    };
    spans.push(Span::styled(hint, model.theme.muted_style()));
    if let HomeFileStatus::Invalid(_) = model.home.file_status {
        spans.push(Span::styled(
            "  ! home.toml invalid - default layout",
            model.theme.warn_style(),
        ));
    }
    let line = super::fit::fit_line(Line::from(spans), usize::from(area.width));
    frame.render_widget(Paragraph::new(line), area);
}

fn render_widget_tabs(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    widgets: &[WidgetConfig],
    cells: &[Cell],
    focused: usize,
) {
    let mut spans = Vec::new();
    for i in reading_order(cells) {
        let style = if i == focused {
            match model.preset {
                UiPreset::Cockpit => model.theme.reversed_accent_style(),
                _ => model.theme.accent_style().add_modifier(Modifier::BOLD),
            }
        } else {
            model.theme.muted_style()
        };
        let label = default_title(&widgets[i].kind);
        let label = widgets[i].title.as_deref().unwrap_or(label);
        let mark = model.glyphs.marker_or_space(i == focused);
        spans.push(Span::styled(format!("{mark}{label} "), style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_kpi_band(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let today = model.cal_today();
    let tz = &model.calendar.tz;
    let now = model.now_timestamp();
    let due = model
        .tasks
        .iter()
        .filter(|t| {
            !t.is_deleted()
                && t.status.is_open()
                && model
                    .active_context
                    .matches(t.workspace_id, &model.workspaces)
                && t.due_at
                    .is_some_and(|d| muster_core::timeblock::local_date(d, tz) == today)
        })
        .count();
    let focus_min = model.capacity_for_day(today).focus_min;
    let _ = now;
    let kpis = [
        ("OPEN", model.open_count().to_string()),
        ("INBOX", model.inbox_count().to_string()),
        ("DUE TODAY", due.to_string()),
        ("FOCUS", format_duration_min(focus_min)),
    ];
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Ratio(1, 4); 4])
        .split(area);
    for (i, (label, value)) in kpis.iter().enumerate() {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(model.glyphs.plain_borders())
            .border_style(model.theme.border_style(false))
            .title(Span::styled(
                format!(" {label} "),
                model.theme.reversed_accent_style(),
            ));
        let inner = block.inner(cols[i]);
        frame.render_widget(block, cols[i]);
        if inner.height >= 4 && inner.width >= 4 * u16::try_from(value.len()).unwrap_or(8) {
            let big = BigText::builder()
                .pixel_size(PixelSize::Quadrant)
                .style(model.theme.accent_style())
                .lines(vec![Line::from(value.clone())])
                .centered()
                .build();
            frame.render_widget(big, inner);
        } else {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    value.clone(),
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                )))
                .centered(),
                inner,
            );
        }
    }
}

/// One-line summary used for collapsed widgets (rail, narrow).
#[must_use]
pub fn widget_summary(model: &Model, w: &WidgetConfig) -> String {
    let sep = format!(" {} ", model.glyphs.sep_dot());
    match w.kind.as_str() {
        "brief" if super::ai_summary::brief_summary(model).is_some() => {
            super::ai_summary::brief_summary(model).unwrap_or_default()
        }
        "brief" => {
            let b = data::brief(model);
            format!(
                "{} meetings{sep}{} overdue{sep}{} due today",
                b.meetings, b.overdue, b.due_today
            )
        }
        "agenda" => {
            let a = data::agenda(model, w.days.unwrap_or(1));
            match &a.next {
                Some((t, m)) => format!(
                    "next: {} in {}",
                    model.display_text(t),
                    format_duration_min(*m)
                ),
                None => format!("{} item(s) today", a.items.len()),
            }
        }
        "tasks" => {
            let (name, _, q, sort) = data::resolve_view(model, w.view.as_deref());
            let tasks = data::view_tasks(model, &q, sort);
            match tasks.first() {
                Some(t) => format!(
                    "{} in {name}{sep}top: {}",
                    tasks.len(),
                    model.display_text(&t.title)
                ),
                None => format!("{name} is empty"),
            }
        }
        "inbox" => format!(
            "{} to triage{sep}enter starts triage",
            data::inbox(model).count
        ),
        "focus" => {
            let f = data::focus(model);
            match f.session {
                Some((kind, rem, _, title)) => {
                    format!(
                        "{kind} {} left{sep}{title}",
                        crate::focus::format_clock(rem.max(0))
                    )
                }
                None => format!("{} focused today", format_duration_min(f.today_min)),
            }
        }
        "capacity" => {
            let c = data::capacity(model);
            format!(
                "{} planned / {} available today",
                format_duration_min(c.today.planned_min),
                format_duration_min(c.today.available_min)
            )
        }
        "stats" => {
            let s = data::stats(model);
            format!(
                "{} done this week{sep}{}d streak",
                s.completed_week, s.streak_days
            )
        }
        "countdown" => data::countdown(model, w)
            .first()
            .map_or_else(|| "no dates configured".to_owned(), countdown_text),
        "clock" => {
            let (t, d) = data::local_clock(model);
            format!("{t}{sep}{d}")
        }
        super::jira_widget::KIND => super::jira_widget::summary(model, w),
        "weather" => weather_summary(model, w),
        "system" => model.home.runtime.system.last().map_or_else(
            || "sampling...".to_owned(),
            |s| {
                format!(
                    "CPU {:.0}%{sep}mem {}",
                    s.cpu,
                    mem_label(s.mem_used, s.mem_total)
                )
            },
        ),
        "tip" => TIPS[data::day_index(model) % TIPS.len()].to_owned(),
        "quote" => quote_text(model, w).0,
        "command" => command_summary(model, w),
        "markdown" => markdown_summary(model, w),
        k if muster_core::config::NEWS_WIDGET_KINDS.contains(&k) => {
            super::feeds::news_summary(model, w)
        }
        k if super::github_widgets::KINDS.contains(&k) => super::github_widgets::summary(model, w),
        super::linear_widget::KIND => super::linear_widget::summary(model),
        other => format!("unknown widget `{other}`"),
    }
}

fn render_collapsed(frame: &mut Frame<'_>, model: &Model, area: Rect, w: &WidgetConfig) {
    let summary = Line::from(vec![
        Span::styled(
            format!(" {} ", widget_title(model, w)),
            model.theme.muted_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(widget_summary(model, w), model.theme.muted_style()),
    ]);
    let mut lines = Vec::new();
    if area.height >= 2 {
        lines.push(Line::from(Span::styled(
            model.glyphs.h_rule().repeat(usize::from(area.width)),
            model.theme.border_style(false),
        )));
    }
    lines.push(summary);
    frame.render_widget(Paragraph::new(lines), area);
}

/// Render one widget tile (block + body).
pub fn render_widget(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    w: &WidgetConfig,
    focused: bool,
) {
    let title = if focused {
        format!("{} {}", model.glyphs.focus_marker(), widget_title(model, w))
    } else {
        widget_title(model, w)
    };
    let mut block = panel_block(model, title, focused);
    if model.preset == UiPreset::Rail {
        // Rail stays borderless: a thin top rule carries the title and separates tiles.
        block = block
            .borders(Borders::TOP)
            .border_set(model.glyphs.plain_borders())
            .border_style(model.theme.border_style(focused));
    }
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    // One column of breathing room before the body text.
    let inner = if inner.width > 2 {
        Rect::new(inner.x + 1, inner.y, inner.width - 1, inner.height)
    } else {
        inner
    };
    match w.kind.as_str() {
        // A cached AI brief when valid, else the template brief.
        "brief" => match super::ai_summary::brief_widget_lines(model) {
            Some(lines) => frame.render_widget(
                Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }),
                inner,
            ),
            None => body(frame, brief_lines(model), inner),
        },
        "agenda" => body(frame, agenda_lines(model, w), inner),
        "tasks" => body(frame, tasks_lines(model, w, inner.height), inner),
        "inbox" => body(frame, inbox_lines(model), inner),
        "focus" => body(frame, focus_lines(model), inner),
        "capacity" => render_capacity(frame, model, inner),
        "stats" => body(frame, stats_lines(model, inner.width), inner),
        "countdown" => body(frame, countdown_lines(model, w), inner),
        "clock" => render_clock(frame, model, w, inner),
        super::jira_widget::KIND => body(
            frame,
            super::jira_widget::lines(model, w, inner.width, inner.height),
            inner,
        ),
        "weather" => body(frame, weather_lines(model, w), inner),
        "system" => render_system(frame, model, inner),
        "quote" | "tip" => render_quote(frame, model, w, inner),
        "command" => render_command(frame, model, w, inner),
        "markdown" => body(frame, markdown_lines(model, w), inner),
        k if super::github_widgets::KINDS.contains(&k) => body(
            frame,
            super::github_widgets::lines(model, w, inner.width, inner.height),
            inner,
        ),
        super::linear_widget::KIND => body(
            frame,
            super::linear_widget::lines(model, w, inner.width, inner.height),
            inner,
        ),
        k if muster_core::config::NEWS_WIDGET_KINDS.contains(&k) => {
            // Remember the tile for the refresh fade-in (tachyonfx `fade_from`).
            model.feeds.news_rects.borrow_mut().push(area);
            super::feeds::render_news_widget(frame, model, inner, w, focused);
        }
        other => body(
            frame,
            vec![
                Line::from(Span::styled(
                    format!("unknown widget `{other}`"),
                    model.theme.warn_style(),
                )),
                Line::from(Span::styled(
                    "Check `type` in home.toml (see docs/home-widgets.md).",
                    model.theme.muted_style(),
                )),
            ],
            inner,
        ),
    }
}

/// Tile body: a line wider than the tile ends with `…` instead of being cut mid-word.
fn body(frame: &mut Frame<'_>, lines: Vec<Line<'static>>, area: Rect) {
    let lines = super::fit::fit_lines(lines, usize::from(area.width));
    frame.render_widget(Paragraph::new(lines), area);
}

fn muted(model: &Model, s: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(s.into(), model.theme.muted_style()))
}

fn kv(model: &Model, key: &str, value: String, style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key:<11}"), model.theme.muted_style()),
        Span::styled(value, style),
    ])
}

fn brief_lines(model: &Model) -> Vec<Line<'static>> {
    let b = data::brief(model);
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", b.greeting),
            model.theme.accent_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} {}", model.glyphs.sep_dot(), b.date_label),
            model.theme.muted_style(),
        ),
    ])];
    let meetings = match &b.next_meeting {
        Some((time, title)) => format!(
            "{} today, next {time} {}",
            b.meetings,
            model.display_text(title)
        ),
        None => format!("{} today", b.meetings),
    };
    lines.push(kv(model, "Meetings", meetings, model.theme.base_style()));
    let overdue_style = if b.overdue > 0 {
        model.theme.danger_style()
    } else {
        model.theme.base_style()
    };
    lines.push(kv(
        model,
        "Overdue",
        format!("{}  {} due today", b.overdue, b.due_today),
        overdue_style,
    ));
    if b.new_external > 0 {
        lines.push(kv(
            model,
            "New ext.",
            b.new_external.to_string(),
            model.theme.info_style(),
        ));
    }
    lines.push(kv(
        model,
        "Wins",
        format!("{} completed yesterday", b.wins_yesterday),
        model.theme.ok_style(),
    ));
    if b.top3.is_empty() {
        lines.push(muted(model, "Top 3: nothing open - `a` to add a task"));
    } else {
        lines.push(muted(model, "Top 3:"));
        for (i, t) in b.top3.iter().enumerate() {
            lines.push(Line::from(vec![
                Span::styled(format!(" {}. ", i + 1), model.theme.accent_style()),
                Span::styled(t.clone(), model.theme.base_style()),
            ]));
        }
    }
    lines
}

fn agenda_lines(model: &Model, w: &WidgetConfig) -> Vec<Line<'static>> {
    let days = w.days.unwrap_or(1);
    let a = data::agenda(model, days);
    let mut lines = Vec::new();
    match &a.next {
        Some((t, m)) => lines.push(Line::from(vec![
            Span::styled("Next: ", model.theme.muted_style()),
            Span::styled(model.display_text(t), model.theme.accent_style()),
            Span::styled(
                format!(" in {}", format_duration_min(*m)),
                model.theme.warn_style(),
            ),
        ])),
        None => lines.push(muted(model, "Nothing else scheduled today")),
    }
    if a.items.is_empty() {
        lines.push(muted(model, "No events or time blocks."));
        lines.push(muted(model, "`2` Today  `5` Calendar"));
        return lines;
    }
    let mut last_date = None;
    for item in &a.items {
        if days > 1 && last_date != Some(item.date) {
            lines.push(muted(model, item.date.strftime("%a %-d %b").to_string()));
            last_date = Some(item.date);
        }
        let glyph = if item.is_event { "●" } else { "▪" };
        let style = if item.now {
            model.theme.accent_style().add_modifier(Modifier::BOLD)
        } else if item.done {
            model
                .theme
                .muted_style()
                .add_modifier(Modifier::CROSSED_OUT)
        } else {
            model.theme.base_style()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{:>7} ", item.time), model.theme.muted_style()),
            Span::styled(
                format!("{glyph} "),
                if item.is_event {
                    model.theme.info_style()
                } else {
                    model.theme.accent_style()
                },
            ),
            Span::styled(model.display_text(&item.title), style),
        ]));
    }
    lines
}

fn tasks_lines(model: &Model, w: &WidgetConfig, height: u16) -> Vec<Line<'static>> {
    let (_, _, q, sort) = data::resolve_view(model, w.view.as_deref());
    let tasks = data::view_tasks(model, &q, sort);
    if tasks.is_empty() {
        return vec![
            muted(model, "Nothing here."),
            muted(model, "`a` quick-add  `4` Tasks"),
        ];
    }
    let open_ids = model.open_ids();
    let mut lines = Vec::new();
    let max = usize::from(height);
    for t in tasks.iter().take(max) {
        let blocked = model.is_task_blocked(t, &open_ids);
        let mut spans = vec![
            Span::styled(
                format!("{} ", model.glyphs.status(t.status, blocked)),
                crate::view::screens::status_color_style(model, t.status, blocked),
            ),
            Span::styled(model.display_text(&t.title), model.theme.base_style()),
        ];
        spans.push(Span::styled(
            format!(
                "  @{}",
                model.display_text(&model.workspace_slug(t.workspace_id))
            ),
            model.theme.muted_style(),
        ));
        lines.push(Line::from(spans));
    }
    if tasks.len() > max && max > 0 {
        lines.truncate(max - 1);
        lines.push(muted(
            model,
            format!("+{} more - enter opens the view", tasks.len() - (max - 1)),
        ));
    }
    lines
}

fn inbox_lines(model: &Model) -> Vec<Line<'static>> {
    let d = data::inbox(model);
    let mut lines = vec![Line::from(vec![
        Span::styled(
            d.count.to_string(),
            if d.count > 0 {
                model.theme.warn_style()
            } else {
                model.theme.ok_style()
            }
            .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" untriaged", model.theme.base_style()),
        Span::styled(
            if d.count > 0 {
                "  enter: triage"
            } else {
                "  inbox zero"
            },
            model.theme.muted_style(),
        ),
    ])];
    for t in d.latest {
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "{} ",
                    model.glyphs.status(muster_core::TaskStatus::Inbox, false)
                ),
                model.theme.muted_style(),
            ),
            Span::styled(t, model.theme.base_style()),
        ]));
    }
    lines
}

fn focus_lines(model: &Model) -> Vec<Line<'static>> {
    let f = data::focus(model);
    let mut lines = Vec::new();
    match f.session {
        Some((kind, rem, paused, title)) => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", model.glyphs.timer_play()),
                    model.theme.ok_style(),
                ),
                Span::styled(
                    crate::focus::format_clock(rem.max(0)),
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {kind}{}", if paused { " (paused)" } else { "" }),
                    model.theme.muted_style(),
                ),
            ]));
            lines.push(Line::from(Span::styled(title, model.theme.base_style())));
            lines.push(muted(model, "enter: open focus view"));
        }
        None => {
            lines.push(muted(model, "No focus session running."));
            match f.suggested {
                Some(t) => lines.push(Line::from(vec![
                    Span::styled("enter: focus on ", model.theme.muted_style()),
                    Span::styled(t, model.theme.base_style()),
                ])),
                None => lines.push(muted(model, "Add a task to start a session.")),
            }
        }
    }
    lines.push(kv(
        model,
        "Today",
        format!("{} focused", format_duration_min(f.today_min)),
        model.theme.ok_style(),
    ));
    lines
}

fn bar(width: usize, value: i64, max: i64) -> String {
    if width == 0 || max <= 0 {
        return String::new();
    }
    let filled = usize::try_from((value.clamp(0, max) * i64::try_from(width).unwrap_or(0)) / max)
        .unwrap_or(0);
    format!(
        "{}{}",
        "█".repeat(filled),
        "░".repeat(width - filled.min(width))
    )
}

fn render_capacity(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let c = data::capacity(model);
    let over = c.today.planned_min > c.today.available_min;
    let bar_w = usize::from(area.width.saturating_sub(2)).min(40);
    let mut lines = vec![
        kv(
            model,
            "Today",
            format!(
                "{} planned / {} free",
                format_duration_min(c.today.planned_min),
                format_duration_min(c.today.available_min)
            ),
            if over {
                model.theme.warn_style()
            } else {
                model.theme.base_style()
            },
        ),
        Line::from(Span::styled(
            bar(
                bar_w,
                c.today.planned_min,
                c.today.available_min.max(c.today.planned_min).max(1),
            ),
            if over {
                model.theme.warn_style()
            } else {
                model.theme.accent_style()
            },
        )),
        kv(
            model,
            "Week",
            format!(
                "{} planned / {} free",
                format_duration_min(c.week_planned_min),
                format_duration_min(c.week_available_min)
            ),
            model.theme.base_style(),
        ),
    ];
    if over {
        lines.push(Line::from(Span::styled(
            "Over capacity today",
            model.theme.warn_style(),
        )));
    }
    let text_h = u16::try_from(lines.len()).unwrap_or(4);
    frame.render_widget(Paragraph::new(lines), area);
    if area.height > text_h + 1 {
        let spark_area = Rect::new(
            area.x,
            area.y + text_h,
            area.width.min(28),
            area.height - text_h,
        );
        let label_h = 1;
        if spark_area.height > label_h {
            let s = Rect::new(
                spark_area.x,
                spark_area.y,
                spark_area.width,
                spark_area.height - label_h,
            );
            frame.render_widget(
                Sparkline::default()
                    .data(&c.burndown)
                    .style(model.theme.info_style()),
                s,
            );
            frame.render_widget(
                Paragraph::new(muted(model, "burndown Mon..Sun")),
                Rect::new(
                    spark_area.x,
                    spark_area.y + s.height,
                    spark_area.width,
                    label_h,
                ),
            );
        }
    }
}

fn stats_lines(model: &Model, width: u16) -> Vec<Line<'static>> {
    let s = data::stats(model);
    let mut lines = vec![
        kv(
            model,
            "This week",
            format!(
                "{} completed ({} today)",
                s.completed_week, s.completed_today
            ),
            model.theme.ok_style(),
        ),
        kv(
            model,
            "Streak",
            format!("{} day(s)", s.streak_days),
            model.theme.accent_style(),
        ),
    ];
    if s.per_workspace.is_empty() {
        lines.push(muted(model, "No time tracked this week."));
        return lines;
    }
    let max = s.per_workspace.first().map_or(1, |(_, m)| *m).max(1);
    let bar_w = usize::from(width.saturating_sub(24)).clamp(4, 24);
    for (name, mins) in s.per_workspace.iter().take(5) {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<10.10} ", name), model.theme.base_style()),
            Span::styled(bar(bar_w, *mins, max), model.theme.accent_style()),
            Span::styled(
                format!(" {}", format_duration_min(*mins)),
                model.theme.muted_style(),
            ),
        ]));
    }
    lines
}

fn countdown_text(i: &data::CountdownItem) -> String {
    match i.days {
        Some(0) => format!("{}: today", i.name),
        Some(1) => format!("{}: tomorrow", i.name),
        Some(d) if d > 1 => format!("{}: {d} days", i.name),
        Some(d) => format!("{}: {} days ago", i.name, -d),
        None => format!("{}: invalid date `{}`", i.name, i.raw),
    }
}

fn countdown_lines(model: &Model, w: &WidgetConfig) -> Vec<Line<'static>> {
    let items = data::countdown(model, w);
    if items.is_empty() {
        return vec![
            muted(model, "No dates configured."),
            muted(model, "Add dates = { launch = \"2027-03-01\" }"),
        ];
    }
    items
        .iter()
        .map(|i| {
            let style = match i.days {
                Some(d) if (0..=7).contains(&d) => model.theme.warn_style(),
                Some(d) if d < 0 => model.theme.muted_style(),
                None => model.theme.danger_style(),
                _ => model.theme.base_style(),
            };
            Line::from(Span::styled(countdown_text(i), style))
        })
        .collect()
}

fn render_clock(frame: &mut Frame<'_>, model: &Model, w: &WidgetConfig, area: Rect) {
    let (time, date) = data::local_clock(model);
    let zones = data::world_clocks(model, &w.timezones);
    let zone_h = u16::try_from(zones.len())
        .unwrap_or(0)
        .min(area.height.saturating_sub(1));
    let (pixel, big_h, big_w) = if area.height >= 8 + 1 + zone_h && area.width >= 40 {
        (PixelSize::Full, 8, 40)
    } else if area.height >= 4 + 1 + zone_h && area.width >= 20 {
        (PixelSize::Quadrant, 4, 20)
    } else {
        (PixelSize::Full, 0, 0)
    };
    let mut y = area.y;
    if big_h > 0 && big_w > 0 {
        let big = BigText::builder()
            .pixel_size(pixel)
            .style(model.theme.accent_style())
            .lines(vec![Line::from(time.clone())])
            .centered()
            .build();
        frame.render_widget(big, Rect::new(area.x, y, area.width, big_h));
        y += big_h;
        frame.render_widget(
            Paragraph::new(muted(model, date)).centered(),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    time,
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  {date}"), model.theme.muted_style()),
            ])),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    let remaining = (area.y + area.height).saturating_sub(y);
    if remaining > 0 && !zones.is_empty() {
        let lines: Vec<Line<'static>> = zones
            .into_iter()
            .map(|(label, t)| {
                Line::from(vec![
                    Span::styled(format!("{label:<14}"), model.theme.muted_style()),
                    Span::styled(t, model.theme.base_style()),
                ])
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines),
            Rect::new(area.x, y, area.width, remaining),
        );
    }
}

fn weather_summary(model: &Model, w: &WidgetConfig) -> String {
    let Some(key) = widget_request_key(w) else {
        return "no location configured".to_owned();
    };
    match model.home.runtime.weather.get(&key) {
        None => "fetching...".to_owned(),
        Some(Err(_)) => "offline".to_owned(),
        Some(Ok(o)) => {
            let (desc, glyph) = describe_code(o.report.weather_code);
            format!(
                "{glyph} {:.0}{} {desc}",
                o.report.temperature,
                o.report.unit()
            )
        }
    }
}

fn weather_lines(model: &Model, w: &WidgetConfig) -> Vec<Line<'static>> {
    if weather_query(w).is_none() {
        return vec![
            muted(model, "Weather is off: no location set."),
            muted(model, "Add latitude/longitude to this"),
            muted(model, "widget in home.toml to enable."),
        ];
    }
    let key = widget_request_key(w).unwrap_or_default();
    let label = w.location.clone().unwrap_or_default();
    match model.home.runtime.weather.get(&key) {
        None => vec![muted(model, "Fetching weather...")],
        Some(Err(err)) => vec![
            Line::from(Span::styled(
                if err == "offline" {
                    "Offline - weather unavailable".to_owned()
                } else {
                    err.clone()
                },
                model.theme.warn_style(),
            )),
            muted(model, "Retrying automatically (r refreshes)."),
        ],
        Some(Ok(o)) => {
            let r = &o.report;
            let (desc, glyph) = describe_code(r.weather_code);
            let mut lines = vec![Line::from(vec![
                Span::styled(format!("{glyph} "), model.theme.accent_style()),
                Span::styled(
                    format!("{:.1}{}", r.temperature, r.unit()),
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  {desc}"), model.theme.base_style()),
            ])];
            if !label.is_empty() {
                lines.push(muted(model, label));
            }
            let mut today = Vec::new();
            if let (Some(h), Some(l)) = (r.high, r.low) {
                today.push(format!("H {h:.0}° L {l:.0}°"));
            }
            if let Some(p) = r.precipitation_probability {
                today.push(format!("rain {p:.0}%"));
            }
            today.push(format!("wind {:.0} km/h", r.wind_speed));
            lines.push(Line::from(Span::styled(
                today.join("  "),
                model.theme.base_style(),
            )));
            if o.source == WeatherSource::Stale {
                lines.push(Line::from(Span::styled(
                    "offline - showing cached report",
                    model.theme.warn_style(),
                )));
            }
            lines
        }
    }
}

fn mem_label(used: u64, total: u64) -> String {
    let gib = |b: u64| b as f64 / 1_073_741_824.0;
    format!("{:.1}/{:.1} GiB", gib(used), gib(total))
}

fn render_system(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let history = &model.home.runtime.system;
    let Some(last) = history.last() else {
        body(frame, vec![muted(model, "Sampling CPU / memory...")], area);
        return;
    };
    let mut lines = vec![
        kv(
            model,
            "CPU",
            format!("{:.0}%", last.cpu),
            model.theme.accent_style(),
        ),
        kv(
            model,
            "Memory",
            mem_label(last.mem_used, last.mem_total),
            model.theme.base_style(),
        ),
    ];
    lines.push(kv(
        model,
        "Battery",
        last.battery
            .map_or_else(|| "n/a".to_owned(), |b| format!("{b}%")),
        match last.battery {
            Some(b) if b < 20 => model.theme.danger_style(),
            _ => model.theme.base_style(),
        },
    ));
    let text_h = 3u16.min(area.height);
    frame.render_widget(Paragraph::new(lines), area);
    if area.height > text_h {
        let data: Vec<u64> = history
            .iter()
            .map(|s| s.cpu.round().clamp(0.0, 100.0) as u64)
            .collect();
        let w = usize::from(area.width);
        let start = data.len().saturating_sub(w);
        frame.render_widget(
            Sparkline::default()
                .data(&data[start..])
                .max(100)
                .style(model.theme.info_style()),
            Rect::new(area.x, area.y + text_h, area.width, area.height - text_h),
        );
    }
}

/// `(text, note)` for the quote widget.
fn quote_text(model: &Model, w: &WidgetConfig) -> (String, Option<String>) {
    let tip = TIPS[data::day_index(model) % TIPS.len()].to_owned();
    if w.kind == "tip" {
        return (tip, None);
    }
    let Some(key) = widget_request_key(w) else {
        return (
            tip,
            Some("set path = \"~/quotes.txt\" for your own quotes".to_owned()),
        );
    };
    match model.home.runtime.files.get(&key) {
        None => ("Loading quotes...".to_owned(), None),
        Some(Err(err)) => (tip, Some(err.clone())),
        Some(Ok(text)) => match data::pick_quote(text, data::day_index(model)) {
            Some(q) => (q, None),
            None => (tip, Some("quotes file is empty".to_owned())),
        },
    }
}

fn render_quote(frame: &mut Frame<'_>, model: &Model, w: &WidgetConfig, area: Rect) {
    let (text, note) = quote_text(model, w);
    let mut lines = vec![Line::from(Span::styled(text, model.theme.base_style()))];
    if let Some(n) = note {
        lines.push(Line::from(Span::styled(n, model.theme.muted_style())));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

fn command_summary(model: &Model, w: &WidgetConfig) -> String {
    let Some(key) = widget_request_key(w) else {
        return "no command configured".to_owned();
    };
    match model.home.runtime.commands.get(&key) {
        None => "running...".to_owned(),
        Some(out) => match &out.status {
            CommandStatus::Success => out
                .stdout
                .lines()
                .next()
                .map(strip_ansi)
                .unwrap_or_default(),
            CommandStatus::Failed(code) => format!(
                "failed (exit {})",
                code.map_or("?".to_owned(), |c| c.to_string())
            ),
            CommandStatus::TimedOut => "timed out".to_owned(),
            CommandStatus::SpawnError(e) => format!("cannot run: {e}"),
        },
    }
}

fn strip_ansi(s: &str) -> String {
    s.as_bytes()
        .into_text()
        .map(|t| {
            t.lines
                .first()
                .map(|l| l.spans.iter().map(|sp| sp.content.as_ref()).collect())
                .unwrap_or_default()
        })
        .unwrap_or_else(|_| s.to_owned())
}

fn render_command(frame: &mut Frame<'_>, model: &Model, w: &WidgetConfig, area: Rect) {
    let Some(key) = widget_request_key(w) else {
        body(
            frame,
            vec![
                muted(model, "No command configured."),
                muted(model, "Add command = \"gh pr status\" in home.toml."),
            ],
            area,
        );
        return;
    };
    let Some(out) = model.home.runtime.commands.get(&key) else {
        body(frame, vec![muted(model, "Running...")], area);
        return;
    };
    let mut text: Text<'static> = out
        .stdout
        .as_bytes()
        .into_text()
        .unwrap_or_else(|_| Text::raw(out.stdout.clone()));
    let status_line = match &out.status {
        CommandStatus::Success => None,
        CommandStatus::Failed(code) => Some(format!(
            "exit {}{}",
            code.map_or("?".to_owned(), |c| c.to_string()),
            out.stderr
                .lines()
                .next()
                .map(|l| format!(": {l}"))
                .unwrap_or_default()
        )),
        CommandStatus::TimedOut => Some(format!(
            "timed out after {}s",
            w.timeout
                .unwrap_or(crate::home::worker::DEFAULT_COMMAND_TIMEOUT.as_secs())
        )),
        CommandStatus::SpawnError(e) => Some(format!("cannot run command: {e}")),
    };
    if let Some(s) = status_line {
        text.lines
            .insert(0, Line::from(Span::styled(s, model.theme.danger_style())));
    }
    if text.lines.is_empty() || (text.lines.len() == 1 && text.lines[0].width() == 0) {
        text = Text::from(muted(model, "(no output)"));
    }
    frame.render_widget(Paragraph::new(text).style(model.theme.base_style()), area);
}

fn markdown_summary(model: &Model, w: &WidgetConfig) -> String {
    let Some(key) = widget_request_key(w) else {
        return "no file pinned".to_owned();
    };
    match model.home.runtime.files.get(&key) {
        None => "loading...".to_owned(),
        Some(Err(e)) => e.clone(),
        Some(Ok(t)) => t
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim_start_matches('#').trim().to_owned())
            .unwrap_or_default(),
    }
}

/// Minimal markdown rendering: headings, bullets, task boxes, quotes, code fences.
fn markdown_lines(model: &Model, w: &WidgetConfig) -> Vec<Line<'static>> {
    let Some(key) = widget_request_key(w) else {
        return vec![
            muted(model, "No file pinned."),
            muted(model, "Add path = \"~/notes/goals.md\" in home.toml."),
        ];
    };
    let text = match model.home.runtime.files.get(&key) {
        None => return vec![muted(model, "Loading...")],
        Some(Err(err)) => {
            return vec![Line::from(Span::styled(
                err.clone(),
                model.theme.warn_style(),
            ))];
        }
        Some(Ok(t)) => t,
    };
    let mut in_code = false;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let t = raw.trim_end();
        if t.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            lines.push(Line::from(Span::styled(
                format!("  {t}"),
                model.theme.muted_style(),
            )));
            continue;
        }
        let trimmed = t.trim_start();
        let line = if let Some(h) = trimmed.strip_prefix('#') {
            Line::from(Span::styled(
                h.trim_start_matches('#').trim().to_owned(),
                model.theme.accent_style().add_modifier(Modifier::BOLD),
            ))
        } else if let Some(rest) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
        {
            Line::from(vec![
                Span::styled("☐ ", model.theme.muted_style()),
                Span::styled(rest.to_owned(), model.theme.base_style()),
            ])
        } else if let Some(rest) = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
        {
            Line::from(vec![
                Span::styled("☑ ", model.theme.ok_style()),
                Span::styled(
                    rest.to_owned(),
                    model
                        .theme
                        .muted_style()
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
            ])
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            Line::from(vec![
                Span::styled("• ", model.theme.accent_style()),
                Span::styled(rest.to_owned(), model.theme.base_style()),
            ])
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            Line::from(Span::styled(format!("│ {rest}"), model.theme.muted_style()))
        } else {
            Line::from(Span::styled(t.replace("**", ""), model.theme.base_style()))
        };
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(muted(model, "(empty file)"));
    }
    lines
}

// ---------------------------------------------------------------------------
// Layout Editor modal
// ---------------------------------------------------------------------------

fn render_layout_editor(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let Some(ed) = &model.home.editor else {
        return;
    };
    let footer_h = 2u16.min(area.height);
    let (grid_area, footer) = (
        Rect::new(area.x, area.y, area.width, area.height - footer_h),
        Rect::new(
            area.x,
            area.y + area.height - footer_h,
            area.width,
            footer_h,
        ),
    );
    let cells = ed.cells();
    // Show a few spare rows below the content so widgets can be moved down.
    let mut padded = cells.clone();
    let bottom = cells.iter().map(|c| c.row + c.h).max().unwrap_or(0);
    padded.push(Cell::new(0, bottom + 2, 1, 1));
    let rects = layout_grid(&padded, grid_area, 0);
    // Grid guide: a dotted line at each of the 12 column boundaries (same rounding as tiles).
    let w = u32::from(grid_area.width.max(1));
    let starts: Vec<u32> = (0..12u32).map(|c| (c * w + 6) / 12).collect();
    let ticks: String = (0..grid_area.width)
        .map(|x| {
            if starts.contains(&u32::from(x)) {
                '┆'
            } else {
                ' '
            }
        })
        .collect();
    for y in grid_area.y..grid_area.y + grid_area.height {
        frame.render_widget(
            Paragraph::new(Span::styled(ticks.clone(), model.theme.muted_style())),
            Rect::new(grid_area.x, y, grid_area.width, 1),
        );
    }
    for (i, w) in ed.widgets.iter().enumerate() {
        let r = rects[i];
        if r.width < 2 || r.height < 1 {
            continue;
        }
        let selected = i == ed.selected;
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(model.glyphs.rounded_borders())
            .border_style(if selected {
                model.theme.accent_style().add_modifier(Modifier::BOLD)
            } else {
                model.theme.border_style(false)
            })
            .title(Span::styled(
                format!(
                    " {} ",
                    w.config
                        .title
                        .as_deref()
                        .unwrap_or(default_title(&w.config.kind))
                ),
                if selected {
                    model.theme.reversed_accent_style()
                } else {
                    model.theme.base_style()
                },
            ))
            .style(model.theme.base_style());
        let inner = block.inner(r);
        frame.render_widget(Clear, r);
        frame.render_widget(block, r);
        frame.render_widget(
            Paragraph::new(vec![
                muted(
                    model,
                    format!(
                        "{} · col {} row {}",
                        w.config.kind, w.config.col, w.config.row
                    ),
                ),
                muted(model, format!("{} x {}", w.config.w, w.config.h)),
            ]),
            inner,
        );
    }
    // A shorter hint row when the full one does not fit (80 columns), then `…` if needed.
    // Omit the footer hints while the entry hint toast is visible so they aren't shown twice.
    const HINTS: &str = " hjkl move  HJKL resize  tab select  a add  # remove  esc save & exit";
    const SHORT_HINTS: &str = " hjkl move  HJKL size  tab next  a add  # del  esc save";
    let hint_toast_visible = model
        .toasts
        .last()
        .is_some_and(|t| t.message.starts_with("Layout editor:"));
    let hints = if hint_toast_visible {
        ""
    } else if usize::from(footer.width) >= 6 + super::fit::display_width(HINTS) {
        HINTS
    } else {
        SHORT_HINTS
    };
    let mut foot = vec![super::fit::fit_line(
        Line::from(vec![
            Span::styled(" EDIT ", model.theme.reversed_accent_style()),
            Span::styled(hints, model.theme.muted_style()),
        ]),
        usize::from(footer.width),
    )];
    let msg = ed.message.clone().unwrap_or_else(|| {
        ed.widgets.get(ed.selected).map_or_else(
            || "No widgets on this page.".to_owned(),
            |w| {
                format!(
                    "Selected: {} ({} of {}) - 12-column grid",
                    w.config.kind,
                    ed.selected + 1,
                    ed.widgets.len()
                )
            },
        )
    });
    foot.push(Line::from(Span::styled(
        format!(" {msg}"),
        if ed
            .message
            .as_deref()
            .is_some_and(|m| m.starts_with("Cannot"))
        {
            model.theme.warn_style()
        } else {
            model.theme.base_style()
        },
    )));
    frame.render_widget(
        Paragraph::new(foot).style(model.theme.surface_style()),
        footer,
    );

    if let Some(cursor) = ed.catalog {
        render_catalog(frame, model, area, cursor);
    }
}

fn render_catalog(frame: &mut Frame<'_>, model: &Model, area: Rect, cursor: usize) {
    let cat = catalog();
    let h = (u16::try_from(cat.len()).unwrap_or(20) + 2).min(area.height);
    let w = 72.min(area.width);
    let popup = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.accent_style())
        .title(Span::styled(
            " Add widget - enter add, esc cancel ",
            model.theme.accent_style(),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    let visible = usize::from(inner.height);
    let start = cursor.saturating_sub(visible.saturating_sub(1));
    // Kind column fits the longest kind (`github_notifications`) plus a gap.
    let kind_w = cat
        .iter()
        .map(|e| e.kind.len() + 1)
        .max()
        .unwrap_or(0)
        .max(16);
    let lines: Vec<Line<'static>> = cat
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, e)| {
            let style = if i == cursor {
                model.theme.selected_style()
            } else {
                model.theme.base_style()
            };
            Line::from(vec![
                Span::styled(format!(" {:<kind_w$}", e.kind), style),
                Span::styled(e.description.to_owned(), model.theme.muted_style()),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}
