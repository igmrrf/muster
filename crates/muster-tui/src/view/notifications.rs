//! Notifications modal (`Notifications` in the Command Palette): GitHub notifications +
//! recently fired reminders with `R` refresh.

use jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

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

/// Render the centered Notifications modal listing unread GitHub notifications and fired reminders.
pub fn render_notifications(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    state: &NotificationsState,
) {
    let w = area.width.saturating_sub(6).clamp(44, 96);
    let h = area.height.saturating_sub(4).clamp(14, 32);
    let popup = centered_rect(area, w, h);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(" Notifications [j/k scroll, R refresh, Esc close] ")
        .borders(Borders::ALL)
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
        for n in gh {
            let repo = model.display_text(&n.repo);
            let title = model.display_text(&n.title);
            lines.push(Line::from(vec![
                Span::styled(format!("  [{repo}] "), model.theme.accent_style()),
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
                Span::styled(format!("[{}] ", r.kind), model.theme.accent_style()),
                Span::styled(model.display_text(&r.key), model.theme.base_style()),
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
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        chunks[0],
    );
    let footer = if state.search.is_visible() {
        state.search.render_bar(&model.theme)
    } else {
        Line::from(Span::styled(
            "j/k scroll · / search · R sync & refresh · Esc close",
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
            updated_at: None,
        }];
        model.fired_reminders = vec![NotificationLogEntry {
            key: "due:task-42:1797408000".to_owned(),
            kind: "due".to_owned(),
            fired_at: Timestamp::from_second(1_797_408_000).unwrap(),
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
        assert!(text.contains("due:task-42:1797408000"), "{text}");
    }
}
