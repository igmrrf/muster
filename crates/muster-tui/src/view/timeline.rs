//! Shared time-grid renderers for the Today timeline (Day) and Calendar 3-day / Week views,
//! plus the cockpit horizontal Today timeline (SPEC §6.3, §8.1, §12.1).

use jiff::civil::Date;
use muster_core::WorkspaceId;
use muster_core::config::{IconSet, UiPreset};
use muster_core::timeblock::{format_duration_min, local_minute_of_day};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::calendar_state::{DAY_MINUTES, HitColumn, ROW_MINUTES, TimelineBlock, floor_row};
use crate::model::Model;

/// Calendar glyphs with an ASCII fallback (`icons = "ascii"` emits only ASCII).
#[derive(Debug, Clone, Copy)]
pub struct CalGlyphs {
    pub event: &'static str,
    pub task: &'static str,
    pub now: &'static str,
    pub cursor: &'static str,
    pub flag: &'static str,
    pub dot_event: &'static str,
    pub dot_task: &'static str,
    pub col_sep: &'static str,
    pub heat: [&'static str; 5],
    pub dash: &'static str,
}

#[must_use]
pub const fn cal_glyphs(set: IconSet) -> CalGlyphs {
    match set {
        IconSet::Ascii => CalGlyphs {
            event: "#",
            task: ":",
            now: "-",
            cursor: ">",
            flag: "!",
            dot_event: "*",
            dot_task: "o",
            col_sep: "|",
            heat: [".", "-", "+", "*", "#"],
            dash: "-",
        },
        IconSet::Nerd | IconSet::Unicode => CalGlyphs {
            event: "\u{2587}",  // ▇
            task: "\u{2591}",   // ░
            now: "\u{2500}",    // ─
            cursor: "\u{25b8}", // ▸
            flag: "\u{2691}",   // ⚑
            dot_event: "\u{25cf}",
            dot_task: "\u{25cb}",
            col_sep: "\u{2502}",
            heat: ["\u{b7}", "\u{2591}", "\u{2592}", "\u{2593}", "\u{2588}"],
            dash: "\u{2013}",
        },
    }
}

/// Workspace accent colour style (falls back to the theme accent).
#[must_use]
pub fn workspace_style(model: &Model, ws: WorkspaceId) -> Style {
    let raw = model
        .workspaces
        .iter()
        .find(|w| w.id == ws)
        .and_then(|w| w.color.as_deref());
    let color = model.theme.resolve_color(raw, model.theme.tokens.accent);
    if model.theme.capability == crate::theme::ColorCapability::NoColor {
        Style::default()
    } else {
        Style::default().fg(color)
    }
}

fn block_styles(model: &Model, b: &TimelineBlock, selected: bool) -> (Style, Style) {
    if selected || b.ghost {
        let s = model.theme.reversed_accent_style();
        return (s, s);
    }
    if b.dimmed {
        let s = model.theme.muted_style().add_modifier(Modifier::DIM);
        return (s, s);
    }
    let glyph = workspace_style(model, b.workspace_id);
    let text = match model.preset {
        // Calendar-style tinted blocks on `rail`.
        UiPreset::Rail => model.theme.surface_style(),
        UiPreset::Bento | UiPreset::Cockpit => model.theme.base_style(),
    };
    let text = if b.status == Some(muster_core::TaskStatus::Done) {
        text.add_modifier(Modifier::CROSSED_OUT)
    } else {
        text
    };
    (glyph.patch(text_bg(text)), text)
}

fn text_bg(s: Style) -> Style {
    match s.bg {
        Some(bg) => Style::default().bg(bg),
        None => Style::default(),
    }
}

/// Short title suffix: meeting marker for events, duration for task blocks.
fn block_suffix(b: &TimelineBlock) -> String {
    if b.is_event() {
        if b.meet_url.is_some() {
            " (Meet)".to_owned()
        } else {
            String::new()
        }
    } else {
        format!(" ~{}", format_duration_min(b.interval.duration_min()))
    }
}

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str, width: u16, style: Style) {
    if width == 0 {
        return;
    }
    buf.set_stringn(x, y, text, usize::from(width), style);
}

fn fill(buf: &mut Buffer, x: u16, y: u16, width: u16, glyph: &str, style: Style) {
    if width == 0 {
        return;
    }
    put(buf, x, y, &glyph.repeat(usize::from(width)), width, style);
}

/// Options for [`render_time_grid`].
#[derive(Debug, Clone, Copy)]
pub struct GridOptions {
    /// Draw a day-header row (multi-day views).
    pub header: bool,
    /// Always reserve the all-day lane (Week view); otherwise only when needed.
    pub all_day_lane: bool,
    /// Show due-only task flags in the day header (Week view, §8.1).
    pub flags: bool,
    /// Timeline has keyboard focus (cursor marker + selected block highlight).
    pub focused: bool,
}

/// First visible wall-clock minute so the cursor row stays on screen.
#[must_use]
pub fn first_visible_minute(cursor_minute: i64, rows: i64) -> i64 {
    let total = DAY_MINUTES / ROW_MINUTES;
    if rows >= total {
        return 0;
    }
    let cursor_row = floor_row(cursor_minute) / ROW_MINUTES;
    // Keep up to 3 h of context above the cursor row.
    let first = (cursor_row - (rows / 3).min(6)).clamp(0, total - rows);
    first * ROW_MINUTES
}

/// Render a vertical time grid (30-min rows) for `dates` side by side.
#[allow(clippy::too_many_lines)]
pub fn render_time_grid(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    dates: &[Date],
    opts: GridOptions,
) {
    const GUTTER: u16 = 6;
    if dates.is_empty() || area.width < GUTTER + 4 || area.height < 2 {
        return;
    }
    let cg = cal_glyphs(model.glyphs.icon_set);
    let theme = &model.theme;
    let tz = &model.calendar.tz;
    let today = model.cal_today();
    let (cursor_date, cursor_minute) = model.timeline_cursor();
    let selected = if opts.focused {
        model.selected_block().map(|b| b.block_ref)
    } else {
        None
    };
    let n = u16::try_from(dates.len()).unwrap_or(1);
    let col_w = (area.width - GUTTER) / n;
    if col_w == 0 {
        return;
    }
    let multi = dates.len() > 1;

    let day_data: Vec<_> = dates.iter().map(|d| model.blocks_for_day(*d)).collect();
    let mut y = area.y;
    let buf = frame.buffer_mut();

    let col_x = |i: usize| area.x + GUTTER + col_w * u16::try_from(i).unwrap_or(0);
    let col_width = |i: usize| {
        if i + 1 == dates.len() {
            area.width - GUTTER - col_w * u16::try_from(i).unwrap_or(0)
        } else {
            col_w
        }
    };
    // Content area of a column (multi-day columns start with a separator).
    let content = |i: usize| {
        let x = col_x(i);
        let w = col_width(i);
        if multi {
            (x + 1, w.saturating_sub(1))
        } else {
            (x, w)
        }
    };

    // Day header row.
    if opts.header {
        for (i, date) in dates.iter().enumerate() {
            let (x, w) = content(i);
            if multi {
                put(buf, col_x(i), y, cg.col_sep, 1, theme.muted_style());
            }
            let mut label = if col_w.saturating_sub(u16::from(multi)) >= 10 {
                date.strftime("%a %d").to_string()
            } else {
                date.strftime("%d").to_string()
            };
            if opts.flags {
                let due = model.due_only_tasks_on(*date).len();
                if due > 0 {
                    label.push_str(&format!(" {}{due}", cg.flag));
                }
            }
            let style = if *date == cursor_date && opts.focused {
                theme.reversed_accent_style()
            } else if *date == today {
                theme.accent_style()
            } else {
                theme.muted_style().add_modifier(Modifier::BOLD)
            };
            put(buf, x, y, &label, w, style);
        }
        y += 1;
    }

    // All-day lane.
    let any_all_day = day_data.iter().any(|(_, a)| !a.is_empty());
    if (opts.all_day_lane || any_all_day) && y < area.bottom() {
        put(buf, area.x, y, "allday", GUTTER, theme.muted_style());
        for (i, (_, items)) in day_data.iter().enumerate() {
            let (x, w) = content(i);
            if multi {
                put(buf, col_x(i), y, cg.col_sep, 1, theme.muted_style());
            }
            if items.is_empty() {
                continue;
            }
            let text = items
                .iter()
                .map(|a| model.display_text(&a.title))
                .collect::<Vec<_>>()
                .join(", ");
            let style = if items.iter().all(|a| a.dimmed) {
                theme.muted_style().add_modifier(Modifier::DIM)
            } else {
                workspace_style(model, items[0].workspace_id)
            };
            put(
                buf,
                x,
                y,
                &format!("{}{} {text}", cg.event, cg.event),
                w,
                style,
            );
        }
        y += 1;
    }

    if y >= area.bottom() {
        return;
    }
    let rows = i64::from(area.bottom() - y);
    let total_rows = DAY_MINUTES / ROW_MINUTES;
    let first = model.calendar.drag_first_minute(false).map_or_else(
        || first_visible_minute(cursor_minute, rows),
        // Keep the grid where it was at mouse-down while a drag is active.
        |m| m.clamp(0, (total_rows - rows).max(0) * ROW_MINUTES),
    );
    let visible_rows = rows.min((DAY_MINUTES - first) / ROW_MINUTES);
    let now_ts = model.now_timestamp();
    let now_min = local_minute_of_day(now_ts, tz);

    // Gutter labels + column separators.
    for r in 0..visible_rows {
        let m = first + r * ROW_MINUTES;
        let ry = y + u16::try_from(r).unwrap_or(0);
        let is_cursor_row = opts.focused && floor_row(cursor_minute) == m;
        let label = format!("{:02}:{:02}", m / 60, m % 60);
        let style = if is_cursor_row {
            theme.reversed_accent_style()
        } else if m % 60 == 0 {
            theme.base_style()
        } else {
            theme.muted_style()
        };
        put(buf, area.x, ry, &label, 5, style);
        if is_cursor_row {
            put(buf, area.x + 5, ry, cg.cursor, 1, theme.accent_style());
        }
        if multi {
            for i in 0..dates.len() {
                put(buf, col_x(i), ry, cg.col_sep, 1, theme.muted_style());
            }
        }
    }

    for (i, date) in dates.iter().enumerate() {
        let (cx, cw) = content(i);
        if cw == 0 {
            continue;
        }
        let grid_rect = Rect::new(cx, y, cw, u16::try_from(visible_rows).unwrap_or(0));
        model.calendar.hit.borrow_mut().columns.push(HitColumn {
            date: *date,
            area: grid_rect,
            first_minute: first,
            minutes_per_row: ROW_MINUTES,
            horizontal: false,
        });

        // Cursor slot highlight.
        if opts.focused && *date == cursor_date {
            let r = (floor_row(cursor_minute) - first) / ROW_MINUTES;
            if (0..visible_rows).contains(&r) {
                fill(
                    buf,
                    cx,
                    y + u16::try_from(r).unwrap_or(0),
                    cw,
                    " ",
                    theme.selected_style(),
                );
            }
        }

        // `── now ──` line.
        if *date == today {
            let r = (now_min - first).div_euclid(ROW_MINUTES);
            if (0..visible_rows).contains(&r) {
                let ry = y + u16::try_from(r).unwrap_or(0);
                let mut line = format!("{}{} now ", cg.now, cg.now);
                line.push_str(&cg.now.repeat(usize::from(cw)));
                put(buf, cx, ry, &line, cw, theme.danger_style());
            }
        }

        let (blocks, _) = &day_data[i];
        let mut drawn = Vec::new();
        for b in blocks {
            let (s, e) = model.block_minutes(b, *date);
            let r0 = (s - first).div_euclid(ROW_MINUTES);
            let r1 = (e - first + ROW_MINUTES - 1).div_euclid(ROW_MINUTES);
            let (v0, v1) = (r0.max(0), r1.min(visible_rows));
            if v0 >= v1 {
                continue;
            }
            let cols = u16::try_from(b.lane.columns.max(1)).unwrap_or(1);
            let col = u16::try_from(b.lane.column).unwrap_or(0);
            let lw = (cw / cols).max(1);
            let bx = cx + (col * lw).min(cw.saturating_sub(1));
            let bw = if col + 1 == cols {
                cw.saturating_sub(col * lw)
            } else {
                lw.min(cw.saturating_sub(col * lw))
            };
            if bw == 0 {
                continue;
            }
            let is_selected = selected == Some(b.block_ref);
            let (gstyle, tstyle) = block_styles(model, b, is_selected);
            let glyph = if b.is_event() { cg.event } else { cg.task };
            let gw = bw.min(2);
            let title = format!("{}{}", model.display_text(&b.title), block_suffix(b));
            let height = v1 - v0;
            let bento_card = model.preset == UiPreset::Bento && height >= 3 && bw >= 6;
            for r in v0..v1 {
                let ry = y + u16::try_from(r).unwrap_or(0);
                if bento_card {
                    let set = model.glyphs.rounded_borders();
                    let inner = bw - 2;
                    let line = if r == v0 {
                        let mut t = format!("{}{} ", set.top_left, glyph);
                        t.push_str(&title);
                        t.push(' ');
                        t.push_str(&set.horizontal_top.repeat(usize::from(bw)));
                        t
                    } else if r + 1 == v1 {
                        format!(
                            "{}{}{}",
                            set.bottom_left,
                            set.horizontal_bottom.repeat(usize::from(inner)),
                            set.bottom_right
                        )
                    } else {
                        format!(
                            "{}{}{}",
                            set.vertical_left,
                            " ".repeat(usize::from(inner)),
                            set.vertical_right
                        )
                    };
                    put(buf, bx, ry, &line, bw, tstyle);
                    if r == v0 {
                        put(buf, bx + bw - 1, ry, set.top_right, 1, tstyle);
                        put(buf, bx + 1, ry, glyph, 1, gstyle);
                    }
                    continue;
                }
                fill(buf, bx, ry, bw, " ", tstyle);
                fill(buf, bx, ry, gw, glyph, gstyle);
                if r == v0 && bw > 3 {
                    put(buf, bx + 3, ry, &title, bw - 3, tstyle);
                }
            }
            drawn.push((
                Rect::new(
                    bx,
                    y + u16::try_from(v0).unwrap_or(0),
                    bw,
                    u16::try_from(v1 - v0).unwrap_or(1),
                ),
                b.block_ref,
            ));
        }
        model.calendar.hit.borrow_mut().blocks.extend(drawn);

        // Empty-day hint on the last row.
        if blocks.is_empty() && !multi && visible_rows > 2 {
            let ry = y + u16::try_from(visible_rows - 1).unwrap_or(0);
            put(
                buf,
                cx,
                ry,
                "No events - a add block, tab timeline",
                cw,
                theme.muted_style(),
            );
        }
    }
}

/// Cockpit horizontal Today timeline: time runs left-to-right, overlaps stack as lanes.
#[allow(clippy::too_many_lines)]
pub fn render_horizontal_day(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    date: Date,
    focused: bool,
) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let cg = cal_glyphs(model.glyphs.icon_set);
    let theme = &model.theme;
    let tz = &model.calendar.tz;
    let (blocks, all_day) = model.blocks_for_day(date);
    let (_, cursor_minute) = model.timeline_cursor();
    let selected = if focused {
        model.selected_block().map(|b| b.block_ref)
    } else {
        None
    };
    let w = i64::from(area.width);
    // Smallest of 5 / 10 / 15 minutes per cell that still shows >= 9 h.
    let mpc: i64 = [5, 10, 15]
        .into_iter()
        .find(|m| w * m >= 9 * 60)
        .unwrap_or(15);
    let span = (w * mpc).min(DAY_MINUTES);
    let start = if span >= DAY_MINUTES {
        0
    } else if let Some(m) = model.calendar.drag_first_minute(true) {
        // Keep the timeline where it was at mouse-down while a drag is active.
        m.clamp(0, DAY_MINUTES - span)
    } else {
        let s = (cursor_minute - span / 3).clamp(0, DAY_MINUTES - span);
        s - s.rem_euclid(60)
    };
    let col_of = |m: i64| (m - start).div_euclid(mpc);
    let buf = frame.buffer_mut();
    let mut y = area.y;

    // Axis row with hour labels.
    let mut h = start / 60;
    while h * 60 < start + span {
        let c = col_of(h * 60);
        if (0..w - 1).contains(&c) {
            let x = area.x + u16::try_from(c).unwrap_or(0);
            let style = if h * 60 == floor_row(cursor_minute) - floor_row(cursor_minute) % 60 {
                theme.accent_style()
            } else {
                theme.muted_style()
            };
            put(buf, x, y, &format!("{h:02}"), 2, style);
        }
        h += 1;
    }
    y += 1;

    if !all_day.is_empty() && y < area.bottom() {
        let text = all_day
            .iter()
            .map(|a| model.display_text(&a.title))
            .collect::<Vec<_>>()
            .join(", ");
        put(
            buf,
            area.x,
            y,
            &format!("{} all-day: {text}", cg.event),
            area.width,
            theme.muted_style(),
        );
        y += 1;
    }

    let lanes = u16::try_from(
        blocks
            .iter()
            .map(|b| b.lane.columns)
            .max()
            .unwrap_or(1)
            .max(1),
    )
    .unwrap_or(1);
    let lane_rows = lanes.min(area.bottom().saturating_sub(y + 1)).max(1);
    let lanes_rect = Rect::new(area.x, y, area.width, lane_rows.min(area.bottom() - y));
    model.calendar.hit.borrow_mut().columns.push(HitColumn {
        date,
        area: lanes_rect,
        first_minute: start,
        minutes_per_row: mpc,
        horizontal: true,
    });

    // `now` marker.
    if date == model.cal_today() {
        let c = col_of(local_minute_of_day(model.now_timestamp(), tz));
        if (0..w).contains(&c) {
            let x = area.x + u16::try_from(c).unwrap_or(0);
            for r in 0..lanes_rect.height {
                put(buf, x, y + r, cg.col_sep, 1, theme.danger_style());
            }
        }
    }

    let mut drawn = Vec::new();
    for b in &blocks {
        let lane = u16::try_from(b.lane.column).unwrap_or(0);
        if lane >= lanes_rect.height {
            continue;
        }
        let (s, e) = model.block_minutes(b, date);
        let c0 = col_of(s).max(0);
        let c1 = ((e - start + mpc - 1).div_euclid(mpc)).min(w);
        if c0 >= c1 {
            continue;
        }
        let x = area.x + u16::try_from(c0).unwrap_or(0);
        let bw = u16::try_from(c1 - c0).unwrap_or(1);
        let ry = y + lane;
        let (gstyle, tstyle) = block_styles(model, b, selected == Some(b.block_ref));
        let glyph = if b.is_event() { cg.event } else { cg.task };
        fill(buf, x, ry, bw, glyph, gstyle);
        if bw > 2 {
            put(
                buf,
                x + 1,
                ry,
                &model.display_text(&b.title),
                bw - 1,
                tstyle,
            );
        }
        drawn.push((Rect::new(x, ry, bw, 1), b.block_ref));
    }
    model.calendar.hit.borrow_mut().blocks.extend(drawn);

    // Cursor row.
    let cy = y + lanes_rect.height;
    if focused && cy < area.bottom() {
        let c = col_of(cursor_minute);
        if (0..w).contains(&c) {
            let x = area.x + u16::try_from(c).unwrap_or(0);
            put(
                buf,
                x,
                cy,
                &format!(
                    "{}{:02}:{:02}",
                    if cg.cursor == ">" { "^" } else { "\u{25b2}" },
                    cursor_minute / 60,
                    cursor_minute % 60
                ),
                area.right().saturating_sub(x),
                theme.accent_style(),
            );
        }
    }
    if blocks.is_empty() && cy < area.bottom() && !focused {
        put(
            buf,
            area.x,
            cy,
            "No events - tab timeline, a add block",
            area.width,
            theme.muted_style(),
        );
    }
}
