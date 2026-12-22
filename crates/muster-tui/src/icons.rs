//! Status & chrome glyph sets across `icons = "nerd" | "unicode" | "ascii"` (SPEC §12.1).
//!
//! Guarantees:
//! - All 8 stored [`TaskStatus`] variants plus derived `blocked` have distinct geometric glyphs.
//! - `IconSet::Ascii` emits zero non-ASCII characters across every status and chrome symbol.

use muster_core::config::IconSet;
use muster_core::{Priority, TaskStatus};
use ratatui::symbols::border;

/// Resolved glyph set for the active [`IconSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyphs {
    pub icon_set: IconSet,
}

impl Glyphs {
    #[must_use]
    pub const fn new(icon_set: IconSet) -> Self {
        Self { icon_set }
    }

    /// Return the distinct glyph for a task's stored status or derived `blocked` state.
    #[must_use]
    pub const fn status(self, status: TaskStatus, blocked: bool) -> &'static str {
        if blocked && status.is_open() {
            return self.blocked();
        }
        match self.icon_set {
            IconSet::Nerd => match status {
                TaskStatus::Inbox => "\u{f01a7}",      // 󰆧
                TaskStatus::Todo => "\u{f0130}",       // 󰄰
                TaskStatus::Next => "\u{f040a}",       // 󰐊
                TaskStatus::InProgress => "\u{f0aa1}", // 󰪡
                TaskStatus::Waiting => "\u{f051f}",    // 󰔟
                TaskStatus::Someday => "\u{f04b2}",    // 󰒲
                TaskStatus::Done => "\u{f0134}",       // 󰄴
                TaskStatus::Cancelled => "\u{f0158}",  // 󰅘
            },
            IconSet::Unicode => match status {
                TaskStatus::Inbox => "◇",
                TaskStatus::Todo => "○",
                TaskStatus::Next => "◎",
                TaskStatus::InProgress => "◐",
                TaskStatus::Waiting => "◷",
                TaskStatus::Someday => "◌",
                TaskStatus::Done => "●",
                TaskStatus::Cancelled => "×",
            },
            IconSet::Ascii => match status {
                TaskStatus::Inbox => "?",
                TaskStatus::Todo => "o",
                TaskStatus::Next => ">",
                TaskStatus::InProgress => "*",
                TaskStatus::Waiting => "~",
                TaskStatus::Someday => ".",
                TaskStatus::Done => "x",
                TaskStatus::Cancelled => "-",
            },
        }
    }

    /// Distinct glyph for derived `blocked` state (§5.4, §12.1).
    #[must_use]
    pub const fn blocked(self) -> &'static str {
        match self.icon_set {
            IconSet::Nerd => "\u{f00ad}", // 󰂭
            IconSet::Unicode => "⊘",
            IconSet::Ascii => "!",
        }
    }

    /// Rollover indicator glyph (`↻`, ASCII `>>`) used in the `↻ rolled n×` badge (§6.7).
    #[must_use]
    pub const fn rollover(self) -> &'static str {
        match self.icon_set {
            IconSet::Nerd | IconSet::Unicode => "\u{21bb}", // ↻
            IconSet::Ascii => ">>",
        }
    }

    /// `↻ rolled n×` badge text for a task that rolled over `count` times (ASCII: `>> rolled nx`).
    #[must_use]
    pub fn rollover_badge(self, count: u32) -> String {
        match self.icon_set {
            IconSet::Nerd | IconSet::Unicode => format!("{} rolled {count}\u{d7}", self.rollover()),
            IconSet::Ascii => format!("{} rolled {count}x", self.rollover()),
        }
    }

    /// Recurring-task marker shown next to a series instance's title.
    #[must_use]
    pub const fn recurring(self) -> &'static str {
        match self.icon_set {
            IconSet::Nerd => "\u{f0456}",   // 󰑖 (md-repeat)
            IconSet::Unicode => "\u{21ba}", // ↺ (recurring instances never roll over)
            IconSet::Ascii => "(r)",
        }
    }

    /// Priority thickness bar used in the `rail` preset (`▏▎▍▌` or ASCII fallback).
    #[must_use]
    pub const fn priority_bar(self, priority: Priority) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => match priority {
                Priority::None => " ",
                Priority::Low => ".",
                Priority::Medium => ":",
                Priority::High => "|",
                Priority::Urgent => "#",
            },
            IconSet::Nerd | IconSet::Unicode => match priority {
                Priority::None => " ",
                Priority::Low => "▏",
                Priority::Medium => "▎",
                Priority::High => "▍",
                Priority::Urgent => "▌",
            },
        }
    }

    /// Marker in front of the focused tile title, the active page / tab and the selected Settings
    /// row, so focus is never shown by colour alone (SPEC §12.3).
    #[must_use]
    pub const fn focus_marker(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => ">",
            IconSet::Nerd | IconSet::Unicode => "▸",
        }
    }

    /// [`Self::focus_marker`] when `on`, else one space (same width either way).
    #[must_use]
    pub const fn marker_or_space(self, on: bool) -> &'static str {
        if on { self.focus_marker() } else { " " }
    }

    /// Context dot marker in the header and workspace rail.
    #[must_use]
    pub const fn context_dot(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "@",
            IconSet::Nerd | IconSet::Unicode => "◉",
        }
    }

    /// Workspace dot in the left rail.
    #[must_use]
    pub const fn workspace_dot(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "*",
            IconSet::Nerd | IconSet::Unicode => "●",
        }
    }

    /// Schedule item glyph on Home (`●` / `▪`, or `*` / `-` in ASCII mode).
    #[must_use]
    pub const fn schedule_item_glyph(self, is_event: bool) -> &'static str {
        match (self.icon_set, is_event) {
            (IconSet::Ascii, true) => "*",
            (IconSet::Ascii, false) => "-",
            (IconSet::Nerd | IconSet::Unicode, true) => "●",
            (IconSet::Nerd | IconSet::Unicode, false) => "▪",
        }
    }

    /// 1-cell truncation ellipsis (`~` in ASCII mode, `…` otherwise).
    #[must_use]
    pub const fn ellipsis(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "~",
            IconSet::Nerd | IconSet::Unicode => "…",
        }
    }

    /// Sync status icon.
    #[must_use]
    pub const fn sync(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "~",
            IconSet::Nerd | IconSet::Unicode => "⟳",
        }
    }

    /// Running focus timer indicator.
    #[must_use]
    pub const fn timer_play(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => ">",
            IconSet::Nerd | IconSet::Unicode => "▶",
        }
    }

    /// Interest badge (`✦` in Unicode/Nerd, `*` in ASCII).
    #[must_use]
    pub const fn interest_badge(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "*",
            IconSet::Nerd | IconSet::Unicode => "✦",
        }
    }

    /// Middle-dot separator.
    #[must_use]
    pub const fn sep_dot(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "|",
            IconSet::Nerd | IconSet::Unicode => "·",
        }
    }

    /// Horizontal rule glyph for borderless `rail` sections.
    #[must_use]
    pub const fn h_rule(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "-",
            IconSet::Nerd | IconSet::Unicode => "─",
        }
    }

    /// Vertical rule glyph for `rail` divider.
    #[must_use]
    pub const fn v_rule(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "|",
            IconSet::Nerd | IconSet::Unicode => "│",
        }
    }

    /// Arrow used in prose such as `feature -> provider` or `Settings -> AI`.
    #[must_use]
    pub const fn arrow(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "->",
            IconSet::Nerd | IconSet::Unicode => "→",
        }
    }

    /// Label of the right-arrow key in key hints.
    #[must_use]
    pub const fn right_key(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "right",
            IconSet::Nerd | IconSet::Unicode => "→",
        }
    }

    /// Dash used as a clause separator or an empty-value placeholder.
    #[must_use]
    pub const fn dash(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "-",
            IconSet::Nerd | IconSet::Unicode => "—",
        }
    }

    /// List bullet.
    #[must_use]
    pub const fn bullet(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "*",
            IconSet::Nerd | IconSet::Unicode => "•",
        }
    }

    /// Single chevron for a selected row or an ordered chain (`a > b > c`).
    #[must_use]
    pub const fn chevron(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => ">",
            IconSet::Nerd | IconSet::Unicode => "›",
        }
    }

    /// Checkbox for a markdown task item.
    #[must_use]
    pub const fn checkbox(self, done: bool) -> &'static str {
        match (self.icon_set, done) {
            (IconSet::Ascii, false) => "[ ]",
            (IconSet::Ascii, true) => "[x]",
            (IconSet::Nerd | IconSet::Unicode, false) => "☐",
            (IconSet::Nerd | IconSet::Unicode, true) => "☑",
        }
    }

    /// Degree sign for temperatures (omitted in ASCII mode).
    #[must_use]
    pub const fn degree(self) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => "",
            IconSet::Nerd | IconSet::Unicode => "°",
        }
    }

    /// Temperature unit suffix: `°C` / `°F`, or `C` / `F` in ASCII mode.
    #[must_use]
    pub const fn temp_unit(self, fahrenheit: bool) -> &'static str {
        match (self.icon_set, fahrenheit) {
            (IconSet::Ascii, false) => "C",
            (IconSet::Ascii, true) => "F",
            (IconSet::Nerd | IconSet::Unicode, false) => "°C",
            (IconSet::Nerd | IconSet::Unicode, true) => "°F",
        }
    }

    /// Condition glyph for a WMO weather code (ASCII stand-in in ASCII mode).
    #[must_use]
    pub const fn weather(self, code: i64) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => crate::home::weather::describe_code_ascii(code),
            IconSet::Nerd | IconSet::Unicode => crate::home::weather::describe_code(code).1,
        }
    }

    /// Dotted column guide in the layout editor grid.
    #[must_use]
    pub const fn grid_guide(self) -> char {
        match self.icon_set {
            IconSet::Ascii => ':',
            IconSet::Nerd | IconSet::Unicode => '┆',
        }
    }

    /// Navigation screen short icon (used in collapsed 5-col `rail` strip).
    #[must_use]
    pub const fn screen_icon(self, index: u8) -> &'static str {
        match self.icon_set {
            IconSet::Ascii => match index {
                1 => "H",
                2 => "T",
                3 => "I",
                4 => "K",
                5 => "C",
                6 => "F",
                7 => "R",
                _ => "S",
            },
            IconSet::Nerd | IconSet::Unicode => match index {
                1 => "⌂",
                2 => "☀",
                3 => "◇",
                4 => "☑",
                5 => "▦",
                6 => "▤",
                7 => "◈",
                _ => "⚙",
            },
        }
    }

    /// Rounded border set (falls back to ASCII when `IconSet::Ascii` is active).
    #[must_use]
    pub const fn rounded_borders(self) -> border::Set<'static> {
        match self.icon_set {
            IconSet::Ascii => ASCII_BORDERS,
            IconSet::Nerd | IconSet::Unicode => border::ROUNDED,
        }
    }

    /// Plain square border set (falls back to ASCII when `IconSet::Ascii` is active).
    #[must_use]
    pub const fn plain_borders(self) -> border::Set<'static> {
        match self.icon_set {
            IconSet::Ascii => ASCII_BORDERS,
            IconSet::Nerd | IconSet::Unicode => border::PLAIN,
        }
    }

    /// Cycle to the next icon set (`nerd` -> `unicode` -> `ascii` -> `nerd`).
    #[must_use]
    pub const fn next_icon_set(current: IconSet) -> IconSet {
        match current {
            IconSet::Nerd => IconSet::Unicode,
            IconSet::Unicode => IconSet::Ascii,
            IconSet::Ascii => IconSet::Nerd,
        }
    }
}

/// Pure-ASCII border set used when `icons = "ascii"`.
pub const ASCII_BORDERS: border::Set<'static> = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn all_eight_statuses_plus_blocked_are_distinct_in_every_icon_set() {
        for set in [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii] {
            let glyphs = Glyphs::new(set);
            let mut seen = HashSet::new();
            for status in TaskStatus::ALL {
                let g = glyphs.status(status, false);
                assert!(!g.is_empty());
                assert!(
                    seen.insert(g),
                    "duplicate glyph `{g}` for {status:?} in {set:?}"
                );
            }
            let blocked = glyphs.status(TaskStatus::Todo, true);
            assert!(
                seen.insert(blocked),
                "blocked glyph `{blocked}` collided in {set:?}"
            );
            assert_eq!(seen.len(), 9);
        }
    }

    #[test]
    fn ascii_icon_set_emits_zero_non_ascii_glyphs() {
        let glyphs = Glyphs::new(IconSet::Ascii);
        for status in TaskStatus::ALL {
            assert!(glyphs.status(status, false).is_ascii());
            assert!(glyphs.status(status, true).is_ascii());
        }
        for pri in [
            Priority::None,
            Priority::Low,
            Priority::Medium,
            Priority::High,
            Priority::Urgent,
        ] {
            assert!(glyphs.priority_bar(pri).is_ascii());
        }
        for sym in [
            glyphs.blocked(),
            glyphs.context_dot(),
            glyphs.workspace_dot(),
            glyphs.schedule_item_glyph(true),
            glyphs.schedule_item_glyph(false),
            glyphs.ellipsis(),
            glyphs.sync(),
            glyphs.timer_play(),
            glyphs.interest_badge(),
            glyphs.sep_dot(),
            glyphs.h_rule(),
            glyphs.arrow(),
            glyphs.right_key(),
            glyphs.dash(),
            glyphs.bullet(),
            glyphs.chevron(),
            glyphs.checkbox(false),
            glyphs.checkbox(true),
            glyphs.degree(),
            glyphs.v_rule(),
            glyphs.temp_unit(false),
            glyphs.temp_unit(true),
        ] {
            assert!(sym.is_ascii(), "expected ASCII glyph, got `{sym}`");
        }
        for i in 1..=8 {
            assert!(glyphs.screen_icon(i).is_ascii());
        }
        for code in [0, 1, 3, 45, 51, 61, 71, 95, -1] {
            assert!(glyphs.weather(code).is_ascii(), "weather {code}");
        }
        assert!(glyphs.grid_guide().is_ascii());
    }
}
