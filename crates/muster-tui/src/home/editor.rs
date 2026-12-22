//! Layout Editor state (`e` on Home): move (`hjkl`), resize (`HJKL`), add from the widget
//! catalog (`a`), remove (`#`), `esc` save & exit (SPEC §7.1, §12.4). Every operation keeps
//! widgets inside the 12-column grid and refuses overlaps.

use muster_core::config::WidgetConfig;
use muster_core::config::{
    GITHUB_WIDGET_KINDS, JIRA_WIDGET_KINDS, LINEAR_WIDGET_KINDS, LOCAL_WIDGET_KINDS,
    NEWS_WIDGET_KINDS,
};

use crate::home::grid::{Cell, GRID_COLS, MAX_GRID_ROWS, can_place, find_free_slot};
use crate::home::persist::EditedWidget;
use crate::pane_search::PaneSearch;

/// Catalog entry: widget kind, one-line description, default size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    pub kind: &'static str,
    pub description: &'static str,
    pub w: u16,
    pub h: u16,
}

/// The widget catalog shown by `a` (Productivity, Ambient, then News placeholders).
#[must_use]
pub fn catalog() -> Vec<CatalogEntry> {
    let describe = |kind: &str| -> (&'static str, u16, u16) {
        match kind {
            "brief" => ("Daily Brief: meetings, top-3, overdue, wins", 8, 4),
            "agenda" => ("Today's events + time blocks, countdown", 4, 8),
            "tasks" => ("Any saved view (default: Next up)", 6, 6),
            "inbox" => ("Untriaged count + latest captures", 4, 4),
            "focus" => ("Pomodoro control + today's focus total", 4, 4),
            "capacity" => ("Planned vs available, week burndown", 6, 4),
            "stats" => ("Completed this week, streak, time per workspace", 6, 4),
            "countdown" => ("Days until named dates", 4, 4),
            "clock" => ("Big clock + world clocks", 4, 4),
            "weather" => ("Current weather + today (Open-Meteo)", 4, 4),
            "system" => ("CPU / memory / battery sparkline", 4, 4),
            "quote" => ("Quote of the day (custom file)", 6, 3),
            "tip" => ("Muster key tip of the day", 6, 3),
            "command" => ("Shell command output on an interval", 6, 6),
            "markdown" => ("Pinned markdown file", 6, 6),
            "feed" => ("Merged news feed (HN, Lobsters, dev.to)", 6, 6),
            "github_trending" => ("GitHub Trending repositories", 6, 6),
            "oss_news" => ("Open-source news RSS bundle", 6, 6),
            "releases" => ("New releases of watched repos", 6, 6),
            "arxiv" => ("arXiv papers (opt-in categories)", 6, 6),
            "digest" => ("AI feed digest (daily summary)", 12, 4),
            "github_inbox" => ("GitHub reviews, assigned work, failing CI", 6, 6),
            "github_notifications" => ("Unread GitHub notifications by repo", 6, 6),
            "repo_pulse" => ("Stars / issues / PRs with sparkline deltas", 6, 4),
            "linear" => ("My Linear issues by state for the current cycle", 6, 8),
            "jira" => ("My open Jira issues + sprint progress", 6, 6),
            _ => ("", 4, 4),
        }
    };
    LOCAL_WIDGET_KINDS
        .iter()
        .chain(NEWS_WIDGET_KINDS.iter())
        .chain(GITHUB_WIDGET_KINDS.iter())
        .chain(LINEAR_WIDGET_KINDS.iter())
        .chain(JIRA_WIDGET_KINDS.iter())
        .map(|kind| {
            let (description, w, h) = describe(kind);
            CatalogEntry {
                kind,
                description,
                w,
                h,
            }
        })
        .collect()
}

/// Layout Editor modal state for one Home page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutEditorState {
    pub page: usize,
    pub widgets: Vec<EditedWidget>,
    pub selected: usize,
    /// Widget count of the page when the editor opened (detects external file edits).
    pub original_count: usize,
    /// `Some(cursor)` while the `a` catalog picker is open.
    pub catalog: Option<usize>,
    pub catalog_search: PaneSearch,
    pub widget_search: PaneSearch,
    /// Last bounds / overlap message (shown in the editor footer).
    pub message: Option<String>,
    pub changed: bool,
    /// Id of the entry toast that lists the editor keys; the footer hints stay hidden while
    /// that toast is on screen so the keys are not shown twice.
    pub hint_toast: Option<u64>,
    /// Key bound to "add widget" (`keys.toml`), named when the page has no widget to edit.
    pub add_key: Option<String>,
}

impl LayoutEditorState {
    /// Start editing `widgets` of page `page`.
    #[must_use]
    pub fn new(page: usize, widgets: &[WidgetConfig]) -> Self {
        Self {
            page,
            widgets: widgets
                .iter()
                .enumerate()
                .map(|(i, w)| EditedWidget {
                    config: w.clone(),
                    orig_index: Some(i),
                })
                .collect(),
            selected: 0,
            original_count: widgets.len(),
            catalog: None,
            catalog_search: PaneSearch::default(),
            widget_search: PaneSearch::default(),
            message: None,
            changed: false,
            hint_toast: None,
            add_key: None,
        }
    }

    /// Grid cells of all widgets.
    #[must_use]
    pub fn cells(&self) -> Vec<Cell> {
        self.widgets
            .iter()
            .map(|w| Cell::new(w.config.col, w.config.row, w.config.w, w.config.h))
            .collect()
    }

    /// Current widget configs (applied to the in-memory Home config on save).
    #[must_use]
    pub fn configs(&self) -> Vec<WidgetConfig> {
        self.widgets.iter().map(|w| w.config.clone()).collect()
    }

    fn try_set(&mut self, cand: Cell, verb: &str) -> bool {
        let Some(w) = self.widgets.get(self.selected) else {
            self.message = Some(crate::key_labels::with_hint(
                "No widget selected",
                self.add_key
                    .as_ref()
                    .map(|k| format!("press {k} to add one")),
            ));
            return false;
        };
        let current = Cell::new(w.config.col, w.config.row, w.config.w, w.config.h);
        if cand == current {
            return false;
        }
        if !cand.in_bounds() {
            self.message = Some(format!("Cannot {verb}: edge of the 12-column grid"));
            return false;
        }
        if !can_place(&self.cells(), Some(self.selected), cand) {
            self.message = Some(format!("Cannot {verb}: another widget is in the way"));
            return false;
        }
        if let Some(w) = self.widgets.get_mut(self.selected) {
            w.config.col = cand.col;
            w.config.row = cand.row;
            w.config.w = cand.w;
            w.config.h = cand.h;
        }
        self.message = None;
        self.changed = true;
        true
    }

    fn selected_cell(&self) -> Option<Cell> {
        self.widgets
            .get(self.selected)
            .map(|w| Cell::new(w.config.col, w.config.row, w.config.w, w.config.h))
    }

    /// Move the selected widget by `(dx, dy)` grid units.
    pub fn move_by(&mut self, dx: i32, dy: i32) -> bool {
        let Some(c) = self.selected_cell() else {
            return self.try_set(Cell::new(0, 0, 1, 1), "move");
        };
        let col = i32::from(c.col) + dx;
        let row = i32::from(c.row) + dy;
        if col < 0 || row < 0 {
            self.message = Some("Cannot move: edge of the 12-column grid".to_owned());
            return false;
        }
        let cand = Cell::new(
            u16::try_from(col).unwrap_or(GRID_COLS),
            u16::try_from(row).unwrap_or(MAX_GRID_ROWS),
            c.w,
            c.h,
        );
        self.try_set(cand, "move")
    }

    /// Resize the selected widget by `(dw, dh)` grid units (minimum 1x1).
    pub fn resize_by(&mut self, dw: i32, dh: i32) -> bool {
        let Some(c) = self.selected_cell() else {
            return self.try_set(Cell::new(0, 0, 1, 1), "resize");
        };
        let w = i32::from(c.w) + dw;
        let h = i32::from(c.h) + dh;
        if w < 1 || h < 1 {
            self.message = Some("Cannot resize: minimum size is 1x1".to_owned());
            return false;
        }
        let cand = Cell::new(
            c.col,
            c.row,
            u16::try_from(w).unwrap_or(GRID_COLS + 1),
            u16::try_from(h).unwrap_or(MAX_GRID_ROWS + 1),
        );
        self.try_set(cand, "resize")
    }

    /// Add a widget of catalog `entry` at the first free slot and select it.
    ///
    /// Returns `false` (with a footer message) when the page has no free slot of that size;
    /// widgets never overlap.
    pub fn add(&mut self, entry: CatalogEntry) -> bool {
        let Some(slot) = find_free_slot(&self.cells(), entry.w, entry.h) else {
            self.message = Some(format!(
                "No room for {} ({}x{}): remove or shrink a widget first",
                entry.kind, entry.w, entry.h
            ));
            return false;
        };
        let mut config = WidgetConfig::new(entry.kind, slot.col, slot.row, slot.w, slot.h);
        if entry.kind == "tasks" {
            config.view = Some("Next up".to_owned());
        }
        self.widgets.push(EditedWidget {
            config,
            orig_index: None,
        });
        self.selected = self.widgets.len() - 1;
        self.changed = true;
        self.message = Some(format!(
            "Added {} at col {}, row {}",
            entry.kind, slot.col, slot.row
        ));
        true
    }

    /// Remove the selected widget.
    pub fn remove(&mut self) -> Option<EditedWidget> {
        if self.widgets.is_empty() {
            self.message = Some("No widget to remove".to_owned());
            return None;
        }
        let removed = self.widgets.remove(self.selected);
        self.selected = self.selected.min(self.widgets.len().saturating_sub(1));
        self.changed = true;
        self.message = Some(format!("Removed {}", removed.config.kind));
        Some(removed)
    }

    /// Select the next / previous widget in reading order.
    pub fn cycle(&mut self, forward: bool) {
        let order = crate::home::grid::reading_order(&self.cells());
        if order.is_empty() {
            return;
        }
        let pos = order.iter().position(|&i| i == self.selected).unwrap_or(0);
        let next = if forward {
            (pos + 1) % order.len()
        } else {
            (pos + order.len() - 1) % order.len()
        };
        self.selected = order[next];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> LayoutEditorState {
        LayoutEditorState::new(
            0,
            &[
                WidgetConfig::new("brief", 0, 0, 8, 4),
                WidgetConfig::new("agenda", 8, 0, 4, 8),
            ],
        )
    }

    #[test]
    fn move_stays_in_grid_and_avoids_overlap() {
        let mut e = editor();
        assert!(!e.move_by(-1, 0), "left edge");
        assert!(!e.move_by(1, 0), "agenda blocks the move right");
        assert!(e.message.as_deref().unwrap().contains("in the way"));
        assert!(e.move_by(0, 1));
        assert_eq!(e.widgets[0].config.row, 1);
        assert!(!e.move_by(0, -2), "top edge");
        e.selected = 1;
        assert!(!e.move_by(1, 0), "right edge of 12 columns");
        assert!(e.message.as_deref().unwrap().contains("12-column"));
    }

    #[test]
    fn resize_bounds() {
        let mut e = editor();
        assert!(!e.resize_by(1, 0), "would overlap agenda");
        assert!(e.resize_by(-7, 0));
        assert_eq!(e.widgets[0].config.w, 1);
        assert!(!e.resize_by(-1, 0), "minimum width 1");
        assert!(e.resize_by(0, 2));
        e.selected = 1;
        assert!(!e.resize_by(1, 0), "cannot leave the grid");
        assert!(e.resize_by(-1, 1));
        assert_eq!((e.widgets[1].config.w, e.widgets[1].config.h), (3, 9));
    }

    #[test]
    fn add_places_in_free_slot_and_remove_clamps_selection() {
        let mut e = editor();
        let clock = catalog().into_iter().find(|c| c.kind == "clock").unwrap();
        assert!(e.add(clock));
        assert_eq!(e.selected, 2);
        let c = e.cells()[2];
        assert_eq!((c.col, c.row), (0, 4));
        for (i, a) in e.cells().iter().enumerate() {
            for b in e.cells().iter().skip(i + 1) {
                assert!(!a.overlaps(*b));
            }
        }
        assert!(e.widgets[2].orig_index.is_none());
        e.remove();
        assert_eq!(e.selected, 1);
        e.remove();
        e.remove();
        assert!(e.widgets.is_empty());
        assert!(e.remove().is_none());
        assert!(!e.move_by(1, 0));
    }

    #[test]
    fn add_on_full_page_is_refused_without_overlap() {
        let mut e = editor();
        e.widgets = vec![EditedWidget {
            config: WidgetConfig::new("brief", 0, 0, GRID_COLS, MAX_GRID_ROWS),
            orig_index: Some(0),
        }];
        e.changed = false;
        let clock = catalog().into_iter().find(|c| c.kind == "clock").unwrap();
        assert!(!e.add(clock));
        assert_eq!(e.widgets.len(), 1, "nothing added");
        assert!(!e.changed);
        assert!(
            e.message
                .as_deref()
                .unwrap()
                .starts_with("No room for clock")
        );
    }

    #[test]
    fn catalog_lists_all_local_widgets_first() {
        let cat = catalog();
        assert_eq!(
            cat.len(),
            LOCAL_WIDGET_KINDS.len()
                + NEWS_WIDGET_KINDS.len()
                + GITHUB_WIDGET_KINDS.len()
                + LINEAR_WIDGET_KINDS.len()
                + JIRA_WIDGET_KINDS.len()
        );
        assert_eq!(cat[0].kind, "brief");
        assert!(cat.iter().all(|c| !c.description.is_empty()));
    }

    #[test]
    fn b32_catalog_uses_user_facing_digest_description() {
        let cat = catalog();
        let digest = cat.iter().find(|e| e.kind == "digest").expect("digest");
        assert!(
            !digest.description.contains("AI ticket"),
            "catalog should not expose internal wording: {}",
            digest.description
        );
    }
}
