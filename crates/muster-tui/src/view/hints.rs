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

    fn essential(mut self) -> Self {
        self.essential = true;
        self
    }

    fn width(&self) -> usize {
        super::fit::display_width(&self.key) + 1 + super::fit::display_width(&self.label)
    }
}

/// The label of the key bound to `action` in `scope`, or `fallback` when it is unbound there.
#[must_use]
pub fn key_label(model: &Model, scope: KeyScope, action: Action, fallback: &str) -> String {
    model
        .keymap
        .chord_for_action(scope, action)
        .map_or_else(|| fallback.to_owned(), |c| c.to_string())
}

/// Bound labels of several actions joined into one key cell: single-character keys are run
/// together (`hjkl`), anything longer is joined with `sep`.
fn joined(model: &Model, scope: KeyScope, actions: &[(Action, &str)], sep: &str) -> String {
    let labels: Vec<String> = actions
        .iter()
        .map(|(a, fallback)| key_label(model, scope, *a, fallback))
        .collect();
    if labels.iter().all(|l| l.chars().count() == 1) {
        labels.concat()
    } else {
        labels.join(sep)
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
    let g = |action: Action| super::global_key_label(model, action);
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
        return move_hints(model);
    }
    match model.screen {
        Screen::Home => home_hints(model),
        Screen::Inbox if model.inbox_count() > 0 && !model.show_trash && !model.triage_active() => {
            vec![Hint::new(
                key_label(model, KeyScope::Triage, Action::EnterTriage, "T"),
                "triage",
            )]
        }
        Screen::Inbox | Screen::Today | Screen::Tasks => Vec::new(),
        Screen::Projects => vec![Hint::new("enter/l", "open")],
        Screen::Calendar => calendar_hints(model),
        Screen::Feeds => feeds_hints(model),
        Screen::Review => review_hints(model),
        Screen::Settings => settings_hints(model),
    }
}

fn move_hints(model: &Model) -> Vec<Hint> {
    let scope = if model.screen == Screen::Calendar {
        KeyScope::Calendar
    } else {
        KeyScope::Today
    };
    let resize = format!(
        "{}/{}",
        key_label(model, scope, Action::ResizeBlockGrow, "+"),
        key_label(model, scope, Action::ResizeBlockShrink, "-")
    );
    vec![
        Hint::new("hjkl", "15m/day"),
        Hint::new(resize, "resize"),
        Hint::new("enter", "save").essential(),
        Hint::new("esc", "cancel").essential(),
    ]
}

fn calendar_hints(model: &Model) -> Vec<Hint> {
    let c = KeyScope::Calendar;
    let k = |action: Action, fallback: &str| key_label(model, c, action, fallback);
    let view = model.calendar.view;
    let mut out = Vec::new();
    match view {
        CalendarView::ThreeDay | CalendarView::Week => {
            if let Some((b, _)) = model.selected_block_summary() {
                let overlaps = model.blocks_at_cursor().len();
                if overlaps > 1 {
                    out.push(Hint::new(
                        k(Action::CycleOverlap, "c"),
                        format!("next {}/{overlaps}", model.calendar.pick % overlaps + 1),
                    ));
                }
                if b.meet_url.is_some() {
                    out.push(Hint::new(k(Action::OpenExternalUrl, "o"), "join"));
                }
                // Read-only events (ICS, read-only calendars, others' invites) cannot be
                // moved or resized: no hint for keys that would only be refused.
                if !b.read_only {
                    out.push(Hint::new(k(Action::MoveBlock, "m"), "move"));
                    out.push(Hint::new(
                        format!(
                            "{}/{}",
                            k(Action::ResizeBlockGrow, "+"),
                            k(Action::ResizeBlockShrink, "-")
                        ),
                        "resize",
                    ));
                }
                if let Some(undo) = super::global_key_label(model, Action::Undo) {
                    out.push(Hint::new(undo, "undo"));
                }
            } else {
                out.push(Hint::new(k(Action::NewCalendarItem, "a"), "add"));
                out.push(Hint::new("hjkl", "move"));
            }
        }
        CalendarView::Month => {
            out.push(Hint::new(k(Action::OpenDetail, "enter"), "open day"));
            out.push(Hint::new("hjkl", "move"));
        }
        CalendarView::Year => {
            out.push(Hint::new(k(Action::OpenDetail, "enter"), "month"));
        }
    }
    out.push(Hint::new(
        k(Action::CycleCalendarView, "v"),
        view.next().label(),
    ));
    out.push(Hint::new(
        format!(
            "{} {}",
            k(Action::PrevPeriod, "["),
            k(Action::NextPeriod, "]")
        ),
        "period",
    ));
    out.push(Hint::new(k(Action::JumpToday, "T"), "today"));
    let add = k(Action::NewCalendarItem, "a");
    if !out.iter().any(|h| h.key == add) {
        out.push(Hint::new(add, "add"));
    }
    out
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
        return vec![
            Hint::new(
                joined(
                    model,
                    le,
                    &[
                        (Action::MoveLeft, "h"),
                        (Action::MoveDown, "j"),
                        (Action::MoveUp, "k"),
                        (Action::MoveRight, "l"),
                    ],
                    " ",
                ),
                "move",
            ),
            Hint::new(
                joined(
                    model,
                    le,
                    &[
                        (Action::LayoutResizeLeft, "H"),
                        (Action::LayoutResizeDown, "J"),
                        (Action::LayoutResizeUp, "K"),
                        (Action::LayoutResizeRight, "L"),
                    ],
                    " ",
                ),
                "resize",
            ),
            Hint::new("tab", "select"),
            Hint::new(key_label(model, le, Action::LayoutAddWidget, "a"), "add"),
            Hint::new(
                key_label(model, le, Action::LayoutRemoveWidget, "#"),
                "remove",
            ),
            Hint::new(
                key_label(model, le, Action::CloseOrBack, "esc"),
                "save & exit",
            )
            .essential(),
        ];
    }
    let h = KeyScope::Home;
    if model.home.expanded {
        return vec![Hint::new(
            format!("{}/esc", key_label(model, h, Action::OpenDetail, "enter")),
            "collapse",
        )];
    }
    vec![
        Hint::new(
            format!(
                "{} {}",
                key_label(model, h, Action::PrevHomePage, "["),
                key_label(model, h, Action::NextHomePage, "]")
            ),
            "pages",
        ),
        Hint::new(
            super::global_key_label(model, Action::CyclePaneNext).unwrap_or_else(|| "tab".into()),
            "focus",
        ),
        Hint::new(key_label(model, h, Action::OpenDetail, "enter"), "open"),
        Hint::new(key_label(model, h, Action::EditHomeLayout, "e"), "edit"),
        Hint::new("/", "search"),
    ]
}

fn feeds_hints(model: &Model) -> Vec<Hint> {
    let f = KeyScope::Feeds;
    let k = |action: Action, fallback: &str| key_label(model, f, action, fallback);
    vec![
        Hint::new("enter", "read"),
        Hint::new(k(Action::OpenComments, "c"), "comments"),
        Hint::new(k(Action::SaveReadLater, "s"), "save"),
        Hint::new(k(Action::ItemToTask, "a"), "task"),
        Hint::new(k(Action::MuteFeed, "m"), "mute"),
        Hint::new(k(Action::OpenExternalUrl, "o"), "open"),
        Hint::new(k(Action::FeedToggleSort, "t"), "sort"),
        Hint::new(k(Action::RefreshWidget, "r"), "refresh"),
        // Narrow terminals show one pane at a time: keep the pane switch visible.
        Hint::new(
            format!(
                "{}/h/l",
                super::global_key_label(model, Action::CyclePaneNext)
                    .unwrap_or_else(|| "tab".into())
            ),
            "pane",
        )
        .essential(),
    ]
}

fn proposal_hints(model: &Model) -> Vec<Hint> {
    let p = KeyScope::Proposal;
    let k = |action: Action, fallback: &str| key_label(model, p, action, fallback);
    let toggle = model.planner.proposal.as_ref().map_or("week", |s| {
        if s.mode == crate::planner_ui::ProposalSpanMode::Day {
            "week"
        } else {
            "day"
        }
    });
    vec![
        Hint::new("j/k", "select").essential(),
        Hint::new(k(Action::ProposalAcceptAll, "enter"), "accept").essential(),
        Hint::new(k(Action::ProposalRejectSelected, "x"), "reject").essential(),
        Hint::new(k(Action::ProposalToggleSpan, "w"), toggle),
        Hint::new(k(Action::ProposalReroll, "r"), "AI"),
        Hint::new(k(Action::CloseOrBack, "esc"), "cancel").essential(),
    ]
}

fn review_hints(model: &Model) -> Vec<Hint> {
    let Some(w) = &model.review.wizard else {
        return vec![
            Hint::new("s", "shutdown").essential(),
            Hint::new("w", "weekly").essential(),
            Hint::new("j/k", "move"),
            Hint::new("enter", "start"),
            Hint::new("b", "daily brief"),
        ];
    };
    let hints = super::review::step_hints(w.kind, w.step);
    hints
        .iter()
        .map(|(k, l)| {
            let k = if *k == "→" {
                model.glyphs.right_key()
            } else {
                *k
            };
            let h = Hint::new(k, *l);
            // Step navigation must stay visible on narrow terminals.
            if matches!(k, "n" | "N" | "n/N" | "esc") {
                h.essential()
            } else {
                h
            }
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
