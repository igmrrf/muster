//! Today screen (`2`): timeline (events `▇`, time-blocked tasks `░`, side-by-side overlaps,
//! `── now ──`), bucketed task pane, and the Capacity bar (SPEC §6.3).

use muster_core::config::UiPreset;
use muster_core::timeblock::{format_duration_min, local_minute_of_day};
use muster_core::{Priority, Task};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::calendar_state::TodayBucket;
use crate::key_labels::legend_lines;
use crate::keymap::{Action, KeyScope};
use crate::model::{FocusPane, Model};
use crate::tasks_state::format_estimate;
use crate::view::Breakpoint;
use crate::view::screens::panel_block;
use crate::view::timeline::{GridOptions, cal_glyphs, render_horizontal_day, render_time_grid};

/// Render the Today screen.
pub fn render_today(frame: &mut Frame<'_>, model: &Model, area: Rect, _bp: Breakpoint) {
    model.calendar.hit.borrow_mut().clear();
    let date = model.today_view_date();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let timeline_focused = model.focus == FocusPane::Secondary;
    let list_focused = model.focus == FocusPane::Primary;

    let today = model.cal_today();
    let offset = date.since(today).map_or(0, |s| s.get_days());
    let title = if offset == 0 {
        format!(
            "Today {} {}",
            model.glyphs.sep_dot(),
            date.strftime("%a %d %b")
        )
    } else {
        format!(
            "{} {} {offset:+}d",
            date.strftime("%a %d %b"),
            model.glyphs.sep_dot()
        )
    };

    let gap = u16::from(model.preset == UiPreset::Bento);
    let (timeline_area, list_area) = if model.preset == UiPreset::Cockpit {
        let (blocks, all_day) = model.blocks_for_day(date);
        let lanes = blocks
            .iter()
            .map(|b| b.lane.columns)
            .max()
            .unwrap_or(1)
            .max(1);
        let want = u16::try_from(lanes).unwrap_or(1) + 5 + u16::from(!all_day.is_empty());
        let h = want.clamp(6, (body.height / 2).max(6)).min(body.height);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(h), Constraint::Min(1)])
            .split(body);
        (parts[0], parts[1])
    } else if body.width >= 70 {
        let parts = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(56),
                Constraint::Length(gap),
                Constraint::Percentage(44),
            ])
            .split(body);
        (parts[0], parts[2])
    } else {
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(body);
        (parts[0], parts[1])
    };

    let tl_block = panel_block(model, title, timeline_focused);
    let tl_inner = tl_block.inner(timeline_area);
    frame.render_widget(tl_block, timeline_area);
    if model.preset == UiPreset::Cockpit {
        render_horizontal_day(frame, model, tl_inner, date, timeline_focused);
    } else {
        render_time_grid(
            frame,
            model,
            tl_inner,
            &[date],
            GridOptions {
                header: false,
                all_day_lane: false,
                flags: false,
                focused: timeline_focused,
            },
        );
    }

    let list_block = panel_block(model, "Tasks".to_owned(), list_focused);
    let list_inner = list_block.inner(list_area);
    frame.render_widget(list_block, list_area);
    render_today_list(frame, model, list_inner, list_focused);

    frame.render_widget(
        Paragraph::new(today_footer_line(model, rows[1].width)).style(model.theme.surface_style()),
        rows[1],
    );
}

/// Capacity bar (or move-mode status) for the Today footer. When the full capacity text does not
/// fit in `width` columns, a compact form is used instead of clipping mid-word.
#[must_use]
pub fn today_footer_line(model: &Model, width: u16) -> Line<'static> {
    let theme = &model.theme;
    let sep = format!(" {} ", model.glyphs.sep_dot());
    if let Some(mv) = model.calendar.moving {
        let tz = &model.calendar.tz;
        let s = local_minute_of_day(mv.current.start, tz);
        let e = local_minute_of_day(mv.current.end, tz);
        return Line::from(vec![
            Span::styled(" MOVE ", theme.reversed_accent_style()),
            Span::styled(
                // Keys are in the bottom hint line.
                format!(" {:02}:{:02}-{:02}:{:02}", s / 60, s % 60, e / 60, e % 60,),
                theme.base_style(),
            ),
        ]);
    }
    let cap = model.capacity_for_day(model.today_view_date());
    let planned_style = if cap.is_over() {
        theme.warn_style().add_modifier(Modifier::BOLD)
    } else {
        theme.base_style()
    };
    let full = vec![
        Span::styled(" Capacity: ", theme.muted_style()),
        Span::styled(
            format!("{} planned", format_duration_min(cap.planned_min)),
            planned_style,
        ),
        Span::styled(
            format!(" / {} available", format_duration_min(cap.available_min)),
            theme.base_style(),
        ),
        Span::styled(sep.clone(), theme.muted_style()),
        Span::styled(
            format!(
                "{} meeting{}",
                cap.meetings,
                if cap.meetings == 1 { "" } else { "s" }
            ),
            theme.base_style(),
        ),
        Span::styled(sep.clone(), theme.muted_style()),
        Span::styled(
            format!("focus {} logged", format_duration_min(cap.focus_min)),
            theme.ok_style(),
        ),
    ];
    // Compact form for narrow terminals (e.g. 80 columns).
    let compact = vec![
        Span::styled(" Cap ", theme.muted_style()),
        Span::styled(format_duration_min(cap.planned_min), planned_style),
        Span::styled(
            format!("/{}", format_duration_min(cap.available_min)),
            theme.base_style(),
        ),
        Span::styled(sep.clone(), theme.muted_style()),
        Span::styled(format!("{} mtg", cap.meetings), theme.base_style()),
        Span::styled(sep.clone(), theme.muted_style()),
        Span::styled(
            format!("{} focus", format_duration_min(cap.focus_min)),
            theme.ok_style(),
        ),
    ];
    let mut extra = Vec::new();
    if model.timeline_active()
        && let Some((b, label)) = model.selected_block_summary()
    {
        extra = vec![
            Span::styled(sep, theme.muted_style()),
            Span::styled(
                format!("{} {label}", model.display_text(&b.title)),
                theme.accent_style(),
            ),
        ];
        if b.meet_url.is_some()
            && let Some(k) = model.timeline_key(Action::OpenExternalUrl)
        {
            extra.push(Span::styled(format!(" ({k} join)"), theme.muted_style()));
        }
    }
    // At 80 columns or narrower, always use the compact form (`Cap 3h15m/9h45m · …`); on wider
    // terminals prefer the full capacity text, falling back to compact if it wouldn't fit. The
    // selected-block summary is optional and only shown when it fits whole.
    let width = usize::from(width);
    let with_extra = |base: &[Span<'static>]| -> Vec<Span<'static>> {
        base.iter().chain(extra.iter()).cloned().collect()
    };
    let candidates = if width <= 80 {
        vec![with_extra(&compact), compact.clone()]
    } else {
        vec![
            with_extra(&full),
            full,
            with_extra(&compact),
            compact.clone(),
        ]
    };
    let spans = candidates
        .into_iter()
        .find(|c| Line::from(c.clone()).width() <= width)
        .unwrap_or(compact);
    Line::from(spans)
}

fn row_meta(model: &Model, bucket: TodayBucket, task: &Task) -> String {
    let tz = &model.calendar.tz;
    let hm = |ts: jiff::Timestamp| {
        let m = local_minute_of_day(ts, tz);
        format!("{:02}:{:02}", m / 60, m % 60)
    };
    match bucket {
        TodayBucket::Overdue => task.due_at.map_or_else(String::new, |d| {
            let days = crate::calendar_state::ts_local_parts(d, tz)
                .0
                .since(model.today_view_date())
                .map_or(0, |s| s.get_days());
            format!("{days}d")
        }),
        TodayBucket::DueToday => match task.due_at {
            Some(d) if task.due_has_time => hm(d),
            _ if model.today_view_date() == model.cal_today() => "today".to_owned(),
            _ => "due".to_owned(),
        },
        TodayBucket::Scheduled => task.start_at.map_or_else(
            || {
                task.estimate_min
                    .map_or_else(|| "sched".to_owned(), format_estimate)
            },
            hm,
        ),
        TodayBucket::UnscheduledNext => task.estimate_min.map_or_else(String::new, format_estimate),
    }
}

/// Bucketed Today task pane (OVERDUE / DUE TODAY / SCHEDULED / UNSCHEDULED NEXT).
pub fn render_today_list(frame: &mut Frame<'_>, model: &Model, area: Rect, focused: bool) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    let theme = &model.theme;
    let g = model.glyphs;
    let cg = cal_glyphs(g.icon_set);
    let date = model.today_view_date();
    let is_today = date == model.cal_today();
    let buckets = model.today_buckets(date);
    let open_ids = model.open_ids();
    let width = usize::from(area.width);

    // (line, flat index if a task row)
    let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut idx = 0usize;
    for (bucket, list) in &buckets {
        if list.is_empty() {
            continue;
        }
        let label = if *bucket == TodayBucket::DueToday && !is_today {
            format!("DUE {}", date.strftime("%a %d %b")).to_uppercase()
        } else {
            bucket.label().to_owned()
        };
        let mut heading = format!("{label} ({})", list.len());
        if *bucket == TodayBucket::UnscheduledNext
            && width >= 34
            && let Some(k) = model.scoped_key(KeyScope::Today, Action::ScheduleNextSlot)
        {
            heading.push_str(&format!("  {k} schedule"));
        }
        let style = if *bucket == TodayBucket::Overdue {
            theme.danger_style().add_modifier(Modifier::BOLD)
        } else {
            theme.muted_style().add_modifier(Modifier::BOLD)
        };
        lines.push((Line::from(Span::styled(heading, style)), None));
        for task in list {
            let blocked = model.is_task_blocked(task, &open_ids);
            let glyph = g.status(task.status, blocked);
            let prio = if task.priority == Priority::None {
                "   ".to_owned()
            } else {
                format!("!{} ", task.priority.level())
            };
            let meta = row_meta(model, *bucket, task);
            let title = model.display_text(&task.title);
            let fixed = 2 + 2 + prio.chars().count() + meta.chars().count() + 1;
            let room = width.saturating_sub(fixed);
            // Measured in cells per grapheme cluster.
            let t = if room > 1 {
                super::fit::ellipsize_with(&title, room, "~")
            } else {
                super::fit::take_width(&title, room)
            };
            let pad =
                width.saturating_sub((fixed + super::fit::display_width(&t)).saturating_sub(1));
            let selected = idx == model.selected_index;
            let base = if selected && focused {
                theme.selected_style()
            } else {
                theme.base_style()
            };
            let meta_style = match bucket {
                TodayBucket::Overdue => theme.danger_style(),
                TodayBucket::DueToday => theme.warn_style(),
                _ => theme.muted_style(),
            };
            let marker = if selected { cg.cursor } else { " " };
            lines.push((
                Line::from(vec![
                    Span::styled(format!("{marker} "), theme.accent_style()),
                    Span::styled(format!("{glyph} "), base),
                    Span::styled(prio, theme.warn_style()),
                    Span::styled(t, base),
                    Span::styled(" ".repeat(pad.saturating_sub(1)), base),
                    Span::styled(format!(" {meta}"), meta_style),
                ]),
                Some(idx),
            ));
            idx += 1;
        }
    }
    if lines.is_empty() {
        let empty_msg = if is_today {
            "No tasks today.".to_owned()
        } else {
            format!("No tasks on {}.", date.strftime("%a %d %b"))
        };
        let mut hint = vec![Line::from(Span::styled(empty_msg, theme.muted_style()))];
        // Keys that do not fit on one row wrap to the next instead of being cut.
        hint.extend(
            legend_lines(
                &[
                    (model.global_key(Action::QuickAdd), "add"),
                    (model.global_key(Action::CyclePaneNext), "timeline"),
                    (
                        model.scoped_key(KeyScope::Today, Action::ScheduleNextSlot),
                        "schedule",
                    ),
                ],
                "  /  ",
                usize::from(area.width),
            )
            .into_iter()
            .map(|l| Line::from(Span::styled(l, theme.muted_style()))),
        );
        frame.render_widget(Paragraph::new(hint), area);
        return;
    }

    // Keep the selected row visible.
    let height = usize::from(area.height);
    let sel_line = lines
        .iter()
        .position(|(_, i)| *i == Some(model.selected_index))
        .unwrap_or(0);
    let offset = sel_line.saturating_sub(height.saturating_sub(1));
    let mut hit = model.calendar.hit.borrow_mut();
    let mut out = Vec::new();
    for (row, (line, i)) in lines.into_iter().skip(offset).take(height).enumerate() {
        if let Some(i) = i {
            let y = area.y + u16::try_from(row).unwrap_or(0);
            hit.list_rows.push((Rect::new(area.x, y, area.width, 1), i));
        }
        out.push(line);
    }
    drop(hit);
    frame.render_widget(Paragraph::new(out), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn b36_today_footer_uses_compact_form_at_80_cols() {
        let model = Model::new(
            muster_core::MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            Instant::now(),
        );
        let line_80 = today_footer_line(&model, 80).to_string();
        assert!(
            line_80.starts_with(" Cap "),
            "expected compact ' Cap ' form at 80 cols, got: {line_80:?}"
        );
        let line_120 = today_footer_line(&model, 120).to_string();
        assert!(
            line_120.starts_with(" Capacity: "),
            "expected full ' Capacity: ' form at 120 cols, got: {line_120:?}"
        );
    }
}
