//! Inbox screen extras (SPEC §11 #3): one-at-a-time Triage card and the "inbox zero"
//! celebration empty state.

use muster_core::config::IconSet;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::keymap::{Action, KeyScope};
use crate::model::{Model, Screen};
use crate::tasks_state::{format_estimate, format_relative_due};
use crate::view::screens::status_color_style;

fn key_hint(model: &Model, key: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(key.to_owned(), model.theme.accent_style()),
        Span::styled(format!(" {label}  "), model.theme.muted_style()),
    ]
}

/// Render the inbox-zero celebration (also used as the empty Inbox list state).
pub fn render_inbox_zero(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let ascii = model.glyphs.icon_set == IconSet::Ascii;
    let badge = if ascii { "\\o/" } else { "✓" };
    let stats = model.views.triage.as_ref().map(|t| {
        format!(
            "Triage session: {} processed, {} skipped",
            t.processed, t.skipped
        )
    });
    let mut lines = vec![
        Line::from(Span::styled(
            badge,
            model.theme.ok_style().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Inbox zero",
            model.theme.ok_style().add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "Everything captured has a home. Nice work.",
            model.theme.base_style(),
        )),
        Line::from(""),
    ];
    if let Some(stats) = stats {
        lines.push(Line::from(Span::styled(stats, model.theme.muted_style())));
        lines.push(Line::from(""));
    }
    let mut hints = Vec::new();
    let exit = model
        .scoped_key(KeyScope::Triage, Action::CloseOrBack)
        .filter(|_| model.triage_active());
    for (key, label) in [
        (model.global_key(Action::QuickAdd), "capture"),
        (model.screen_key(Screen::Tasks), "tasks"),
        (exit, "exit triage"),
    ] {
        if let Some(key) = key {
            hints.extend(key_hint(model, &key, label));
        }
    }
    lines.push(Line::from(hints));

    let height = lines.len() as u16;
    let top = area.height.saturating_sub(height) / 2;
    let inner = Rect::new(
        area.x,
        area.y.saturating_add(top),
        area.width,
        height.min(area.height),
    );
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), inner);
}

/// Render the one-at-a-time Triage card for the current Inbox item.
pub fn render_triage(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let Some(task) = model.triage_current() else {
        render_inbox_zero(frame, model, area);
        return;
    };
    let total = model.ordered_visible_tasks().len();
    let position = model.selected_index.min(total.saturating_sub(1)) + 1;
    let open_ids = model.open_ids();
    let blocked = model.is_task_blocked(task, &open_ids);
    let glyph = model.glyphs.status(task.status, blocked);
    let now = model.now_timestamp();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(area);

    let processed = model.views.triage.as_ref().map_or(0, |t| t.processed);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!("TRIAGE {position}/{total}"),
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("   {processed} processed this session"),
                    model.theme.muted_style(),
                ),
            ]),
            Line::from(Span::styled(
                model.glyphs.h_rule().repeat(usize::from(area.width)),
                model.theme.border_style(true),
            )),
        ]),
        chunks[0],
    );

    let mut body = vec![
        Line::from(vec![
            Span::styled(
                format!("{glyph} "),
                status_color_style(model, task.status, blocked),
            ),
            Span::styled(
                model.display_text(&task.title),
                model.theme.base_style().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];
    let mut meta = vec![
        format!("@{}", model.workspace_slug(task.workspace_id)),
        format!("#{}", task.display_id.get()),
    ];
    if let Some(pid) = task.project_id {
        meta.push(format!("+{}", model.project_name(pid)));
    }
    for tag in model.tag_names_for(task) {
        meta.push(format!("#{tag}"));
    }
    if task.priority.level() > 0 {
        meta.push(format!("!{}", task.priority.level()));
    }
    if let Some(est) = task.estimate_min {
        meta.push(format_estimate(est));
    }
    let sep = format!(" {} ", model.glyphs.sep_dot());
    body.push(Line::from(Span::styled(
        meta.join(&sep),
        model.theme.info_style(),
    )));
    let age_days = (now.as_second() - task.created_at.as_second()).max(0) / 86_400;
    let mut dates = vec![if age_days == 0 {
        "captured today".to_owned()
    } else {
        format!("captured {age_days}d ago")
    }];
    if let Some((due, overdue)) = format_relative_due(task, now) {
        dates.push(format!(
            "due {due}{}",
            if overdue { " (overdue)" } else { "" }
        ));
    }
    body.push(Line::from(Span::styled(
        dates.join(&sep),
        model.theme.muted_style(),
    )));
    if !task.description.trim().is_empty() {
        body.push(Line::from(""));
        for line in task.description.lines().take(6) {
            body.push(Line::from(Span::styled(
                model.display_text(line),
                model.theme.base_style(),
            )));
        }
    }
    frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), chunks[1]);

    let t = |action| model.scoped_key(KeyScope::Triage, action);
    // The default skip key is the right arrow, drawn as an arrow where the icon set has one.
    let skip = t(Action::TriageSkip).map(|k| {
        if k == "right" {
            model.glyphs.right_key().to_owned()
        } else {
            k
        }
    });
    // Wrap the legend by whole `key label` pairs so a key never separates from its label.
    let width = usize::from(chunks[2].width).max(1);
    let mut legend: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for (key, label) in [
        (t(Action::TriageTodo), "todo"),
        (t(Action::TriageNext), "next"),
        (t(Action::TriageSomeday), "someday"),
        (t(Action::SetDue), "due"),
        (t(Action::MoveTask), "move"),
        (t(Action::DeleteTask), "delete"),
        (skip, "skip"),
        (model.global_key(Action::Undo), "undo"),
        (t(Action::CloseOrBack), "exit"),
    ] {
        let Some(key) = key else {
            continue;
        };
        let pair_width = key.chars().count() + label.chars().count() + 3;
        if used > 0 && used + pair_width > width {
            legend.push(Line::from(std::mem::take(&mut current)));
            used = 0;
        }
        current.extend(key_hint(model, &key, label));
        used += pair_width;
    }
    if !current.is_empty() {
        legend.push(Line::from(current));
    }
    frame.render_widget(Paragraph::new(legend), chunks[2]);
}
