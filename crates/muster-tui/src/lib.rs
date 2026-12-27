//! Ratatui terminal interface for Muster.
//!
//! Implements the Elm architecture (`Model` -> `Message` -> `update` -> `view`),
//! 4-layer scoped keymap engine, token-based themes, 3 UI presets (`rail`, `bento`, `cockpit`),
//! preset-tuned `tachyonfx` motion, floating Quick-add modal, editable Detail pane,
//! `$EDITOR` round-trip, shell shortcuts, unlimited AuditLog undo/redo, and off-thread SQLite
//! worker (SPEC §4, §6.1, §6.2, §12, §13.2).

pub mod ai_interactive_ui;
pub mod ai_summary_ui;
pub mod ai_ui;
pub mod ai_worker;
pub mod calendar_state;
pub mod calendar_ui;
pub mod daemon_link;
pub mod db;
pub mod detail;
pub mod editor;
pub mod entity_prompt;
pub mod feeds;
pub mod focus;
pub mod home;
pub mod icons;
mod inline_prompt;
mod key_labels;
pub mod keymap;
pub mod mac_shortcut;
pub mod model;
pub mod motion;
pub mod notifications_ui;
pub mod onboarding;
pub mod opener;
mod overlay_search;
pub mod pane_search;
pub mod planner_ui;
pub mod quick_add;
pub mod recurrence_ui;
pub mod review;
pub mod runtime;
pub mod shell_setup;
pub mod snapshot;
pub mod stderr_redirect;
pub mod sync_ui;
pub mod task_views;
pub mod tasks_state;
pub mod term_backend;
pub mod terminal_pane;
pub mod theme;
pub mod time_db;
#[cfg(unix)]
pub mod tty_watch;
pub mod view;

use anyhow::Result;
use muster_core::{MusterConfig, MusterPaths};
use tracing::info;

pub use calendar_state::{
    BlockRef, CalendarData, CalendarUi, CalendarView, HitMap, TimelineBlock, TodayBucket,
};
pub use db::{
    DbRequest, DbResponse, DbWorker, NewBlockKind, QuickAddSubmission, StoreSnapshot,
    apply_status_transition, persist_quick_add,
};
pub use detail::{DetailField, DetailState};
pub use editor::{
    ShellShortcutResult, apply_task_frontmatter, encode_osc52, format_yank_line, open_external_url,
    run_external_editor, run_shell_shortcut, serialize_task_frontmatter,
};
pub use icons::Glyphs;
pub use key_labels::UNDO_HINT;
pub use keymap::{Action, DispatchContext, DispatchOutcome, KeyChord, KeyScope, KeyStroke, Keymap};
pub use model::{
    ContextSwitcherState, EffectCmd, FocusPane, HelpState, Message, Model, Overlay, PaletteCommand,
    PaletteItem, PaletteState, PendingPrefix, Screen, Toast, ToastLevel, UndoEntry,
    WHICH_KEY_DELAY,
};
pub use motion::{MotionEngine, MotionEvent};
pub use opener::{RecordingOpener, SystemOpener, UrlOpenError, UrlOpener, validate_open_url};
pub use planner_ui::{PlannerUi, ProposalSpanMode, ProposalState};
pub use quick_add::{
    AutocompleteItem, AutocompleteKind, PendingEntityConfirm, QuickAddSaveMode, QuickAddState,
};
pub use recurrence_ui::{
    SeriesScopeState, first_instances_preview, format_preview_date, parse_recurrence_input,
};
pub use task_views::{
    BOARD_COLUMNS, BoardState, FoldMode, TREE_DEFAULT_LEVELS, TaskLayout, TaskViewState, TreeKey,
    TreeRow, TreeRowKind, TriageState,
};
pub use tasks_state::{
    GroupBy, InlinePromptKind, InlinePromptState, due_bucket_label, format_estimate,
    format_relative_due, parse_date_input, parse_estimate_input,
};
pub use theme::{BUILTIN_THEMES, ColorCapability, Theme, ThemeTokens};
pub use view::Breakpoint;

/// Launch the interactive Muster TUI shell.
pub fn run(config: &MusterConfig, paths: &MusterPaths, no_color: bool) -> Result<()> {
    info!(
        preset = ?config.config.ui.preset,
        theme = %config.config.ui.theme,
        icons = ?config.config.ui.icons,
        no_color,
        "starting muster TUI"
    );
    runtime::run_tui(config, paths, no_color)
}
