//! In-overlay `/` search (B6) for the Notifications modal and the time-entry list, plus the
//! command palette's result navigation keys.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::model::{EffectCmd, Model, Overlay};
use crate::pane_search::SearchKeyOutcome;
use crate::tasks_state::ts_to_local_zoned;

/// Plain text of one time entry for the time-entry list `/` search.
fn time_entry_search_text(e: &muster_core::TimeEntry) -> String {
    let s = ts_to_local_zoned(e.start);
    let source = match e.source {
        muster_core::TimeEntrySource::Focus => "focus",
        muster_core::TimeEntrySource::Manual => "manual",
        muster_core::TimeEntrySource::Timer => "timer",
    };
    format!(
        "{} {:02}:{:02} {source} {}",
        s.date(),
        s.hour(),
        s.minute(),
        e.note.as_deref().unwrap_or("")
    )
}

/// Palette result navigation: `ctrl-n` / `ctrl-p` move like `down` / `up`. Every other key
/// keeps its code (the query is a text input, so plain `n` / `N` are typed).
#[must_use]
pub(crate) fn palette_nav_code(key: KeyEvent) -> KeyCode {
    let ctrl_only =
        key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char('n') if ctrl_only => KeyCode::Down,
        KeyCode::Char('p') if ctrl_only => KeyCode::Up,
        code => code,
    }
}

impl Model {
    /// `/`, `n` / `N`, `esc` inside the Notifications modal and the time-entry list.
    /// `None` when the key is not a search key (the overlay handles it as before).
    pub(crate) fn overlay_search_key(&mut self, key: KeyEvent) -> Option<Vec<EffectCmd>> {
        // Computed before borrowing the overlay: a jump never scrolls past the last page, so
        // `k` moves immediately afterwards (AC-A5).
        let notifications_max = if matches!(self.overlay, Overlay::Notifications(_)) {
            crate::view::notifications::max_scroll(self)
        } else {
            0
        };
        match &mut self.overlay {
            Overlay::Notifications(state) => {
                // Lines as last rendered (the modal is drawn before any key reaches it).
                let items = state.search_lines.borrow().clone();
                state.search.refresh_matches(&items);
                let SearchKeyOutcome::Consumed { jump_to } =
                    state.search.handle_key(key, || &items)
                else {
                    return None;
                };
                if let Some(line) = jump_to {
                    state.scroll = line.min(notifications_max);
                }
            }
            Overlay::TimeEntries(state) => {
                let items: Vec<String> = state.entries.iter().map(time_entry_search_text).collect();
                state.search.refresh_matches(&items);
                let SearchKeyOutcome::Consumed { jump_to } =
                    state.search.handle_key(key, || &items)
                else {
                    return None;
                };
                if let Some(idx) = jump_to.filter(|i| *i < items.len()) {
                    state.selected = idx;
                }
            }
            _ => return None,
        }
        self.dirty = true;
        Some(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use jiff::Timestamp;
    use muster_core::{MusterConfig, TaskId, TimeEntry, TimeEntryId, TimeEntrySource};
    use muster_store::{GithubNotification, NotificationLogEntry};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::focus::TimeEntriesState;
    use crate::model::{Message, NotificationsState, PaletteState};
    use crate::theme::ColorCapability;
    use crate::view::render;

    fn key(code: KeyCode) -> Message {
        Message::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn model() -> (Model, Instant) {
        let now = Instant::now();
        (
            Model::new(
                MusterConfig::default(),
                None,
                ColorCapability::TrueColor,
                now,
            ),
            now,
        )
    }

    fn draw(model: &Model) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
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

    /// AC-S2: `/` searches the Notifications modal; `n` cycles matches and scrolls to them;
    /// `esc` clears the search before it closes the modal.
    #[test]
    fn b6_notifications_modal_slash_search() {
        let (mut model, now) = model();
        model.home.runtime.github.notifications = (0..20)
            .map(|i| GithubNotification {
                account_id: "gh-1".to_owned(),
                thread_id: format!("t-{i}"),
                repo: "acme/muster".to_owned(),
                subject_type: "PullRequest".to_owned(),
                title: if i == 17 {
                    "Needle in the haystack".to_owned()
                } else {
                    format!("Routine update {i}")
                },
                reason: "subscribed".to_owned(),
                unread: true,
                api_url: None,
                updated_at: None,
            })
            .collect();
        model.fired_reminders = vec![NotificationLogEntry {
            key: "due:task-42:1797408000".to_owned(),
            kind: "due".to_owned(),
            fired_at: Timestamp::from_second(1_797_408_000).unwrap(),
            title: None,
        }];
        model.overlay = Overlay::Notifications(NotificationsState::default());
        model.viewport = (100, 30);
        draw(&model);

        model.update(key(KeyCode::Char('/')), now);
        for c in "needle".chars() {
            model.update(key(KeyCode::Char(c)), now);
        }
        model.update(key(KeyCode::Enter), now);
        let Overlay::Notifications(state) = &model.overlay else {
            panic!("modal closed");
        };
        assert_eq!(state.search.matches.len(), 1);
        let line = state.search.current_match().unwrap();
        // The jump is clamped to the last page (AC-A5): 24 lines, 23 list rows at 100x30.
        let max = crate::view::notifications::max_scroll(&model);
        assert_eq!(max, 1);
        assert!(line > max, "match must sit past the last page start");
        assert_eq!(state.scroll, max);
        let text = draw(&model);
        assert!(text.contains("Needle in the haystack"), "{text}");
        assert!(text.contains("/needle"), "search bar missing:\n{text}");

        // One `k` after the jump moves the view straight away (no overshoot to burn off).
        model.update(key(KeyCode::Char('k')), now);
        let Overlay::Notifications(state) = &model.overlay else {
            panic!("modal closed");
        };
        assert_eq!(
            state.scroll,
            max - 1,
            "`k` must move immediately after a jump"
        );

        // `n` stays on the single match; `esc` clears the search, a second `esc` closes.
        model.update(key(KeyCode::Char('n')), now);
        model.update(key(KeyCode::Esc), now);
        let Overlay::Notifications(state) = &model.overlay else {
            panic!("esc closed the modal instead of clearing the search");
        };
        assert!(!state.search.is_visible());
        model.update(key(KeyCode::Esc), now);
        assert!(matches!(model.overlay, Overlay::None));
    }

    /// AC-S2: `/` searches the time-entry list and moves the selection to the match.
    #[test]
    fn b6_time_entries_slash_search() {
        let (mut model, now) = model();
        let task_id = TaskId::new();
        let mut state = TimeEntriesState::new(task_id);
        state.loaded = true;
        state.entries = (0..12)
            .map(|i| TimeEntry {
                id: TimeEntryId::new(),
                task_id,
                start: Timestamp::from_second(1_797_408_000 + i * 3_600).unwrap(),
                end: Some(Timestamp::from_second(1_797_408_000 + i * 3_600 + 1_800).unwrap()),
                source: TimeEntrySource::Manual,
                note: Some(if i == 9 {
                    "code review".to_owned()
                } else {
                    format!("deep work {i}")
                }),
            })
            .collect();
        model.overlay = Overlay::TimeEntries(state);

        for c in "/review".chars() {
            model.update(key(KeyCode::Char(c)), now);
        }
        let Overlay::TimeEntries(state) = &model.overlay else {
            panic!("overlay closed");
        };
        assert_eq!(state.selected, 9);
        model.update(key(KeyCode::Enter), now);
        let text = draw(&model);
        assert!(text.contains("/review"), "search bar missing:\n{text}");

        // Entries reload with fewer rows: `n` never selects past the end.
        if let Overlay::TimeEntries(state) = &mut model.overlay {
            state.entries.truncate(3);
            state.selected = 0;
        }
        model.update(key(KeyCode::Char('n')), now);
        let Overlay::TimeEntries(state) = &model.overlay else {
            panic!("overlay closed");
        };
        assert!(state.selected < 3, "selected {}", state.selected);
        assert!(state.search.matches.is_empty());
    }

    /// AC-S3: `ctrl-n` / `ctrl-p` move between palette results; plain `n` is typed.
    #[test]
    fn b6_palette_ctrl_n_ctrl_p_move_between_results() {
        let (mut model, now) = model();
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        let selected = |m: &Model| match &m.overlay {
            Overlay::CommandPalette(PaletteState {
                selected, filtered, ..
            }) => (*selected, filtered.len()),
            _ => panic!("palette not open"),
        };
        let (start, len) = selected(&model);
        assert!(len > 2);
        let ctrl = |c| Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        model.update(ctrl('n'), now);
        assert_eq!(selected(&model).0, start + 1);
        model.update(ctrl('n'), now);
        model.update(ctrl('p'), now);
        assert_eq!(selected(&model).0, start + 1);
        model.update(key(KeyCode::Char('n')), now);
        let Overlay::CommandPalette(p) = &model.overlay else {
            panic!("palette closed");
        };
        assert_eq!(p.query, "n");
    }

    /// AC-S3: the help overlay documents that the palette query is its in-pane filter, the
    /// `/` global search prefix and the result navigation keys.
    #[test]
    fn b6_help_has_palette_section() {
        let (model, _) = model();
        for screen in [crate::model::Screen::Home, crate::model::Screen::Tasks] {
            let sections = model.keymap.help_sections(screen);
            let palette = sections
                .iter()
                .find(|s| s.title == "Command Palette")
                .expect("palette help section");
            let has = |key: &str, word: &str| {
                palette
                    .entries
                    .iter()
                    .any(|e| e.key.contains(key) && e.description.contains(word))
            };
            assert!(has("type", "in-pane search"));
            assert!(has("/words", "Global FTS"));
            assert!(has("ctrl-n", "Next result"));
            assert!(has("ctrl-p", "Previous result"));
        }
    }
}
