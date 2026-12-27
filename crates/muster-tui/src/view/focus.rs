//! Full-screen Focus / Pomodoro view (`f`) with a `tui-big-text` countdown, plus the manual
//! time-entry list and weekly time report overlays (SPEC §11 #1–#2).

use muster_core::config::IconSet;
use muster_store::{FocusKind, TimeBucket};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use tui_big_text::{BigText, PixelSize};

use crate::focus::{TimeEntriesState, TimeReportState, format_clock, format_tracked};
use crate::keymap::Action;
use crate::model::Model;
use crate::tasks_state::{format_estimate, ts_to_local_zoned};

fn bar(model: &Model, ratio: f64, width: usize) -> String {
    let (full, empty) = if model.glyphs.icon_set == IconSet::Ascii {
        ('#', '-')
    } else {
        ('█', '░')
    };
    let ratio = ratio.clamp(0.0, 1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let filled = ((width as f64) * ratio).round() as usize;
    let mut s = String::with_capacity(width * 3);
    s.extend(std::iter::repeat_n(full, filled.min(width)));
    s.extend(std::iter::repeat_n(empty, width.saturating_sub(filled)));
    s
}

/// Countdown label for compact chrome: `12:34` or `+01:15` once overtime.
#[must_use]
pub fn clock_label(remaining: i64) -> String {
    if remaining < 0 {
        format!("+{}", format_clock(remaining))
    } else {
        format_clock(remaining)
    }
}

/// Digit size and height for the countdown; `None` = one line of plain text. The smaller pixel
/// sizes pack several pixels into one block glyph, which ASCII cannot show, so ASCII icon mode
/// uses plain text there.
fn pixel_size_for(area: Rect, ascii: bool) -> (Option<PixelSize>, u16) {
    if area.height >= 20 && area.width >= 48 {
        (Some(PixelSize::Full), 8)
    } else if ascii {
        (None, 1)
    } else if area.height >= 14 && area.width >= 48 {
        (Some(PixelSize::HalfHeight), 4)
    } else {
        (Some(PixelSize::Quadrant), 4)
    }
}

/// Render the full-screen Focus view.
pub fn render_focus_screen(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(model.theme.base_style()), area);
    let now = model.now_timestamp();
    let session = model.time.focus_session.as_ref();
    let (pixel, big_h) = pixel_size_for(area, model.glyphs.icon_set == IconSet::Ascii);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header
            Constraint::Min(0),    // top spacer
            Constraint::Length(1), // task
            Constraint::Length(1), // spacer
            Constraint::Length(big_h),
            Constraint::Length(1), // spacer
            Constraint::Length(1), // progress
            Constraint::Length(1), // stats
            Constraint::Length(1), // state
            Constraint::Min(0),    // bottom spacer
            Constraint::Length(1), // footer
        ])
        .split(area);

    let sep = format!(" {} ", model.glyphs.sep_dot());
    let task_title = session
        .or(model.time.focus_last.as_ref())
        .and_then(|s| model.task_by_id(s.task_id))
        .map(|t| format!("#{} {}", t.display_id.get(), model.display_text(&t.title)))
        .unwrap_or_default();

    let (kind_label, kind_style) = match session.map(|s| s.kind) {
        Some(FocusKind::Work) | None => ("Focus", model.theme.accent_style()),
        Some(k) => (k.label(), model.theme.ok_style()),
    };
    let cycle_label = session
        .map(|s| {
            let every = model.config.config.focus.long_break_every.max(1);
            match s.kind {
                FocusKind::Work => format!("session {}/{every}", s.cycle_index % every + 1),
                _ => format!("{} done", s.cycle_index),
            }
        })
        .unwrap_or_default();
    let header = Line::from(vec![
        Span::styled(" Muster", model.theme.accent_style()),
        Span::styled(format!("{sep}{kind_label}"), kind_style),
        Span::styled(
            if cycle_label.is_empty() {
                String::new()
            } else {
                format!("{sep}{cycle_label}")
            },
            model.theme.muted_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(header).style(model.theme.surface_style()),
        chunks[0],
    );

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            task_title,
            model.theme.base_style(),
        )))
        .alignment(Alignment::Center),
        chunks[2],
    );

    let footer_text = match session {
        Some(s) if s.kind == FocusKind::Work => {
            "space pause  enter done  + extend  s stop  b break  n next  esc back  q quit"
        }
        Some(_) => "space pause  enter done  + extend  s stop  n focus  esc back  q quit",
        None => "enter next  b break  n focus again  esc back  q quit",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer_text,
            model.theme.muted_style(),
        )))
        .alignment(Alignment::Center)
        .style(model.theme.surface_style()),
        chunks[10],
    );

    let Some(s) = session else {
        // Between sessions: summarise the last one.
        let (big, msg) = match &model.time.focus_last {
            Some(last) => {
                let logged = format_tracked(last.accumulated_secs);
                let msg = match (last.kind, last.completed) {
                    (FocusKind::Work, true) => format!("Session complete - logged {logged}"),
                    (FocusKind::Work, false) => format!("Session stopped - logged {logged}"),
                    (k, _) => format!("{} over", k.label()),
                };
                ("DONE", msg)
            }
            None => ("--:--", "Starting focus session...".to_owned()),
        };
        render_big(frame, model, chunks[4], big, pixel, model.theme.ok_style());
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(msg, model.theme.ok_style())))
                .alignment(Alignment::Center),
            chunks[7],
        );
        return;
    };

    let remaining = s.remaining_secs(now);
    let elapsed = s.elapsed_secs(now);
    let overtime = remaining < 0;
    let big = clock_label(remaining);
    let big_style = if s.is_paused() {
        model.theme.muted_style()
    } else if overtime {
        model.theme.warn_style()
    } else {
        kind_style
    };
    render_big(frame, model, chunks[4], &big, pixel, big_style);

    #[allow(clippy::cast_precision_loss)]
    let ratio = if s.planned_secs > 0 {
        elapsed as f64 / s.planned_secs as f64
    } else {
        0.0
    };
    let bar_w = usize::from(area.width.saturating_sub(16).min(48));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pct = (ratio.clamp(0.0, 1.0) * 100.0).round() as u32;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(bar(model, ratio, bar_w), big_style),
            Span::styled(format!(" {pct:>3}%"), model.theme.muted_style()),
        ]))
        .alignment(Alignment::Center),
        chunks[6],
    );

    let mut stats = format!(
        "elapsed {} / {} planned",
        format_clock(elapsed),
        format_clock(s.planned_secs)
    );
    if s.kind == FocusKind::Work {
        let tracked = model.tracked_secs_for(s.task_id);
        stats.push_str(&format!("{sep}task total {}", format_tracked(tracked)));
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(stats, model.theme.muted_style())))
            .alignment(Alignment::Center),
        chunks[7],
    );

    let (state, state_style) = if s.is_paused() {
        ("PAUSED - space to resume", model.theme.warn_style())
    } else if overtime {
        (
            "TIME UP - enter to complete, + to extend",
            model.theme.warn_style(),
        )
    } else {
        ("RUNNING", model.theme.ok_style())
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(state, state_style))).alignment(Alignment::Center),
        chunks[8],
    );
}

fn render_big(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    text: &str,
    pixel: Option<PixelSize>,
    style: Style,
) {
    let Some(pixel) = pixel else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(text.to_owned(), style)))
                .alignment(Alignment::Center),
            area,
        );
        return;
    };
    let big = BigText::builder()
        .pixel_size(pixel)
        .style(style.bg(model.theme.tokens.bg))
        .lines(vec![Line::from(text.to_owned())])
        .centered()
        .build();
    frame.render_widget(big, area);
    // BigText draws lit pixels as `█`; ASCII icon mode redraws them as `#`.
    if model.glyphs.icon_set == IconSet::Ascii {
        let area = area.intersection(frame.area());
        let buf = frame.buffer_mut();
        for pos in area.positions() {
            if let Some(cell) = buf.cell_mut(pos)
                && !cell.symbol().is_ascii()
            {
                cell.set_symbol("#");
            }
        }
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn popup_block<'a>(model: &Model, title: String) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.surface_style())
}

/// Render the manual time-entry list overlay for one task.
pub fn render_time_entries(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &TimeEntriesState,
) {
    render_time_entries_with_prompt(frame, model, area, state, None);
}

/// Render the manual time-entry list overlay, optionally keeping an inline add/edit prompt
/// docked at the bottom so the list remains visible while typing.
pub fn render_time_entries_with_prompt(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &TimeEntriesState,
    prompt: Option<&crate::tasks_state::InlinePromptState>,
) {
    let w = 76.min(area.width.saturating_sub(4)).max(40);
    let h = 20.min(area.height.saturating_sub(2)).max(10);
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let task = model.task_by_id(state.task_id);
    let title = task
        .map(|t| {
            format!(
                " Time - #{} {} ",
                t.display_id.get(),
                model.display_text(&t.title)
            )
        })
        .unwrap_or_else(|| " Time ".to_owned());
    let block = popup_block(model, title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let actual = model.tracked_secs_for(state.task_id);
    let mut header = vec![
        Span::styled("Actual ", model.theme.muted_style()),
        Span::styled(format_tracked(actual), model.theme.base_style()),
    ];
    if let Some(est) = task.and_then(|t| t.estimate_min) {
        let planned = i64::from(est) * 60;
        let diff = actual - planned;
        header.push(Span::styled("  Planned ", model.theme.muted_style()));
        header.push(Span::styled(format_estimate(est), model.theme.base_style()));
        let (label, style) = if diff > 0 {
            (
                format!("  +{} over", format_tracked(diff)),
                model.theme.warn_style(),
            )
        } else {
            (
                format!("  {} left", format_tracked(-diff)),
                model.theme.ok_style(),
            )
        };
        header.push(Span::styled(label, style));
    }
    let mut lines = vec![Line::from(header), Line::from("")];

    if !state.loaded {
        lines.push(Line::from(Span::styled(
            "Loading...",
            model.theme.muted_style(),
        )));
    } else if state.entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "No time logged yet. a add an entry, or f to focus.",
            model.theme.muted_style(),
        )));
    }
    let now = model.now_timestamp();
    let bottom_h: u16 = if prompt.is_some() { 4 } else { 1 };
    let list_rows = usize::from(inner.height.saturating_sub(3 + bottom_h));
    let skip = state.selected.saturating_sub(list_rows.saturating_sub(1));
    for (i, e) in state.entries.iter().enumerate().skip(skip).take(list_rows) {
        let s = ts_to_local_zoned(e.start);
        let end_label = e.end.map_or_else(
            || "now  ".to_owned(),
            |end| {
                let z = ts_to_local_zoned(end);
                format!("{:02}:{:02}", z.hour(), z.minute())
            },
        );
        let secs = muster_store::entry_secs(e, now);
        let source = match e.source {
            muster_core::TimeEntrySource::Focus => "focus",
            muster_core::TimeEntrySource::Manual => "manual",
            muster_core::TimeEntrySource::Timer => "timer",
        };
        let text = format!(
            "{} {} {:02}:{:02}-{end_label} {:>6} {:<6} {}",
            if i == state.selected { ">" } else { " " },
            s.date(),
            s.hour(),
            s.minute(),
            format_tracked(secs),
            source,
            e.note.as_deref().unwrap_or("")
        );
        let style = if i == state.selected {
            model.theme.selected_style()
        } else if e.end.is_none() {
            model.theme.ok_style()
        } else {
            model.theme.base_style()
        };
        lines.push(Line::from(Span::styled(text, style)));
    }

    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(bottom_h),
    );
    frame.render_widget(Paragraph::new(lines), body);
    let bottom = Rect::new(
        inner.x,
        inner.y + inner.height.saturating_sub(bottom_h),
        inner.width,
        bottom_h,
    );
    if let Some(p) = prompt {
        let rule_w = usize::from(inner.width);
        let title = format!(
            "{} {} ",
            model.glyphs.h_rule().repeat(2),
            p.kind.title(model)
        );
        let pad = rule_w.saturating_sub(title.chars().count());
        let input_style = if model.inline_prompt_select_all && !p.input.is_empty() {
            model.theme.reversed_accent_style()
        } else {
            model.theme.base_style()
        };
        let prompt_lines = vec![
            Line::from(Span::styled(
                format!("{title}{}", model.glyphs.h_rule().repeat(pad)),
                model.theme.accent_style(),
            )),
            Line::from(vec![
                Span::styled("> ", model.theme.accent_style()),
                Span::styled(p.input.clone(), input_style),
                Span::styled("_", model.theme.reversed_accent_style()),
            ]),
            Line::from(Span::styled(
                p.hint.clone(),
                if p.hint.starts_with("Error: ") {
                    model.theme.danger_style()
                } else {
                    model.theme.muted_style()
                },
            )),
            Line::from(Span::styled(
                "enter save  esc cancel",
                model.theme.muted_style(),
            )),
        ];
        frame.render_widget(Paragraph::new(prompt_lines), bottom);
    } else if state.search.is_visible() {
        frame.render_widget(
            Paragraph::new(state.search.render_bar(&model.theme)),
            bottom,
        );
    } else {
        // `u` always undoes here; a remapped undo key is the one the toasts name.
        let undo = model
            .global_key(Action::Undo)
            .unwrap_or_else(|| "u".to_owned());
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("a add  e edit  # delete  {undo} undo  j/k move  / search  esc close"),
                model.theme.muted_style(),
            )),
            bottom,
        );
    }
}

fn bucket_lines(
    model: &Model,
    title: &str,
    buckets: &[TimeBucket],
    total: i64,
    width: u16,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        title.to_owned(),
        model.theme.accent_style(),
    ))];
    if buckets.is_empty() {
        lines.push(Line::from(Span::styled("  -", model.theme.muted_style())));
    }
    let label_w = 28usize;
    let bar_w = usize::from(width).saturating_sub(label_w + 14).clamp(4, 30);
    for b in buckets.iter().take(8) {
        #[allow(clippy::cast_precision_loss)]
        let ratio = if total > 0 && b.secs >= 60 {
            b.secs as f64 / total as f64
        } else {
            0.0
        };
        let mut label: String = b.label.chars().take(label_w - 1).collect();
        if b.label.chars().count() >= label_w {
            label.pop();
            label.push('~');
        }
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {label:<w$}", w = label_w - 2),
                model.theme.base_style(),
            ),
            Span::styled(bar(model, ratio, bar_w), model.theme.info_style()),
            Span::styled(
                format!(" {:>7}", format_tracked(b.secs)),
                model.theme.base_style(),
            ),
        ]));
    }
    lines.push(Line::from(""));
    lines
}

/// Render the weekly time report overlay.
pub fn render_time_report(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &TimeReportState,
) {
    let w = 90.min(area.width.saturating_sub(4)).max(40);
    let h = 36.min(area.height.saturating_sub(2)).max(10);
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let block = popup_block(
        model,
        format!(" Weekly Time - week of {} ", state.week_start),
    );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines: Vec<Line<'static>> = Vec::new();
    match &state.report {
        None => lines.push(Line::from(Span::styled(
            "Loading...",
            model.theme.muted_style(),
        ))),
        Some(r) if r.total_secs == 0 => lines.push(Line::from(Span::styled(
            "No time logged this week.",
            model.theme.muted_style(),
        ))),
        Some(r) => {
            lines.push(Line::from(vec![
                Span::styled("Total ", model.theme.muted_style()),
                Span::styled(format_tracked(r.total_secs), model.theme.accent_style()),
                Span::styled(
                    format!("  ({} entries)", r.entries.len()),
                    model.theme.muted_style(),
                ),
            ]));
            lines.push(Line::from(""));
            lines.extend(bucket_lines(
                model,
                "By workspace",
                &r.by_workspace,
                r.total_secs,
                inner.width,
            ));
            lines.extend(bucket_lines(
                model,
                "By project",
                &r.by_project,
                r.total_secs,
                inner.width,
            ));
            lines.extend(bucket_lines(
                model,
                "By category",
                &r.by_category,
                r.total_secs,
                inner.width,
            ));
        }
    }
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    frame.render_widget(Paragraph::new(lines), body);
    let footer = Rect::new(
        inner.x,
        inner.y + inner.height.saturating_sub(1),
        inner.width,
        1,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            "[ ] prev/next week  T this week  e export CSV  esc close",
            model.theme.muted_style(),
        )),
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorCapability;
    use muster_core::MusterConfig;
    use std::time::Instant;

    #[test]
    fn b25_zero_minute_bucket_draws_zero_filled_bar() {
        let model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let buckets = vec![TimeBucket {
            label: "Personal".to_owned(),
            secs: 30,
        }];
        let lines = bucket_lines(&model, "By workspace", &buckets, 30, 80);
        let row: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(row.contains("0m"), "row should show 0m: {row}");
        assert!(
            !row.contains('█') && !row.contains('#'),
            "0m row must not draw filled bar: {row}"
        );
    }
}
