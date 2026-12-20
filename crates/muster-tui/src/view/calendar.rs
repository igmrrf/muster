//! Calendar screen (`5`): 3-day, Week (7 cols, 30-min rows, all-day lane, due flags),
//! Month (dots + counts, `enter` drills into the day), and Year heatmap (SPEC §8.1).

use jiff::civil::{Date, date};
use muster_core::timeblock::{format_duration_min, local_minute_of_day};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::calendar_state::{CalendarView, add_days, heat_level, week_start};
use crate::model::Model;
use crate::view::Breakpoint;
use crate::view::screens::panel_block;
use crate::view::timeline::{GridOptions, cal_glyphs, render_time_grid};

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str, width: u16, style: Style) {
    if width > 0 {
        buf.set_stringn(x, y, text, usize::from(width), style);
    }
}

/// Render the Calendar screen.
pub fn render_calendar(frame: &mut Frame<'_>, model: &Model, area: Rect, _bp: Breakpoint) {
    model.calendar.hit.borrow_mut().clear();
    let view = model.calendar.view;
    let block = panel_block(
        model,
        format!("Calendar {} {}", model.glyphs.sep_dot(), view.label()),
        true,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 3 || inner.width < 20 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    frame.render_widget(Paragraph::new(period_line(model, rows[0].width)), rows[0]);
    match view {
        CalendarView::ThreeDay | CalendarView::Week => {
            let dates = model.calendar_grid_dates();
            render_time_grid(
                frame,
                model,
                rows[1],
                &dates,
                GridOptions {
                    header: true,
                    all_day_lane: view == CalendarView::Week,
                    flags: true,
                    focused: true,
                },
            );
        }
        CalendarView::Month => render_month(frame, model, rows[1]),
        CalendarView::Year => render_year(frame, model, rows[1]),
    }
    frame.render_widget(
        Paragraph::new(calendar_footer(model, rows[2].width)).style(model.theme.surface_style()),
        rows[2],
    );
}

/// Period label plus key hints. The `m move` / `+/- resize` hints (also shown in the
/// selected-block footer) are left out when the whole line does not fit `width`, so a narrow
/// terminal never shows a hint cut mid-word (P-127).
fn period_line(model: &Model, width: u16) -> Line<'static> {
    let theme = &model.theme;
    let cg = cal_glyphs(model.glyphs.icon_set);
    let cursor = model.calendar_cursor_date();
    let label = match model.calendar.view {
        CalendarView::ThreeDay | CalendarView::Week => {
            let dates = model.calendar_grid_dates();
            let (a, b) = (dates[0], dates[dates.len() - 1]);
            format!(
                "{} {} {}",
                a.strftime("%a %d %b"),
                cg.dash,
                b.strftime("%a %d %b %Y")
            )
        }
        CalendarView::Month => cursor.strftime("%B %Y").to_string(),
        CalendarView::Year => cursor.strftime("%Y").to_string(),
    };
    let sep = model.glyphs.sep_dot();
    let editable = model
        .selected_block_summary()
        .is_none_or(|(b, _)| !b.read_only);
    let edit_hints = if editable {
        format!(" {sep} m move {sep} +/- resize")
    } else {
        String::new()
    };
    let head = format!(" {label} ");
    let base = format!(
        " v {} {sep} [ ] period {sep} T today {sep} a add",
        model.calendar.view.next().label()
    );
    let fits = |text: &str| Line::from(format!("{head}{text}")).width() <= usize::from(width);
    let hints = if fits(&format!("{base}{edit_hints}")) {
        format!("{base}{edit_hints}")
    } else {
        base
    };
    Line::from(vec![
        Span::styled(head, theme.accent_style()),
        Span::styled(hints, theme.muted_style()),
    ])
}

fn calendar_footer(model: &Model, width: u16) -> Line<'static> {
    let theme = &model.theme;
    let sep = format!(" {} ", model.glyphs.sep_dot());
    if model.calendar.moving.is_some() {
        return crate::view::today::today_footer_line(model, u16::MAX);
    }
    let cursor = model.calendar_cursor_date();
    match model.calendar.view {
        CalendarView::ThreeDay | CalendarView::Week => {
            if let Some((b, label)) = model.selected_block_summary() {
                let mut spans = vec![
                    Span::styled(" ", theme.base_style()),
                    Span::styled(model.display_text(&b.title), theme.accent_style()),
                    Span::styled(format!(" {label}"), theme.base_style()),
                ];
                // Key hints, each added only while the whole hint fits (P-126, P-127): a
                // narrow footer drops trailing hints instead of cutting one mid-word.
                let mut hints: Vec<String> = Vec::new();
                // P-126: `c` cycles the blocks that share the cursor slot.
                let overlaps = model.blocks_at_cursor().len();
                if overlaps > 1 {
                    hints.push(format!(
                        "c next {}/{overlaps}",
                        model.calendar.pick % overlaps + 1
                    ));
                }
                if b.meet_url.is_some() {
                    hints.push("o join".to_owned());
                }
                // Read-only events (ICS, read-only calendars, others' invites) cannot be moved
                // or resized: no hint for keys that would only be refused (ticket 28 P-67).
                if b.read_only {
                    hints.push("read-only".to_owned());
                } else {
                    hints.push("m move".to_owned());
                    hints.push("+/- resize".to_owned());
                }
                hints.push("u undo".to_owned());
                let mut used = Line::from(spans.clone()).width();
                for hint in hints {
                    let text = format!("{sep}{hint}");
                    let w = Line::from(text.as_str()).width();
                    if used + w > usize::from(width) {
                        break;
                    }
                    used += w;
                    spans.push(Span::styled(text, theme.muted_style()));
                }
                Line::from(spans)
            } else {
                let (_, minute) = model.timeline_cursor();
                Line::from(Span::styled(
                    format!(
                        " {} {:02}:{:02}{sep}a add block here{sep}hjkl move cursor",
                        cursor.strftime("%a %d %b"),
                        minute / 60,
                        minute % 60
                    ),
                    theme.muted_style(),
                ))
            }
        }
        CalendarView::Month => {
            let (ev, tasks) = model.day_counts(cursor);
            Line::from(Span::styled(
                format!(
                    " {}: {ev} event(s), {tasks} task(s){sep}enter open day{sep}hjkl move",
                    cursor.strftime("%a %d %b")
                ),
                theme.muted_style(),
            ))
        }
        CalendarView::Year => {
            let heat = model.year_heat(cursor.year());
            let (done, focus) = heat.get(&cursor).copied().unwrap_or((0, 0));
            let total_done: u32 = heat.values().map(|v| v.0).sum();
            let total_focus: i64 = heat.values().map(|v| v.1).sum();
            Line::from(Span::styled(
                format!(
                    " {}: {done} done, {} focus{sep}{}: {total_done} done, {} focus{sep}enter month",
                    cursor.strftime("%a %d %b"),
                    format_duration_min(focus),
                    cursor.year(),
                    format_duration_min(total_focus)
                ),
                theme.muted_style(),
            ))
        }
    }
}

fn render_month(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let theme = &model.theme;
    let cg = cal_glyphs(model.glyphs.icon_set);
    let cursor = model.calendar_cursor_date();
    let today = model.cal_today();
    let first = cursor.first_of_month();
    let last = cursor.last_of_month();
    let grid_start = week_start(first);
    let weeks = i64::from((last.since(grid_start).map_or(0, |s| s.get_days()) / 7) + 1);
    if area.height < 2 || area.width < 14 {
        return;
    }
    let cell_w = area.width / 7;
    let cell_h = ((area.height - 1) / u16::try_from(weeks).unwrap_or(6)).max(1);
    let buf = frame.buffer_mut();
    for (i, name) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        .iter()
        .enumerate()
    {
        let x = area.x + cell_w * u16::try_from(i).unwrap_or(0);
        put(
            buf,
            x + 1,
            area.y,
            name,
            cell_w.saturating_sub(1),
            theme.muted_style().add_modifier(Modifier::BOLD),
        );
    }
    let mut cells = Vec::new();
    for wk in 0..weeks {
        for wd in 0..7i64 {
            let d = add_days(grid_start, wk * 7 + wd);
            let x = area.x + cell_w * u16::try_from(wd).unwrap_or(0);
            let y = area.y + 1 + cell_h * u16::try_from(wk).unwrap_or(0);
            if y >= area.bottom() {
                continue;
            }
            let h = cell_h.min(area.bottom() - y);
            let rect = Rect::new(x, y, cell_w, h);
            cells.push((rect, d));
            for r in 0..h {
                put(buf, x, y + r, cg.col_sep, 1, theme.muted_style());
            }
            let in_month = d.month() == cursor.month();
            let num_style = if d == cursor {
                theme.reversed_accent_style()
            } else if d == today {
                theme.accent_style()
            } else if in_month {
                theme.base_style()
            } else {
                theme.muted_style().add_modifier(Modifier::DIM)
            };
            let (ev, tasks) = model.day_counts(d);
            let mut counts = String::new();
            if ev > 0 {
                counts.push_str(&format!("{}{ev}", cg.dot_event));
            }
            if tasks > 0 {
                if !counts.is_empty() {
                    counts.push(' ');
                }
                counts.push_str(&format!("{}{tasks}", cg.dot_task));
            }
            let num = format!("{:>2}", d.day());
            put(buf, x + 1, y, &num, cell_w.saturating_sub(1), num_style);
            if !counts.is_empty() {
                let count_style = if in_month {
                    theme.info_style()
                } else {
                    theme.muted_style()
                };
                if h >= 2 {
                    put(
                        buf,
                        x + 1,
                        y + 1,
                        &counts,
                        cell_w.saturating_sub(1),
                        count_style,
                    );
                } else {
                    put(
                        buf,
                        x + 4,
                        y,
                        &counts,
                        cell_w.saturating_sub(4),
                        count_style,
                    );
                }
            }
            // Event titles on taller cells.
            if h >= 3 && in_month {
                let (blocks, all_day) = model.blocks_for_day(d);
                let titles: Vec<String> = all_day
                    .iter()
                    .map(|a| a.title.clone())
                    .chain(blocks.iter().map(|b| {
                        let m = local_minute_of_day(b.clipped.start, &model.calendar.tz);
                        format!("{:02}:{:02} {}", m / 60, m % 60, b.title)
                    }))
                    .collect();
                for (k, t) in titles.iter().take(usize::from(h - 2)).enumerate() {
                    put(
                        buf,
                        x + 1,
                        y + 2 + u16::try_from(k).unwrap_or(0),
                        &model.display_text(t),
                        cell_w.saturating_sub(1),
                        theme.muted_style(),
                    );
                }
            }
        }
    }
    model.calendar.hit.borrow_mut().cells.extend(cells);
}

fn render_year(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let theme = &model.theme;
    let cg = cal_glyphs(model.glyphs.icon_set);
    let cursor = model.calendar_cursor_date();
    let today = model.cal_today();
    let year = cursor.year();
    let Ok(jan1) = Date::new(year, 1, 1) else {
        return;
    };
    let dec31 = date(year, 12, 31);
    let start = week_start(jan1);
    let weeks = i64::from(dec31.since(start).map_or(0, |s| s.get_days()) / 7) + 1;
    const LABEL: u16 = 4;
    if area.width <= LABEL || area.height < 9 {
        return;
    }
    let avail = i64::from(area.width - LABEL);
    let cell_w: u16 = if avail >= weeks * 2 { 2 } else { 1 };
    let heat = model.year_heat(year);
    let buf = frame.buffer_mut();

    // Month labels.
    let mut last_label_end = 0u16;
    for m in 1..=12i8 {
        let Ok(d) = Date::new(year, m, 1) else {
            continue;
        };
        let col = d.since(start).map_or(0, |s| s.get_days()) / 7;
        let x = area.x + LABEL + cell_w * u16::try_from(col).unwrap_or(0);
        if x >= last_label_end && x + 3 <= area.right() {
            put(
                buf,
                x,
                area.y,
                &d.strftime("%b").to_string(),
                3,
                theme.muted_style(),
            );
            last_label_end = x + 4;
        }
    }
    for (r, name) in ["Mon", "", "Wed", "", "Fri", "", "Sun"].iter().enumerate() {
        put(
            buf,
            area.x,
            area.y + 1 + u16::try_from(r).unwrap_or(0),
            name,
            LABEL,
            theme.muted_style(),
        );
    }
    let mut cells = Vec::new();
    for wk in 0..weeks {
        let x = area.x + LABEL + cell_w * u16::try_from(wk).unwrap_or(0);
        if x + cell_w > area.right() {
            break;
        }
        for wd in 0..7i64 {
            let d = add_days(start, wk * 7 + wd);
            if d.year() != year {
                continue;
            }
            let y = area.y + 1 + u16::try_from(wd).unwrap_or(0);
            let (done, focus) = heat.get(&d).copied().unwrap_or((0, 0));
            let level = usize::from(heat_level(done, focus));
            let style = if d == cursor {
                theme.reversed_accent_style()
            } else if level == 0 {
                theme.muted_style()
            } else if d == today {
                theme.accent_style()
            } else {
                theme.ok_style()
            };
            let glyph = cg.heat[level].repeat(usize::from(cell_w));
            put(buf, x, y, &glyph, cell_w, style);
            cells.push((Rect::new(x, y, cell_w, 1), d));
        }
    }
    // Legend.
    let ly = area.y + 9;
    if ly < area.bottom() {
        let legend = format!(
            "Less {} {} {} {} {} More   (completed tasks + focus hours per day)",
            cg.heat[0], cg.heat[1], cg.heat[2], cg.heat[3], cg.heat[4]
        );
        put(
            buf,
            area.x + LABEL,
            ly,
            &legend,
            area.width - LABEL,
            theme.muted_style(),
        );
    }
    model.calendar.hit.borrow_mut().cells.extend(cells);
}
