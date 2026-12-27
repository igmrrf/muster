//! Inline prompt lifecycle shared by every screen (B21): opening a prompt (with its prefill
//! select-all state) and validating input before the prompt closes.

use crate::model::{Model, Overlay};
use crate::tasks_state::{
    InlinePromptKind, InlinePromptState, parse_date_input, parse_estimate_input,
};

impl Model {
    /// Open an inline prompt. A prefilled value starts "selected": the first typed character
    /// replaces it, `backspace` clears it. Set here, where the prompt is built, so it holds
    /// whatever opened the prompt (a key, the palette, a mouse click or a worker message).
    pub(crate) fn open_inline_prompt(&mut self, state: InlinePromptState) {
        self.inline_prompt_select_all = !state.input.is_empty();
        self.overlay = Overlay::InlinePrompt(state);
        self.dirty = true;
    }

    /// Why the prompt's input cannot be submitted, checked before the prompt closes so a typo
    /// keeps the prompt (and what the user typed) open with the error inline.
    pub(crate) fn inline_prompt_error(&self, prompt: &InlinePromptState) -> Option<String> {
        let raw = prompt.input.trim();
        match prompt.kind {
            InlinePromptKind::EditTitle if raw.is_empty() => {
                Some("Title cannot be empty".to_owned())
            }
            InlinePromptKind::SetDue | InlinePromptKind::SetScheduled
                if !raw.is_empty() && parse_date_input(raw, self.today_date()).is_none() =>
            {
                Some(format!("Invalid date: {raw}"))
            }
            InlinePromptKind::SnoozeCustom
                if parse_date_input(raw, self.today_date()).is_none() =>
            {
                Some(format!("Invalid snooze date: {raw}"))
            }
            InlinePromptKind::JumpToDate
                if parse_date_input(raw, self.cal_today()).is_none()
                    && raw.parse::<jiff::civil::Date>().is_err() =>
            {
                Some(format!("Unrecognised date `{raw}`"))
            }
            InlinePromptKind::SetEstimate
                if !raw.is_empty() && parse_estimate_input(raw).is_none() =>
            {
                Some(format!("Invalid estimate: {raw}"))
            }
            InlinePromptKind::AddTimeEntry | InlinePromptKind::EditTimeEntry(_) => {
                crate::focus::parse_time_entry_input(
                    &prompt.input,
                    self.today_date(),
                    self.now_timestamp(),
                )
                .err()
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use muster_core::{
        DisplayId, MusterConfig, Task, TaskId, TimeEntryId, Workspace, WorkspaceKind,
    };

    use super::*;
    use crate::focus::TimeEntriesState;
    use crate::model::{Message, Screen};
    use crate::theme::ColorCapability;

    fn key(code: KeyCode) -> Message {
        Message::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(model: &mut Model, text: &str, now: Instant) {
        for c in text.chars() {
            model.update(key(KeyCode::Char(c)), now);
        }
    }

    fn model_with_task() -> (Model, TaskId, Instant) {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ws = Workspace::new(
            "Personal",
            "personal",
            WorkspaceKind::Personal,
            None,
            model.now_timestamp(),
        )
        .unwrap();
        let task = Task::new(
            DisplayId::new(1).unwrap(),
            "Write report",
            ws.id,
            model.now_timestamp(),
        )
        .unwrap();
        let id = task.id;
        model.workspaces = vec![ws];
        model.tasks = vec![task];
        (model, id, now)
    }

    fn open(model: &mut Model, kind: InlinePromptKind, target: TaskId, input: &str) {
        model.open_inline_prompt(InlinePromptState {
            kind,
            target_ids: vec![target],
            input: input.to_owned(),
            hint: "hint".to_owned(),
        });
    }

    fn open_prompt(model: &Model) -> Option<&InlinePromptState> {
        match &model.overlay {
            Overlay::InlinePrompt(p) => Some(p),
            _ => None,
        }
    }

    /// AC-S4: each validated prompt kind stays open on bad input, keeps the typed text and
    /// shows the error inline; nothing is sent to the DB.
    #[test]
    fn b21_invalid_input_keeps_prompt_open_with_input_and_inline_error() {
        let cases = [
            (InlinePromptKind::SetDue, "nextish", "Invalid date"),
            (
                InlinePromptKind::SetScheduled,
                "someday-ish",
                "Invalid date",
            ),
            (
                InlinePromptKind::JumpToDate,
                "blursday",
                "Unrecognised date",
            ),
            (InlinePromptKind::SetEstimate, "lots", "Invalid estimate"),
            (
                InlinePromptKind::SnoozeCustom,
                "later",
                "Invalid snooze date",
            ),
            (InlinePromptKind::EditTitle, "   ", "Title cannot be empty"),
        ];
        for (kind, input, error) in cases {
            let (mut model, id, now) = model_with_task();
            model.screen = Screen::Tasks;
            open(&mut model, kind.clone(), id, "");
            type_text(&mut model, input, now);
            let cmds = model.update(key(KeyCode::Enter), now);
            assert!(cmds.is_empty(), "{kind:?}: submitted {cmds:?}");
            let prompt = open_prompt(&model)
                .unwrap_or_else(|| panic!("{kind:?}: prompt closed on invalid input"));
            assert_eq!(prompt.kind, kind);
            assert_eq!(prompt.input, input, "{kind:?}: input lost");
            assert!(
                prompt.hint.starts_with("Error: ") && prompt.hint.contains(error),
                "{kind:?}: hint {:?}",
                prompt.hint
            );
            // The next key edits the prompt instead of firing a global shortcut.
            model.update(key(KeyCode::Char('q')), now);
            assert_eq!(
                open_prompt(&model).map(|p| p.input.as_str()),
                Some(format!("{input}q").as_str())
            );
            assert!(!model.should_quit);
        }
    }

    #[test]
    fn b21_valid_due_date_still_submits_and_closes() {
        let (mut model, id, now) = model_with_task();
        open(&mut model, InlinePromptKind::SetDue, id, "");
        type_text(&mut model, "tomorrow", now);
        let cmds = model.update(key(KeyCode::Enter), now);
        assert!(open_prompt(&model).is_none());
        assert!(!cmds.is_empty(), "valid due date was not submitted");
    }

    /// AC-S4: an invalid time entry reopens the add / edit prompt with the input, not the
    /// entry list, and keeps the list as the backdrop.
    #[test]
    fn b21_invalid_time_entry_keeps_prompt_not_list() {
        for edit in [false, true] {
            let (mut model, id, now) = model_with_task();
            model.overlay = Overlay::TimeEntries(TimeEntriesState::new(id));
            model.time.entries_backdrop = Some(TimeEntriesState::new(id));
            let kind = if edit {
                InlinePromptKind::EditTimeEntry(TimeEntryId::new())
            } else {
                InlinePromptKind::AddTimeEntry
            };
            open(&mut model, kind.clone(), id, "");
            type_text(&mut model, "banana", now);
            let cmds = model.update(key(KeyCode::Enter), now);
            assert!(cmds.is_empty(), "invalid entry submitted: {cmds:?}");
            let prompt = open_prompt(&model).expect("time-entry prompt closed");
            assert_eq!(prompt.kind, kind);
            assert_eq!(prompt.input, "banana");
            assert!(prompt.hint.starts_with("Error: "), "{}", prompt.hint);
            assert!(
                model.time.entries_backdrop.is_some(),
                "entry list backdrop dropped while the prompt is open"
            );
        }
    }

    /// AC-S5: the prefill select-all state is set where the prompt is built, so a prompt
    /// opened outside the key handler (palette command, mouse, worker message) also replaces
    /// its prefilled value on the first typed character.
    #[test]
    fn b21_prefill_select_all_set_when_prompt_is_built_not_by_key_wrapper() {
        let (mut model, id, now) = model_with_task();
        model.inline_prompt_select_all = false;
        // Built directly (no key event): the flag must already be on.
        open(&mut model, InlinePromptKind::SetDue, id, "2026-12-25");
        assert!(model.inline_prompt_select_all);
        type_text(&mut model, "tomorrow", now);
        assert_eq!(
            open_prompt(&model).map(|p| p.input.as_str()),
            Some("tomorrow")
        );
        // An empty prompt is not in select-all mode.
        model.update(key(KeyCode::Esc), now);
        open(&mut model, InlinePromptKind::SetDue, id, "");
        assert!(!model.inline_prompt_select_all);
    }
}
