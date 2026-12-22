//! The single key-hint line at the bottom of every screen (B2 / B18 / B22).
//!
//! Screens do not draw their own hint rows. Each screen describes its keys here
//! ([`screen_hints`]); the frame preset (`rail`, `bento`, `cockpit`, compact) merges them with
//! its global keys into one bottom line ([`hint_line`]). Keys come from `keys.toml` where the
//! action has a binding, so remaps show in the footer.

use muster_core::config::UiPreset;
use ratatui::text::{Line, Span};

use crate::calendar_state::CalendarView;
use crate::home::settings::SettingsTab;
use crate::key_labels::key_pair;
use crate::keymap::{Action, KeyScope};
use crate::model::{Model, Screen};

/// One `key label` pair in the hint line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    pub key: String,
    pub label: String,
    /// Kept before any optional hint when the line is too narrow.
    pub essential: bool,
}

impl Hint {
    fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            essential: false,
        }
    }

    /// A hint for a remappable key; `None` when its action is unbound.
    fn bound(key: Option<String>, label: impl Into<String>) -> Option<Self> {
        key.map(|k| Self::new(k, label))
    }

    fn essential(mut self) -> Self {
        self.essential = true;
        self
    }

    fn width(&self) -> usize {
        super::fit::display_width(&self.key) + 1 + super::fit::display_width(&self.label)
    }
}

/// Bound labels of several actions joined into one key cell: single-character keys are run
/// together (`hjkl`), anything longer is joined with a space. `None` when all are unbound.
fn joined(model: &Model, scope: KeyScope, actions: &[Action]) -> Option<String> {
    let labels: Vec<String> = actions
        .iter()
        .filter_map(|a| model.scoped_key(scope, *a))
        .collect();
    if labels.is_empty() {
        None
    } else if labels.iter().all(|l| l.chars().count() == 1) {
        Some(labels.concat())
    } else {
        Some(labels.join(" "))
    }
}

/// Which set of global keys a frame shows next to the screen hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalSet {
    Rail,
    Bento,
    Cockpit,
    Compact,
}

impl GlobalSet {
    #[must_use]
    pub const fn for_preset(preset: UiPreset) -> Self {
        match preset {
            UiPreset::Rail => Self::Rail,
            UiPreset::Bento => Self::Bento,
            UiPreset::Cockpit => Self::Cockpit,
        }
    }
}

/// Global keys for a frame, from `keys.toml`. The help key is essential: it lists every key
/// the line has no room for. Unbound actions are left out.
#[must_use]
pub fn global_hints(model: &Model, set: GlobalSet) -> Vec<Hint> {
    let g = |action: Action| model.global_key(action);
    let mut out = Vec::new();
    let mut push = |key: Option<String>, label: &str| {
        if let Some(key) = key {
            out.push(Hint::new(key, label));
        }
    };
    match set {
        GlobalSet::Rail => {
            push(g(Action::OpenCommandPalette), "cmd");
        }
        GlobalSet::Bento => {
            push(g(Action::OpenContextSwitcher), "ctx");
            push(g(Action::OpenCommandPalette), "cmd");
        }
        GlobalSet::Cockpit => {
            let screens = match (g(Action::ScreenHome), g(Action::ScreenReview)) {
                (Some(a), Some(b)) => Some(format!("{a}-{b}")),
                _ => None,
            };
            push(screens, "screens");
            push(g(Action::ScreenSettings), "settings");
            push(g(Action::OpenContextSwitcher), "context");
            push(g(Action::OpenCommandPalette), "palette");
            push(g(Action::ToggleScramble), "scramble");
        }
        GlobalSet::Compact => {
            push(g(Action::QuickAdd), "add");
        }
    }
    if let Some(help) = g(Action::OpenHelp) {
        out.push(Hint::new(help, "help").essential());
    }
    let quit = match (set, g(Action::QuitPrompt), g(Action::QuitImmediate)) {
        (GlobalSet::Cockpit, Some(q), Some(qq)) => Some(format!("{q}/{qq}")),
        (_, q, _) => q,
    };
    if let Some(quit) = quit {
        out.push(Hint::new(quit, "quit"));
    }
    out
}

/// Keys of the active screen (and its current mode), most useful first.
#[must_use]
pub fn screen_hints(model: &Model) -> Vec<Hint> {
    if model.proposal_active() && matches!(model.screen, Screen::Today | Screen::Calendar) {
        return proposal_hints(model);
    }
    if model.calendar.moving.is_some() && matches!(model.screen, Screen::Today | Screen::Calendar) {
        return move_hints();
    }
    match model.screen {
        Screen::Home => home_hints(model),
        Screen::Inbox if model.inbox_count() > 0 && !model.show_trash && !model.triage_active() => {
            Hint::bound(
                model.scoped_key(KeyScope::Triage, Action::EnterTriage),
                "triage",
            )
            .into_iter()
            .collect()
        }
        Screen::Inbox | Screen::Today | Screen::Tasks => Vec::new(),
        Screen::Projects => vec![Hint::new("enter/l", "open")],
        Screen::Calendar => calendar_hints(model),
        Screen::Feeds => feeds_hints(model),
        Screen::Review => review_hints(model),
        Screen::Settings => settings_hints(model),
    }
}

/// Move mode reads its keys directly, so they are not remappable.
fn move_hints() -> Vec<Hint> {
    vec![
        Hint::new("hjkl", "15m/day"),
        Hint::new("+/-", "resize"),
        Hint::new("enter", "save").essential(),
        Hint::new("esc", "cancel").essential(),
    ]
}

fn calendar_hints(model: &Model) -> Vec<Hint> {
    let k = |action: Action| model.scoped_key(KeyScope::Calendar, action);
    let view = model.calendar.view;
    let mut out: Vec<Option<Hint>> = Vec::new();
    let mut add_shown = false;
    match view {
        CalendarView::ThreeDay | CalendarView::Week => {
            if let Some((b, _)) = model.selected_block_summary() {
                let overlaps = model.blocks_at_cursor().len();
                if overlaps > 1 {
                    out.push(Hint::bound(
                        k(Action::CycleOverlap),
                        format!("next {}/{overlaps}", model.calendar.pick % overlaps + 1),
                    ));
                }
                if b.meet_url.is_some() {
                    out.push(Hint::bound(k(Action::OpenExternalUrl), "join"));
                }
                // Read-only events (ICS, read-only calendars, others' invites) cannot be
                // moved or resized: no hint for keys that would only be refused.
                if !b.read_only {
                    out.push(Hint::bound(k(Action::MoveBlock), "move"));
                    out.push(Hint::bound(
                        key_pair(
                            k(Action::ResizeBlockGrow),
                            k(Action::ResizeBlockShrink),
                            "/",
                        ),
                        "resize",
                    ));
                }
                out.push(Hint::bound(model.global_key(Action::Undo), "undo"));
            } else {
                out.push(Hint::bound(k(Action::NewCalendarItem), "add"));
                add_shown = true;
                out.push(Some(Hint::new("hjkl", "move")));
            }
        }
        CalendarView::Month => {
            out.push(Hint::bound(k(Action::OpenDetail), "open day"));
            out.push(Some(Hint::new("hjkl", "move")));
        }
        CalendarView::Year => {
            out.push(Hint::bound(k(Action::OpenDetail), "month"));
        }
    }
    out.push(Hint::bound(
        k(Action::CycleCalendarView),
        view.next().label(),
    ));
    out.push(Hint::bound(
        key_pair(k(Action::PrevPeriod), k(Action::NextPeriod), " "),
        "period",
    ));
    out.push(Hint::bound(k(Action::JumpToday), "today"));
    if !add_shown {
        out.push(Hint::bound(k(Action::NewCalendarItem), "add"));
    }
    out.into_iter().flatten().collect()
}

fn home_hints(model: &Model) -> Vec<Hint> {
    if let Some(ed) = &model.home.editor {
        if ed.catalog.is_some() {
            return Vec::new();
        }
        // The entry toast already lists these keys; show them once.
        if ed
            .hint_toast
            .is_some_and(|id| model.toasts.iter().any(|t| t.id == id))
        {
            return Vec::new();
        }
        let le = KeyScope::LayoutEditor;
        let k = |action: Action| model.scoped_key(le, action);
        return [
            Hint::bound(
                joined(
                    model,
                    le,
                    &[
                        Action::MoveLeft,
                        Action::MoveDown,
                        Action::MoveUp,
                        Action::MoveRight,
                    ],
                ),
                "move",
            ),
            Hint::bound(
                joined(
                    model,
                    le,
                    &[
                        Action::LayoutResizeLeft,
                        Action::LayoutResizeDown,
                        Action::LayoutResizeUp,
                        Action::LayoutResizeRight,
                    ],
                ),
                "resize",
            ),
            Some(Hint::new("tab", "select")),
            Hint::bound(k(Action::LayoutAddWidget), "add"),
            Hint::bound(k(Action::LayoutRemoveWidget), "remove"),
            Hint::bound(k(Action::CloseOrBack), "save & exit").map(Hint::essential),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    let h = |action: Action| model.scoped_key(KeyScope::Home, action);
    if model.home.expanded {
        let keys = key_pair(
            h(Action::OpenDetail),
            model.global_key(Action::CloseOrBack),
            "/",
        );
        return Hint::bound(keys, "collapse").into_iter().collect();
    }
    [
        Hint::bound(
            key_pair(h(Action::PrevHomePage), h(Action::NextHomePage), " "),
            "pages",
        ),
        Hint::bound(model.global_key(Action::CyclePaneNext), "focus"),
        Hint::bound(h(Action::OpenDetail), "open"),
        Hint::bound(h(Action::EditHomeLayout), "edit"),
        Hint::bound(model.global_key(Action::Filter), "search"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn feeds_hints(model: &Model) -> Vec<Hint> {
    let k = |action: Action| model.scoped_key(KeyScope::Feeds, action);
    // Narrow terminals show one pane at a time: keep the pane switch visible.
    let pane = key_pair(
        model.global_key(Action::CyclePaneNext),
        Some("h/l".to_owned()),
        "/",
    );
    [
        Some(Hint::new("enter", "read")),
        Hint::bound(k(Action::OpenComments), "comments"),
        Hint::bound(k(Action::SaveReadLater), "save"),
        Hint::bound(k(Action::ItemToTask), "task"),
        Hint::bound(k(Action::MuteFeed), "mute"),
        Hint::bound(k(Action::OpenExternalUrl), "open"),
        Hint::bound(k(Action::FeedToggleSort), "sort"),
        Hint::bound(k(Action::RefreshWidget), "refresh"),
        Hint::bound(pane, "pane").map(Hint::essential),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn proposal_hints(model: &Model) -> Vec<Hint> {
    let k = |action: Action| model.scoped_key(KeyScope::Proposal, action);
    let toggle = model.planner.proposal.as_ref().map_or("week", |s| {
        if s.mode == crate::planner_ui::ProposalSpanMode::Day {
            "week"
        } else {
            "day"
        }
    });
    [
        Some(Hint::new("j/k", "select").essential()),
        Hint::bound(k(Action::ProposalAcceptAll), "accept").map(Hint::essential),
        Hint::bound(k(Action::ProposalRejectSelected), "reject").map(Hint::essential),
        Hint::bound(k(Action::ProposalToggleSpan), toggle),
        Hint::bound(k(Action::ProposalReroll), "AI"),
        Hint::bound(k(Action::CloseOrBack), "cancel").map(Hint::essential),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn review_hints(model: &Model) -> Vec<Hint> {
    // The picker and the wizards read their own keys directly; undo and the daily brief are
    // global actions.
    let Some(w) = &model.review.wizard else {
        return [
            Some(Hint::new("s", "shutdown").essential()),
            Some(Hint::new("w", "weekly").essential()),
            Some(Hint::new("j/k", "move")),
            Some(Hint::new("enter", "start")),
            Hint::bound(model.global_key(Action::OpenDailyBrief), "daily brief"),
        ]
        .into_iter()
        .flatten()
        .collect();
    };
    let hints = super::review::step_hints(w.kind, w.step);
    hints
        .iter()
        .filter_map(|(k, l)| {
            if *l == "undo" {
                return Hint::bound(model.global_key(Action::Undo), *l);
            }
            let k = if *k == "→" {
                model.glyphs.right_key()
            } else {
                *k
            };
            let h = Hint::new(k, *l);
            // Step navigation must stay visible on narrow terminals.
            Some(if matches!(k, "n" | "N" | "n/N" | "esc") {
                h.essential()
            } else {
                h
            })
        })
        .collect()
}

fn settings_hints(model: &Model) -> Vec<Hint> {
    let st = &model.home.settings;
    // A prompt, confirmation, or search bar owns the settings bottom row and names its keys.
    if st.input.is_some() || st.confirm_delete || st.confirm_preset || st.search.is_visible() {
        return Vec::new();
    }
    let tabs = Hint::new("h/l [ ]", "tab");
    let mut out: Vec<Hint> = match st.tab {
        SettingsTab::Appearance => vec![
            Hint::new("j/k", "select"),
            Hint::new("enter/space", "cycle"),
        ],
        SettingsTab::Workspaces if st.ws_field.is_some() => vec![
            Hint::new("j/k", "field"),
            Hint::new("enter", "edit/cycle"),
            Hint::new("esc", "back to list").essential(),
        ],
        SettingsTab::Workspaces => vec![
            Hint::new("j/k", "select"),
            Hint::new("enter", "edit fields"),
            Hint::new("a", "add"),
            Hint::new("r", "rename"),
            Hint::new("#", "delete"),
        ],
        SettingsTab::HomeLayout => vec![
            Hint::new("j/k", "preview preset"),
            Hint::new("enter", "apply"),
            Hint::new("e", "open layout editor"),
        ],
        SettingsTab::Sync => vec![
            Hint::new("r", "retry"),
            Hint::new("R", "retry all"),
            Hint::new("d", "discard"),
            Hint::new("enter", "inspect"),
            Hint::new("1", "local"),
            Hint::new("2", "remote"),
        ],
        SettingsTab::Ai => vec![
            Hint::new("t", "test request"),
            Hint::new("+/-", "budget 1M"),
            Hint::new("p", "always preview"),
            Hint::new("r", "refresh"),
        ],
    };
    if st.ws_field.is_none() || st.tab != SettingsTab::Workspaces {
        out.push(tabs.essential());
    }
    out
}

/// Merge `screen` and `global` hints into one line at most `width` cells wide.
///
/// Essential hints are placed first, then the other screen hints, then the other global
/// keys; a hint is either shown whole or left out (never cut mid-word). Screen hints keep
/// their order and come before the global keys. `lead` adds one space of left padding.
#[must_use]
pub fn hint_line(
    model: &Model,
    screen: &[Hint],
    global: &[Hint],
    width: usize,
    lead: bool,
) -> Line<'static> {
    const SEP: usize = 2;
    let all: Vec<&Hint> = screen.iter().chain(global).collect();
    let mut keep = vec![false; all.len()];
    let mut used = usize::from(lead);
    let n_screen = screen.len();
    // Pass order: essential hints, other screen hints, other global keys.
    let order = (0..all.len())
        .filter(|&i| all[i].essential)
        .chain((0..n_screen).filter(|&i| !all[i].essential))
        .chain((n_screen..all.len()).filter(|&i| !all[i].essential));
    for i in order {
        let w = all[i].width() + if keep.contains(&true) { SEP } else { 0 };
        if used + w <= width {
            keep[i] = true;
            used += w;
        }
    }

    let mut spans = Vec::new();
    if lead {
        spans.push(Span::styled(" ", model.theme.muted_style()));
    }
    let mut first = true;
    for (h, _) in all.iter().zip(&keep).filter(|(_, k)| **k) {
        if !first {
            spans.push(Span::styled("  ", model.theme.muted_style()));
        }
        first = false;
        spans.push(Span::styled(h.key.clone(), model.theme.accent_style()));
        spans.push(Span::styled(
            format!(" {}", h.label),
            model.theme.muted_style(),
        ));
    }
    Line::from(spans)
}

/// The frame's bottom hint line: the active screen's keys merged with `set`'s global keys.
#[must_use]
pub fn frame_hint_line(model: &Model, set: GlobalSet, width: usize, lead: bool) -> Line<'static> {
    hint_line(
        model,
        &screen_hints(model),
        &global_hints(model, set),
        width,
        lead,
    )
}
