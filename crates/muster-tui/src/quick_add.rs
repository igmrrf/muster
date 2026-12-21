//! Floating Quick-add modal state, live `muster-core` parsing, fuzzy autocomplete,
//! and inline confirmation prompts for unknown `@workspace`, `+project`, and `^category` (§6.1).

use std::collections::HashSet;

use jiff::Timestamp;
use muster_core::{
    Category, Context, DisplayId, KnownProject, KnownWorkspace, ParsedQuickAdd, Project,
    QuickAddContext, QuickAddError, Tag, Task, Workspace, parse_quick_add,
};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

use crate::tasks_state::ts_to_local_zoned;

/// Which entity sigil is currently being autocompleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteKind {
    Workspace,
    Project,
    Tag,
    Category,
}

impl AutocompleteKind {
    #[must_use]
    pub const fn sigil(self) -> char {
        match self {
            Self::Workspace => '@',
            Self::Project => '+',
            Self::Tag => '#',
            Self::Category => '^',
        }
    }
}

/// One fuzzy-matched autocomplete suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteItem {
    pub kind: AutocompleteKind,
    pub insert_value: String,
    pub label: String,
    pub detail: String,
}

/// Inline confirmation prompt when saving with an unknown `@workspace`, `+project`, or `^category`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEntityConfirm {
    pub kind: AutocompleteKind,
    pub name: String,
    pub suggestion: Option<String>,
    pub open_detail: bool,
    pub keep_open: bool,
}

/// Save mode triggered by `enter`, `shift-enter`, or `ctrl-enter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAddSaveMode {
    /// `enter`: save and close modal.
    SaveAndClose,
    /// `shift-enter`: save and open Detail pane on the new task.
    SaveAndOpenDetail,
    /// `ctrl-enter`: save and keep modal open for rapid multi-capture.
    SaveAndKeepOpen,
}

/// Complete state of the floating Quick-add modal (`a` context-aware / `A` bare).
#[derive(Debug, Clone)]
pub struct QuickAddState {
    pub input: String,
    pub cursor: usize,
    /// Whether this modal was opened context-aware (`a`) vs bare (`A`).
    pub context_aware: bool,
    /// Active single-workspace slug when `context_aware` is true.
    pub context_workspace: Option<String>,
    /// Live deterministic parse result (updated on every keystroke).
    pub parsed: Option<ParsedQuickAdd>,
    pub parse_error: Option<String>,
    /// Active fuzzy autocomplete suggestions for the token under cursor.
    pub suggestions: Vec<AutocompleteItem>,
    pub selected_suggestion: usize,
    /// Pending inline confirmation for an unresolved `@workspace`, `+project`, or `^category`.
    pub pending_confirm: Option<PendingEntityConfirm>,
    /// Confirmed entity creations for the current input.
    pub confirmed_create_workspace: bool,
    pub confirmed_create_project: bool,
    pub confirmed_create_category: bool,
}

impl QuickAddState {
    /// Create a fresh Quick-add state.
    #[must_use]
    pub fn new(context_aware: bool, active_context: Context, workspaces: &[Workspace]) -> Self {
        let context_workspace = if context_aware {
            match active_context {
                Context::All => None,
                Context::Workspace(id) => workspaces
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.slug.clone()),
            }
        } else {
            None
        };

        Self {
            input: String::new(),
            cursor: 0,
            context_aware,
            context_workspace,
            parsed: None,
            parse_error: None,
            suggestions: Vec::new(),
            selected_suggestion: 0,
            pending_confirm: None,
            confirmed_create_workspace: false,
            confirmed_create_project: false,
            confirmed_create_category: false,
        }
    }

    /// Insert a character at cursor position.
    pub fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.pending_confirm = None;
    }

    /// Delete the character immediately before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = prev_char_boundary(&self.input, self.cursor);
        self.input.drain(prev..self.cursor);
        self.cursor = prev;
        self.pending_confirm = None;
    }

    /// Move cursor left by one character.
    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = prev_char_boundary(&self.input, self.cursor);
        }
    }

    /// Move cursor right by one character.
    pub fn move_right(&mut self) {
        if self.cursor < self.input.len() {
            self.cursor = next_char_boundary(&self.input, self.cursor);
        }
    }

    /// Reset input for `ctrl-enter` rapid multi-capture while keeping context settings.
    pub fn clear_for_next(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.parsed = None;
        self.parse_error = None;
        self.suggestions.clear();
        self.selected_suggestion = 0;
        self.pending_confirm = None;
        self.confirmed_create_workspace = false;
        self.confirmed_create_project = false;
        self.confirmed_create_category = false;
    }

    /// Re-run deterministic `parse_quick_add` and refresh fuzzy autocomplete suggestions.
    pub fn reparse(
        &mut self,
        workspaces: &[Workspace],
        projects: &[Project],
        categories: &[Category],
        tags: &[Tag],
        tasks: &[Task],
        now: Timestamp,
    ) {
        let ctx = build_quick_add_context(
            self.context_workspace.clone(),
            workspaces,
            projects,
            categories,
            tags,
            tasks,
            now,
        );

        if self.input.trim().is_empty() {
            self.parsed = None;
            self.parse_error = None;
        } else {
            match parse_quick_add(&self.input, &ctx) {
                Ok(mut parsed) => {
                    // In TUI, we always know the full project catalog (even when empty),
                    // so any unknown `+project` must trigger inline confirmation (§6.1).
                    if let Some(proj_name) = &parsed.project
                        && parsed.unresolved.project.is_none()
                    {
                        let ws_id = workspaces
                            .iter()
                            .find(|w| w.slug.eq_ignore_ascii_case(&parsed.workspace))
                            .map(|w| w.id);
                        let exists = projects.iter().any(|p| {
                            ws_id.is_some_and(|wid| p.workspace_id == wid)
                                && (p.name.eq_ignore_ascii_case(proj_name)
                                    || p.slug.eq_ignore_ascii_case(proj_name))
                        });
                        if !exists {
                            parsed.unresolved.project = Some(muster_core::UnresolvedEntity {
                                name: proj_name.clone(),
                                suggestion: None,
                            });
                        }
                    }
                    // Same for `^category`: with every category deleted the parser has no
                    // catalog to flag it against, and the task would save uncategorised.
                    if let Some(cat_name) = &parsed.category
                        && parsed.unresolved.category.is_none()
                        && !categories
                            .iter()
                            .any(|c| c.name.eq_ignore_ascii_case(cat_name))
                    {
                        parsed.unresolved.category = Some(muster_core::UnresolvedEntity {
                            name: cat_name.clone(),
                            suggestion: None,
                        });
                    }
                    self.parsed = Some(parsed);
                    self.parse_error = None;
                }
                Err(QuickAddError::EmptyTitle) => {
                    self.parsed = None;
                    self.parse_error = Some("Title cannot be empty".to_owned());
                }
            }
        }

        self.refresh_autocomplete(workspaces, projects, categories, tags);
    }

    /// Accept the currently selected autocomplete suggestion into `input`.
    pub fn accept_suggestion(&mut self) -> bool {
        let Some(item) = self.suggestions.get(self.selected_suggestion).cloned() else {
            return false;
        };
        let Some((token_start, _kind, _query)) = active_sigil_token(&self.input, self.cursor)
        else {
            return false;
        };

        let formatted = if item.insert_value.contains(' ') {
            format!("{}\"{}\" ", item.kind.sigil(), item.insert_value)
        } else {
            format!("{}{} ", item.kind.sigil(), item.insert_value)
        };
        self.input
            .replace_range(token_start..self.cursor, &formatted);
        self.cursor = token_start + formatted.len();
        self.suggestions.clear();
        self.selected_suggestion = 0;
        true
    }

    /// Replace an unresolved entity token in `input` with its fuzzy suggestion.
    pub fn apply_unresolved_suggestion(
        &mut self,
        kind: AutocompleteKind,
        old_name: &str,
        new_name: &str,
    ) {
        let sigil = kind.sigil();
        let needle_plain = format!("{sigil}{old_name}");
        let needle_quoted = format!("{sigil}\"{old_name}\"");
        let replacement = if new_name.contains(' ') {
            format!("{sigil}\"{new_name}\"")
        } else {
            format!("{sigil}{new_name}")
        };
        if let Some(pos) = self.input.find(&needle_quoted) {
            self.input
                .replace_range(pos..pos + needle_quoted.len(), &replacement);
            self.cursor = self.input.len();
        } else if let Some(pos) = self.input.find(&needle_plain) {
            self.input
                .replace_range(pos..pos + needle_plain.len(), &replacement);
            self.cursor = self.input.len();
        }
    }

    /// Return the next unconfirmed unknown entity, if any.
    #[must_use]
    pub fn next_unconfirmed_entity(
        &self,
        save_mode: QuickAddSaveMode,
    ) -> Option<PendingEntityConfirm> {
        let parsed = self.parsed.as_ref()?;
        let open_detail = save_mode == QuickAddSaveMode::SaveAndOpenDetail;
        let keep_open = save_mode == QuickAddSaveMode::SaveAndKeepOpen;

        if let Some(ws) = &parsed.unresolved.workspace
            && !self.confirmed_create_workspace
        {
            return Some(PendingEntityConfirm {
                kind: AutocompleteKind::Workspace,
                name: ws.name.clone(),
                suggestion: ws.suggestion.clone(),
                open_detail,
                keep_open,
            });
        }
        if let Some(proj) = &parsed.unresolved.project
            && !self.confirmed_create_project
        {
            return Some(PendingEntityConfirm {
                kind: AutocompleteKind::Project,
                name: proj.name.clone(),
                suggestion: proj.suggestion.clone(),
                open_detail,
                keep_open,
            });
        }
        if let Some(cat) = &parsed.unresolved.category
            && !self.confirmed_create_category
        {
            return Some(PendingEntityConfirm {
                kind: AutocompleteKind::Category,
                name: cat.name.clone(),
                suggestion: cat.suggestion.clone(),
                open_detail,
                keep_open,
            });
        }
        None
    }

    fn refresh_autocomplete(
        &mut self,
        workspaces: &[Workspace],
        projects: &[Project],
        categories: &[Category],
        tags: &[Tag],
    ) {
        let Some((_start, kind, query)) = active_sigil_token(&self.input, self.cursor) else {
            self.suggestions.clear();
            self.selected_suggestion = 0;
            return;
        };

        let candidates: Vec<AutocompleteItem> = match kind {
            AutocompleteKind::Workspace => workspaces
                .iter()
                .map(|w| AutocompleteItem {
                    kind,
                    insert_value: w.slug.clone(),
                    label: format!("@{}", w.slug),
                    detail: w.name.clone(),
                })
                .collect(),
            AutocompleteKind::Project => projects
                .iter()
                .map(|p| {
                    let ws_slug = workspaces
                        .iter()
                        .find(|w| w.id == p.workspace_id)
                        .map_or("personal", |w| w.slug.as_str());
                    AutocompleteItem {
                        kind,
                        insert_value: p.name.clone(),
                        label: format!("+{}", p.name),
                        detail: format!("@{ws_slug}"),
                    }
                })
                .collect(),
            AutocompleteKind::Tag => tags
                .iter()
                .map(|t| AutocompleteItem {
                    kind,
                    insert_value: t.name.clone(),
                    label: format!("#{}", t.name),
                    detail: "tag".to_owned(),
                })
                .collect(),
            AutocompleteKind::Category => categories
                .iter()
                .map(|c| AutocompleteItem {
                    kind,
                    insert_value: c.name.clone(),
                    label: format!("^{}", c.name),
                    detail: "category".to_owned(),
                })
                .collect(),
        };

        if query.is_empty() {
            self.suggestions = candidates.into_iter().take(6).collect();
            self.selected_suggestion = self
                .selected_suggestion
                .min(self.suggestions.len().saturating_sub(1));
            return;
        }

        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, AutocompleteItem)> = Vec::new();

        for item in candidates {
            let haystack = format!("{} {}", item.insert_value, item.detail);
            if let Some(score) = pattern.score(Utf32Str::new(&haystack, &mut buf), &mut matcher) {
                scored.push((score, item));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
        self.suggestions = scored.into_iter().take(6).map(|(_, item)| item).collect();
        self.selected_suggestion = self
            .selected_suggestion
            .min(self.suggestions.len().saturating_sub(1));
    }
}

/// Build a [`QuickAddContext`] from the live TUI snapshot state.
#[must_use]
pub fn build_quick_add_context(
    active_context: Option<String>,
    workspaces: &[Workspace],
    projects: &[Project],
    categories: &[Category],
    tags: &[Tag],
    tasks: &[Task],
    now: Timestamp,
) -> QuickAddContext {
    let zoned = ts_to_local_zoned(now);
    let mut ctx = QuickAddContext::new(zoned);
    ctx.active_context = active_context;
    ctx.default_workspace = "personal".to_owned();
    ctx.known_workspaces = workspaces
        .iter()
        .map(|w| KnownWorkspace {
            slug: w.slug.clone(),
            ai_enabled: w.ai_enabled.unwrap_or(true),
            eod_time: None,
        })
        .collect();
    ctx.known_projects = projects
        .iter()
        .filter_map(|p| {
            let ws = workspaces.iter().find(|w| w.id == p.workspace_id)?;
            Some(KnownProject::new(p.name.clone(), ws.slug.clone()))
        })
        .collect();
    ctx.known_categories = categories.iter().map(|c| c.name.clone()).collect();
    ctx.known_tags = tags.iter().map(|t| t.name.clone()).collect();
    let known_ids: HashSet<DisplayId> = tasks
        .iter()
        .filter(|t| !t.is_deleted())
        .map(|t| t.display_id)
        .collect();
    ctx.known_task_ids = Some(known_ids);
    ctx
}

fn active_sigil_token(input: &str, cursor: usize) -> Option<(usize, AutocompleteKind, &str)> {
    let before = input.get(..cursor)?;
    // Stop autocompleting inside verbatim description after `//`.
    if before.contains(" //") || before.starts_with("//") {
        return None;
    }
    let token_start = before.rfind(char::is_whitespace).map_or(0, |idx| idx + 1);
    let token = &before[token_start..];
    let first = token.chars().next()?;
    let kind = match first {
        '@' => AutocompleteKind::Workspace,
        '+' => AutocompleteKind::Project,
        '#' => AutocompleteKind::Tag,
        '^' => AutocompleteKind::Category,
        _ => return None,
    };
    let query = token[first.len_utf8()..].trim_start_matches('"');
    Some((token_start, kind, query))
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = (idx + 1).min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}
