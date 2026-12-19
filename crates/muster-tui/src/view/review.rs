//! Review screen (`7` / `gr`): the picker and the Shutdown / Weekly review wizards
//! (ticket 25). The summary steps show the text captured from the ticket 23 overlay.

use muster_core::Task;
use muster_store::TimeBucket;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::focus::format_tracked;
use crate::model::Model;
use crate::review::{ReviewKind, STEP_COUNT, Wizard};
use crate::tasks_state::format_relative_due;
use crate::view::Breakpoint;
use crate::view::screens::{panel_block, status_color_style};

/// Short step labels for the progress line.
const fn short_steps(kind: ReviewKind) -> [&'static str; 5] {
    match kind {
        ReviewKind::Shutdown => ["Today", "Stale", "Time", "Summary", "Tomorrow"],
        ReviewKind::Weekly => ["Inbox", "Waiting", "Projects", "Stats", "Summary"],
    }
}

/// Key hints per step.
fn step_hints(kind: ReviewKind, step: usize) -> &'static [(&'static str, &'static str)] {
    match (kind, step) {
        (ReviewKind::Shutdown, 0) => &[
            ("x", "done"),
            (">", "tomorrow"),
            ("zt/zw/zm/zd", "defer"),
            ("ss", "someday"),
            ("u", "undo"),
            ("n", "next"),
            ("esc", "picker"),
        ],
        (ReviewKind::Shutdown, 1) => &[
            ("d", "defer 1w"),
            ("s", "someday"),
            ("#", "delete"),
            ("→", "keep"),
            ("x", "done"),
            ("u", "undo"),
            ("n/N", "next/back"),
        ],
        (ReviewKind::Shutdown, 2) => &[
            ("a", "log time"),
            ("e", "entries"),
            ("u", "undo"),
            ("n/N", "next/back"),
        ],
        (ReviewKind::Shutdown, 4) => &[("P", "plan tomorrow"), ("n", "finish"), ("N", "back")],
        (ReviewKind::Weekly, 0) => &[("T", "triage"), ("n", "next"), ("esc", "picker")],
        (ReviewKind::Weekly, 1) => &[
            ("f", "follow up"),
            ("o", "reopen"),
            ("c", "archive"),
            ("x", "done"),
            ("u", "undo"),
            ("n/N", "next/back"),
        ],
        (ReviewKind::Weekly, 2) => &[("enter", "open project"), ("n/N", "next/back")],
        (ReviewKind::Weekly, 3) => &[("n/N", "next/back")],
        (ReviewKind::Shutdown, 3) => &[
            ("enter", "show"),
            ("r", "regenerate"),
            ("y", "copy"),
            ("n/N", "next/back"),
        ],
        _ => &[
            ("enter", "show"),
            ("r", "regenerate"),
            ("y", "copy"),
            ("n", "finish"),
            ("N", "back"),
        ],
    }
}

fn hint_line(model: &Model, hints: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (k, label) in hints {
        spans.push(Span::styled((*k).to_owned(), model.theme.accent_style()));
        spans.push(Span::styled(
            format!(" {label}  "),
            model.theme.muted_style(),
        ));
    }
    Line::from(spans)
}

/// Render the Review screen.
pub fn render_review(frame: &mut Frame<'_>, model: &Model, area: Rect, _bp: Breakpoint) {
    let title = model
        .review
        .wizard
        .as_ref()
        .map_or("Review", |w| w.kind.title());
    let block = panel_block(model, title.to_owned(), true);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    match &model.review.wizard {
        None => render_picker(frame, model, inner),
        Some(w) => render_wizard(frame, model, inner, w),
    }
}

fn render_picker(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let mut lines = vec![
        Line::from(Span::styled(
            "Pick a review",
            model.theme.base_style().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    for (i, kind) in ReviewKind::ALL.iter().enumerate() {
        let selected = i == model.review.picker;
        let marker = if selected { "▸ " } else { "  " };
        let style = if selected {
            model.theme.selected_style()
        } else {
            model.theme.base_style()
        };
        lines.push(Line::from(vec![
            Span::styled(marker, model.theme.accent_style()),
            Span::styled(format!("[{}] ", kind.key()), model.theme.accent_style()),
            Span::styled(kind.title(), style.add_modifier(Modifier::BOLD)),
        ]));
        lines.push(Line::from(Span::styled(
            format!("      {}", kind.blurb()),
            model.theme.muted_style(),
        )));
        lines.push(Line::from(""));
    }
    lines.push(hint_line(
        model,
        &[
            ("s", "shutdown"),
            ("w", "weekly"),
            ("j/k", "move"),
            ("enter", "start"),
            ("b", "daily brief"),
        ],
    ));
    lines.push(Line::from(Span::styled(
        "Also grs / grw, or ctrl-k \"Shutdown review\" / \"Weekly review\".",
        model.theme.muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn progress_line(model: &Model, w: &Wizard) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("Step {}/{STEP_COUNT}  ", w.step + 1),
        model.theme.accent_style().add_modifier(Modifier::BOLD),
    )];
    for (i, label) in short_steps(w.kind).iter().enumerate() {
        let style = if i == w.step {
            model.theme.reversed_accent_style()
        } else if i < w.step {
            model.theme.ok_style()
        } else {
            model.theme.muted_style()
        };
        spans.push(Span::styled(format!(" {} {label} ", i + 1), style));
        if i + 1 < STEP_COUNT {
            spans.push(Span::styled(
                model.glyphs.sep_dot().to_owned(),
                model.theme.muted_style(),
            ));
        }
    }
    Line::from(spans)
}

fn render_wizard(frame: &mut Frame<'_>, model: &Model, area: Rect, w: &Wizard) {
    let hints = hint_line(model, step_hints(w.kind, w.step));
    let hint_len: usize = hints.spans.iter().map(|s| s.content.chars().count()).sum();
    let hint_height = if hint_len > usize::from(area.width.max(1)) {
        2
    } else {
        1
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(hint_height),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(progress_line(model, w)).wrap(Wrap { trim: false }),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            w.kind.steps()[w.step].to_owned(),
            model.theme.base_style().add_modifier(Modifier::BOLD),
        ))),
        chunks[1],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            model.glyphs.h_rule().repeat(usize::from(area.width)),
            model.theme.border_style(false),
        ))),
        chunks[2],
    );
    let body = chunks[3];
    let (lines, cursor_line) = if w.data.is_none() {
        (
            vec![Line::from(Span::styled(
                "Loading…",
                model.theme.muted_style(),
            ))],
            None,
        )
    } else {
        match w.kind {
            ReviewKind::Shutdown => shutdown_lines(model, w, body.width),
            ReviewKind::Weekly => weekly_lines(model, w, body.width),
        }
    };
    render_scrolled(frame, lines, cursor_line, body);
    frame.render_widget(Paragraph::new(hints).wrap(Wrap { trim: false }), chunks[4]);
}

/// Render `lines`, scrolled so `cursor` stays visible.
fn render_scrolled(
    frame: &mut Frame<'_>,
    lines: Vec<Line<'static>>,
    cursor: Option<usize>,
    area: Rect,
) {
    let height = usize::from(area.height.max(1));
    let offset = cursor.map_or(0, |c| c.saturating_sub(height.saturating_sub(2)));
    let visible: Vec<Line<'static>> = lines.into_iter().skip(offset).collect();
    let para = Paragraph::new(visible);
    // Steps without a list cursor (summary, stats, inbox) wrap long lines instead of cutting.
    let para = if cursor.is_none() {
        para.wrap(Wrap { trim: false })
    } else {
        para
    };
    frame.render_widget(para, area);
}

/// Body lines plus the index of the cursor's line.
type Body = (Vec<Line<'static>>, Option<usize>);

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn task_row(
    model: &Model,
    task: &Task,
    selected: bool,
    width: u16,
    extra: Vec<Span<'static>>,
) -> Line<'static> {
    let glyph = model.glyphs.status(task.status, false);
    let id = format!("#{:<3} ", task.display_id.get());
    let extra_len: usize = extra.iter().map(|s| s.content.chars().count()).sum();
    let room = usize::from(width)
        .saturating_sub(2 + 2 + id.len() + extra_len + 1)
        .max(8);
    let title = truncate(&model.display_text(&task.title), room);
    let title_style = if selected {
        model.theme.selected_style()
    } else {
        model.theme.base_style()
    };
    let mut spans = vec![
        Span::styled(
            if selected { "▸ " } else { "  " },
            model.theme.accent_style(),
        ),
        Span::styled(
            format!("{glyph} "),
            status_color_style(model, task.status, false),
        ),
        Span::styled(id, model.theme.muted_style()),
        Span::styled(title, title_style),
    ];
    if !extra.is_empty() {
        spans.push(Span::raw(" "));
        spans.extend(extra);
    }
    Line::from(spans)
}

fn chip(text: String, style: Style) -> Span<'static> {
    Span::styled(format!(" {text}"), style)
}

/// Due / scheduled / rolled chips for a task.
fn task_chips(model: &Model, task: &Task) -> Vec<Span<'static>> {
    let now = model.now_timestamp();
    let mut out = Vec::new();
    if let Some((label, overdue)) = format_relative_due(task, now) {
        let style = if overdue {
            model.theme.danger_style()
        } else {
            model.theme.warn_style()
        };
        out.push(chip(format!("due {label}"), style));
    }
    if let Some(d) = task.scheduled_for
        && task.due_at.is_none()
    {
        out.push(chip(
            format!("sched {}", d.strftime("%a %d")),
            model.theme.info_style(),
        ));
    }
    if task.rollover_count > 0 {
        out.push(chip(
            model.glyphs.rollover_badge(task.rollover_count),
            model.theme.warn_style(),
        ));
    }
    out.push(chip(
        format!("@{}", model.workspace_slug(task.workspace_id)),
        model.theme.muted_style(),
    ));
    out
}

fn heading(model: &Model, text: String) -> Line<'static> {
    Line::from(Span::styled(
        text,
        model.theme.info_style().add_modifier(Modifier::BOLD),
    ))
}

fn muted(model: &Model, text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(text.into(), model.theme.muted_style()))
}

fn hm(model: &Model, ts: jiff::Timestamp) -> String {
    ts.to_zoned_datetime(model.calendar.tz.clone())
        .strftime("%H:%M")
        .to_string()
}

fn summary_lines(model: &Model, w: &Wizard) -> Body {
    let mut lines = Vec::new();
    let (_, kind) = w.kind.summary_step();
    match &w.summary {
        Some(s) => {
            lines.push(Line::from(Span::styled(
                s.label.clone(),
                model.theme.accent_style(),
            )));
            lines.push(Line::from(""));
            for l in s.text.lines() {
                lines.push(Line::from(Span::styled(
                    l.to_owned(),
                    model.theme.base_style(),
                )));
            }
        }
        None => {
            let generating = model
                .ai_summary
                .overlay
                .as_ref()
                .is_some_and(|o| o.kind == kind);
            lines.push(muted(
                model,
                if generating {
                    "Generating the summary…"
                } else {
                    "Press enter to generate the summary (AI when configured, else the template)."
                },
            ));
        }
    }
    (lines, None)
}

fn shutdown_lines(model: &Model, w: &Wizard, width: u16) -> Body {
    let Some(d) = w.shutdown() else {
        return (Vec::new(), None);
    };
    let cur = w.cursor();
    let mut lines = Vec::new();
    let mut cursor_line = None;
    match w.step {
        0 => {
            lines.push(muted(
                model,
                format!(
                    "{} unfinished task(s) scheduled or due today (or earlier)",
                    d.incomplete.len()
                ),
            ));
            if d.incomplete.is_empty() {
                lines.push(Line::from(Span::styled(
                    "Nothing left for today. Nice work.",
                    model.theme.ok_style(),
                )));
            }
            for (i, t) in d.incomplete.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                lines.push(task_row(model, t, i == cur, width, task_chips(model, t)));
            }
            if let Some(p) = w.pending {
                lines.push(muted(model, format!("{p}… waiting for the second key")));
            }
        }
        1 => {
            lines.push(Line::from(Span::styled(
                "Still relevant? [d] Defer  [s] Someday  [#] Delete  [→] Keep",
                model.theme.warn_style().add_modifier(Modifier::BOLD),
            )));
            if let Some(id) = w.confirm_delete {
                let label = model
                    .task_by_id(id)
                    .map(|t| format!("#{}", t.display_id.get()))
                    .unwrap_or_default();
                lines.push(Line::from(Span::styled(
                    format!("Delete {label}? y confirms, any other key cancels"),
                    model.theme.danger_style().add_modifier(Modifier::BOLD),
                )));
            }
            let rows = w.stale_rows();
            if rows.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No task has rolled over 3 or more times.",
                    model.theme.ok_style(),
                )));
            }
            for (i, t) in rows.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                lines.push(task_row(model, t, i == cur, width, task_chips(model, t)));
            }
            if !w.kept.is_empty() {
                lines.push(muted(
                    model,
                    format!("{} kept for now (still flagged next review)", w.kept.len()),
                ));
            }
        }
        2 => {
            lines.push(Line::from(vec![
                Span::styled("Tracked today ", model.theme.muted_style()),
                Span::styled(
                    format_tracked(d.tracked_secs),
                    model.theme.accent_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ·  focus ", model.theme.muted_style()),
                Span::styled(format_tracked(d.focus_secs), model.theme.ok_style()),
            ]));
            if d.entries.is_empty() {
                lines.push(muted(model, "No time logged today."));
            }
            for (i, e) in d.entries.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                let end = e
                    .entry
                    .end
                    .map_or_else(|| "now  ".to_owned(), |t| hm(model, t));
                let source = match e.entry.source {
                    muster_core::TimeEntrySource::Focus => "focus",
                    muster_core::TimeEntrySource::Manual => "manual",
                    muster_core::TimeEntrySource::Timer => "timer",
                };
                let room = usize::from(width).saturating_sub(40).max(8);
                lines.push(Line::from(vec![
                    Span::styled(
                        if i == cur { "▸ " } else { "  " },
                        model.theme.accent_style(),
                    ),
                    Span::styled(
                        format!("{}-{end} ", hm(model, e.entry.start)),
                        model.theme.muted_style(),
                    ),
                    Span::styled(
                        format!("{:>6} ", format_tracked(e.secs)),
                        model.theme.accent_style(),
                    ),
                    Span::styled(
                        format!("#{:<3} ", e.task_display_id),
                        model.theme.muted_style(),
                    ),
                    Span::styled(
                        truncate(&model.display_text(&e.task_title), room),
                        if i == cur {
                            model.theme.selected_style()
                        } else {
                            model.theme.base_style()
                        },
                    ),
                    Span::styled(format!("  {source}"), model.theme.muted_style()),
                ]));
            }
            if !d.untracked.is_empty() {
                lines.push(Line::from(""));
                lines.push(heading(model, "No time logged yet".to_owned()));
                for (j, t) in d.untracked.iter().enumerate() {
                    let i = d.entries.len() + j;
                    if i == cur {
                        cursor_line = Some(lines.len());
                    }
                    lines.push(task_row(model, t, i == cur, width, Vec::new()));
                }
            }
        }
        3 => return summary_lines(model, w),
        _ => {
            lines.push(muted(
                model,
                format!("Tomorrow · {}", d.tomorrow.strftime("%A %d %b")),
            ));
            lines.push(heading(
                model,
                format!("Meetings ({})", d.tomorrow_events.len()),
            ));
            if d.tomorrow_events.is_empty() {
                lines.push(muted(model, "  No meetings."));
            }
            for (i, e) in d.tomorrow_events.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                let when = if e.all_day {
                    "all day    ".to_owned()
                } else {
                    format!("{}-{}", hm(model, e.start), hm(model, e.end))
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        if i == cur { "▸ " } else { "  " },
                        model.theme.accent_style(),
                    ),
                    Span::styled(format!("{when} "), model.theme.info_style()),
                    Span::styled(
                        truncate(
                            &model.display_text(&e.title),
                            usize::from(width).saturating_sub(16).max(8),
                        ),
                        model.theme.base_style(),
                    ),
                ]));
            }
            lines.push(heading(
                model,
                format!("Due or scheduled ({})", d.tomorrow_tasks.len()),
            ));
            if d.tomorrow_tasks.is_empty() {
                lines.push(muted(model, "  Nothing due or scheduled."));
            }
            for (j, t) in d.tomorrow_tasks.iter().enumerate() {
                let i = d.tomorrow_events.len() + j;
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                lines.push(task_row(model, t, i == cur, width, task_chips(model, t)));
            }
            lines.push(Line::from(""));
            lines.push(muted(model, "P opens the Planner for tomorrow."));
        }
    }
    (lines, cursor_line)
}

fn bucket_lines(
    model: &Model,
    title: &str,
    buckets: &[TimeBucket],
    width: u16,
) -> Vec<Line<'static>> {
    let mut lines = vec![heading(model, title.to_owned())];
    if buckets.is_empty() {
        lines.push(muted(model, "  No time logged."));
        return lines;
    }
    let max = buckets.iter().map(|b| b.secs).max().unwrap_or(1).max(1);
    let label_w = (usize::from(width) / 3).clamp(10, 32);
    let bar_w = usize::from(width).saturating_sub(label_w + 12).clamp(4, 30);
    for b in buckets.iter().take(6) {
        let filled = ((b.secs as f64 / max as f64) * bar_w as f64).round() as usize;
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "  {:<label_w$}",
                    truncate(&model.display_text(&b.label), label_w)
                ),
                model.theme.base_style(),
            ),
            Span::styled(
                format!(" {:>6} ", format_tracked(b.secs)),
                model.theme.accent_style(),
            ),
            Span::styled("█".repeat(filled.max(1)), model.theme.ok_style()),
        ]));
    }
    lines
}

fn weekly_lines(model: &Model, w: &Wizard, width: u16) -> Body {
    let Some(d) = w.weekly() else {
        return (Vec::new(), None);
    };
    let cur = w.cursor();
    let mut lines = Vec::new();
    let mut cursor_line = None;
    match w.step {
        0 => {
            if d.inbox_count == 0 {
                lines.push(Line::from(Span::styled(
                    "Inbox zero. Everything captured has a home.",
                    model.theme.ok_style().add_modifier(Modifier::BOLD),
                )));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{}", d.inbox_count),
                        model.theme.warn_style().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" untriaged item(s) in the Inbox", model.theme.base_style()),
                ]));
                lines.push(Line::from(""));
                lines.push(muted(
                    model,
                    "T jumps to Triage (one card at a time); 7 brings you back here.",
                ));
            }
        }
        1 => {
            lines.push(heading(model, format!("Waiting ({})", d.waiting.len())));
            if d.waiting.is_empty() {
                lines.push(muted(model, "  Nothing waiting."));
            }
            for (i, a) in d.waiting.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                let mut extra = Vec::new();
                if let Some(on) = &a.task.waiting_on {
                    extra.push(chip(
                        format!("on {}", model.display_text(on)),
                        model.theme.info_style(),
                    ));
                }
                extra.push(chip(a.days_label(), model.theme.warn_style()));
                lines.push(task_row(model, &a.task, i == cur, width, extra));
            }
            lines.push(heading(
                model,
                format!(
                    "Someday, idle {}+ days ({})",
                    muster_store::STALE_SOMEDAY_DAYS,
                    d.stale_someday.len()
                ),
            ));
            if d.stale_someday.is_empty() {
                lines.push(muted(model, "  No stale someday items."));
            }
            for (j, a) in d.stale_someday.iter().enumerate() {
                let i = d.waiting.len() + j;
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                let extra = vec![chip(
                    format!("idle {}", a.days_label()),
                    model.theme.muted_style(),
                )];
                lines.push(task_row(model, &a.task, i == cur, width, extra));
            }
        }
        2 => {
            let flagged = d.projects.iter().filter(|p| p.needs_next_action()).count();
            lines.push(muted(
                model,
                format!(
                    "{} active project(s), {flagged} without a next action",
                    d.projects.len()
                ),
            ));
            if d.projects.is_empty() {
                lines.push(muted(model, "  No active projects."));
            }
            let name_w = usize::from(width).saturating_sub(2 + 24 + 18).clamp(10, 48);
            for (i, p) in d.projects.iter().enumerate() {
                if i == cur {
                    cursor_line = Some(lines.len());
                }
                let name = truncate(
                    &format!(
                        "{} / {}",
                        model.display_text(&p.workspace),
                        model.display_text(&p.project.name)
                    ),
                    name_w,
                );
                let mut spans = vec![
                    Span::styled(
                        if i == cur { "▸ " } else { "  " },
                        model.theme.accent_style(),
                    ),
                    Span::styled(
                        format!("{name:<name_w$}"),
                        if i == cur {
                            model.theme.selected_style()
                        } else {
                            model.theme.base_style()
                        },
                    ),
                    Span::styled(
                        format!(" open {:>2} next {:>2} done {:>2}", p.open, p.next, p.done),
                        model.theme.muted_style(),
                    ),
                ];
                if p.needs_next_action() {
                    spans.push(Span::styled(
                        "  ! no next action",
                        model.theme.danger_style().add_modifier(Modifier::BOLD),
                    ));
                }
                lines.push(Line::from(spans));
            }
        }
        3 => {
            let s = &d.stats;
            lines.push(Line::from(vec![
                Span::styled("Completed ", model.theme.muted_style()),
                Span::styled(
                    s.completed.to_string(),
                    model.theme.ok_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ·  streak ", model.theme.muted_style()),
                Span::styled(
                    format!("{} day(s)", s.streak_days),
                    model.theme.accent_style(),
                ),
                Span::styled("  ·  tracked ", model.theme.muted_style()),
                Span::styled(format_tracked(s.total_secs), model.theme.accent_style()),
            ]));
            lines.extend(bucket_lines(model, "By workspace", &s.by_workspace, width));
            lines.extend(bucket_lines(model, "By project", &s.by_project, width));
            lines.extend(bucket_lines(model, "By category", &s.by_category, width));
        }
        _ => return summary_lines(model, w),
    }
    (lines, cursor_line)
}
