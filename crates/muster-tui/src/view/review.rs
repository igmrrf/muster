//! Review screen (`7` / `gr`): the picker and the Shutdown / Weekly review wizards. The summary
//! steps show the text captured from the summary overlay.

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
        let marker = cursor(model, selected);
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
                if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                    "Loading..."
                } else {
                    "Loading…"
                },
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
    if w.data.is_some() && w.step == w.kind.summary_step().0 {
        render_clipped(frame, model, lines, body);
    } else {
        render_scrolled(frame, lines, cursor_line, body);
    }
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

/// Render pre-wrapped summary `lines` from the top; when they do not fit, the last row says
/// so instead of silently clipping: `enter` opens the scrollable overlay.
fn render_clipped(frame: &mut Frame<'_>, model: &Model, mut lines: Vec<Line<'static>>, area: Rect) {
    let height = usize::from(area.height);
    if lines.len() > height && height > 0 {
        let ascii = model.glyphs.icon_set == muster_core::config::IconSet::Ascii;
        let more = if ascii {
            "... (enter for the full summary)"
        } else {
            "… (enter for the full summary)"
        };
        lines.truncate(height - 1);
        lines.push(muted(
            model,
            super::fit::ellipsize_for(more, usize::from(area.width), ascii),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Greedy word wrap of `text` to `width` columns; every row keeps the line's leading indent.
///
/// Every pass consumes at least one char, so it always terminates. The indent is kept only
/// while it leaves at least half the row for text; a wider indent (e.g. an AI reply line
/// with 80 leading spaces) is dropped. A word longer than the room left is hard-split. Every
/// row fits in `width` columns, except a single char wider than the whole row (a wide char
/// at `width` 1), which gets a row of its own. `width` 0 yields no rows.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let cols = |s: &str| Span::raw(s).width();
    if width == 0 {
        return Vec::new();
    }
    if cols(text) <= width {
        return vec![text.to_owned()];
    }
    let indent_cols = text.chars().take_while(|c| *c == ' ').count();
    let indent = if indent_cols * 2 <= width {
        " ".repeat(indent_cols)
    } else {
        String::new()
    };
    // At least ceil(width / 2) >= 1 column of room per row.
    let room = width - indent.len();
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut row_cols = 0;
    for word in text.split_whitespace() {
        let word_cols = cols(word);
        if !row.is_empty() && row_cols + 1 + word_cols <= room {
            row.push(' ');
            row.push_str(word);
            row_cols += 1 + word_cols;
            continue;
        }
        if !row.is_empty() {
            rows.push(format!("{indent}{row}"));
            row.clear();
            row_cols = 0;
        }
        // The word starts a fresh row; split it wherever the room runs out. Splits fall between
        // grapheme clusters, measured as drawn: `⚠️` (VS16) and ZWJ emoji are 2 cells.
        for g in unicode_segmentation::UnicodeSegmentation::graphemes(word, true) {
            let g_cols = cols(g);
            if !row.is_empty() && row_cols + g_cols > room {
                rows.push(format!("{indent}{row}"));
                row.clear();
                row_cols = 0;
            }
            if row.is_empty() && g_cols > room {
                // A wide cluster that the indent leaves no room for gets a row without it.
                rows.push(g.to_owned());
                continue;
            }
            row.push_str(g);
            row_cols += g_cols;
        }
    }
    if !row.is_empty() {
        rows.push(format!("{indent}{row}"));
    }
    rows
}

/// Body lines plus the index of the cursor's line.
type Body = (Vec<Line<'static>>, Option<usize>);

/// Row cursor (`▸ `, or `> ` in ASCII icon mode) or two spaces.
fn cursor(model: &Model, on: bool) -> &'static str {
    match (on, model.glyphs.icon_set) {
        (false, _) => "  ",
        (true, muster_core::config::IconSet::Ascii) => "> ",
        (true, _) => "▸ ",
    }
}

fn truncate(model: &Model, s: &str, max: usize) -> String {
    super::fit::ellipsize_with(s, max, model.glyphs.ellipsis())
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
    let title = truncate(model, &model.display_text(&task.title), room);
    let title_style = if selected {
        model.theme.selected_style()
    } else {
        model.theme.base_style()
    };
    let mut spans = vec![
        Span::styled(cursor(model, selected), model.theme.accent_style()),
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

fn summary_lines(model: &Model, w: &Wizard, width: u16) -> Body {
    let mut lines = Vec::new();
    let (_, kind) = w.kind.summary_step();
    let width = usize::from(width);
    match &w.summary {
        Some(s) => {
            // The label takes at most two rows: when the `(why …)` detail does not fit in two,
            // only the short label is shown (the overlay shows the full reason).
            let full = wrap_text(&s.label, width);
            let label_rows = match s.label.split_once(" (") {
                Some((short, _)) if full.len() > 2 => vec![truncate(model, short, width)],
                _ if full.len() > 2 => vec![truncate(model, &s.label, width)],
                _ => full,
            };
            for row in label_rows {
                lines.push(Line::from(Span::styled(row, model.theme.accent_style())));
            }
            lines.push(Line::from(""));
            for l in s.text.lines() {
                for row in wrap_text(l, width) {
                    lines.push(Line::from(Span::styled(row, model.theme.base_style())));
                }
            }
        }
        None => {
            let generating = model
                .ai_summary
                .overlay
                .as_ref()
                .is_some_and(|o| o.kind == kind);
            let hint = if generating {
                if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                    "Generating the summary..."
                } else {
                    "Generating the summary…"
                }
            } else {
                "Press enter to generate the summary (AI when configured, else the template)."
            };
            for row in wrap_text(hint, width) {
                lines.push(muted(model, row));
            }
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
                let msg = if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                    format!("{p}... waiting for the second key")
                } else {
                    format!("{p}… waiting for the second key")
                };
                lines.push(muted(model, msg));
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
                Span::styled(
                    format!("  {}  focus ", model.glyphs.sep_dot()),
                    model.theme.muted_style(),
                ),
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
                    Span::styled(cursor(model, i == cur), model.theme.accent_style()),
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
                        truncate(model, &model.display_text(&e.task_title), room),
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
        3 => return summary_lines(model, w, width),
        _ => {
            lines.push(muted(
                model,
                format!(
                    "Tomorrow {} {}",
                    model.glyphs.sep_dot(),
                    d.tomorrow.strftime("%A %d %b")
                ),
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
                    Span::styled(cursor(model, i == cur), model.theme.accent_style()),
                    Span::styled(format!("{when} "), model.theme.info_style()),
                    Span::styled(
                        truncate(
                            model,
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
                    truncate(model, &model.display_text(&b.label), label_w)
                ),
                model.theme.base_style(),
            ),
            Span::styled(
                format!(" {:>6} ", format_tracked(b.secs)),
                model.theme.accent_style(),
            ),
            Span::styled(
                if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                    "#"
                } else {
                    "█"
                }
                .repeat(filled.max(1)),
                model.theme.ok_style(),
            ),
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
                    model,
                    &format!(
                        "{} / {}",
                        model.display_text(&p.workspace),
                        model.display_text(&p.project.name)
                    ),
                    name_w,
                );
                let mut spans = vec![
                    Span::styled(cursor(model, i == cur), model.theme.accent_style()),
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
                Span::styled(
                    format!("  {}  streak ", model.glyphs.sep_dot()),
                    model.theme.muted_style(),
                ),
                Span::styled(
                    format!("{} day(s)", s.streak_days),
                    model.theme.accent_style(),
                ),
                Span::styled(
                    format!("  {}  tracked ", model.glyphs.sep_dot()),
                    model.theme.muted_style(),
                ),
                Span::styled(format_tracked(s.total_secs), model.theme.accent_style()),
            ]));
            lines.extend(bucket_lines(model, "By workspace", &s.by_workspace, width));
            lines.extend(bucket_lines(model, "By project", &s.by_project, width));
            lines.extend(bucket_lines(model, "By category", &s.by_category, width));
        }
        _ => return summary_lines(model, w, width),
    }
    (lines, cursor_line)
}

#[cfg(test)]
mod tests {
    use super::wrap_text;
    use ratatui::text::Span;
    use std::sync::mpsc;
    use std::time::Duration;

    fn cols(s: &str) -> usize {
        Span::raw(s).width()
    }

    /// Runs `wrap_text` on a helper thread so a regression shows up as a failure, not a hang.
    fn wrap_or_hang(text: &str, width: usize) -> Vec<String> {
        let (tx, rx) = mpsc::channel();
        let owned = text.to_owned();
        std::thread::spawn(move || {
            let _ = tx.send(wrap_text(&owned, width));
        });
        rx.recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("wrap_text did not finish: width {width}, text {text:?}"))
    }

    /// Every row fits, except a lone char wider than the whole row.
    fn assert_rows_fit(rows: &[String], width: usize, text: &str) {
        for row in rows {
            // A lone grapheme cluster (e.g. `⚠️`, a ZWJ emoji) wider than the whole row.
            let lone_wide =
                unicode_segmentation::UnicodeSegmentation::graphemes(row.as_str(), true).count()
                    == 1
                    && cols(row) > width;
            assert!(
                cols(row) <= width || lone_wide,
                "row {row:?} ({} cols) wider than {width}; text {text:?}",
                cols(row)
            );
        }
    }

    /// Non-space content is kept, in order (wrapping only moves whitespace).
    fn assert_content_kept(rows: &[String], text: &str) {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        assert_eq!(squash(&rows.concat()), squash(text), "rows {rows:?}");
    }

    /// Emoji presentation sequences (`⚠️` = U+26A0 U+FE0F, ZWJ sequences) are measured
    /// as the 2 cells they draw, so a dense run is split to fit.
    #[test]
    fn r2_1_vs16_and_zwj_emoji_rows_fit() {
        for text in ["⚠\u{fe0f}".repeat(60), "👩\u{200d}💻".repeat(40)] {
            for width in [1, 2, 3, 7, 74, 80] {
                let rows = wrap_or_hang(&text, width);
                assert_rows_fit(&rows, width, &text);
                assert_content_kept(&rows, &text);
                // Never split inside a cluster (no row starts with the selector or the joiner).
                assert!(
                    rows.iter()
                        .all(|r| !r.starts_with('\u{fe0f}') && !r.starts_with('\u{200d}')),
                    "{rows:?}"
                );
            }
        }
    }

    #[test]
    fn r1_1_indent_equal_to_width_terminates_and_fits() {
        let text = format!("{}word another", " ".repeat(76));
        let rows = wrap_or_hang(&text, 76);
        assert_rows_fit(&rows, 76, &text);
        assert_content_kept(&rows, &text);
        assert_eq!(
            rows,
            vec!["word another".to_owned()],
            "a too-wide indent is dropped"
        );
    }

    #[test]
    fn r1_1_indent_wider_than_width_terminates_and_fits() {
        for (indent, width) in [(80, 76), (10, 8), (74, 74), (200, 40), (5, 1)] {
            let text = format!("{}alpha beta gamma", " ".repeat(indent));
            let rows = wrap_or_hang(&text, width);
            assert_rows_fit(&rows, width, &text);
            assert_content_kept(&rows, &text);
        }
    }

    #[test]
    fn r1_1_small_indent_is_kept_as_a_hanging_indent() {
        let rows = wrap_text("    one two three four five six", 16);
        assert_eq!(rows, vec!["    one two", "    three four", "    five six"]);
    }

    #[test]
    fn r1_1_width_zero_and_one() {
        assert!(wrap_text("anything at all", 0).is_empty());
        let rows = wrap_or_hang("  ab cd", 1);
        assert_eq!(rows, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn r1_1_very_long_word_is_hard_split_at_the_room_left() {
        let word = "x".repeat(50);
        let text = format!("  {word} tail");
        let rows = wrap_or_hang(&text, 12);
        assert_rows_fit(&rows, 12, &text);
        assert_content_kept(&rows, &text);
        assert!(rows.iter().all(|r| r.starts_with("  ")), "{rows:?}");
        // A long word in the middle of a line is split too (it used to overflow the row).
        let text = format!("lead {word}");
        let rows = wrap_or_hang(&text, 10);
        assert_rows_fit(&rows, 10, &text);
        assert_content_kept(&rows, &text);
    }

    #[test]
    fn r1_1_wide_chars_never_overflow_or_hang() {
        let text = "  日本語のテキストを折り返す テスト";
        for width in 1..=12 {
            let rows = wrap_or_hang(text, width);
            assert_rows_fit(&rows, width, text);
            assert_content_kept(&rows, text);
        }
    }

    /// Fuzz-style property: for pseudo-random lines (indents, long words, wide chars, tabs)
    /// and every width 0..=90, `wrap_text` terminates, every row fits and no content is lost.
    #[test]
    fn r1_1_wrap_text_always_terminates_and_rows_fit() {
        // VS16 and ZWJ emoji sequences are in the alphabet too.
        let alphabet: Vec<char> = "abcdefghij  \t日é\u{301}-./⚠\u{fe0f}👩\u{200d}💻"
            .chars()
            .collect();
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (tx, rx) = mpsc::channel();
        let mut cases = Vec::new();
        for _ in 0..400 {
            let indent = usize::try_from(next() % 120).expect("small");
            let len = usize::try_from(next() % 160).expect("small");
            let mut text = " ".repeat(indent);
            for _ in 0..len {
                let i = usize::try_from(next() % alphabet.len() as u64).expect("small");
                text.push(alphabet[i]);
            }
            cases.push(text);
        }
        std::thread::spawn(move || {
            for text in cases {
                for width in 0..=90 {
                    let rows = wrap_text(&text, width);
                    if width == 0 {
                        assert!(rows.is_empty());
                        continue;
                    }
                    assert_rows_fit(&rows, width, &text);
                    assert_content_kept(&rows, &text);
                }
            }
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(60))
            .expect("wrap_text fuzz did not finish (hang or panic)");
    }
}
