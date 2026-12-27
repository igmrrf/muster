//! Key labels for text that names a remappable key (AC-H2).
//!
//! Hints, tips, palette rows and toasts read the key bound in `keys.toml` here. An unbound
//! action has no label (`None`): callers leave the key, or the whole hint, out. Keys that a
//! modal, the detail pane or a wizard reads directly are not remappable and stay literal.

use muster_core::UnplacedReason;

use crate::keymap::{Action, KeyScope, Keymap};
use crate::model::{Model, Screen};
use crate::review::ReviewKind;
use crate::view::fit::display_width;

/// Undo hint at the end of a mutation summary. The DB worker and the undo stack carry it
/// verbatim; [`Model::push_toast`] swaps in the bound key. The trailing unit separator is never
/// drawn: it tells the hint apart from a title that ends in the same words.
pub const UNDO_HINT: &str = " - u undo\u{1f}";

impl Keymap {
    /// Label of the primary key bound to `action` in `scope`.
    #[must_use]
    pub fn label(&self, scope: KeyScope, action: Action) -> Option<String> {
        self.chord_for_action(scope, action).map(|c| c.to_string())
    }

    /// Label of a second single-character key bound to `action` (`H` next to `[`).
    fn alias_label(&self, scope: KeyScope, action: Action) -> Option<String> {
        let primary = self.chord_for_action(scope, action)?;
        self.bindings_for_scope(scope)
            .into_iter()
            .find(|b| b.action == action && b.chord != primary)
            .map(|b| b.chord.to_string())
    }
}

impl Model {
    /// Key bound to a global `action`.
    #[must_use]
    pub fn global_key(&self, action: Action) -> Option<String> {
        self.keymap.label(KeyScope::Global, action)
    }

    /// Key bound to `action` in `scope`.
    #[must_use]
    pub fn scoped_key(&self, scope: KeyScope, action: Action) -> Option<String> {
        self.keymap.label(scope, action)
    }

    /// Key that opens `screen`.
    #[must_use]
    pub fn screen_key(&self, screen: Screen) -> Option<String> {
        self.global_key(screen.action())
    }

    /// Keys that start a review from anywhere: the review key, then the picker's fixed key.
    #[must_use]
    pub fn review_keys(&self, kind: ReviewKind) -> Option<String> {
        let go = self.global_key(Action::GoReview)?;
        // `gr` + `s` reads as one sequence; `ctrl-e` + `s` needs a gap.
        let gap = if go.chars().count() > 2 { " " } else { "" };
        Some(format!("{go}{gap}{}", kind.key()))
    }

    /// Replace the undo hint of a mutation summary with the bound undo key, or drop it when
    /// undo is unbound. Text without the hint (a title that reads ` - u undo`) is left alone.
    #[must_use]
    pub(crate) fn localize_undo_hint(&self, message: String) -> String {
        if !message.contains(UNDO_HINT) {
            return message;
        }
        let hint = self
            .global_key(Action::Undo)
            .map_or_else(String::new, |key| format!(" - {key} undo"));
        message.replace(UNDO_HINT, &hint)
    }

    /// Offline message for feeds, with the refresh key.
    #[must_use]
    pub fn offline_hint(&self) -> String {
        self.global_key(Action::RefreshNow).map_or_else(
            || "Offline - showing cached items".to_owned(),
            |k| format!("Offline - press {k} to refresh when connected"),
        )
    }

    /// Why the planner could not place a task. A task too large for any slot also names the
    /// breakdown key when one is bound.
    #[must_use]
    pub(crate) fn unplaced_reason(&self, reason: &UnplacedReason) -> String {
        let text = reason.to_string();
        if !matches!(reason, UnplacedReason::TooLarge { .. }) {
            return text;
        }
        match self.scoped_key(KeyScope::Lists, Action::AiBreakdown) {
            Some(k) => format!("{text} {} press {k} to break down", self.glyphs.dash()),
            None => text,
        }
    }

    /// Tips for the `tip` widget with the bound keys. A tip about an unbound action is left out.
    #[must_use]
    pub fn key_tips(&self) -> Vec<String> {
        let g = |a| self.global_key(a);
        let tip = |key: Option<String>, text: &str| key.map(|k| format!("`{k}` {text}"));
        let triage = || {
            let t = |a| self.scoped_key(KeyScope::Triage, a);
            let enter = t(Action::EnterTriage)?;
            let steps = legend(
                &[
                    (t(Action::TriageTodo), "todo"),
                    (t(Action::TriageNext), "next"),
                    (t(Action::TriageSomeday), "someday"),
                ],
                ", ",
            );
            let steps = if steps.is_empty() {
                steps
            } else {
                format!(": {steps}")
            };
            Some(format!(
                "`{enter}` on the Inbox starts one-at-a-time triage{steps}."
            ))
        };
        let pages = || {
            let h = KeyScope::Home;
            let (prev, next) = (Action::PrevHomePage, Action::NextHomePage);
            let switch = self
                .scoped_key(h, prev)
                .zip(self.scoped_key(h, next))
                .map(|(p, n)| {
                    let aliases = self
                        .keymap
                        .alias_label(h, prev)
                        .zip(self.keymap.alias_label(h, next))
                        .map_or_else(String::new, |(p, n)| format!(" (or {p} / {n})"));
                    format!("`{p}` / `{n}`{aliases} switch Home pages")
                });
            let edit = self
                .scoped_key(h, Action::EditHomeLayout)
                .map(|e| format!("`{e}` edits the layout"));
            sentence([switch, edit])
        };
        [
            g(Action::QuickAdd).map(|k| {
                format!("Press `{k}` anywhere to quick-add: `Ship docs @work +v1 tomorrow !3`.")
            }),
            tip(
                g(Action::GoViews),
                "opens saved views and smart lists such as Next up and Overdue.",
            ),
            triage(),
            tip(
                g(Action::ToggleFocusTimer),
                "starts a Pomodoro focus session on the selected task.",
            ),
            pages(),
            tip(
                g(Action::OpenCommandPalette),
                "opens the command palette; type /words to search everything.",
            ),
            tip(
                self.scoped_key(KeyScope::Lists, Action::CycleLayout),
                "cycles the Tasks layout: List, Board, Tree.",
            ),
            tip(
                g(Action::OpenContextSwitcher),
                "switches context to one workspace (and its children).",
            ),
            sentence([
                g(Action::Undo).map(|k| format!("`{k}` undoes any change")),
                g(Action::Redo).map(|k| format!("`{k}` redoes it")),
            ]),
            tip(
                g(Action::ToggleScramble),
                "scrambles titles for screen sharing.",
            ),
            tip(
                self.scoped_key(KeyScope::Today, Action::ScheduleNextSlot),
                "on Today schedules the selected task at the next free slot.",
            ),
            tip(
                g(Action::ScreenSettings),
                "opens Settings: presets, themes, workspaces, layout presets.",
            ),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// `; `-joined clauses ending in a period, or `None` when every clause is missing.
fn sentence(clauses: [Option<String>; 2]) -> Option<String> {
    let parts: Vec<String> = clauses.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| format!("{}.", parts.join("; ")))
}

/// `key label` pairs joined with `sep`; pairs whose action is unbound are left out.
#[must_use]
pub(crate) fn legend(pairs: &[(Option<String>, &str)], sep: &str) -> String {
    pairs
        .iter()
        .filter_map(|(key, label)| key.as_ref().map(|k| format!("{k} {label}")))
        .collect::<Vec<_>>()
        .join(sep)
}

/// [`legend`] wrapped into lines at most `width` cells wide. A `key label` pair is never
/// split: a pair that does not fit starts the next line.
#[must_use]
pub(crate) fn legend_lines(
    pairs: &[(Option<String>, &str)],
    sep: &str,
    width: usize,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for (key, label) in pairs {
        let Some(key) = key else { continue };
        let pair = format!("{key} {label}");
        match lines.last_mut() {
            Some(line)
                if display_width(line) + display_width(sep) + display_width(&pair) <= width =>
            {
                line.push_str(sep);
                line.push_str(&pair);
            }
            _ => lines.push(pair),
        }
    }
    lines
}

/// `text - legend` with as many leading `key label` pairs as fit in `width` cells; `text`
/// alone when not even the first pair fits.
#[must_use]
pub(crate) fn with_fitting_legend(
    text: &str,
    pairs: &[(Option<String>, &str)],
    sep: &str,
    width: usize,
) -> String {
    let bound: Vec<&(Option<String>, &str)> = pairs.iter().filter(|(k, _)| k.is_some()).collect();
    (0..=bound.len())
        .rev()
        .map(|n| {
            let shown: Vec<(Option<String>, &str)> =
                bound[..n].iter().map(|p| (*p).clone()).collect();
            with_hint(text, Some(legend(&shown, sep)))
        })
        .find(|line| display_width(line) <= width)
        .unwrap_or_else(|| text.to_owned())
}

/// Two keys joined with `sep`; one of them alone when the other is unbound.
#[must_use]
pub(crate) fn key_pair(a: Option<String>, b: Option<String>, sep: &str) -> Option<String> {
    let keys: Vec<String> = [a, b].into_iter().flatten().collect();
    (!keys.is_empty()).then(|| keys.join(sep))
}

/// `text` followed by ` - {hint}`, or `text` alone when there is no hint.
#[must_use]
pub(crate) fn with_hint(text: &str, hint: Option<String>) -> String {
    match hint.filter(|h| !h.is_empty()) {
        Some(h) => format!("{text} - {h}"),
        None => text.to_owned(),
    }
}
