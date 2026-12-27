//! View state & transitions: §6.5 query filtering (`/` live filter, smart lists, saved
//! views), Tasks layouts (List / Board / Tree, SPEC §6.4), Inbox Triage mode (§11 #3), global
//! FTS5 palette search, and best-effort mouse click/drag on the Board.
//!
//! Lives beside `model.rs` as `impl Model` blocks so the shared model file only carries small
//! registration hunks.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use jiff::tz::TimeZone;
use muster_core::{
    EvalContext, ProjectId, Query, SavedView, SavedViewId, SortKey, Task, TaskId, TaskStatus,
    ViewLayout, is_builtin_smart_list, parse_query,
};
use muster_store::{SearchHit, SearchKind};
use ratatui::layout::Rect;

use crate::db::DbRequest;
use crate::detail::DetailState;
use crate::key_labels::UNDO_HINT;
use crate::key_labels::{key_pair, legend, with_hint};
use crate::keymap::{Action, KeyScope};
use crate::model::{
    EffectCmd, FocusPane, Model, Overlay, PaletteCommand, PaletteItem, Screen, ToastLevel,
};
use crate::motion::MotionEvent;
use crate::tasks_state::{InlinePromptKind, InlinePromptState};

/// Kanban columns in workflow order (SPEC §5.4). `someday` / `cancelled` are hidden from the
/// Board (parked / terminal-without-history), matching "hidden from default views".
pub const BOARD_COLUMNS: [TaskStatus; 6] = [
    TaskStatus::Inbox,
    TaskStatus::Todo,
    TaskStatus::Next,
    TaskStatus::InProgress,
    TaskStatus::Waiting,
    TaskStatus::Done,
];

/// Default number of outline levels shown expanded in Tree layout (project → task → subtask).
pub const TREE_DEFAULT_LEVELS: usize = 3;

/// Tasks screen layout (SPEC §6.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TaskLayout {
    #[default]
    List,
    Board,
    Tree,
}

impl TaskLayout {
    /// Next layout in the `w` cycle.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::List => Self::Board,
            Self::Board => Self::Tree,
            Self::Tree => Self::List,
        }
    }

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::List => "List",
            Self::Board => "Board",
            Self::Tree => "Tree",
        }
    }

    /// Convert from a stored [`ViewLayout`] (`calendar` falls back to List).
    #[must_use]
    pub const fn from_view(layout: ViewLayout) -> Self {
        match layout {
            ViewLayout::Board => Self::Board,
            ViewLayout::Tree => Self::Tree,
            ViewLayout::List | ViewLayout::Calendar => Self::List,
        }
    }

    /// Convert to the stored [`ViewLayout`].
    #[must_use]
    pub const fn to_view(self) -> ViewLayout {
        match self {
            Self::List => ViewLayout::List,
            Self::Board => ViewLayout::Board,
            Self::Tree => ViewLayout::Tree,
        }
    }
}

/// Board cursor (column index into [`BOARD_COLUMNS`], row within that column).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardState {
    pub col: usize,
    pub row: usize,
}

/// Fold key for Tree layout nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeKey {
    /// A project group (`None` = tasks without a project).
    Project(Option<ProjectId>),
    /// A task with subtasks.
    Task(TaskId),
}

/// Kind of a rendered Tree row.
#[derive(Debug, Clone)]
pub enum TreeRowKind<'a> {
    Project {
        id: Option<ProjectId>,
        label: String,
        count: usize,
    },
    Task(&'a Task),
}

/// One visible Tree row.
#[derive(Debug, Clone)]
pub struct TreeRow<'a> {
    /// Outline level (projects are level 0, top-level tasks 1, subtasks 2, ...).
    pub depth: usize,
    pub key: TreeKey,
    pub kind: TreeRowKind<'a>,
    /// Number of direct children (tasks) under this node.
    pub child_count: usize,
    pub expanded: bool,
    /// Key of the parent node (for `zc` on a leaf).
    pub parent: Option<TreeKey>,
}

/// Inbox Triage mode session state (§11 #3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriageState {
    /// Items processed (status set or deleted) this session. Recounted from
    /// `acted` after every snapshot, so `u` / `ctrl-r` keep it accurate.
    pub processed: usize,
    /// Distinct items currently skipped with `→` (excluding items later processed).
    pub skipped: usize,
    /// Last task acted on (restored as the current card after `u`).
    pub last_acted: Option<TaskId>,
    /// Distinct tasks moved or deleted by a triage action this session.
    pub acted: Vec<TaskId>,
    /// Distinct tasks skipped with `→` that have not since been processed.
    pub skipped_ids: Vec<TaskId>,
}

impl TriageState {
    fn note_acted(&mut self, id: TaskId) {
        self.processed += 1;
        self.last_acted = Some(id);
        if !self.acted.contains(&id) {
            self.acted.push(id);
        }
        self.skipped_ids.retain(|&x| x != id);
        self.skipped = self.skipped_ids.len();
    }

    fn note_skipped(&mut self, id: TaskId) {
        if !self.skipped_ids.contains(&id) {
            self.skipped_ids.push(id);
        }
        self.skipped = self.skipped_ids.len();
    }
}

/// Hit-test geometry written by the Board renderer and read by mouse handling.
#[derive(Debug, Clone, Default)]
pub struct BoardHitMap {
    /// `(column rect, column index)`.
    pub columns: Vec<(Rect, usize)>,
    /// `(card rect, column index, row index)`.
    pub cards: Vec<(Rect, usize, usize)>,
}

/// Query, saved-view and layout state carried by [`Model`].
#[derive(Debug, Clone, Default)]
pub struct TaskViewState {
    pub layout: TaskLayout,
    pub board: BoardState,
    pub tree_folds: HashMap<TreeKey, bool>,
    pub triage: Option<TriageState>,
    pub saved_views: Vec<SavedView>,
    pub active_view: Option<SavedViewId>,
    /// Last successfully parsed `/` filter.
    pub filter_query: Query,
    /// Parse error for the current `/` filter text (shown inline).
    pub filter_error: Option<String>,
    /// Filter text before the `/` prompt opened (restored on `esc`).
    pub filter_before_prompt: Option<String>,
    /// Task to re-select after the next snapshot (board moves, undo in triage, search jumps).
    pub pending_select: Option<TaskId>,
    /// Saved view name to activate once it appears in a snapshot.
    pub pending_view_name: Option<String>,
    pub board_hits: RefCell<BoardHitMap>,
    /// Task under the mouse when a drag started on the Board.
    pub drag_origin: Option<TaskId>,
    /// Monotonic sequence for palette global-search requests.
    pub search_seq: u64,
}

pub(crate) fn sort_tasks(tasks: &mut [&Task], sort: SortKey) {
    tasks.sort_by(|a, b| {
        let primary = match sort {
            SortKey::Position => std::cmp::Ordering::Equal,
            SortKey::Urgency => b.urgency.total_cmp(&a.urgency),
            SortKey::Due => match (a.due_at, b.due_at) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
            SortKey::Completed => b.completed_at.cmp(&a.completed_at),
            SortKey::Priority => b
                .priority
                .cmp(&a.priority)
                .then_with(|| b.urgency.total_cmp(&a.urgency)),
        };
        primary
            .then_with(|| a.position.total_cmp(&b.position))
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
}

impl Model {
    // -----------------------------------------------------------------------
    // Query filtering
    // -----------------------------------------------------------------------

    /// In-memory query evaluation context over the current snapshot.
    #[must_use]
    pub fn eval_context(&self) -> EvalContext {
        let now = self.now_timestamp();
        EvalContext::new(
            now,
            self.today_date(),
            TimeZone::system(),
            &self.workspaces,
            &self.projects,
            &self.categories,
            &self.tags,
            &self.tasks,
        )
    }

    /// Currently applied saved view / smart list (Tasks screen only).
    #[must_use]
    pub fn active_view(&self) -> Option<&SavedView> {
        let id = self.views.active_view?;
        self.views.saved_views.iter().find(|v| v.id == id)
    }

    /// Effective query for the current screen: active view (Tasks only) AND the `/` filter.
    #[must_use]
    pub fn effective_query(&self) -> Query {
        let view_q = if self.screen == Screen::Tasks {
            self.active_view()
                .and_then(|v| parse_query(&v.query).ok())
                .unwrap_or_default()
        } else {
            Query::all()
        };
        view_q.and(self.views.filter_query.clone())
    }

    /// Filter and order `candidates` by the effective query and the active view's sort key.
    pub(crate) fn apply_query_and_sort<'a>(&self, mut candidates: Vec<&'a Task>) -> Vec<&'a Task> {
        let query = self.effective_query();
        if !query.is_empty() {
            let ctx = self.eval_context();
            candidates.retain(|t| query.matches(t, &ctx));
        }
        let sort = if self.screen == Screen::Tasks {
            self.active_view()
                .map(|v| SortKey::from_stored(v.sort_by.as_deref()))
                .unwrap_or_default()
        } else {
            SortKey::Position
        };
        sort_tasks(&mut candidates, sort);
        candidates
    }

    /// Update the `/` filter text, re-parsing it (keeps the last valid query on error).
    pub fn set_filter_text(&mut self, text: &str) {
        self.text_filter = text.trim().to_owned();
        match parse_query(&self.text_filter) {
            Ok(q) => {
                self.views.filter_query = q;
                self.views.filter_error = None;
            }
            Err(err) => self.views.filter_error = Some(err.to_string()),
        }
        self.clamp_cursors();
        self.dirty = true;
    }

    // -----------------------------------------------------------------------
    // Layout-aware selection
    // -----------------------------------------------------------------------

    /// Whether the Tasks screen is rendering a non-List layout.
    #[must_use]
    pub fn layout_active(&self, layout: TaskLayout) -> bool {
        self.screen == Screen::Tasks && !self.show_trash && self.views.layout == layout
    }

    /// Board columns `(status, tasks)` built from the filtered visible tasks.
    #[must_use]
    pub fn board_columns(&self) -> Vec<(TaskStatus, Vec<&Task>)> {
        let visible = self.visible_tasks();
        BOARD_COLUMNS
            .iter()
            .map(|status| {
                (
                    *status,
                    visible
                        .iter()
                        .copied()
                        .filter(|t| t.status == *status)
                        .collect(),
                )
            })
            .collect()
    }

    /// Visible Tree rows (project → task → subtasks) honouring fold state.
    #[must_use]
    pub fn tree_rows(&self) -> Vec<TreeRow<'_>> {
        let visible = self.visible_tasks();
        let visible_ids: HashSet<TaskId> = visible.iter().map(|t| t.id).collect();
        let mut children: HashMap<TaskId, Vec<&Task>> = HashMap::new();
        let mut roots: Vec<&Task> = Vec::new();
        for task in &visible {
            match task.parent_id {
                Some(pid) if visible_ids.contains(&pid) => {
                    children.entry(pid).or_default().push(task);
                }
                _ => roots.push(task),
            }
        }

        // Group roots by project in project order, "No project" last.
        let mut groups: Vec<(Option<ProjectId>, String, Vec<&Task>)> = Vec::new();
        for project in self.visible_projects() {
            let tasks: Vec<&Task> = roots
                .iter()
                .copied()
                .filter(|t| t.project_id == Some(project.id))
                .collect();
            if !tasks.is_empty() {
                groups.push((Some(project.id), self.display_text(&project.name), tasks));
            }
        }
        let known: HashSet<ProjectId> = groups.iter().filter_map(|g| g.0).collect();
        let orphans: Vec<&Task> = roots
            .iter()
            .copied()
            .filter(|t| t.project_id.is_none_or(|pid| !known.contains(&pid)))
            .collect();
        if !orphans.is_empty() {
            groups.push((None, "No project".to_owned(), orphans));
        }

        let mut rows = Vec::new();
        for (pid, label, tasks) in groups {
            let key = TreeKey::Project(pid);
            let expanded = self.tree_expanded(key, 0);
            rows.push(TreeRow {
                depth: 0,
                key,
                kind: TreeRowKind::Project {
                    id: pid,
                    label,
                    count: tasks.len(),
                },
                child_count: tasks.len(),
                expanded,
                parent: None,
            });
            if expanded {
                for task in tasks {
                    self.push_tree_task(&mut rows, task, 1, key, &children);
                }
            }
        }
        rows
    }

    fn push_tree_task<'a>(
        &self,
        rows: &mut Vec<TreeRow<'a>>,
        task: &'a Task,
        depth: usize,
        parent: TreeKey,
        children: &HashMap<TaskId, Vec<&'a Task>>,
    ) {
        let key = TreeKey::Task(task.id);
        let kids = children.get(&task.id).map(Vec::as_slice).unwrap_or(&[]);
        let expanded = !kids.is_empty() && self.tree_expanded(key, depth);
        rows.push(TreeRow {
            depth,
            key,
            kind: TreeRowKind::Task(task),
            child_count: kids.len(),
            expanded,
            parent: Some(parent),
        });
        if expanded && depth < 32 {
            for child in kids {
                self.push_tree_task(rows, child, depth + 1, key, children);
            }
        }
    }

    /// Fold state: explicit override, else open for the first [`TREE_DEFAULT_LEVELS`] levels.
    fn tree_expanded(&self, key: TreeKey, depth: usize) -> bool {
        self.views
            .tree_folds
            .get(&key)
            .copied()
            .unwrap_or(depth + 1 < TREE_DEFAULT_LEVELS)
    }

    /// Number of selectable rows in the current list-like layout.
    #[must_use]
    pub fn cursor_len(&self) -> usize {
        if self.layout_active(TaskLayout::Tree) {
            self.tree_rows().len()
        } else if self.layout_active(TaskLayout::Board) {
            self.board_columns()
                .get(self.views.board.col)
                .map_or(0, |(_, list)| list.len())
        } else {
            self.ordered_visible_tasks().len()
        }
    }

    /// Selected task for Board / Tree layouts (`None` when in List layout).
    #[must_use]
    pub(crate) fn layout_selected_task(&self) -> Option<Option<&Task>> {
        if self.layout_active(TaskLayout::Board) {
            let cols = self.board_columns();
            let pick = cols
                .get(self.views.board.col)
                .and_then(|(_, list)| list.get(self.views.board.row).copied());
            // Re-borrow from `self.tasks` so the lifetime is tied to `self`, not `cols`.
            return Some(pick.and_then(|t| self.task_by_id(t.id)));
        }
        if self.layout_active(TaskLayout::Tree) {
            let rows = self.tree_rows();
            let pick = rows.get(self.selected_index).and_then(|r| match r.kind {
                TreeRowKind::Task(t) => Some(t.id),
                TreeRowKind::Project { .. } => None,
            });
            return Some(pick.and_then(|id| self.task_by_id(id)));
        }
        None
    }

    /// Clamp cursors after the visible set changed.
    pub(crate) fn clamp_cursors(&mut self) {
        if self.layout_active(TaskLayout::Board) {
            let cols = self.board_columns().len();
            self.views.board.col = self.views.board.col.min(cols.saturating_sub(1));
            let len = self.cursor_len();
            self.views.board.row = self.views.board.row.min(len.saturating_sub(1));
        } else {
            let len = self.cursor_len();
            self.selected_index = self.selected_index.min(len.saturating_sub(1));
        }
    }

    /// Move the cursor to `id` in the current layout, if it is visible.
    pub(crate) fn select_task(&mut self, id: TaskId) -> bool {
        if self.layout_active(TaskLayout::Board) {
            for (ci, (_, list)) in self.board_columns().iter().enumerate() {
                if let Some(ri) = list.iter().position(|t| t.id == id) {
                    self.views.board = BoardState { col: ci, row: ri };
                    return true;
                }
            }
            return false;
        }
        if self.layout_active(TaskLayout::Tree) {
            // Unfold ancestors so the task is reachable.
            let mut cur = self.task_by_id(id).and_then(|t| t.parent_id);
            let mut opened = Vec::new();
            while let Some(pid) = cur {
                opened.push(TreeKey::Task(pid));
                cur = self.task_by_id(pid).and_then(|t| t.parent_id);
            }
            for key in opened {
                self.views.tree_folds.insert(key, true);
            }
            let pos = self
                .tree_rows()
                .iter()
                .position(|r| matches!(r.kind, TreeRowKind::Task(t) if t.id == id));
            if let Some(idx) = pos {
                self.selected_index = idx;
                return true;
            }
            return false;
        }
        if let Some(idx) = self.ordered_visible_tasks().iter().position(|t| t.id == id) {
            self.selected_index = idx;
            return true;
        }
        false
    }

    /// Apply post-snapshot bookkeeping: saved views, pending selection, pending view activation.
    pub(crate) fn after_snapshot(&mut self, saved_views: Vec<SavedView>) {
        self.views.saved_views = saved_views;
        if let Some(state) = &mut self.views.triage {
            // An acted task counts while it is out of the Inbox (moved or
            // deleted); undo puts it back, so the count drops again.
            let tasks = &self.tasks;
            state.processed = state
                .acted
                .iter()
                .filter(|id| {
                    tasks
                        .iter()
                        .find(|t| t.id == **id)
                        .is_none_or(|t| t.is_deleted() || t.status != TaskStatus::Inbox)
                })
                .count();
        }
        if let Some(id) = self.views.active_view
            && !self.views.saved_views.iter().any(|v| v.id == id)
        {
            self.views.active_view = None;
        }
        if let Some(name) = self.views.pending_view_name.take() {
            if let Some(view) = self
                .views
                .saved_views
                .iter()
                .find(|v| v.name.eq_ignore_ascii_case(&name))
            {
                self.views.active_view = Some(view.id);
                self.text_filter.clear();
                self.views.filter_query = Query::all();
                self.views.filter_error = None;
            } else {
                self.views.pending_view_name = Some(name);
            }
        }
        if let Some(id) = self.views.pending_select.take() {
            self.select_task(id);
        }
        self.clamp_cursors();
    }

    // -----------------------------------------------------------------------
    // Layout switching, Board and Tree actions
    // -----------------------------------------------------------------------

    /// Switch the Tasks layout, keeping the selected task under the cursor.
    pub fn set_layout(&mut self, layout: TaskLayout, now: Instant) -> Vec<EffectCmd> {
        if self.screen != Screen::Tasks {
            self.push_toast(
                ToastLevel::Info,
                "Layouts (List / Board / Tree) apply to the Tasks screen (4)",
                now,
            );
            return Vec::new();
        }
        let keep = self.selected_task().map(|t| t.id);
        self.views.layout = layout;
        self.selected_index = 0;
        self.views.board = BoardState::default();
        if let Some(id) = keep {
            self.select_task(id);
        }
        self.clamp_cursors();
        self.push_toast(ToastLevel::Info, format!("Layout: {}", layout.label()), now);
        vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
    }

    /// Move the Board cursor between columns (`h` / `l`).
    pub(crate) fn board_focus_column(&mut self, delta: isize) {
        let cols = BOARD_COLUMNS.len();
        let next = self
            .views
            .board
            .col
            .checked_add_signed(delta)
            .unwrap_or(0)
            .min(cols - 1);
        self.views.board.col = next;
        let len = self.cursor_len();
        self.views.board.row = self.views.board.row.min(len.saturating_sub(1));
        self.dirty = true;
    }

    /// Move the Board cursor within the focused column (`j` / `k`).
    pub(crate) fn board_move_row(&mut self, delta: isize) {
        let len = self.cursor_len();
        if len == 0 {
            self.views.board.row = 0;
        } else {
            self.views.board.row = self
                .views
                .board
                .row
                .checked_add_signed(delta)
                .unwrap_or(0)
                .min(len - 1);
        }
        if self.visual_mode
            && let Some(t) = self.selected_task()
        {
            let id = t.id;
            self.visual_selected.insert(id);
        }
        self.dirty = true;
    }

    /// Move the selected task(s) to the adjacent Board column (`H` / `L`), persisted + undoable.
    pub fn board_move_task(&mut self, delta: isize, now: Instant) -> Vec<EffectCmd> {
        if !self.layout_active(TaskLayout::Board) {
            let columns = key_pair(
                self.scoped_key(KeyScope::Lists, Action::BoardLeft),
                self.scoped_key(KeyScope::Lists, Action::BoardRight),
                " / ",
            )
            .unwrap_or_else(|| "Column keys".to_owned());
            let msg = with_hint(
                &format!("{columns} move tasks between Board columns"),
                self.scoped_key(KeyScope::Lists, Action::CycleLayout)
                    .map(|k| format!("press {k} to switch layout")),
            );
            self.push_toast(ToastLevel::Info, msg, now);
            return Vec::new();
        }
        let Some(task) = self.selected_task() else {
            return Vec::new();
        };
        let Some(col) = BOARD_COLUMNS.iter().position(|s| *s == task.status) else {
            return Vec::new();
        };
        let Some(target_col) = col
            .checked_add_signed(delta)
            .filter(|c| *c < BOARD_COLUMNS.len())
        else {
            return Vec::new();
        };
        let target = BOARD_COLUMNS[target_col];
        self.move_task_to_status(task.id, target, now)
    }

    /// Transition `id` (or the visual selection containing it) to `target` as one undoable batch.
    pub(crate) fn move_task_to_status(
        &mut self,
        id: TaskId,
        target: TaskStatus,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let ids = if self.visual_selected.contains(&id) {
            self.target_task_ids()
        } else {
            vec![id]
        };
        let movable: Vec<TaskId> = ids
            .into_iter()
            .filter(|tid| {
                self.task_by_id(*tid).is_some_and(|t| {
                    t.status != target
                        && (t.status.can_transition_to(target) || t.status.is_terminal())
                })
            })
            .collect();
        if movable.is_empty() {
            let msg = if target == TaskStatus::Inbox {
                "Triaged tasks cannot move back to Inbox".to_owned()
            } else {
                format!("Cannot move to {}", target.as_str())
            };
            self.push_toast(ToastLevel::Warn, msg, now);
            return vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
        }
        if let Some(col) = BOARD_COLUMNS.iter().position(|s| *s == target) {
            self.views.board.col = col;
        }
        self.views.pending_select = Some(id);
        let summary = format!(
            "Moved {} task(s) -> {}{UNDO_HINT}",
            movable.len(),
            target.as_str()
        );
        let mut cmds = vec![EffectCmd::Db(DbRequest::TransitionStatus {
            task_ids: movable,
            target,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })];
        if target == TaskStatus::Done {
            cmds.push(EffectCmd::TriggerMotion(MotionEvent::TaskComplete));
        }
        cmds
    }

    /// Tree folds: `za` toggle, `zo` open, `zc` close (vim semantics on the containing fold).
    pub fn tree_fold(&mut self, mode: FoldMode, now: Instant) -> Vec<EffectCmd> {
        if !self.layout_active(TaskLayout::Tree) {
            let folds: Vec<String> = [Action::FoldToggle, Action::FoldOpen, Action::FoldClose]
                .into_iter()
                .filter_map(|a| self.scoped_key(KeyScope::Lists, a))
                .collect();
            let folds = if folds.is_empty() {
                "Folds".to_owned()
            } else {
                format!("Folds ({})", folds.join(" / "))
            };
            let msg = with_hint(
                &format!("{folds} apply to the Tree layout"),
                self.scoped_key(KeyScope::Lists, Action::CycleLayout)
                    .map(|k| format!("press {k} to switch")),
            );
            self.push_toast(ToastLevel::Info, msg, now);
            return Vec::new();
        }
        let rows = self.tree_rows();
        let Some(row) = rows.get(self.selected_index) else {
            return Vec::new();
        };
        let (key, expanded, on_parent) = if row.child_count > 0 {
            (row.key, row.expanded, false)
        } else if let Some(parent) = row.parent {
            let parent_expanded = rows
                .iter()
                .find(|r| r.key == parent)
                .is_some_and(|r| r.expanded);
            (parent, parent_expanded, true)
        } else {
            return Vec::new();
        };
        let open = match mode {
            FoldMode::Toggle => !expanded,
            FoldMode::Open => {
                if on_parent {
                    return Vec::new();
                }
                true
            }
            FoldMode::Close => false,
        };
        drop(rows);
        self.views.tree_folds.insert(key, open);
        if !open && on_parent {
            // Cursor jumps to the fold that just closed.
            if let Some(idx) = self.tree_rows().iter().position(|r| r.key == key) {
                self.selected_index = idx;
            }
        }
        self.clamp_cursors();
        self.dirty = true;
        Vec::new()
    }

    // -----------------------------------------------------------------------
    // Saved views / smart lists
    // -----------------------------------------------------------------------

    /// Apply a saved view or smart list on the Tasks screen.
    pub fn apply_view(&mut self, id: SavedViewId, now: Instant) -> Vec<EffectCmd> {
        let Some(view) = self.views.saved_views.iter().find(|v| v.id == id).cloned() else {
            return Vec::new();
        };
        let mut cmds = if self.screen == Screen::Tasks {
            Vec::new()
        } else {
            self.navigate_to(Screen::Tasks)
        };
        self.views.active_view = Some(id);
        self.views.layout = TaskLayout::from_view(view.layout);
        self.project_filter = None;
        self.show_trash = false;
        self.selected_index = 0;
        self.views.board = BoardState::default();
        if let Err(err) = parse_query(&view.query) {
            self.push_toast(
                ToastLevel::Error,
                format!("View `{}` has an invalid query: {err}", view.name),
                now,
            );
        } else {
            self.push_toast(ToastLevel::Info, format!("View: {}", view.name), now);
        }
        self.clamp_cursors();
        cmds.push(EffectCmd::TriggerMotion(MotionEvent::ToastAppear));
        cmds
    }

    /// Clear the active saved view (back to all tasks).
    pub fn clear_view(&mut self, now: Instant) -> Vec<EffectCmd> {
        self.views.active_view = None;
        self.selected_index = 0;
        self.clamp_cursors();
        self.push_toast(ToastLevel::Info, "View: All tasks", now);
        Vec::new()
    }

    /// Open an inline prompt for saving / editing / renaming a view.
    pub fn open_view_prompt(&mut self, kind: InlinePromptKind, now: Instant) -> Vec<EffectCmd> {
        let (input, hint) = match kind {
            InlinePromptKind::SaveView => {
                let query = self.save_view_query();
                if query.is_empty() {
                    let filter = self
                        .global_key(Action::Filter)
                        .map_or_else(String::new, |k| format!("{k} "));
                    self.push_toast(
                        ToastLevel::Warn,
                        format!("Nothing to save - set a {filter}filter or apply a view first"),
                        now,
                    );
                    return Vec::new();
                }
                (String::new(), format!("Query: {query}"))
            }
            InlinePromptKind::EditViewQuery => {
                let Some(view) = self.active_view() else {
                    self.push_toast(ToastLevel::Warn, "No active view to edit", now);
                    return Vec::new();
                };
                (
                    view.query.clone(),
                    format!("Editing `{}` (saves current layout too)", view.name),
                )
            }
            InlinePromptKind::RenameView => {
                let Some(view) = self.active_view() else {
                    self.push_toast(ToastLevel::Warn, "No active view to rename", now);
                    return Vec::new();
                };
                if is_builtin_smart_list(&view.id.to_string()) {
                    self.push_toast(
                        ToastLevel::Warn,
                        "Built-in smart lists cannot be renamed",
                        now,
                    );
                    return Vec::new();
                }
                (view.name.clone(), "New view name".to_owned())
            }
            _ => return Vec::new(),
        };
        self.open_inline_prompt(InlinePromptState {
            kind,
            target_ids: Vec::new(),
            input,
            hint,
        });
        self.dirty = true;
        Vec::new()
    }

    /// Query text captured by "Save filter as view": active view AND `/` filter.
    #[must_use]
    pub fn save_view_query(&self) -> String {
        let view_q = self
            .active_view()
            .map(|v| v.query.trim().to_owned())
            .unwrap_or_default();
        let filter = self.text_filter.trim();
        match (view_q.is_empty(), filter.is_empty()) {
            (true, true) => String::new(),
            (false, true) => view_q,
            (true, false) => filter.to_owned(),
            (false, false) => format!("({view_q}) and ({filter})"),
        }
    }

    /// Submit a view prompt. Returns `None` when the prompt kind is not view-related.
    pub(crate) fn submit_view_prompt(
        &mut self,
        prompt: &InlinePromptState,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        let raw = prompt.input.trim().to_owned();
        let cmds = match prompt.kind {
            InlinePromptKind::SaveView => {
                if raw.is_empty() {
                    self.push_toast(ToastLevel::Warn, "View name cannot be empty", now);
                    return Some(Vec::new());
                }
                if self
                    .views
                    .saved_views
                    .iter()
                    .any(|v| v.name.eq_ignore_ascii_case(&raw))
                {
                    self.push_toast(
                        ToastLevel::Warn,
                        format!("A view named `{raw}` exists"),
                        now,
                    );
                    return Some(Vec::new());
                }
                let position = self
                    .views
                    .saved_views
                    .iter()
                    .map(|v| v.position)
                    .fold(0.0_f64, f64::max)
                    + muster_core::DEFAULT_STEP;
                let view = SavedView {
                    id: SavedViewId::new(),
                    name: raw.clone(),
                    query: self.save_view_query(),
                    layout: self.views.layout.to_view(),
                    group_by: None,
                    sort_by: None,
                    pinned_to_home: false,
                    position,
                };
                self.views.pending_view_name = Some(raw.clone());
                vec![EffectCmd::Db(DbRequest::SaveView {
                    view: Box::new(view),
                    summary: format!("Saved view `{raw}`"),
                })]
            }
            InlinePromptKind::EditViewQuery => {
                if let Err(err) = parse_query(&raw) {
                    self.push_toast(ToastLevel::Error, format!("Invalid query: {err}"), now);
                    let mut reopened = prompt.clone();
                    reopened.hint = format!("Error: {err}");
                    self.overlay = Overlay::InlinePrompt(reopened);
                    return Some(Vec::new());
                }
                let Some(mut view) = self.active_view().cloned() else {
                    return Some(Vec::new());
                };
                view.query = raw;
                view.layout = self.views.layout.to_view();
                let name = view.name.clone();
                vec![EffectCmd::Db(DbRequest::UpdateView {
                    view: Box::new(view),
                    summary: format!("Edited view `{name}`"),
                })]
            }
            InlinePromptKind::RenameView => {
                let Some(mut view) = self.active_view().cloned() else {
                    return Some(Vec::new());
                };
                if raw.is_empty() {
                    self.push_toast(ToastLevel::Warn, "View name cannot be empty", now);
                    return Some(Vec::new());
                }
                let old = std::mem::replace(&mut view.name, raw.clone());
                vec![EffectCmd::Db(DbRequest::UpdateView {
                    view: Box::new(view),
                    summary: format!("Renamed view `{old}` -> `{raw}`"),
                })]
            }
            _ => return None,
        };
        Some(cmds)
    }

    /// Delete the active custom view (built-in smart lists are protected).
    pub fn delete_active_view(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(view) = self.active_view().cloned() else {
            self.push_toast(ToastLevel::Warn, "No active view to delete", now);
            return Vec::new();
        };
        if is_builtin_smart_list(&view.id.to_string()) {
            self.push_toast(
                ToastLevel::Warn,
                "Built-in smart lists cannot be deleted",
                now,
            );
            return Vec::new();
        }
        vec![EffectCmd::Db(DbRequest::DeleteView {
            id: view.id,
            summary: format!("Deleted view `{}`{UNDO_HINT}", view.name),
        })]
    }

    /// Palette entries for views, layouts and view management.
    pub(crate) fn view_palette_items(&self) -> Vec<PaletteItem> {
        let mut items = Vec::new();
        items.push(PaletteItem {
            label: "View: All tasks".to_owned(),
            category: "View",
            hint: "clear view".to_owned(),
            command: PaletteCommand::ClearView,
        });
        for view in &self.views.saved_views {
            let builtin = is_builtin_smart_list(&view.id.to_string());
            items.push(PaletteItem {
                label: format!("View: {}", view.name),
                category: "View",
                hint: if builtin {
                    "smart list".to_owned()
                } else {
                    view.query.clone()
                },
                command: PaletteCommand::ApplyView(view.id),
            });
        }
        for layout in [TaskLayout::List, TaskLayout::Board, TaskLayout::Tree] {
            items.push(PaletteItem {
                label: format!("Layout: {}", layout.label()),
                category: "Layout",
                hint: legend(
                    &[(
                        self.scoped_key(KeyScope::Lists, Action::CycleLayout),
                        "cycles",
                    )],
                    "",
                ),
                command: PaletteCommand::SetLayout(layout),
            });
        }
        items.push(PaletteItem {
            label: "View: Save current filter as view...".to_owned(),
            category: "View",
            hint: "saved view".to_owned(),
            command: PaletteCommand::SaveViewPrompt,
        });
        items.push(PaletteItem {
            label: "View: Edit active view query...".to_owned(),
            category: "View",
            hint: "saved view".to_owned(),
            command: PaletteCommand::EditViewPrompt,
        });
        items.push(PaletteItem {
            label: "View: Rename active view...".to_owned(),
            category: "View",
            hint: "saved view".to_owned(),
            command: PaletteCommand::RenameViewPrompt,
        });
        items.push(PaletteItem {
            label: "View: Delete active view".to_owned(),
            category: "View",
            hint: legend(&[(self.global_key(Action::Undo), "undo")], ""),
            command: PaletteCommand::DeleteActiveView,
        });
        items.push(PaletteItem {
            label: "Search everything (type / then words)".to_owned(),
            category: "Search",
            hint: "/ FTS5".to_owned(),
            command: PaletteCommand::StartSearch,
        });
        items
    }

    // -----------------------------------------------------------------------
    // Palette global search
    // -----------------------------------------------------------------------

    /// Issue a global FTS5 search request for the palette's `/query`.
    pub(crate) fn request_global_search(&mut self, text: &str) -> Vec<EffectCmd> {
        self.views.search_seq += 1;
        vec![EffectCmd::Db(DbRequest::GlobalSearch {
            seq: self.views.search_seq,
            text: text.to_owned(),
        })]
    }

    /// Apply global search results to the open palette (ignores stale responses).
    pub(crate) fn apply_search_results(&mut self, seq: u64, hits: Vec<SearchHit>) {
        if seq != self.views.search_seq {
            return;
        }
        let scramble = self.scramble;
        let ascii = self.glyphs.icon_set == muster_core::config::IconSet::Ascii;
        if let Overlay::CommandPalette(state) = &mut self.overlay {
            state.search_items = hits
                .into_iter()
                .map(|hit| PaletteItem {
                    label: if scramble {
                        crate::model::scramble_string(&hit.title, ascii)
                    } else {
                        hit.title.clone()
                    },
                    category: hit.kind.label(),
                    hint: hit.detail.clone(),
                    command: PaletteCommand::OpenSearchHit(Box::new(hit)),
                })
                .collect();
            state.refilter();
            self.dirty = true;
        }
    }

    /// Open a global search hit: tasks jump to the Tasks screen detail; others toast / open URL.
    pub(crate) fn open_search_hit(&mut self, hit: &SearchHit, now: Instant) -> Vec<EffectCmd> {
        match hit.kind {
            SearchKind::Task => {
                let Ok(id) = TaskId::parse(&hit.id) else {
                    return Vec::new();
                };
                let mut cmds = self.navigate_to(Screen::Tasks);
                self.views.active_view = None;
                self.views.layout = TaskLayout::List;
                self.project_filter = None;
                self.show_trash = false;
                self.set_filter_text("");
                if self.select_task(id)
                    && let Some(task) = self.task_by_id(id).cloned()
                {
                    self.detail = Some(DetailState::for_task(&task));
                    self.focus = FocusPane::Secondary;
                    cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(id)));
                } else {
                    self.push_toast(ToastLevel::Info, "Task is deferred or hidden", now);
                }
                cmds
            }
            SearchKind::Event | SearchKind::FeedItem => {
                let what = if hit.kind == SearchKind::Event {
                    "Event"
                } else {
                    "Feed item"
                };
                self.push_toast(ToastLevel::Info, format!("{what}: {}", hit.title), now);
                match &hit.url {
                    Some(url) if !url.is_empty() => vec![EffectCmd::OpenUrl(url.clone())],
                    _ => Vec::new(),
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Inbox Triage mode
    // -----------------------------------------------------------------------

    /// Enter one-at-a-time Triage mode on the Inbox screen (`T`).
    pub fn enter_triage(&mut self, now: Instant) -> Vec<EffectCmd> {
        if self.screen != Screen::Inbox {
            return Vec::new();
        }
        if self.views.triage.is_some() {
            return Vec::new();
        }
        self.views.triage = Some(TriageState::default());
        self.visual_mode = false;
        self.visual_selected.clear();
        self.detail = None;
        self.focus = FocusPane::Primary;
        self.selected_index = 0;
        let n = self.ordered_visible_tasks().len();
        let key = |a| self.scoped_key(KeyScope::Triage, a);
        let keys = legend(
            &[
                (key(Action::TriageTodo), "todo"),
                (key(Action::TriageNext), "next"),
                (key(Action::TriageSomeday), "someday"),
                (key(Action::CloseOrBack), "exit"),
            ],
            "  ",
        );
        self.push_toast(
            ToastLevel::Info,
            with_hint(&format!("Triage: {n} item(s)"), Some(keys)),
            now,
        );
        vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
    }

    /// Whether Triage mode is active.
    #[must_use]
    pub fn triage_active(&self) -> bool {
        self.views.triage.is_some() && self.screen == Screen::Inbox
    }

    /// Current Triage card.
    #[must_use]
    pub fn triage_current(&self) -> Option<&Task> {
        if !self.triage_active() {
            return None;
        }
        self.selected_task()
    }

    /// Triage `t` / `n` / `s`: move the current item out of the Inbox (undoable).
    pub fn triage_set_status(&mut self, target: TaskStatus) -> Vec<EffectCmd> {
        let Some(task) = self.triage_current() else {
            return Vec::new();
        };
        let id = task.id;
        let summary = format!(
            "Triage #{} -> {}{UNDO_HINT}",
            task.display_id.get(),
            target.as_str()
        );
        if let Some(state) = &mut self.views.triage {
            state.note_acted(id);
        }
        vec![EffectCmd::Db(DbRequest::TransitionStatus {
            task_ids: vec![id],
            target,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// Triage `→`: skip to the next item (wraps).
    pub fn triage_skip(&mut self) -> Vec<EffectCmd> {
        let len = self.ordered_visible_tasks().len();
        if len == 0 {
            return Vec::new();
        }
        let current_id = self.triage_current().map(|t| t.id);
        self.selected_index = (self.selected_index + 1) % len;
        if let (Some(state), Some(id)) = (&mut self.views.triage, current_id) {
            state.note_skipped(id);
        }
        self.dirty = true;
        Vec::new()
    }

    /// Record a triage delete (`#`) for the processed counter.
    pub(crate) fn triage_note_delete(&mut self) {
        let current = self.triage_current().map(|t| t.id);
        if let (Some(state), Some(id)) = (&mut self.views.triage, current) {
            state.note_acted(id);
        }
    }

    /// Exit Triage mode.
    pub fn exit_triage(&mut self, now: Instant) {
        if let Some(state) = self.views.triage.take() {
            self.push_toast(
                ToastLevel::Info,
                format!(
                    "Triage done: {} processed, {} skipped",
                    state.processed, state.skipped
                ),
                now,
            );
        }
        self.selected_index = 0;
        self.dirty = true;
    }

    // -----------------------------------------------------------------------
    // Action routing
    // -----------------------------------------------------------------------

    /// Handle query, saved-view and layout actions (and layout-specific variants of list actions).
    /// Returns `None` to fall through to the generic handler in `model.rs`.
    pub(crate) fn execute_view_action(
        &mut self,
        action: Action,
        now: Instant,
    ) -> Option<Vec<EffectCmd>> {
        let board = self.layout_active(TaskLayout::Board);
        let tree = self.layout_active(TaskLayout::Tree);
        let cmds = match action {
            Action::CycleLayout => self.set_layout(self.views.layout.next(), now),
            Action::GoViews => {
                let mut state = self.build_palette_state();
                state.query = "View: ".to_owned();
                state.refilter();
                self.overlay = Overlay::CommandPalette(state);
                self.dirty = true;
                Vec::new()
            }
            Action::EnterTriage => self.enter_triage(now),
            Action::TriageTodo => self.triage_set_status(TaskStatus::Todo),
            Action::TriageNext => self.triage_set_status(TaskStatus::Next),
            Action::TriageSomeday => self.triage_set_status(TaskStatus::Someday),
            Action::TriageSkip => self.triage_skip(),
            Action::BoardLeft => self.board_move_task(-1, now),
            Action::BoardRight => self.board_move_task(1, now),
            Action::FoldToggle => self.tree_fold(FoldMode::Toggle, now),
            Action::FoldOpen => self.tree_fold(FoldMode::Open, now),
            Action::FoldClose => self.tree_fold(FoldMode::Close, now),
            Action::MoveLeft if board => {
                self.board_focus_column(-1);
                Vec::new()
            }
            Action::MoveDown if board => {
                self.board_move_row(1);
                Vec::new()
            }
            Action::MoveUp if board => {
                self.board_move_row(-1);
                Vec::new()
            }
            Action::GoTop if board => {
                self.views.board.row = 0;
                self.dirty = true;
                Vec::new()
            }
            Action::MoveBottom if board => {
                self.views.board.row = self.cursor_len().saturating_sub(1);
                self.dirty = true;
                Vec::new()
            }
            Action::MoveDown if tree => {
                let max = self.cursor_len().saturating_sub(1);
                self.selected_index = (self.selected_index + 1).min(max);
                if self.visual_mode
                    && let Some(t) = self.selected_task()
                {
                    let id = t.id;
                    self.visual_selected.insert(id);
                }
                self.dirty = true;
                Vec::new()
            }
            Action::MoveBottom if tree => {
                self.selected_index = self.cursor_len().saturating_sub(1);
                self.dirty = true;
                Vec::new()
            }
            Action::ReorderDown | Action::ReorderUp if board || tree => {
                let pair = |a, b| {
                    key_pair(
                        self.scoped_key(KeyScope::Lists, a),
                        self.scoped_key(KeyScope::Lists, b),
                        " / ",
                    )
                };
                // One of the reorder keys was pressed, so the first pair is never empty.
                let reorder = pair(Action::ReorderDown, Action::ReorderUp).unwrap_or_default();
                let columns = pair(Action::BoardLeft, Action::BoardRight)
                    .map_or_else(String::new, |k| format!(" ({k} move Board columns)"));
                self.push_toast(
                    ToastLevel::Info,
                    format!("{reorder} reorder works in List layout{columns}"),
                    now,
                );
                Vec::new()
            }
            Action::DeleteTask if self.triage_active() => {
                self.triage_note_delete();
                return None;
            }
            Action::Undo | Action::Redo if board => {
                // Follow the card the undo / redo moves back.
                self.views.pending_select = self.selected_task().map(|t| t.id);
                return None;
            }
            Action::Undo if self.triage_active() => {
                if let Some(state) = &self.views.triage {
                    self.views.pending_select = state.last_acted;
                }
                return None;
            }
            Action::CloseOrBack => {
                if self.triage_active() {
                    self.pending_prefix = None;
                    self.exit_triage(now);
                    return Some(Vec::new());
                }
                let nothing_else = !self.visual_mode
                    && self.visual_selected.is_empty()
                    && !self.show_trash
                    && self.project_filter.is_none();
                if nothing_else && !self.text_filter.is_empty() {
                    self.pending_prefix = None;
                    self.set_filter_text("");
                    self.selected_index = 0;
                    return Some(Vec::new());
                }
                if nothing_else && self.screen == Screen::Tasks && self.views.active_view.is_some()
                {
                    self.pending_prefix = None;
                    return Some(self.clear_view(now));
                }
                return None;
            }
            Action::Filter => {
                if self.screen == Screen::Home {
                    return None;
                }
                self.views.filter_before_prompt = Some(self.text_filter.clone());
                let hint = self.views.filter_error.as_ref().map_or_else(
                    || "Live filter - enter keeps it, esc restores, empty clears".to_owned(),
                    |e| format!("Error: {e}"),
                );
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::FilterTasks,
                    target_ids: Vec::new(),
                    input: self.text_filter.clone(),
                    hint,
                });
                self.dirty = true;
                Vec::new()
            }
            _ => return None,
        };
        Some(cmds)
    }

    /// Live `/` filter: called on every keystroke in the filter prompt.
    pub(crate) fn live_filter_update(&mut self, prompt: &mut InlinePromptState) {
        if prompt.kind != InlinePromptKind::FilterTasks {
            return;
        }
        self.set_filter_text(&prompt.input);
        if self.views.filter_error.is_some() {
            // Invalid text: show the filter from before `/` (what `esc` restores)
            // instead of whatever half-typed prefix parsed last, so the list and
            // its count never reflect a query the user did not write.
            self.views.filter_query = self
                .views
                .filter_before_prompt
                .as_deref()
                .and_then(|before| parse_query(before).ok())
                .unwrap_or_else(Query::all);
            self.clamp_cursors();
        }
        self.selected_index = 0;
        self.views.board.row = 0;
        prompt.hint = match &self.views.filter_error {
            Some(err) => format!("Error: {err}"),
            None => format!("{} match(es)", self.visible_tasks().len()),
        };
    }

    // -----------------------------------------------------------------------
    // Mouse (best-effort: Board click / drag, wheel scroll)
    // -----------------------------------------------------------------------

    /// Handle a mouse event. Never panics; unknown targets are ignored.
    pub fn handle_mouse(&mut self, ev: MouseEvent, now: Instant) -> Vec<EffectCmd> {
        if !matches!(self.overlay, Overlay::None) {
            return Vec::new();
        }
        if matches!(self.screen, Screen::Today | Screen::Calendar) {
            return self.calendar_mouse(ev, now);
        }
        match ev.kind {
            MouseEventKind::ScrollDown => {
                if self.layout_active(TaskLayout::Board) {
                    self.board_move_row(1);
                } else if self.screen.has_list_pane() {
                    let max = self.cursor_len().saturating_sub(1);
                    self.selected_index = (self.selected_index + 1).min(max);
                    self.dirty = true;
                }
                Vec::new()
            }
            MouseEventKind::ScrollUp => {
                if self.layout_active(TaskLayout::Board) {
                    self.board_move_row(-1);
                } else if self.screen.has_list_pane() {
                    self.selected_index = self.selected_index.saturating_sub(1);
                    self.dirty = true;
                }
                Vec::new()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if !self.layout_active(TaskLayout::Board) {
                    return Vec::new();
                }
                let hit = {
                    let hits = self.views.board_hits.borrow();
                    hits.cards
                        .iter()
                        .find(|(r, _, _)| rect_contains(*r, ev.column, ev.row))
                        .map(|(_, c, r)| (*c, *r))
                        .or_else(|| {
                            hits.columns
                                .iter()
                                .find(|(r, _)| rect_contains(*r, ev.column, ev.row))
                                .map(|(_, c)| (*c, usize::MAX))
                        })
                };
                if let Some((col, row)) = hit {
                    self.views.board.col = col.min(BOARD_COLUMNS.len() - 1);
                    if row != usize::MAX {
                        self.views.board.row = row;
                    }
                    self.clamp_cursors();
                    self.views.drag_origin = (row != usize::MAX)
                        .then(|| self.selected_task().map(|t| t.id))
                        .flatten();
                    self.dirty = true;
                }
                Vec::new()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(origin) = self.views.drag_origin.take() else {
                    return Vec::new();
                };
                if !self.layout_active(TaskLayout::Board) {
                    return Vec::new();
                }
                let target_col = {
                    let hits = self.views.board_hits.borrow();
                    hits.columns
                        .iter()
                        .find(|(r, _)| rect_contains(*r, ev.column, ev.row))
                        .map(|(_, c)| *c)
                };
                let Some(col) = target_col.filter(|c| *c < BOARD_COLUMNS.len()) else {
                    return Vec::new();
                };
                let target = BOARD_COLUMNS[col];
                match self.task_by_id(origin) {
                    Some(task) if task.status != target => {
                        self.move_task_to_status(origin, target, now)
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }
}

/// Fold operation for Tree layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldMode {
    Toggle,
    Open,
    Close,
}

fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorCapability;
    use muster_core::{DisplayId, MusterConfig, WorkspaceId};

    fn triage_test_model(titles: &[&str]) -> Model {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let ws_id = WorkspaceId::default();
        let ts = jiff::Timestamp::UNIX_EPOCH;
        model.tasks = titles
            .iter()
            .enumerate()
            .map(|(i, title)| {
                let mut task =
                    Task::new(DisplayId::new((i + 1) as u64).unwrap(), *title, ws_id, ts).unwrap();
                task.status = TaskStatus::Inbox;
                task
            })
            .collect();
        model.screen = Screen::Inbox;
        model.enter_triage(Instant::now());
        model
    }

    #[test]
    fn triage_skipped_then_processed_counts_each_item_once() {
        let mut model = triage_test_model(&["First", "Second"]);

        // Skip First -> moves to Second (1 skipped).
        model.triage_skip();
        assert_eq!(model.triage_current().unwrap().title, "Second");
        {
            let state = model.views.triage.as_ref().unwrap();
            assert_eq!(state.skipped, 1);
            assert_eq!(state.processed, 0);
        }

        // Skip Second -> wraps back to First (2 skipped).
        model.triage_skip();
        assert_eq!(model.triage_current().unwrap().title, "First");
        // Skip First a second time -> still 2 distinct skipped items, not 3.
        model.triage_skip();
        assert_eq!(model.triage_current().unwrap().title, "Second");
        assert_eq!(model.views.triage.as_ref().unwrap().skipped, 2);

        // Process Second -> removes Second from skipped, adds to processed (1 processed, 1 skipped).
        let second_id = model.triage_current().unwrap().id;
        model.triage_set_status(TaskStatus::Todo);
        model.tasks.retain(|t| t.id != second_id);
        model.after_snapshot(Vec::new());
        {
            let state = model.views.triage.as_ref().unwrap();
            assert_eq!(state.processed, 1);
            assert_eq!(state.skipped, 1);
        }

        // Process First -> removes First from skipped, adds to processed (2 processed, 0 skipped).
        let first_id = model.triage_current().unwrap().id;
        model.triage_note_delete();
        model.tasks.retain(|t| t.id != first_id);
        model.after_snapshot(Vec::new());
        {
            let state = model.views.triage.as_ref().unwrap();
            assert_eq!(state.processed, 2);
            assert_eq!(state.skipped, 0);
        }
    }
}
