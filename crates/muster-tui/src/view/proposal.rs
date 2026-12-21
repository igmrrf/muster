//! Proposal mode view (`P` on Today / Calendar, SPEC §6.6): ghost blocks on a day timeline
//! (Day) or per-day agenda (Week / 3-day), the reasoned **Unplaced (N)** drawer with focus-cap
//! usage, and the Proposal bar with key hints.

use jiff::civil::Date;
use muster_core::config::{IconSet, UiPreset};
use muster_core::planner::energy_label;
use muster_core::timeblock::{
    all_day_covers, day_bounds, format_duration_min, local_minute_of_day,
};
use muster_core::{EventStatus, Interval, ProposedBlock, TaskStatus};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::calendar_state::ROW_MINUTES;
use crate::model::Model;
use crate::planner_ui::{ProposalSpanMode, ProposalState};
use crate::view::Breakpoint;
use crate::view::screens::panel_block;
use crate::view::timeline::workspace_style;

/// Glyphs for the proposal timeline (ASCII fallback when `icons = "ascii"`).
struct PGlyphs {
    ghost: &'static str,
    event: &'static str,
    block: &'static str,
    unplaced: &'static str,
    warn: &'static str,
}

const fn pglyphs(set: IconSet) -> PGlyphs {
    match set {
        IconSet::Ascii => PGlyphs {
            ghost: "+",
            event: "#",
            block: ":",
            unplaced: "o",
            warn: "!",
        },
        IconSet::Nerd | IconSet::Unicode => PGlyphs {
            ghost: "\u{2592}",    // ▒
            event: "\u{2587}",    // ▇
            block: "\u{2591}",    // ░
            unplaced: "\u{25cb}", // ○
            warn: "\u{26a0}",     // ⚠
        },
    }
}

/// Kind of timeline item.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Event,
    Block,
    Ghost(usize),
}

struct Item {
    kind: ItemKind,
    start: i64,
    end: i64,
    label: String,
    style: Style,
}

fn hm(min: i64) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

/// Flags suffix for a ghost block (`~30m?`, `high`, `off-peak`, `⚠ past due`).
fn ghost_flags(b: &ProposedBlock, warn: &str) -> String {
    let mut parts = vec![b.duration_label()];
    if let Some(e) = b.energy {
        parts.push(energy_label(e).to_owned());
    }
    if b.off_peak {
        parts.push("off-peak".to_owned());
    }
    if b.past_due {
        parts.push(format!("{warn} past due"));
    }
    parts.join(" ")
}

/// Render Proposal mode in place of the Today / Calendar content area.
pub fn render_proposal(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let Some(state) = model.planner.proposal.as_ref() else {
        return;
    };
    model.calendar.hit.borrow_mut().clear();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let gap = u16::from(model.preset == UiPreset::Bento);
    let (left, right) = if body.width >= 100 && bp != Breakpoint::Narrow {
        let parts = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(58),
                Constraint::Length(gap),
                Constraint::Percentage(42),
            ])
            .split(body);
        (parts[0], parts[2])
    } else {
        let want = u16::try_from(state.proposal.unplaced.len() * 2 + 4).unwrap_or(u16::MAX);
        let drawer = want.clamp(5, (body.height / 2).max(5)).min(body.height);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(drawer)])
            .split(body);
        (parts[0], parts[1])
    };

    let sep = model.glyphs.sep_dot();
    let title = match state.mode {
        ProposalSpanMode::Day => format!(
            "Proposal {sep} Day {sep} {}",
            state.span.start.strftime("%a %d %b")
        ),
        ProposalSpanMode::ThreeDay | ProposalSpanMode::Week => format!(
            "Proposal {sep} {} {sep} {} - {}",
            state.mode.label(),
            state.span.start.strftime("%d %b"),
            state.span.end().strftime("%d %b")
        ),
    };
    let tl_block = panel_block(model, title, true);
    let tl_inner = tl_block.inner(left);
    frame.render_widget(tl_block, left);
    match state.mode {
        ProposalSpanMode::Day => render_day(frame, model, state, tl_inner),
        ProposalSpanMode::ThreeDay | ProposalSpanMode::Week => {
            render_agenda(frame, model, state, tl_inner);
        }
    }

    let drawer_block = panel_block(
        model,
        format!("Unplaced ({})", state.proposal.unplaced.len()),
        false,
    );
    let drawer_inner = drawer_block.inner(right);
    frame.render_widget(drawer_block, right);
    render_drawer(frame, model, state, drawer_inner);

    frame.render_widget(
        Paragraph::new(proposal_bar(model, state, rows[1].width))
            .style(model.theme.surface_style()),
        rows[1],
    );
    model.calendar.hit.borrow_mut().mode_bar = Some(rows[1]);
}

/// Day timeline: 30-minute rows with events `▇`, existing blocks `░`, ghost blocks `▒`.
fn render_day(frame: &mut Frame<'_>, model: &Model, state: &ProposalState, area: Rect) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    let g = pglyphs(model.glyphs.icon_set);
    let theme = &model.theme;
    let tz = &model.calendar.tz;
    let date = state.span.start;
    let Ok(day) = day_bounds(date, tz) else {
        return;
    };
    let minutes = |iv: Interval| -> Option<(i64, i64)> {
        let c = iv.intersect(&day)?;
        let s = if c.start == day.start {
            0
        } else {
            local_minute_of_day(c.start, tz)
        };
        let e = if c.end == day.end {
            24 * 60
        } else {
            local_minute_of_day(c.end, tz)
        };
        Some((s, e.max(s + 1)))
    };

    let mut items: Vec<Item> = Vec::new();
    let mut all_day: Vec<String> = Vec::new();
    for ev in &model.calendar.data.events {
        if ev.status == EventStatus::Cancelled || !ev.visible {
            continue;
        }
        let Ok(iv) = Interval::new(ev.start, ev.end) else {
            continue;
        };
        if ev.all_day {
            if all_day_covers(ev.start, ev.end, tz, date) {
                all_day.push(model.display_text(&ev.title));
            }
            continue;
        }
        if let Some((s, e)) = minutes(iv) {
            items.push(Item {
                kind: ItemKind::Event,
                start: s,
                end: e,
                label: format!("{}-{} {}", hm(s), hm(e), model.display_text(&ev.title)),
                style: workspace_style(model, ev.workspace_id),
            });
        }
    }
    for t in &model.tasks {
        if t.is_deleted() || t.status == TaskStatus::Cancelled {
            continue;
        }
        let Some(iv) = Model::task_block_interval(t) else {
            continue;
        };
        if let Some((s, e)) = minutes(iv) {
            items.push(Item {
                kind: ItemKind::Block,
                start: s,
                end: e,
                label: format!("{}-{} {}", hm(s), hm(e), model.display_text(&t.title)),
                style: theme.muted_style(),
            });
        }
    }
    for (i, b) in state.proposal.blocks.iter().enumerate() {
        if b.date != date {
            continue;
        }
        if let Some((s, e)) = minutes(b.interval) {
            let selected = i == state.selected;
            items.push(Item {
                kind: ItemKind::Ghost(i),
                start: s,
                end: e,
                label: format!(
                    "{}-{} {} {}",
                    hm(s),
                    hm(e),
                    model.display_text(&b.title),
                    ghost_flags(b, g.warn)
                ),
                style: if selected {
                    theme.reversed_accent_style()
                } else {
                    theme.accent_style().add_modifier(Modifier::ITALIC)
                },
            });
        }
    }
    items.sort_by_key(|it| (it.start, it.end));

    let mut y = area.y;
    let buf = frame.buffer_mut();
    if !all_day.is_empty() {
        let text = format!("allday {}{} {}", g.event, g.event, all_day.join(", "));
        buf.set_stringn(
            area.x,
            y,
            &text,
            usize::from(area.width),
            theme.muted_style(),
        );
        y += 1;
    }
    if y >= area.bottom() {
        return;
    }
    let visible = i64::from(area.bottom() - y);

    // Range: union of work windows and items (09:00-18:00 when the day is empty), widened to
    // fill the panel and clamped to the day.
    let windows: Vec<(i64, i64)> = model
        .context_work_windows(date)
        .into_iter()
        .filter_map(minutes)
        .collect();
    let first_item = items
        .iter()
        .map(|i| i.start)
        .chain(windows.iter().map(|w| w.0))
        .min()
        .unwrap_or(9 * 60);
    let last_item = items
        .iter()
        .map(|i| i.end)
        .chain(windows.iter().map(|w| w.1))
        .max()
        .unwrap_or(18 * 60)
        .max(first_item + 60);
    // 15-minute rows when the whole range fits, otherwise 30-minute rows (scrolling).
    let row_min = if (last_item - first_item) / 15 <= visible {
        15
    } else {
        ROW_MINUTES
    };
    let mut range_start = (first_item / row_min) * row_min;
    let range_end = last_item.max(range_start + visible * row_min).min(24 * 60);
    if range_end - range_start < visible * row_min {
        range_start = ((range_end - visible * row_min).max(0) / row_min) * row_min;
    }
    let total_rows = ((range_end - range_start) + row_min - 1) / row_min;
    // Keep the selected ghost visible.
    let sel_start = items
        .iter()
        .find(|i| i.kind == ItemKind::Ghost(state.selected))
        .map_or(range_start, |i| i.start);
    let sel_row = (sel_start - range_start) / row_min;
    let max_first = (total_rows - visible).max(0);
    let first_row = (sel_row - visible / 3).clamp(0, max_first);
    let now_min =
        (date == model.cal_today()).then(|| local_minute_of_day(model.now_timestamp(), tz));

    let content_x = area.x + 6;
    let content_w = area.width.saturating_sub(6);
    for r in 0..visible.min(total_rows - first_row) {
        let m = range_start + (first_row + r) * row_min;
        let ry = y + u16::try_from(r).unwrap_or(0);
        let gutter_style = if now_min.is_some_and(|n| n >= m && n < m + row_min) {
            theme.danger_style()
        } else if m % 60 == 0 {
            theme.base_style()
        } else {
            theme.muted_style()
        };
        buf.set_stringn(area.x, ry, hm(m), 5, gutter_style);
        let starts: Vec<&Item> = items
            .iter()
            .filter(|i| i.start >= m && i.start < m + row_min)
            .collect();
        let covering = items.iter().find(|i| i.start < m && i.end > m);
        let glyph = |it: &Item| match it.kind {
            ItemKind::Event => g.event,
            ItemKind::Block => g.block,
            ItemKind::Ghost(_) => g.ghost,
        };
        if let Some(first) = starts.first() {
            let mut x = content_x;
            let mut remaining = content_w;
            for (n, it) in starts.iter().enumerate() {
                if remaining < 4 {
                    break;
                }
                let text = if n == 0 {
                    format!("{}{} {}", glyph(it), glyph(it), it.label)
                } else {
                    format!(" {} {}", glyph(it), it.label)
                };
                let style = if n == 0 { first.style } else { it.style };
                let w = remaining.min(u16::try_from(text.chars().count()).unwrap_or(u16::MAX));
                buf.set_stringn(x, ry, &text, usize::from(w), style);
                x += w;
                remaining -= w;
            }
        } else if let Some(it) = covering {
            let text = format!("{}{}", glyph(it), glyph(it));
            buf.set_stringn(
                content_x,
                ry,
                &text,
                usize::from(content_w.min(2)),
                it.style,
            );
        }
    }
}

/// Week / 3-day agenda: per-day headers with event counts, ghost blocks underneath.
fn render_agenda(frame: &mut Frame<'_>, model: &Model, state: &ProposalState, area: Rect) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    let g = pglyphs(model.glyphs.icon_set);
    let theme = &model.theme;
    let tz = &model.calendar.tz;
    let today = model.cal_today();
    let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    for date in state.span.dates() {
        let past = date < today;
        let ghosts: Vec<(usize, &ProposedBlock)> = state
            .proposal
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.date == date)
            .collect();
        let events = events_on(model, date);
        let mut header = date.strftime("%a %d %b").to_string();
        if past {
            header.push_str("  (past)");
        } else {
            let mins: i64 = ghosts.iter().map(|(_, b)| b.duration_min()).sum();
            header.push_str(&format!(
                "  {} block{} {} {} event{}",
                ghosts.len(),
                if ghosts.len() == 1 { "" } else { "s" },
                format_duration_min(mins),
                events,
                if events == 1 { "" } else { "s" },
            ));
        }
        let hstyle = if date == today {
            theme.accent_style().add_modifier(Modifier::BOLD)
        } else {
            theme.base_style().add_modifier(Modifier::BOLD)
        };
        lines.push((Line::from(Span::styled(header, hstyle)), None));
        for (i, b) in ghosts {
            let s = local_minute_of_day(b.interval.start, tz);
            let e = local_minute_of_day(b.interval.end, tz);
            let style = if i == state.selected {
                theme.reversed_accent_style()
            } else {
                theme.accent_style().add_modifier(Modifier::ITALIC)
            };
            let text = format!(
                "  {}{} {}-{} {} {}",
                g.ghost,
                g.ghost,
                hm(s),
                hm(e),
                model.display_text(&b.title),
                ghost_flags(b, g.warn)
            );
            lines.push((Line::from(Span::styled(text, style)), Some(i)));
        }
    }
    let visible = usize::from(area.height);
    let sel_line = lines
        .iter()
        .position(|(_, i)| *i == Some(state.selected))
        .unwrap_or(0);
    let first = sel_line
        .saturating_sub(visible / 3)
        .min(lines.len().saturating_sub(visible));
    let shown: Vec<Line<'static>> = lines
        .into_iter()
        .skip(first)
        .take(visible)
        .map(|(l, _)| l)
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
}

fn events_on(model: &Model, date: Date) -> usize {
    let Ok(day) = day_bounds(date, &model.calendar.tz) else {
        return 0;
    };
    model
        .calendar
        .data
        .events
        .iter()
        .filter(|e| e.status != EventStatus::Cancelled && e.visible)
        .filter(|e| {
            if e.all_day {
                all_day_covers(e.start, e.end, &model.calendar.tz, date)
            } else {
                Interval::new(e.start, e.end).is_ok_and(|iv| iv.overlaps(&day))
            }
        })
        .count()
}

/// Unplaced drawer: selected ghost details, focus-cap usage, and reasoned unplaced tasks.
fn render_drawer(frame: &mut Frame<'_>, model: &Model, state: &ProposalState, area: Rect) {
    let g = pglyphs(model.glyphs.icon_set);
    let theme = &model.theme;
    let tz = &model.calendar.tz;
    let sep = model.glyphs.sep_dot();
    let mut lines: Vec<Line<'static>> = Vec::new();

    for u in &state.proposal.unplaced {
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", g.unplaced), theme.warn_style()),
            Span::styled(
                format!("#{} {}", u.display_id.get(), model.display_text(&u.title)),
                theme.base_style(),
            ),
        ]));
        let mut reason = u.reason.to_string();
        if model.glyphs.icon_set == IconSet::Ascii {
            reason = reason.replace('\u{2014}', "-");
        }
        lines.push(Line::from(Span::styled(
            format!("  {reason}"),
            theme.muted_style(),
        )));
    }
    if state.proposal.unplaced.is_empty() {
        lines.push(Line::from(Span::styled(
            "Every candidate fits.",
            theme.ok_style(),
        )));
    }

    if let Some(b) = state.selected_block() {
        let s = local_minute_of_day(b.interval.start, tz);
        let e = local_minute_of_day(b.interval.end, tz);
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("Selected ", theme.muted_style()),
            Span::styled(
                format!("#{} {}", b.display_id.get(), model.display_text(&b.title)),
                theme.accent_style(),
            ),
        ]));
        lines.push(Line::from(Span::styled(
            format!(
                "  {} {}-{} {sep} {}",
                b.date.strftime("%a %d"),
                hm(s),
                hm(e),
                ghost_flags(b, g.warn)
            ),
            theme.base_style(),
        )));
    }

    let loads: Vec<_> = state
        .proposal
        .load
        .iter()
        .filter(|l| state.mode == ProposalSpanMode::Day || l.proposed_min > 0)
        .collect();
    if !loads.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Focus cap",
            theme.muted_style().add_modifier(Modifier::BOLD),
        )));
        for l in loads {
            let used = l.existing_min + l.proposed_min;
            let day = if state.mode == ProposalSpanMode::Day {
                String::new()
            } else {
                format!("{} ", l.date.strftime("%a %d"))
            };
            let style = if used >= l.cap_min {
                theme.warn_style()
            } else {
                theme.base_style()
            };
            lines.push(Line::from(Span::styled(
                format!(
                    "  {day}{} {} / {}",
                    l.workspace,
                    format_duration_min(used),
                    format_duration_min(l.cap_min)
                ),
                style,
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

/// Proposal bar: mode badge, totals, and key hints (compact form when narrow).
#[must_use]
pub fn proposal_bar(model: &Model, state: &ProposalState, width: u16) -> Line<'static> {
    let theme = &model.theme;
    let sep = model.glyphs.sep_dot();
    let n = state.proposal.blocks.len();
    let totals = format!(
        " {} {sep} {n} block{} {sep} {} ",
        state.mode.label(),
        if n == 1 { "" } else { "s" },
        format_duration_min(state.proposal.total_min())
    );
    let toggle = if state.mode == ProposalSpanMode::Day {
        "week"
    } else {
        "day"
    };
    let full = format!(
        " j/k select {sep} enter accept {sep} x reject {sep} w {toggle} {sep} r AI {sep} esc cancel"
    );
    let medium =
        format!(" j/k {sep} enter accept {sep} x reject {sep} w {toggle} {sep} r AI {sep} esc");
    let compact = format!(" j/k {sep} enter {sep} x {sep} w {toggle} {sep} r AI {sep} esc");
    let badge = " PROPOSAL ";
    let used = badge.chars().count() + totals.chars().count();
    let minimal = format!(" j/k {sep} enter {sep} x {sep} w {sep} r {sep} esc");
    let hints = [full, medium, compact]
        .into_iter()
        .find(|h| used + h.chars().count() <= usize::from(width))
        .unwrap_or(minimal);
    Line::from(vec![
        Span::styled(badge, theme.reversed_accent_style()),
        Span::styled(totals, theme.accent_style()),
        Span::styled(hints, theme.muted_style()),
    ])
}
