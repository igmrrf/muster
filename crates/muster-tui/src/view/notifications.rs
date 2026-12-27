//! Notifications modal (`Notifications` in the Command Palette): GitHub notifications +
//! recently fired reminders with `R` refresh.

use jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::keymap::{Action, KeyChord, KeyScope};
use crate::model::{Model, NotificationsState};

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn format_ts(ts: jiff::Timestamp) -> String {
    let z = ts.to_zoned_datetime(TimeZone::system());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        z.year(),
        z.month(),
        z.day(),
        z.hour(),
        z.minute()
    )
}

/// Short age of a GitHub notification's `updated_at` relative to `now` (`now`, `5m ago`,
/// `3h ago`, `2d ago`); older than a week (or in the future) prints the local date.
fn format_age(ts: jiff::Timestamp, now: jiff::Timestamp, tz: &TimeZone) -> String {
    let secs = now.as_second() - ts.as_second();
    match secs {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m ago", secs / 60),
        3_600..86_400 => format!("{}h ago", secs / 3_600),
        86_400..604_800 => format!("{}d ago", secs / 86_400),
        _ => {
            let z = ts.to_zoned_datetime(tz.clone());
            format!("{:04}-{:02}-{:02}", z.year(), z.month(), z.day())
        }
    }
}

/// Fallback label for a fired reminder whose subject no longer exists (deleted task / event).
fn reminder_fallback(kind: &str) -> String {
    match kind {
        "task_due" => "(deleted task)".to_owned(),
        "time_block" => "(deleted time block)".to_owned(),
        "event_start" => "(deleted event)".to_owned(),
        "focus_end" => "Focus session".to_owned(),
        "daily_brief" => "Daily brief".to_owned(),
        "missed_summary" => "Missed reminders".to_owned(),
        other => other.replace('_', " "),
    }
}

/// Short tag for a `notification_log` kind.
fn kind_label(kind: &str) -> &str {
    match kind {
        "task_due" => "due",
        "time_block" => "block",
        "event_start" => "event",
        "focus_end" => "focus",
        "daily_brief" => "brief",
        "missed_summary" => "missed",
        other => other,
    }
}

/// Size of the modal for a terminal `area`.
fn popup_rect(area: Rect) -> Rect {
    let w = area.width.saturating_sub(6).clamp(44, 96);
    let h = area.height.saturating_sub(4).clamp(14, 32);
    centered_rect(area, w, h)
}

/// Rows of the scrolling list (inside the border, above the one-line footer) for `area`.
fn list_height(area: Rect) -> usize {
    usize::from(popup_rect(area).height.saturating_sub(3).max(1))
}

/// Number of lines in the modal's list (one line per row; long rows are clipped, not wrapped,
/// so this matches what is drawn).
fn content_len(model: &Model) -> usize {
    let gh = model.home.runtime.github.notifications.len().max(1);
    let rem = model.fired_reminders.len().max(1);
    // Two section headers plus the blank separator.
    gh + rem + 3
}

/// Largest useful scroll offset for the modal at the model's current viewport, so `j` stops at
/// the last page and `k` moves immediately after an overshoot (AC-A5).
#[must_use]
pub fn max_scroll(model: &Model) -> usize {
    let (w, h) = model.viewport;
    content_len(model).saturating_sub(list_height(Rect::new(0, 0, w, h)))
}

/// Footer hint for the refresh key. `sync` is named only when a GitHub account is configured:
/// without one the key reloads the fired reminders and nothing is synced. `R` always works; a
/// single key bound to refresh in `keys.toml` is shown instead.
fn refresh_hint(model: &Model) -> String {
    let key = model
        .keymap
        .chord_for_action(KeyScope::Global, Action::RefreshNow)
        .filter(|chord| matches!(chord, KeyChord::Single(_)))
        .map_or_else(|| "R".to_owned(), |chord| chord.to_string());
    if model.github_configured() {
        format!("{key} sync & refresh")
    } else {
        format!("{key} refresh")
    }
}

/// Render the centered Notifications modal listing unread GitHub notifications and fired reminders.
pub fn render_notifications(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &NotificationsState,
) {
    let popup = popup_rect(area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(" Notifications ")
        .borders(Borders::ALL)
        .border_set(model.glyphs.plain_borders())
        .style(model.theme.base_style())
        .border_style(model.theme.border_style(true));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let gh = &model.home.runtime.github.notifications;
    lines.push(Line::from(Span::styled(
        format!("GitHub Notifications ({})", gh.len()),
        model.theme.accent_style().add_modifier(Modifier::BOLD),
    )));
    if gh.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No unread GitHub notifications.",
            model.theme.muted_style(),
        )));
    } else {
        let now = jiff::Timestamp::now();
        let tz = TimeZone::system();
        for n in gh {
            let repo = model.display_text(&n.repo);
            let title = model.display_text(&n.title);
            let age = n
                .updated_at
                .map_or_else(|| "-".to_owned(), |t| format_age(t, now, &tz));
            lines.push(Line::from(vec![
                Span::styled(format!("  {age:>10} "), model.theme.muted_style()),
                Span::styled(format!("[{repo}] "), model.theme.accent_style()),
                Span::styled(format!("({}) ", n.reason), model.theme.muted_style()),
                Span::styled(title, model.theme.base_style()),
            ]));
        }
    }

    lines.push(Line::from(""));

    let reminders = &model.fired_reminders;
    lines.push(Line::from(Span::styled(
        format!("Fired Reminders ({})", reminders.len()),
        model.theme.accent_style().add_modifier(Modifier::BOLD),
    )));
    if reminders.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No reminders have fired yet.",
            model.theme.muted_style(),
        )));
    } else {
        for r in reminders {
            let when = format_ts(r.fired_at);
            lines.push(Line::from(vec![
                Span::styled(format!("  {when} "), model.theme.muted_style()),
                Span::styled(
                    format!("[{}] ", kind_label(&r.kind)),
                    model.theme.accent_style(),
                ),
                Span::styled(
                    model.display_text(
                        &r.title
                            .clone()
                            .unwrap_or_else(|| reminder_fallback(&r.kind)),
                    ),
                    model.theme.base_style(),
                ),
            ]));
        }
    }

    *state.search_lines.borrow_mut() = lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    let max_scroll = lines
        .len()
        .saturating_sub(usize::from(chunks[0].height.max(1)));
    let scroll = u16::try_from(state.scroll.min(max_scroll)).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), chunks[0]);
    let footer = if state.search.is_visible() {
        state.search.render_bar(&model.theme)
    } else {
        let sep = model.glyphs.sep_dot();
        Line::from(Span::styled(
            format!(
                "j/k scroll {sep} / search {sep} {} {sep} Esc close",
                refresh_hint(model)
            ),
            model.theme.muted_style(),
        ))
    };
    frame.render_widget(Paragraph::new(footer), chunks[1]);
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use muster_store::{GithubNotification, NotificationLogEntry};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::model::Overlay;
    use crate::theme::ColorCapability;
    use crate::view::render;

    #[test]
    fn notifications_modal_renders_github_notifications_and_fired_reminders() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.home.runtime.github.notifications = vec![GithubNotification {
            account_id: "gh-1".to_owned(),
            thread_id: "t-1".to_owned(),
            repo: "acme/muster".to_owned(),
            subject_type: "PullRequest".to_owned(),
            title: "Fix notifications view".to_owned(),
            reason: "review_requested".to_owned(),
            unread: true,
            api_url: None,
            updated_at: Some(Timestamp::now() - jiff::SignedDuration::from_mins(5)),
        }];
        model.fired_reminders = vec![NotificationLogEntry {
            key: "due:task-42:1797408000".to_owned(),
            kind: "task_due".to_owned(),
            fired_at: Timestamp::from_second(1_797_408_000).unwrap(),
            title: Some("Send the report".to_owned()),
        }];
        model.overlay = Overlay::Notifications(NotificationsState::default());

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &model)).unwrap();

        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Notifications"), "{text}");
        assert!(text.contains("acme/muster"), "{text}");
        assert!(text.contains("Fix notifications view"), "{text}");
        assert!(text.contains("Fired Reminders (1)"), "{text}");
        assert!(text.contains("[due] Send the report"), "{text}");
        assert!(
            !text.contains("due:task-42:1797408000"),
            "raw key leaked: {text}"
        );
        assert!(text.contains("5m ago"), "GitHub updated_at shown: {text}");
    }

    #[test]
    fn deleted_reminder_subject_falls_back_to_a_label_not_the_key() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        model.fired_reminders = vec![NotificationLogEntry {
            key: "event:ev-1:1797408000".to_owned(),
            kind: "event_start".to_owned(),
            fired_at: Timestamp::from_second(1_797_408_000).unwrap(),
            title: None,
        }];
        model.overlay = Overlay::Notifications(NotificationsState::default());
        let text = draw(&model, 100, 30);
        assert!(text.contains("[event] (deleted event)"), "{text}");
        assert!(!text.contains("ev-1"), "{text}");
    }

    #[test]
    fn github_age_is_short_and_local() {
        let tz = TimeZone::UTC;
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let ago = |s: i64| Timestamp::from_second(1_800_000_000 - s).unwrap();
        assert_eq!(format_age(ago(10), now, &tz), "now");
        assert_eq!(format_age(ago(5 * 60), now, &tz), "5m ago");
        assert_eq!(format_age(ago(3 * 3600), now, &tz), "3h ago");
        assert_eq!(format_age(ago(2 * 86_400), now, &tz), "2d ago");
        assert_eq!(format_age(ago(30 * 86_400), now, &tz), "2026-12-16");
    }

    #[test]
    fn max_scroll_stops_at_the_last_page() {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        model.viewport = (100, 30);
        assert_eq!(max_scroll(&model), 0, "everything fits");
        model.fired_reminders = (0..40)
            .map(|i| NotificationLogEntry {
                key: format!("brief:{i}"),
                kind: "daily_brief".to_owned(),
                fired_at: Timestamp::from_second(1_797_408_000 + i).unwrap(),
                title: None,
            })
            .collect();
        // 30 rows: popup 26 high, 23 list rows; 1 + 1 + 1 + 1 + 40 = 44 lines.
        assert_eq!(max_scroll(&model), 44 - 23);
    }

    fn draw(model: &Model, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, model)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }
}
