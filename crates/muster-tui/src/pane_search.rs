//! Shared incremental in-pane search state (`/` to search, `n`/`N` next/prev, `esc` to clear).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

/// Outcome of passing a [`KeyEvent`] to [`PaneSearch::handle_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKeyOutcome {
    /// Key was not handled by in-pane search; caller should process it normally.
    Ignored,
    /// Search state changed (typing, `n`/`N`, `enter`, or `esc` cleared), with optional jump target.
    Consumed { jump_to: Option<usize> },
}

/// Reusable incremental in-pane search state for long lists and overlays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneSearch {
    /// Whether the search input bar is actively capturing typed characters.
    pub active: bool,
    /// Current search query (non-empty means matches remain active after `Enter`).
    pub query: String,
    /// Sorted indices of matching items in the pane.
    pub matches: Vec<usize>,
    /// Current cursor inside `matches` (for `n` / `N`).
    pub match_cursor: usize,
}

impl PaneSearch {
    /// Whether any search UI (input bar or active query badge) should be shown.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.active || !self.query.is_empty()
    }

    /// Clear search state completely.
    pub fn clear(&mut self) {
        self.active = false;
        self.query.clear();
        self.matches.clear();
        self.match_cursor = 0;
    }

    /// Index of the currently selected match, if any.
    #[must_use]
    pub fn current_match(&self) -> Option<usize> {
        self.matches.get(self.match_cursor).copied()
    }

    /// Whether `index` is one of the current matches.
    #[must_use]
    pub fn is_match(&self, index: usize) -> bool {
        self.matches.binary_search(&index).is_ok()
    }

    /// Human-readable status label (e.g. `"/rust (1/3)"`).
    #[must_use]
    pub fn status_label(&self) -> Option<String> {
        if !self.is_visible() {
            return None;
        }
        if self.query.is_empty() {
            Some("/_".to_owned())
        } else if self.matches.is_empty() {
            Some(format!("/{} (0/0)", self.query))
        } else {
            Some(format!(
                "/{} ({}/{})",
                self.query,
                self.match_cursor + 1,
                self.matches.len()
            ))
        }
    }

    /// Render a single-line search bar for the bottom of a pane/overlay.
    #[must_use]
    pub fn render_bar(&self, theme: &Theme) -> Line<'static> {
        let cursor = if self.active { "_" } else { "" };
        let count = if self.query.is_empty() {
            String::new()
        } else if self.matches.is_empty() {
            "  0/0".to_owned()
        } else {
            format!("  {}/{}", self.match_cursor + 1, self.matches.len())
        };
        let hint = if self.active {
            "  enter confirm  esc clear"
        } else {
            "  n/N next/prev  / search  esc clear"
        };
        Line::from(vec![
            Span::styled(" /", theme.accent_style()),
            Span::styled(format!("{}{cursor}", self.query), theme.base_style()),
            Span::styled(count, theme.info_style()),
            Span::styled(hint, theme.muted_style()),
        ])
    }

    /// Recompute `matches` from `items` (case-insensitive substring match) and return the
    /// index of the current match if any.
    pub fn update_matches<I, S>(&mut self, items: I) -> Option<usize>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.matches.clear();
        self.match_cursor = 0;
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        for (idx, item) in items.into_iter().enumerate() {
            if item.as_ref().to_lowercase().contains(&needle) {
                self.matches.push(idx);
            }
        }
        self.current_match()
    }

    /// Recompute `matches` against a changed item list (refresh, source switch) while keeping
    /// the query and, when it still matches, the current match. Every stored index is then
    /// in range for `items`, so `n` / `N` can never jump past the end of a shrunk list.
    pub fn refresh_matches<I, S>(&mut self, items: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if self.query.trim().is_empty() {
            self.matches.clear();
            self.match_cursor = 0;
            return;
        }
        let previous = self.current_match();
        let cursor = self.match_cursor;
        self.update_matches(items);
        self.match_cursor = previous
            .and_then(|p| self.matches.iter().position(|m| *m == p))
            .unwrap_or_else(|| cursor.min(self.matches.len().saturating_sub(1)));
    }

    /// Handle a key event for in-pane search.
    ///
    /// `items` is invoked only when the query changes so callers avoid allocating on unrelated keys.
    pub fn handle_key<F, I, S>(&mut self, key: KeyEvent, items: F) -> SearchKeyOutcome
    where
        F: FnOnce() -> I,
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if self.active {
            match key.code {
                KeyCode::Esc => {
                    self.clear();
                    return SearchKeyOutcome::Consumed { jump_to: None };
                }
                KeyCode::Enter => {
                    self.active = false;
                    return SearchKeyOutcome::Consumed {
                        jump_to: self.current_match(),
                    };
                }
                KeyCode::Char('u')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.query.clear();
                    let jump_to = self.update_matches(items());
                    return SearchKeyOutcome::Consumed { jump_to };
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    let jump_to = self.update_matches(items());
                    return SearchKeyOutcome::Consumed { jump_to };
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.query.push(c);
                    let jump_to = self.update_matches(items());
                    return SearchKeyOutcome::Consumed { jump_to };
                }
                _ => return SearchKeyOutcome::Consumed { jump_to: None },
            }
        }

        if key.modifiers.is_empty() && key.code == KeyCode::Char('/') {
            self.active = true;
            self.query.clear();
            self.matches.clear();
            self.match_cursor = 0;
            return SearchKeyOutcome::Consumed { jump_to: None };
        }
        if !self.query.is_empty() {
            if key.modifiers.is_empty() && key.code == KeyCode::Esc {
                self.clear();
                return SearchKeyOutcome::Consumed { jump_to: None };
            }
            if key.modifiers.is_empty() && key.code == KeyCode::Char('n') {
                if !self.matches.is_empty() {
                    self.match_cursor = (self.match_cursor + 1) % self.matches.len();
                }
                return SearchKeyOutcome::Consumed {
                    jump_to: self.current_match(),
                };
            }
            if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                && key.code == KeyCode::Char('N')
            {
                if !self.matches.is_empty() {
                    self.match_cursor =
                        (self.match_cursor + self.matches.len() - 1) % self.matches.len();
                }
                return SearchKeyOutcome::Consumed {
                    jump_to: self.current_match(),
                };
            }
        }

        SearchKeyOutcome::Ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn refresh_matches_keeps_indices_in_range_and_current_match() {
        let mut s = PaneSearch::default();
        for c in ['/', 't'] {
            s.handle_key(k(KeyCode::Char(c)), || ["a", "t1", "b", "t2", "t3"]);
        }
        s.handle_key(k(KeyCode::Enter), || ["a", "t1", "b", "t2", "t3"]);
        s.handle_key(k(KeyCode::Char('n')), || ["a", "t1", "b", "t2", "t3"]);
        assert_eq!(s.current_match(), Some(3));
        // The list shrank: the old match at index 3 is gone.
        s.refresh_matches(["t1", "x"]);
        assert_eq!(s.matches, vec![0]);
        assert_eq!(s.current_match(), Some(0));
        assert_eq!(
            s.handle_key(k(KeyCode::Char('n')), || ["t1", "x"]),
            SearchKeyOutcome::Consumed { jump_to: Some(0) }
        );
        // A refresh that still contains the current match keeps it selected.
        s.refresh_matches(["x", "y", "t1", "t9"]);
        assert_eq!(s.matches, vec![2, 3]);
        s.handle_key(k(KeyCode::Char('n')), || ["x", "y", "t1", "t9"]);
        assert_eq!(s.current_match(), Some(3));
        s.refresh_matches(["t0", "x", "y", "t1", "t9"]);
        assert_eq!(s.matches, vec![0, 3, 4]);
        assert_eq!(s.current_match(), Some(3));
    }

    #[test]
    fn incremental_search_cycle_and_clear() {
        let items = ["Alpha", "Beta task", "Gamma", "Delta Task"];
        let mut s = PaneSearch::default();
        assert_eq!(
            s.handle_key(k(KeyCode::Char('j')), || items),
            SearchKeyOutcome::Ignored
        );
        assert_eq!(
            s.handle_key(k(KeyCode::Char('/')), || items),
            SearchKeyOutcome::Consumed { jump_to: None }
        );
        assert!(s.active);

        assert_eq!(
            s.handle_key(k(KeyCode::Char('t')), || items),
            SearchKeyOutcome::Consumed { jump_to: Some(1) }
        );
        assert_eq!(
            s.handle_key(k(KeyCode::Char('a')), || items),
            SearchKeyOutcome::Consumed { jump_to: Some(1) }
        );
        assert_eq!(s.matches, vec![1, 3]);

        assert_eq!(
            s.handle_key(k(KeyCode::Enter), || items),
            SearchKeyOutcome::Consumed { jump_to: Some(1) }
        );
        assert!(!s.active);
        assert_eq!(
            s.handle_key(k(KeyCode::Char('n')), || items),
            SearchKeyOutcome::Consumed { jump_to: Some(3) }
        );
        assert_eq!(
            s.handle_key(
                KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
                || items
            ),
            SearchKeyOutcome::Consumed { jump_to: Some(1) }
        );
        assert_eq!(
            s.handle_key(k(KeyCode::Esc), || items),
            SearchKeyOutcome::Consumed { jump_to: None }
        );
        assert!(!s.is_visible());
        assert_eq!(
            s.handle_key(k(KeyCode::Esc), || items),
            SearchKeyOutcome::Ignored
        );
    }
}
