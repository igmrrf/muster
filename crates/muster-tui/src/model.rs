//! Elm architecture state (`Model`), events (`Message`), and pure `update` transitions
//! (SPEC §4.1–§4.3, §6.1, §6.2, §12.1–§12.4, §13.2).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    Category, CategoryId, Context, DisplayId, MusterConfig, Priority, Project, ProjectId,
    SavedViewId, SeriesId, Tag, Task, TaskId, TaskStatus, TimeEntry, UrgencyBreakdown,
    UrgencyContext, Workspace, blocking_task_ids, compute_urgency, is_blocked, open_task_ids,
    position_between, rebalance_positions,
};
use muster_store::{SearchHit, UndoToken};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

use crate::db::{DbRequest, DbResponse, QuickAddSubmission, StoreSnapshot};
use crate::detail::{DetailField, DetailState};
use crate::editor::{ShellShortcutResult, format_yank_line};
use crate::icons::Glyphs;
use crate::key_labels::UNDO_HINT;
use crate::keymap::{Action, DispatchContext, DispatchOutcome, KeyScope, Keymap};
use crate::motion::MotionEvent;
use crate::quick_add::{AutocompleteKind, QuickAddSaveMode, QuickAddState};
use crate::task_views::{TaskLayout, TaskViewState};
use crate::tasks_state::{
    GroupBy, InlinePromptKind, InlinePromptState, date_time_to_timestamp, date_to_eod_timestamp,
    due_bucket_label, parse_date_input, parse_estimate_input, shift_days, ts_to_local_zoned,
};
use crate::theme::{BUILTIN_THEMES, ColorCapability, Theme};

/// Delay before displaying the which-key popup after a prefix key (`g`, `p`, `s`, `z`, `!`).
pub const WHICH_KEY_DELAY: Duration = Duration::from_millis(300);

/// Default toast lifetime.
pub const TOAST_TTL: Duration = Duration::from_secs(4);

/// Top-level screens (`1`–`7`, `gp` Projects, `,` Settings; SPEC §4.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Screen {
    #[default]
    Home,
    Today,
    Inbox,
    Tasks,
    Projects,
    Calendar,
    Feeds,
    Review,
    Settings,
}

impl Screen {
    /// Primary screens `1`–`7` shown in the navigation bar/rail.
    pub const PRIMARY: [Self; 7] = [
        Self::Home,
        Self::Today,
        Self::Inbox,
        Self::Tasks,
        Self::Calendar,
        Self::Feeds,
        Self::Review,
    ];

    /// The global action that opens this screen (its key label is [`Model::screen_key`]).
    #[must_use]
    pub const fn action(self) -> Action {
        match self {
            Self::Home => Action::ScreenHome,
            Self::Today => Action::ScreenToday,
            Self::Inbox => Action::ScreenInbox,
            Self::Tasks => Action::ScreenTasks,
            Self::Projects => Action::GoProject,
            Self::Calendar => Action::ScreenCalendar,
            Self::Feeds => Action::ScreenFeeds,
            Self::Review => Action::ScreenReview,
            Self::Settings => Action::ScreenSettings,
        }
    }

    /// Screen index (`1..=9`).
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::Home => 1,
            Self::Today => 2,
            Self::Inbox => 3,
            Self::Tasks => 4,
            Self::Calendar => 5,
            Self::Feeds => 6,
            Self::Review => 7,
            Self::Settings => 8,
            Self::Projects => 9,
        }
    }

    /// Display title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Today => "Today",
            Self::Inbox => "Inbox",
            Self::Tasks => "Tasks",
            Self::Projects => "Projects",
            Self::Calendar => "Calendar",
            Self::Feeds => "Feeds",
            Self::Review => "Review",
            Self::Settings => "Settings",
        }
    }

    /// Screen-level [`KeyScope`] if any.
    #[must_use]
    pub const fn key_scope(self) -> Option<KeyScope> {
        match self {
            Self::Home => Some(KeyScope::Home),
            Self::Today => Some(KeyScope::Today),
            Self::Calendar => Some(KeyScope::Calendar),
            Self::Feeds => Some(KeyScope::Feeds),
            Self::Inbox | Self::Tasks | Self::Projects | Self::Review | Self::Settings => None,
        }
    }

    /// Whether this screen's primary pane uses `[lists]` bindings.
    #[must_use]
    pub const fn has_list_pane(self) -> bool {
        matches!(self, Self::Today | Self::Inbox | Self::Tasks)
    }
}

/// Focused UI pane for `tab` / `shift-tab` cycling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FocusPane {
    Rail,
    #[default]
    Primary,
    Secondary,
}

/// Severity level for transient toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warn,
    Error,
}

/// Transient status-bar / pill notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub id: u64,
    pub level: ToastLevel,
    pub message: String,
    /// `message` with Muster's own glyphs in their ASCII forms, when they differ. Shown after
    /// a live switch to ASCII icons; user text is the same in both.
    ascii: Option<String>,
    pub expires_at: Instant,
}

/// Pending 2-key prefix state (`g`, `p`, `s`, `z`, `!`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingPrefix {
    pub prefix: char,
    pub pressed_at: Instant,
    pub show_which_key: bool,
}

/// One entry in the unlimited session undo / redo stack (backed by `AuditLog` batches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub token: UndoToken,
    pub summary: String,
}

/// Command palette entry kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteCommand {
    SwitchScreen(Screen),
    SetPreset(UiPreset),
    SetTheme(String),
    SetIcons(IconSet),
    SelectContext(Context),
    ToggleTrash,
    ToggleScramble,
    ToggleRail,
    OpenHelp,
    RefreshNow,
    QuitPrompt,
    /// Weekly time report overlay.
    OpenTimeReport,
    /// Export the current week's time entries as CSV.
    ExportTimeCsv,
    // Saved views / smart lists, layouts, and global FTS5 search.
    ApplyView(SavedViewId),
    ClearView,
    SetLayout(TaskLayout),
    SaveViewPrompt,
    EditViewPrompt,
    RenameViewPrompt,
    DeleteActiveView,
    StartSearch,
    OpenSearchHit(Box<SearchHit>),
    /// Start the Shutdown / Weekly review wizard.
    StartReview(crate::review::ReviewKind),
    /// Open the Notifications modal (GitHub notifications + fired reminders).
    OpenNotifications,
}

/// One searchable item in the Command Palette (`ctrl-k` / `:`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub label: String,
    pub category: &'static str,
    pub hint: String,
    pub command: PaletteCommand,
}

/// State of the Command Palette overlay.
#[derive(Debug, Clone, Default)]
pub struct PaletteState {
    pub query: String,
    pub selected: usize,
    pub items: Vec<PaletteItem>,
    pub filtered: Vec<usize>,
    /// Global FTS5 search results shown while `query` starts with `/`.
    pub search_items: Vec<PaletteItem>,
}

impl PaletteState {
    /// Whether the palette is in global-search mode (`/words`).
    #[must_use]
    pub fn in_search_mode(&self) -> bool {
        self.query.starts_with('/')
    }

    /// Items currently being listed (search hits in search mode, commands otherwise).
    #[must_use]
    pub fn active_items(&self) -> &[PaletteItem] {
        if self.in_search_mode() {
            &self.search_items
        } else {
            &self.items
        }
    }

    /// Re-filter `items` using `nucleo-matcher` fuzzy matching against `query`.
    pub fn refilter(&mut self) {
        if self.in_search_mode() {
            self.filtered = (0..self.search_items.len()).collect();
            self.selected = self.selected.min(self.filtered.len().saturating_sub(1));
            return;
        }
        if self.query.trim().is_empty() {
            self.filtered = (0..self.items.len()).collect();
            self.selected = self.selected.min(self.filtered.len().saturating_sub(1));
            return;
        }

        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let pattern = Pattern::parse(&self.query, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, usize)> = Vec::new();

        for (idx, item) in self.items.iter().enumerate() {
            let haystack = format!("{} {} {}", item.category, item.label, item.hint);
            let score = pattern.score(Utf32Str::new(&haystack, &mut buf), &mut matcher);
            if let Some(s) = score {
                scored.push((s, idx));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        self.filtered = scored.into_iter().map(|(_, idx)| idx).collect();
        self.selected = 0;
    }

    /// Return the currently selected [`PaletteItem`].
    #[must_use]
    pub fn current_item(&self) -> Option<&PaletteItem> {
        let idx = *self.filtered.get(self.selected)?;
        self.active_items().get(idx)
    }
}

/// State of the Context Switcher overlay (`@` / `gc`).
#[derive(Debug, Clone, Default)]
pub struct ContextSwitcherState {
    pub query: String,
    pub selected: usize,
}

/// State of the Help overlay (`?`).
#[derive(Debug, Clone, Default)]
pub struct HelpState {
    pub scroll: u16,
    pub max_scroll: std::cell::Cell<u16>,
    pub search: crate::pane_search::PaneSearch,
}

impl HelpState {
    #[must_use]
    pub fn with_max_scroll(max_scroll: u16) -> Self {
        Self {
            scroll: 0,
            max_scroll: std::cell::Cell::new(max_scroll),
            search: crate::pane_search::PaneSearch::default(),
        }
    }
}

/// Plain-text help lines in render order, used for in-overlay `/` search.
#[must_use]
pub(crate) fn help_search_lines(keymap: &Keymap, screen: Screen) -> Vec<String> {
    let mut lines = Vec::new();
    for section in keymap.help_sections(screen) {
        if section.entries.is_empty() {
            continue;
        }
        lines.push(format!("[{}]", section.title));
        for entry in section.entries {
            lines.push(format!("  {:<16}{}", entry.key, entry.description));
        }
        lines.push(String::new());
    }
    lines
}

/// State of the Notifications modal.
#[derive(Debug, Clone, Default)]
pub struct NotificationsState {
    pub scroll: usize,
    /// `/` in-modal search (B6) over the rendered lines.
    pub search: crate::pane_search::PaneSearch,
    /// Plain text of the lines drawn last frame, the `/` search's items.
    pub search_lines: std::cell::RefCell<Vec<String>>,
}

/// Active global overlay (modal precedence layer).
#[derive(Debug, Clone, Default)]
pub enum Overlay {
    #[default]
    None,
    CommandPalette(PaletteState),
    ContextSwitcher(ContextSwitcherState),
    Help(HelpState),
    QuitPrompt,
    QuickAdd(Box<QuickAddState>),
    InlinePrompt(InlinePromptState),
    UrgencyInfo(TaskId),
    /// "This instance" vs "this and following" scope prompt for recurring edits (§6.7).
    SeriesScope(crate::recurrence_ui::SeriesScopeState),
    /// Manual time entries for a task (`T` in the Detail pane).
    TimeEntries(crate::focus::TimeEntriesState),
    /// Weekly time report by workspace / project / category.
    TimeReport(Box<crate::focus::TimeReportState>),
    /// Notifications modal (GitHub notifications + fired reminders).
    Notifications(NotificationsState),
}

/// Preferred size for the toggleable terminal pane (B5 / B20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalPaneSize {
    #[default]
    Split,
    Full,
}

impl TerminalPaneSize {
    /// Toggle between split and full-screen terminal pane sizes.
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Split => Self::Full,
            Self::Full => Self::Split,
        }
    }

    /// Human-readable size label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Split => "split",
            Self::Full => "full",
        }
    }
}

/// Side-effect commands returned by [`Model::update`].
#[derive(Debug, Clone)]
pub enum EffectCmd {
    Db(DbRequest),
    TriggerMotion(MotionEvent),
    OpenExternalEditor(Task),
    RunShellShortcut {
        slot: u8,
        command: String,
        task: Task,
    },
    CopyOsc52(String),
    OpenUrl(String),
    Suspend,
    OpenTerminal {
        size: TerminalPaneSize,
    },
    /// `ctrl-y`: resize the open terminal pane to `size` (or report the next pane's size).
    ResizeTerminal {
        size: TerminalPaneSize,
    },
    Quit,
    /// Post desktop notifications through the configured notifier.
    Notify(Vec<muster_daemon::Notification>),
    /// Run a macOS Shortcut via `shortcuts run <name>` (optional Focus/DND toggle).
    RunMacShortcut(String),
    /// Async Home widget work (weather, command, system, pinned files).
    Widget(crate::home::worker::WidgetRequest),
    /// Feeds reader / news widget work (refresh, article, comments, flags, mutes).
    Feed(crate::feeds::worker::FeedRequest),
    /// Daemon link command (notify_changed / delegated refresh).
    Daemon(crate::daemon_link::LinkCmd),
    /// Send a prepared AI request.
    Ai(crate::ai_worker::AiJob),
}

/// Toast text for a failed DB request. A refused edit of a read-only event (ICS subscription,
/// read-only calendar, someone else's invite) shows its plain reason, not the error chain.
fn db_error_toast(err: &str) -> String {
    match err.rsplit_once(": ") {
        Some((_, reason)) if reason.contains("read-only") => format!("Read-only: {reason}"),
        _ => format!("DB error: {err}"),
    }
}

/// Input events processed by [`Model::update`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum Message {
    Key(KeyEvent),
    Tick(Instant),
    Resize(u16, u16),
    Db(DbResponse),
    EditorFinished(Box<Result<Task, String>>),
    ShellFinished(ShellShortcutResult),
    /// Mouse input: Today & Calendar timelines (click / drag / resize / wheel, §12.3), plus
    /// best-effort Board click / drag and list wheel scroll on the other screens.
    Mouse(MouseEvent),
    /// Result of async Home widget work.
    Widget(crate::home::worker::WidgetResponse),
    /// Result of feed worker work.
    Feed(crate::feeds::worker::FeedResponse),
    /// Daemon socket / scheduler lease event.
    Daemon(crate::daemon_link::LinkEvent),
    /// AI request progress.
    Ai(crate::ai_worker::AiEvent),
}

/// Complete Elm application state for Muster TUI.
#[derive(Debug, Clone)]
pub struct Model {
    pub config: MusterConfig,
    pub themes_dir: Option<PathBuf>,
    pub preset: UiPreset,
    pub theme: Theme,
    pub glyphs: Glyphs,
    pub keymap: Keymap,

    pub screen: Screen,
    pub nav_history: Vec<Screen>,
    pub focus: FocusPane,
    pub rail_collapsed: bool,
    pub home_page_idx: usize,
    pub selected_index: usize,
    pub project_selected_index: usize,
    pub settings_index: usize,

    pub overlay: Overlay,
    pub pending_prefix: Option<PendingPrefix>,
    pub scramble: bool,

    // Tasks list & detail state
    pub group_by: GroupBy,
    pub show_trash: bool,
    pub project_filter: Option<ProjectId>,
    pub text_filter: String,
    pub visual_mode: bool,
    pub visual_selected: HashSet<TaskId>,
    pub detail: Option<DetailState>,
    pub detail_return_focus: Option<FocusPane>,
    pub last_yanked: Option<String>,
    /// True when an `Overlay::InlinePrompt` opened with prefilled text that has not yet been
    /// edited, so the first printable key replaces it instead of appending.
    pub(crate) inline_prompt_select_all: bool,
    /// Query filter, saved views, layouts, triage, and search state.
    pub views: TaskViewState,

    // Session undo / redo stacks (unlimited within session, backed by AuditLog)
    pub undo_stack: Vec<UndoEntry>,
    pub redo_stack: Vec<UndoEntry>,
    /// Highest audit row seen in a snapshot; `None` until the first one. Agent (MCP) batches
    /// above it join `undo_stack`.
    pub agent_audit_seen: Option<i64>,

    // Store snapshot
    pub active_context: Context,
    pub workspaces: Vec<Workspace>,
    pub projects: Vec<Project>,
    pub categories: Vec<Category>,
    pub tags: Vec<Tag>,
    pub tasks: Vec<Task>,
    pub recurrence_rules: HashMap<SeriesId, String>,
    /// Recurrence series keyed by id (rule, mode, EXDATEs, current occurrence) for previews.
    pub recurrence_series: HashMap<SeriesId, muster_core::RecurrenceSeries>,
    /// Local date the daily rollover job last ran for (§6.7). Set only when the job succeeded.
    pub last_rollover_date: Option<jiff::civil::Date>,
    /// Rollover run sent and not answered yet, and when a failed run may be retried.
    pub rollover_pending: crate::recurrence_ui::RolloverPending,
    pub running_timer: Option<TimeEntry>,
    pub data_version: i64,
    pub sync_status: String,
    /// Sync pill, toast tracker and Settings → Sync panel state.
    pub sync: crate::sync_ui::SyncUiState,
    /// AI dialog, consent / usage data and Settings → AI panel state.
    pub ai: crate::ai_ui::AiUiState,
    /// Brief overlay, summary streams and the Home summary cache.
    pub ai_summary: crate::ai_summary_ui::SummaryUiState,
    /// Interactive AI: parse, plan re-roll, breakdown and Ask Muster state.
    pub interactive: crate::ai_interactive_ui::InteractiveUi,
    /// Focus mode, time tracking, and reminder polling state.
    pub time: crate::focus::TimeUiState,

    pub toasts: Vec<Toast>,
    next_toast_id: u64,
    pub clock_label: String,
    /// Wall-clock minute `clock_label` was computed for (refreshed on the tick).
    pub clock_minute: i64,
    /// Optional fixed timestamp for deterministic relative-date rendering in snapshot tests.
    pub reference_now: Option<Timestamp>,
    pub viewport: (u16, u16),

    pub dirty: bool,
    pub should_quit: bool,
    pub terminal_size: TerminalPaneSize,
    /// Terminal pane `ctrl-t` opened in Rex / tmux, so `ctrl-y` can resize it (B5).
    pub terminal_pane: Option<crate::terminal_pane::OpenPane>,
    pub last_db_poll: Instant,
    /// Task ID to keep selected after Today `<` / `>` due-date mutations.
    pending_cursor_task_id: Option<TaskId>,

    /// Today timeline + local Calendar state and data (§6.3, §8.1).
    pub calendar: crate::calendar_state::CalendarUi,

    /// Home grid, widget runtime, Layout Editor and Settings state.
    pub home: crate::home::HomeUiState,

    /// Feeds reader and Home news widget state.
    pub feeds: crate::feeds::FeedsUiState,
    /// Planner Proposal mode state.
    pub planner: crate::planner_ui::PlannerUi,
    /// Daemon connection and scheduler lease state.
    pub daemon: crate::daemon_link::DaemonUiState,
    /// Review screen: picker and Shutdown / Weekly wizards.
    pub review: crate::review::ReviewUi,
    /// Recently fired reminders from `notification_log`.
    pub fired_reminders: Vec<muster_store::NotificationLogEntry>,
}

impl Model {
    /// Construct a new TUI `Model` from loaded configuration and environment capabilities.
    #[must_use]
    pub fn new(
        config: MusterConfig,
        themes_dir: Option<PathBuf>,
        color_cap: ColorCapability,
        now: Instant,
    ) -> Self {
        let preset = config.config.ui.preset;
        let theme = Theme::load(&config.config.ui.theme, themes_dir.as_deref(), color_cap);
        let glyphs = Glyphs::new(config.config.ui.icons);
        let keymap = Keymap::from_config(&config.keys);

        let mut model = Self {
            config,
            themes_dir,
            preset,
            theme,
            glyphs,
            keymap,
            screen: Screen::Home,
            nav_history: Vec::new(),
            focus: FocusPane::Primary,
            rail_collapsed: false,
            home_page_idx: 0,
            selected_index: 0,
            project_selected_index: 0,
            settings_index: 0,
            overlay: Overlay::None,
            pending_prefix: None,
            scramble: false,
            group_by: GroupBy::None,
            show_trash: false,
            project_filter: None,
            text_filter: String::new(),
            visual_mode: false,
            visual_selected: HashSet::new(),
            detail: None,
            detail_return_focus: None,
            last_yanked: None,
            inline_prompt_select_all: false,
            views: TaskViewState::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            agent_audit_seen: None,
            active_context: Context::All,
            workspaces: Vec::new(),
            projects: Vec::new(),
            categories: Vec::new(),
            tags: Vec::new(),
            tasks: Vec::new(),
            recurrence_rules: HashMap::new(),
            recurrence_series: HashMap::new(),
            last_rollover_date: None,
            rollover_pending: crate::recurrence_ui::RolloverPending::default(),
            running_timer: None,
            data_version: 0,
            sync_status: "local".to_owned(),
            sync: crate::sync_ui::SyncUiState::default(),
            ai: crate::ai_ui::AiUiState::default(),
            ai_summary: crate::ai_summary_ui::SummaryUiState::default(),
            interactive: crate::ai_interactive_ui::InteractiveUi::default(),
            time: crate::focus::TimeUiState::default(),
            toasts: Vec::new(),
            next_toast_id: 1,
            clock_label: clock_label_at(Timestamp::now()),
            clock_minute: Timestamp::now().as_second().div_euclid(60),
            reference_now: None,
            viewport: (120, 40),
            dirty: true,
            should_quit: false,
            terminal_size: TerminalPaneSize::Split,
            terminal_pane: None,
            last_db_poll: now,
            pending_cursor_task_id: None,
            calendar: crate::calendar_state::CalendarUi::default(),
            home: crate::home::HomeUiState::default(),
            feeds: crate::feeds::FeedsUiState::default(),
            planner: crate::planner_ui::PlannerUi::default(),
            daemon: crate::daemon_link::DaemonUiState::default(),
            review: crate::review::ReviewUi::default(),
            fired_reminders: Vec::new(),
        };

        // Surface any keys.toml startup collision / validation warnings as toasts (SPEC §12.4).
        let warnings: Vec<String> = model
            .keymap
            .warnings()
            .iter()
            .map(|w| w.message.clone())
            .collect();
        for msg in warnings {
            model.push_toast(ToastLevel::Warn, msg, now);
        }

        model
    }

    /// Effective current timestamp (uses `reference_now` when set in deterministic tests).
    #[must_use]
    pub fn now_timestamp(&self) -> Timestamp {
        self.reference_now.unwrap_or_else(Timestamp::now)
    }

    /// Effective local calendar date.
    #[must_use]
    pub fn today_date(&self) -> jiff::civil::Date {
        ts_to_local_zoned(self.now_timestamp()).date()
    }

    /// Push a transient toast notification. The undo marker of a mutation summary shows the
    /// undo key bound in `keys.toml`.
    pub fn push_toast(&mut self, level: ToastLevel, message: impl Into<String>, now: Instant) {
        let message = self.localize_undo_hint(message.into());
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toasts.push(Toast {
            id,
            level,
            message,
            ascii: None,
            expires_at: now + TOAST_TTL,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.dirty = true;
    }

    /// [`Self::push_toast`] for a message with glyphs from [`Self::glyphs`] or a masked title.
    /// `text` is also rendered with the ASCII set, so a later switch to ASCII icons can show
    /// that form without guessing which characters belong to the user.
    pub(crate) fn push_glyph_toast(
        &mut self,
        level: ToastLevel,
        now: Instant,
        text: impl Fn(&Self) -> String,
    ) {
        let message = text(self);
        let current = std::mem::replace(
            &mut self.glyphs,
            Glyphs::new(muster_core::config::IconSet::Ascii),
        );
        let ascii = text(self);
        self.glyphs = current;
        let ascii = (ascii != message).then_some(ascii);
        self.push_toast(level, message, now);
        if let Some(toast) = self.toasts.last_mut() {
            toast.ascii = ascii;
        }
    }

    /// Switch the icon set live. Toasts already on screen were written with the old set's
    /// glyphs: with ASCII picked they show their ASCII form, so no non-ASCII icon stays
    /// visible. Titles and names in them are not touched.
    pub(crate) fn set_icon_set(&mut self, icons: muster_core::config::IconSet) {
        self.glyphs = Glyphs::new(icons);
        if icons == muster_core::config::IconSet::Ascii {
            for toast in &mut self.toasts {
                if let Some(ascii) = toast.ascii.take() {
                    toast.message = ascii;
                }
            }
        }
        self.dirty = true;
    }

    /// Return the active [`DispatchContext`] for 4-layer keymap resolution.
    #[must_use]
    pub fn dispatch_context(&self) -> DispatchContext {
        if self.triage_active() {
            return DispatchContext {
                modal: Some(KeyScope::Triage),
                focused_pane: None,
                screen: None,
            };
        }
        let focused_pane = if self.focus == FocusPane::Primary && self.screen.has_list_pane() {
            Some(KeyScope::Lists)
        } else {
            None
        };
        DispatchContext {
            modal: None,
            focused_pane,
            screen: self.screen.key_scope(),
        }
    }

    /// Format text through Scramble mode (`ctrl-s`) when active, masking sensitive titles/names.
    #[must_use]
    pub fn display_text(&self, raw: &str) -> String {
        if !self.scramble {
            return raw.to_owned();
        }
        scramble_string(raw, self.glyphs.icon_set == IconSet::Ascii)
    }

    /// Display name of the currently active workspace [`Context`] (respects scramble mode).
    #[must_use]
    pub fn active_context_label(&self) -> String {
        match self.active_context {
            Context::All => "All".to_owned(),
            Context::Workspace(id) => self
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .map(|w| self.display_text(&w.name))
                .unwrap_or_else(|| "Workspace".to_owned()),
        }
    }

    /// Whether the active `/` filter or saved view constrains status or completion
    /// (`status:` / `st:` / `completed:`), judged on the parsed query, not the raw text.
    fn has_explicit_status_filter(&self) -> bool {
        (self.views.filter_error.is_none() && self.views.filter_query.constrains_status())
            || (self.screen == Screen::Tasks
                && self.active_view().is_some_and(|v| {
                    muster_core::parse_query(&v.query).is_ok_and(|q| q.constrains_status())
                }))
    }

    /// Tasks visible under the active [`Context`], trash toggle, project filter, and text filter.
    #[must_use]
    pub fn visible_tasks(&self) -> Vec<&Task> {
        let now = self.now_timestamp();
        let hide_terminal = !self.show_trash
            && !self.layout_active(TaskLayout::Board)
            && !self.has_explicit_status_filter();
        let out: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| {
                if self.show_trash {
                    if !t.is_deleted() {
                        return false;
                    }
                } else {
                    if t.is_deleted() || t.is_deferred_at(now) {
                        return false;
                    }
                    if hide_terminal && !t.status.is_open() {
                        return false;
                    }
                    if self.screen == Screen::Inbox && t.status != TaskStatus::Inbox {
                        return false;
                    }
                }
                if !self
                    .active_context
                    .matches(t.workspace_id, &self.workspaces)
                {
                    return false;
                }
                if self.screen != Screen::Inbox
                    && let Some(pid) = self.project_filter
                    && t.project_id != Some(pid)
                {
                    return false;
                }
                true
            })
            .collect();
        // §6.5 query filter (`/` + active saved view) and view sort order.
        self.apply_query_and_sort(out)
    }

    /// Group `visible_tasks()` according to `self.group_by` (`ctrl-g`).
    #[must_use]
    pub fn grouped_visible_tasks(&self) -> Vec<(String, Vec<&Task>)> {
        let tasks = self.visible_tasks();
        if self.group_by == GroupBy::None {
            return vec![(String::new(), tasks)];
        }
        let now = self.now_timestamp();
        let mut groups: BTreeMap<String, Vec<&Task>> = BTreeMap::new();
        for task in tasks {
            let key = match self.group_by {
                GroupBy::None => String::new(),
                GroupBy::Status => task.status.as_str().to_owned(),
                GroupBy::DueBucket => due_bucket_label(task, now).to_owned(),
                GroupBy::Project => task
                    .project_id
                    .map(|pid| self.project_name(pid))
                    .unwrap_or_else(|| "No Project".to_owned()),
                GroupBy::Workspace => self.workspace_name(task.workspace_id),
                GroupBy::Category => task
                    .category_id
                    .map(|cid| self.category_name(cid))
                    .unwrap_or_else(|| "No Category".to_owned()),
                GroupBy::Tag => {
                    let names = self.tag_names_for(task);
                    names
                        .first()
                        .map(|n| format!("#{n}"))
                        .unwrap_or_else(|| "Untagged".to_owned())
                }
            };
            groups.entry(key).or_default().push(task);
        }
        let mut out: Vec<(String, Vec<&Task>)> = groups.into_iter().collect();
        match self.group_by {
            GroupBy::DueBucket => {
                out.sort_by_key(|(k, _)| crate::tasks_state::due_bucket_sort_rank(k));
            }
            GroupBy::Status => {
                out.sort_by_key(|(k, _)| crate::tasks_state::status_sort_rank(k));
            }
            _ => {}
        }
        out
    }

    /// Flattened task order matching the currently rendered grouped list.
    #[must_use]
    pub fn ordered_visible_tasks(&self) -> Vec<&Task> {
        if self.screen == Screen::Today && !self.show_trash {
            // Today right pane: OVERDUE / DUE TODAY / SCHEDULED / UNSCHEDULED NEXT (§6.3).
            return self.today_flat_tasks();
        }
        self.grouped_visible_tasks()
            .into_iter()
            .flat_map(|(_, list)| list)
            .collect()
    }

    /// Currently selected task in the active list view.
    #[must_use]
    pub fn selected_task(&self) -> Option<&Task> {
        if let Some(pick) = self.layout_selected_task() {
            return pick;
        }
        self.ordered_visible_tasks()
            .get(self.selected_index)
            .copied()
    }

    /// Target task IDs for list mutations: all visually selected tasks if non-empty, else cursor task.
    #[must_use]
    pub fn target_task_ids(&self) -> Vec<TaskId> {
        if !self.visual_selected.is_empty() {
            self.ordered_visible_tasks()
                .into_iter()
                .filter(|t| self.visual_selected.contains(&t.id))
                .map(|t| t.id)
                .collect()
        } else if let Some(t) = self.selected_task() {
            vec![t.id]
        } else {
            Vec::new()
        }
    }

    /// Visible projects under the active [`Context`], ordered by workspace then name.
    #[must_use]
    pub fn visible_projects(&self) -> Vec<&Project> {
        let mut out: Vec<&Project> = self
            .projects
            .iter()
            .filter(|p| {
                !p.archived
                    && self
                        .active_context
                        .matches(p.workspace_id, &self.workspaces)
            })
            .collect();
        out.sort_by(|a, b| {
            self.workspace_name(a.workspace_id)
                .cmp(&self.workspace_name(b.workspace_id))
                .then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    /// Subtasks of `parent_id` (excluding soft-deleted tasks).
    #[must_use]
    pub fn subtasks_of(&self, parent_id: TaskId) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| !t.is_deleted() && t.parent_id == Some(parent_id))
            .collect()
    }

    /// Look up any task by [`TaskId`].
    #[must_use]
    pub fn task_by_id(&self, id: TaskId) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// Open task IDs set for derived `blocked` computation.
    #[must_use]
    pub fn open_ids(&self) -> HashSet<TaskId> {
        open_task_ids(&self.tasks)
    }

    /// Whether `task` is currently derived-blocked.
    #[must_use]
    pub fn is_task_blocked(&self, task: &Task, open_ids: &HashSet<TaskId>) -> bool {
        is_blocked(task, open_ids)
    }

    /// Compute full §5.5 [`UrgencyBreakdown`] for `task`.
    #[must_use]
    pub fn urgency_breakdown_for(&self, task: &Task) -> UrgencyBreakdown {
        let open_ids = self.open_ids();
        let blocking = blocking_task_ids(&self.tasks);
        let tag_names = self.tag_names_for(task);
        let ctx = UrgencyContext {
            now: self.now_timestamp(),
            today: self.today_date(),
            open_task_ids: &open_ids,
            is_blocking: blocking.contains(&task.id),
            tag_names: &tag_names,
        };
        compute_urgency(task, &ctx, &self.config.config.urgency)
    }

    /// Count of inbox tasks visible in the active context.
    #[must_use]
    pub fn inbox_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                !t.is_deleted()
                    && t.status == TaskStatus::Inbox
                    && self
                        .active_context
                        .matches(t.workspace_id, &self.workspaces)
            })
            .count()
    }

    /// Count of open tasks visible in the active context.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                !t.is_deleted()
                    && t.status.is_open()
                    && self
                        .active_context
                        .matches(t.workspace_id, &self.workspaces)
            })
            .count()
    }

    /// Count of soft-deleted tasks in Trash under active context.
    #[must_use]
    pub fn trash_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                t.is_deleted()
                    && self
                        .active_context
                        .matches(t.workspace_id, &self.workspaces)
            })
            .count()
    }

    /// Active workspace name lookup by ID (respects scramble mode).
    #[must_use]
    pub fn workspace_name(&self, id: muster_core::WorkspaceId) -> String {
        self.workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| self.display_text(&w.name))
            .unwrap_or_else(|| "Personal".to_owned())
    }

    /// Active workspace slug lookup by ID (respects scramble mode).
    #[must_use]
    pub fn workspace_slug(&self, id: muster_core::WorkspaceId) -> String {
        self.workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| self.display_text(&w.slug))
            .unwrap_or_else(|| "personal".to_owned())
    }

    /// Project name lookup by ID (respects scramble mode).
    #[must_use]
    pub fn project_name(&self, id: ProjectId) -> String {
        self.projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| self.display_text(&p.name))
            .unwrap_or_else(|| "Project".to_owned())
    }

    /// Category name lookup by ID.
    #[must_use]
    pub fn category_name(&self, id: CategoryId) -> String {
        self.categories
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Category".to_owned())
    }

    /// Tag names attached to `task`.
    #[must_use]
    pub fn tag_names_for(&self, task: &Task) -> Vec<String> {
        task.tags
            .iter()
            .filter_map(|tid| self.tags.iter().find(|t| t.id == *tid))
            .map(|t| t.name.clone())
            .collect()
    }

    /// Switch screen while recording history for `backspace`.
    pub fn navigate_to(&mut self, target: Screen) -> Vec<EffectCmd> {
        if self.screen == target {
            return Vec::new();
        }
        self.nav_history.push(self.screen);
        if self.nav_history.len() > 32 {
            self.nav_history.remove(0);
        }
        self.screen = target;
        self.selected_index = 0;
        self.views.triage = None;
        self.visual_mode = false;
        self.visual_selected.clear();
        if target != Screen::Tasks {
            self.detail = None;
            self.detail_return_focus = None;
            self.focus = FocusPane::Primary;
            self.project_filter = None;
        }
        self.dirty = true;
        vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
    }

    /// Pure Elm update function: processes one [`Message`] and returns side-effect [`EffectCmd`]s.
    pub fn update(&mut self, msg: Message, now: Instant) -> Vec<EffectCmd> {
        match msg {
            Message::Resize(w, h) => {
                self.viewport = (w, h);
                // A taller window shows more rows: keep the Notifications list on its last
                // page instead of beyond it.
                let max = crate::view::notifications::max_scroll(self);
                if let Overlay::Notifications(state) = &mut self.overlay {
                    state.scroll = state.scroll.min(max);
                }
                self.dirty = true;
                Vec::new()
            }
            Message::Tick(ts) => self.handle_tick(ts),
            Message::Widget(resp) => {
                self.apply_widget_response(resp);
                Vec::new()
            }
            Message::Feed(resp) => self.apply_feed_response(resp, now),
            Message::Daemon(ev) => self.handle_daemon_event(ev, now),
            Message::Ai(ev) => {
                let mut cmds = self.ai_event(ev);
                cmds.extend(self.ai_interactive_after_event(now));
                cmds
            }
            Message::Db(resp) => {
                let mut cmds = self.handle_db(resp, now);
                cmds.extend(self.take_time_effects());
                cmds
            }
            Message::Key(key) => {
                let cmds = self.handle_key(key, now);
                self.drop_stale_entries_backdrop();
                let mut cmds = self.intercept_series_edits(cmds);
                cmds.extend(self.calendar_event_view_cmds());
                cmds
            }
            Message::Mouse(ev) => {
                let cmds = self.handle_mouse(ev, now);
                self.drop_stale_entries_backdrop();
                let mut cmds = self.intercept_series_edits(cmds);
                cmds.extend(self.calendar_event_view_cmds());
                cmds
            }
            Message::EditorFinished(res) => match *res {
                Ok(updated) => {
                    let summary = format!("Edited #{} in $EDITOR", updated.display_id.get());
                    let cmds = vec![EffectCmd::Db(DbRequest::UpdateTasks {
                        tasks: vec![updated],
                        summary,
                        urgency_config: self.config.config.urgency.clone(),
                    })];
                    self.intercept_series_edits(cmds)
                }
                Err(err) => {
                    self.push_toast(ToastLevel::Error, format!("Editor error: {err}"), now);
                    Vec::new()
                }
            },
            Message::ShellFinished(res) => {
                let level = if res.success {
                    ToastLevel::Success
                } else {
                    ToastLevel::Error
                };
                let msg = if res.output.is_empty() {
                    format!(
                        "!{} {}",
                        res.slot,
                        if res.success { "ok" } else { "failed" }
                    )
                } else {
                    format!("!{}: {}", res.slot, res.output)
                };
                self.push_toast(level, msg, now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
        }
    }

    fn handle_tick(&mut self, now: Instant) -> Vec<EffectCmd> {
        let mut cmds = Vec::new();

        // Trigger 300ms which-key popup if a prefix is waiting.
        if let Some(pending) = &mut self.pending_prefix
            && !pending.show_which_key
            && now.saturating_duration_since(pending.pressed_at) >= WHICH_KEY_DELAY
        {
            pending.show_which_key = true;
            self.dirty = true;
        }

        self.clock_tick();

        // Expire old toasts.
        let before = self.toasts.len();
        self.toasts.retain(|t| t.expires_at > now);
        if self.toasts.len() != before {
            self.dirty = true;
        }

        // Day-start rollover (startup and local midnight, §6.7).
        if let Some(cmd) = self.rollover_tick(now) {
            cmds.push(cmd);
        }

        // Poll SQLite PRAGMA data_version every 2 seconds (SPEC §13.2).
        if now.saturating_duration_since(self.last_db_poll) >= Duration::from_secs(2) {
            self.last_db_poll = now;
            cmds.push(EffectCmd::Db(DbRequest::CheckDataVersion(
                self.data_version,
            )));
            // Hand edits to config.toml `[workspaces.*]` privacy keys (home::config_watch).
            cmds.extend(self.workspace_config_check(now).1);
        }

        cmds.extend(self.time_tick(now));
        self.sync_tick();
        cmds.extend(self.ai_tick());
        cmds.extend(self.summary_tick());
        cmds.extend(self.review_tick());
        cmds.extend(self.home_tick(now));
        cmds.extend(self.feeds_tick(now));
        cmds
    }

    fn handle_db(&mut self, resp: DbResponse, now: Instant) -> Vec<EffectCmd> {
        match resp {
            DbResponse::Ai(res) => self.ai_db_result(res, now),
            DbResponse::AiSummary(res) => self.summary_db_result(res),
            DbResponse::AiInteractive(res) => self.ai_interactive_loaded(res, now),
            DbResponse::Review(res) => self.review_db_result(res, now),
            DbResponse::SyncPanel {
                snapshot,
                message,
                flush,
            } => {
                self.apply_snapshot(snapshot);
                self.sync_panel_applied(message, flush, now)
            }
            DbResponse::WorkspaceConfigApplied {
                snapshot,
                updated,
                warnings,
            } => {
                self.apply_snapshot(snapshot);
                self.workspace_config_applied(&updated, warnings, now);
                Vec::new()
            }
            DbResponse::SnapshotLoaded(snap) => {
                self.apply_snapshot(snap);
                self.reattach_after_launch(now);
                // Another process may have refreshed feeds: re-read the news cache.
                self.feed_cache_reload().into_iter().collect()
            }
            DbResponse::MutationApplied {
                snapshot,
                undo_token,
                summary,
                created_task_id,
                open_detail,
            } => {
                self.apply_snapshot(snapshot);
                self.undo_stack.push(UndoEntry {
                    token: undo_token,
                    summary: summary.clone(),
                });
                self.redo_stack.clear();
                self.visual_mode = false;
                self.visual_selected.clear();
                self.push_toast(ToastLevel::Success, summary, now);

                let preserve_id = self.pending_cursor_task_id.take();
                let mut cmds = vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
                if let Some(tid) = created_task_id {
                    let is_subtask_of_open_detail = !open_detail
                        && self.detail.as_ref().is_some_and(|d| {
                            self.task_by_id(tid)
                                .is_some_and(|t| t.parent_id == Some(d.task_id))
                        });
                    if is_subtask_of_open_detail {
                        if let Some(d) = &mut self.detail
                            && let Some(parent) =
                                self.tasks.iter().find(|t| t.id == d.task_id).cloned()
                        {
                            d.sync_from_task(&parent);
                            cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(parent.id)));
                            self.select_task(parent.id);
                        }
                    } else {
                        self.select_task(tid);
                        if open_detail && let Some(task) = self.task_by_id(tid).cloned() {
                            self.screen = Screen::Tasks;
                            self.detail_return_focus = None;
                            self.detail = Some(DetailState::for_task(&task));
                            self.focus = FocusPane::Secondary;
                            cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(tid)));
                        }
                    }
                } else {
                    if let Some(tid) = preserve_id {
                        self.select_task(tid);
                    }
                    if let Some(d) = &mut self.detail
                        && let Some(task) = self.tasks.iter().find(|t| t.id == d.task_id).cloned()
                    {
                        d.sync_from_task(&task);
                        cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(task.id)));
                    }
                }
                cmds.extend(self.refresh_time_overlays());
                cmds
            }
            DbResponse::UndoApplied { snapshot, summary } => {
                self.apply_snapshot(snapshot);
                // Name the redo key bound in `keys.toml` (B22), not a fixed `ctrl-r`.
                let summary = match self.global_key(Action::Redo) {
                    Some(redo) => format!("{summary} - {redo} redo"),
                    None => summary,
                };
                self.push_toast(ToastLevel::Info, summary, now);
                let mut cmds = vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
                if let Some(d) = &mut self.detail
                    && let Some(task) = self.tasks.iter().find(|t| t.id == d.task_id).cloned()
                {
                    d.sync_from_task(&task);
                    cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(task.id)));
                }
                cmds.extend(self.refresh_time_overlays());
                cmds
            }
            DbResponse::RedoApplied { snapshot, summary } => {
                self.apply_snapshot(snapshot);
                self.push_toast(ToastLevel::Info, summary, now);
                let mut cmds = vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
                if let Some(d) = &mut self.detail
                    && let Some(task) = self.tasks.iter().find(|t| t.id == d.task_id).cloned()
                {
                    d.sync_from_task(&task);
                    cmds.push(EffectCmd::Db(DbRequest::LoadTaskAudit(task.id)));
                }
                cmds.extend(self.refresh_time_overlays());
                cmds
            }
            DbResponse::TaskAuditLoaded { task_id, records } => {
                if let Some(d) = &mut self.detail
                    && d.task_id == task_id
                {
                    d.audit_records = records;
                    self.dirty = true;
                }
                Vec::new()
            }
            DbResponse::TimerStopped { stopped } => {
                self.running_timer = None;
                self.time.focus_session = None;
                self.should_quit = true;
                if stopped {
                    self.push_toast(ToastLevel::Info, "Timer stopped", now);
                }
                vec![EffectCmd::Quit]
            }
            DbResponse::RolloverApplied { snapshot, rolled } => {
                self.rollover_succeeded();
                self.apply_snapshot(snapshot);
                self.announce_rollover(rolled, now)
            }
            DbResponse::Time(resp) => self.handle_time_response(resp, now),
            DbResponse::SearchResults { seq, hits } => {
                self.apply_search_results(seq, hits);
                Vec::new()
            }
            DbResponse::Error(err) => {
                self.views.pending_view_name = None;
                self.workspace_config_failed();
                self.rollover_failed(now);
                self.push_toast(ToastLevel::Error, db_error_toast(&err), now);
                Vec::new()
            }
        }
    }

    /// Put the batches an MCP client wrote since the previous snapshot on the undo stack, so
    /// the undo key reverses them like this session's own changes. What was already in the
    /// database when the session started is not adopted.
    fn adopt_agent_changes(&mut self, changes: &crate::db::AgentChanges) {
        let Some(seen) = self.agent_audit_seen else {
            self.agent_audit_seen = Some(changes.high_water);
            return;
        };
        for (rowid, batch_id) in &changes.batches {
            if *rowid > seen {
                self.undo_stack.push(UndoEntry {
                    token: UndoToken::new(batch_id.clone()),
                    summary: "agent change (MCP)".to_owned(),
                });
                self.redo_stack.clear();
            }
        }
        self.agent_audit_seen = Some(seen.max(changes.high_water));
    }

    /// Apply a loaded [`StoreSnapshot`] directly to model state (also useful in snapshot tests).
    pub fn apply_snapshot(&mut self, snap: StoreSnapshot) {
        self.adopt_agent_changes(&snap.agent_changes);
        let previous_workspaces = std::mem::replace(&mut self.workspaces, snap.workspaces);
        self.after_workspaces_reload(&previous_workspaces);
        self.summary_after_snapshot(&previous_workspaces);
        self.review_after_snapshot();
        self.projects = snap.projects;
        self.categories = snap.categories;
        self.tags = snap.tags;
        self.tasks = snap.tasks;
        self.recurrence_rules = snap.recurrence_rules;
        self.recurrence_series = snap.recurrence_series;
        self.running_timer = snap.running_timer;
        self.apply_time_snapshot(snap.focus_session, snap.tracked_secs);
        self.data_version = snap.data_version;
        self.calendar.data = snap.calendar;
        self.apply_sync_health(snap.sync);
        self.home.runtime.github = snap.github;
        self.home.runtime.linear = snap.linear;
        self.home.runtime.jira = snap.jira;
        self.fired_reminders = snap.fired_reminders;
        self.after_snapshot(snap.saved_views);

        let max_idx = self.cursor_len().saturating_sub(1);
        self.selected_index = self.selected_index.min(max_idx);
        let max_proj = self.visible_projects().len().saturating_sub(1);
        self.project_selected_index = self.project_selected_index.min(max_proj);
        self.dirty = true;
    }

    fn handle_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let cmds = self.handle_key_inner(key, now);
        // The select-all state is set by `open_inline_prompt`; drop it once no prompt is open.
        if !matches!(self.overlay, Overlay::InlinePrompt(_)) {
            self.inline_prompt_select_all = false;
        }
        cmds
    }

    fn handle_key_inner(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        // Keep the summary text on an open review step before an overlay key closes it.
        self.review_observe_summary();
        // An open AI dialog (consent / preview / streaming) is modal above everything.
        if let Some(cmds) = self.ai_pre_key(key, now) {
            return cmds;
        }
        // Breakdown / Ask Muster modals, `ctrl-a` in Quick-add, `?` in the palette. Runs
        // before the summary hook so an open Ask / Breakdown modal keeps every key.
        if let Some(cmds) = self.ai_interactive_pre_key(key, now) {
            return cmds;
        }
        // The summary overlay (Brief) is modal too; Home `r` on brief / digest.
        if matches!(self.overlay, Overlay::None)
            && let Some(cmds) = self.summary_pre_key(key)
        {
            return cmds;
        }

        // Layer 1 (Modal/Overlay): active overlay intercepts all keys before pane/screen/global.
        if !matches!(self.overlay, Overlay::None) {
            self.pending_prefix = None;
            return self.handle_overlay_key(key, now);
        }

        // Planner Proposal mode is modal.
        if let Some(cmds) = self.proposal_pre_key(key, now) {
            return cmds;
        }

        // Layout Editor modal and Settings screen keys.
        if let Some(cmds) = self.home_pre_key(key, now) {
            return cmds;
        }

        // Feeds reader panes / pickers and Home news-widget rows.
        if let Some(cmds) = self.feeds_pre_key(key, now) {
            return cmds;
        }

        // Full-screen Focus view captures keys below the modal layer.
        if self.time.focus_mode {
            self.pending_prefix = None;
            return self.handle_focus_key(key, now);
        }

        // Active Detail pane (focused on Secondary, or open as overlay on <160 cols).
        let detail_overlay_active =
            self.detail.is_some() && (self.focus == FocusPane::Secondary || self.viewport.0 < 160);
        if detail_overlay_active {
            self.pending_prefix = None;
            let editing_desc = self.detail.as_ref().is_some_and(|d| d.editing_description);
            if !editing_desc {
                let global_ctx = DispatchContext {
                    modal: None,
                    focused_pane: None,
                    screen: None,
                };
                if let DispatchOutcome::Action(action @ (Action::Undo | Action::Redo), _) =
                    self.keymap.dispatch(global_ctx, None, key)
                {
                    return self.execute_action(action, now);
                }
            }
            return self.handle_detail_key(key, now);
        }

        // Cancel pending prefix on Esc.
        if key.code == KeyCode::Esc && self.pending_prefix.is_some() {
            self.pending_prefix = None;
            self.dirty = true;
            return Vec::new();
        }

        // Review screen picker and Shutdown / Weekly wizards.
        if let Some(cmds) = self.review_pre_key(key, now) {
            return cmds;
        }

        // Today / Calendar move mode and timeline cursor keys (§8.1).
        if let Some(cmds) = self.calendar_pre_key(key, now) {
            return cmds;
        }

        let ctx = self.dispatch_context();
        let prefix = self.pending_prefix.map(|p| p.prefix);

        // Trash view restore shortcut `r`
        if prefix.is_none()
            && self.show_trash
            && self.screen.has_list_pane()
            && key.modifiers.is_empty()
            && key.code == KeyCode::Char('r')
        {
            let ids = self.target_task_ids();
            if !ids.is_empty() {
                return vec![EffectCmd::Db(DbRequest::RestoreTasks {
                    task_ids: ids,
                    urgency_config: self.config.config.urgency.clone(),
                })];
            }
            return Vec::new();
        }

        // Projects screen navigation and drill-down (`j`/`k`, `enter`/`l`).
        if prefix.is_none()
            && self.screen == Screen::Projects
            && self.focus == FocusPane::Primary
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    let max_idx = self.visible_projects().len().saturating_sub(1);
                    self.project_selected_index = (self.project_selected_index + 1).min(max_idx);
                    self.dirty = true;
                    return Vec::new();
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.project_selected_index = self.project_selected_index.saturating_sub(1);
                    self.dirty = true;
                    return Vec::new();
                }
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                    if let Some(proj) = self
                        .visible_projects()
                        .get(self.project_selected_index)
                        .copied()
                    {
                        let pid = proj.id;
                        let name = proj.name.clone();
                        self.project_filter = Some(pid);
                        let cmds = self.navigate_to(Screen::Tasks);
                        self.push_toast(ToastLevel::Info, format!("Project: +{name}"), now);
                        return cmds;
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }

        // Inbox screen: `[triage] enter` (`T`) starts Triage mode unless a list binding claims it.
        if prefix.is_none() && self.screen == Screen::Inbox && !self.triage_active() {
            let triage_ctx = DispatchContext {
                modal: Some(KeyScope::Triage),
                focused_pane: None,
                screen: None,
            };
            let enters = matches!(
                self.keymap.dispatch(triage_ctx, None, key),
                DispatchOutcome::Action(Action::EnterTriage, KeyScope::Triage)
            );
            let claimed = matches!(
                self.keymap.dispatch(ctx, None, key),
                DispatchOutcome::Action(_, scope) if scope != KeyScope::Global
            );
            if enters && !claimed {
                return self.enter_triage(now);
            }
        }

        // Board layout: `l` / `→` move between columns (`enter` still opens detail).
        if prefix.is_none()
            && self.focus == FocusPane::Primary
            && self.layout_active(TaskLayout::Board)
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Char('l') | KeyCode::Right)
        {
            self.board_focus_column(1);
            return Vec::new();
        }

        match self.keymap.dispatch(ctx, prefix, key) {
            DispatchOutcome::Prefix(ch) => {
                self.pending_prefix = Some(PendingPrefix {
                    prefix: ch,
                    pressed_at: now,
                    show_which_key: false,
                });
                self.dirty = true;
                Vec::new()
            }
            DispatchOutcome::Action(action, _scope) => {
                self.pending_prefix = None;
                self.execute_action(action, now)
            }
            DispatchOutcome::Unmatched => {
                if self.pending_prefix.is_some() {
                    self.pending_prefix = None;
                    self.dirty = true;
                }
                Vec::new()
            }
        }
    }

    pub(crate) fn execute_action(&mut self, action: Action, now: Instant) -> Vec<EffectCmd> {
        if let Some(cmds) = self.summary_action(action, now) {
            return cmds;
        }
        if let Some(cmds) = self.review_action(action) {
            return cmds;
        }
        if matches!(action, Action::AiBreakdown) {
            // `B` on the selected task.
            return match self.selected_task().map(|t| t.id) {
                Some(id) => self.ai_breakdown_task(id, now),
                None => Vec::new(),
            };
        }
        if let Some(cmds) = self.feeds_action(action, now) {
            return cmds;
        }
        if let Some(cmds) = self.home_action(action, now) {
            return cmds;
        }
        if let Some(cmds) = self.execute_view_action(action, now) {
            return cmds;
        }
        if let Some(cmds) = self.calendar_action(action, now) {
            return cmds;
        }
        match action {
            Action::ScreenHome => self.navigate_to(Screen::Home),
            Action::ScreenToday | Action::GoToday => {
                self.calendar.today_date = None;
                self.calendar.today_minute = None;
                self.calendar.pick = 0;
                self.dirty = true;
                self.navigate_to(Screen::Today)
            }
            Action::ScreenInbox | Action::GoInbox => self.navigate_to(Screen::Inbox),
            Action::ScreenTasks => self.navigate_to(Screen::Tasks),
            Action::GoProject => self.navigate_to(Screen::Projects),
            Action::ScreenCalendar | Action::GoDate => self.navigate_to(Screen::Calendar),
            Action::ScreenFeeds => self.navigate_to(Screen::Feeds),
            Action::ScreenReview | Action::GoReview => self.navigate_to(Screen::Review),
            Action::ScreenSettings => self.navigate_to(Screen::Settings),
            Action::GoWorkspace | Action::OpenContextSwitcher => {
                self.overlay = Overlay::ContextSwitcher(ContextSwitcherState::default());
                self.dirty = true;
                Vec::new()
            }
            Action::OpenCommandPalette => {
                let state = self.build_palette_state();
                self.overlay = Overlay::CommandPalette(state);
                self.dirty = true;
                Vec::new()
            }
            Action::QuickAdd => {
                let mut qa = QuickAddState::new(true, self.active_context, &self.workspaces);
                qa.reparse(
                    &self.workspaces,
                    &self.projects,
                    &self.categories,
                    &self.tags,
                    &self.tasks,
                    self.now_timestamp(),
                );
                self.overlay = Overlay::QuickAdd(Box::new(qa));
                self.dirty = true;
                Vec::new()
            }
            Action::QuickAddBare => {
                let mut qa = QuickAddState::new(false, self.active_context, &self.workspaces);
                qa.reparse(
                    &self.workspaces,
                    &self.projects,
                    &self.categories,
                    &self.tags,
                    &self.tasks,
                    self.now_timestamp(),
                );
                self.overlay = Overlay::QuickAdd(Box::new(qa));
                self.dirty = true;
                Vec::new()
            }
            Action::Filter => {
                if self.screen == Screen::Home {
                    return self.run_palette_command(PaletteCommand::StartSearch, now);
                }
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::FilterTasks,
                    target_ids: Vec::new(),
                    input: self.text_filter.clone(),
                    hint: "Substring match on title/description".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::OpenHelp => {
                let lines = self.keymap.help_line_count(self.screen);
                let max_scroll = u16::try_from(lines.saturating_sub(18)).unwrap_or(u16::MAX);
                self.overlay = Overlay::Help(HelpState::with_max_scroll(max_scroll));
                self.dirty = true;
                Vec::new()
            }
            Action::QuitPrompt => {
                self.overlay = Overlay::QuitPrompt;
                self.dirty = true;
                Vec::new()
            }
            Action::QuitImmediate => {
                self.should_quit = true;
                vec![EffectCmd::Quit]
            }
            Action::ToggleFocusTimer => self.toggle_focus(now),
            Action::Suspend => vec![EffectCmd::Suspend],
            Action::OpenTerminal => vec![EffectCmd::OpenTerminal {
                size: self.terminal_size,
            }],
            Action::ToggleTerminalSize => {
                self.terminal_size = self.terminal_size.toggle();
                vec![EffectCmd::ResizeTerminal {
                    size: self.terminal_size,
                }]
            }
            Action::ToggleScramble => {
                self.scramble = !self.scramble;
                let msg = if self.scramble {
                    "Scramble mode ON - titles & workspaces masked"
                } else {
                    "Scramble mode OFF"
                };
                self.push_toast(ToastLevel::Info, msg, now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            Action::ToggleRail => {
                if self.preset == UiPreset::Rail {
                    self.rail_collapsed = !self.rail_collapsed;
                    self.dirty = true;
                    Vec::new()
                } else {
                    let preset = format!("{:?}", self.preset).to_lowercase();
                    self.push_toast(
                        ToastLevel::Info,
                        format!(
                            "Sidebar toggle only applies to the rail preset (active: {preset})"
                        ),
                        now,
                    );
                    vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
                }
            }
            Action::CyclePaneNext => {
                self.focus = match self.focus {
                    FocusPane::Rail => FocusPane::Primary,
                    FocusPane::Primary => FocusPane::Secondary,
                    FocusPane::Secondary => {
                        if self.preset == UiPreset::Rail {
                            FocusPane::Rail
                        } else {
                            FocusPane::Primary
                        }
                    }
                };
                if self.focus == FocusPane::Secondary
                    && let Some(detail) = &mut self.detail
                {
                    detail.field_idx = 0;
                }
                self.dirty = true;
                Vec::new()
            }
            Action::CyclePanePrev => {
                self.focus = match self.focus {
                    FocusPane::Rail => FocusPane::Secondary,
                    FocusPane::Primary => {
                        if self.preset == UiPreset::Rail {
                            FocusPane::Rail
                        } else {
                            FocusPane::Secondary
                        }
                    }
                    FocusPane::Secondary => FocusPane::Primary,
                };
                if self.focus == FocusPane::Secondary
                    && let Some(detail) = &mut self.detail
                {
                    detail.field_idx = 0;
                }
                self.dirty = true;
                Vec::new()
            }
            Action::HistoryBack => {
                if let Some(prev) = self.nav_history.pop() {
                    self.screen = prev;
                    self.project_filter = None;
                    if prev != Screen::Tasks {
                        self.detail = None;
                        self.detail_return_focus = None;
                        self.focus = FocusPane::Primary;
                    }
                    self.selected_index = 0;
                    self.dirty = true;
                    vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
                } else {
                    Vec::new()
                }
            }
            Action::CloseOrBack => {
                self.pending_prefix = None;
                if self.visual_mode || !self.visual_selected.is_empty() {
                    self.visual_mode = false;
                    self.visual_selected.clear();
                } else if self.show_trash {
                    self.show_trash = false;
                    self.selected_index = 0;
                } else if self.project_filter.is_some() {
                    self.project_filter = None;
                    self.selected_index = 0;
                } else if !self.text_filter.is_empty() {
                    self.text_filter.clear();
                    self.selected_index = 0;
                }
                self.dirty = true;
                Vec::new()
            }
            Action::RefreshNow | Action::RefreshWidget => {
                self.push_toast(ToastLevel::Info, "Refreshing local store...", now);
                let mut cmds = vec![
                    EffectCmd::Db(DbRequest::LoadSnapshot),
                    EffectCmd::TriggerMotion(MotionEvent::ToastAppear),
                ];
                // Forward manual refreshes to a connected daemon.
                cmds.extend(self.daemon_refresh_effects(now));
                // `R` also syncs integrations now (immediate outbox flush).
                if action == Action::RefreshNow {
                    cmds.push(self.request_sync(false));
                }
                cmds
            }
            Action::Undo => {
                if let Some(entry) = self.undo_stack.pop() {
                    let req = DbRequest::Undo {
                        token: entry.token.clone(),
                        summary: entry.summary.clone(),
                        urgency_config: self.config.config.urgency.clone(),
                    };
                    self.redo_stack.push(entry);
                    vec![EffectCmd::Db(req)]
                } else {
                    self.push_toast(ToastLevel::Info, "Nothing to undo", now);
                    Vec::new()
                }
            }
            Action::Redo => {
                if let Some(entry) = self.redo_stack.pop() {
                    let req = DbRequest::Redo {
                        token: entry.token.clone(),
                        summary: entry.summary.clone(),
                        urgency_config: self.config.config.urgency.clone(),
                    };
                    self.undo_stack.push(entry);
                    vec![EffectCmd::Db(req)]
                } else {
                    self.push_toast(ToastLevel::Info, "Nothing to redo", now);
                    Vec::new()
                }
            }
            Action::PrevHomePage => {
                let count = self.config.home.page.len().max(1);
                self.home_page_idx = (self.home_page_idx + count - 1) % count;
                self.dirty = true;
                Vec::new()
            }
            Action::NextHomePage => {
                let count = self.config.home.page.len().max(1);
                self.home_page_idx = (self.home_page_idx + 1) % count;
                self.dirty = true;
                Vec::new()
            }
            Action::MoveDown => {
                if self.screen == Screen::Settings {
                    self.settings_index = (self.settings_index + 1).min(3);
                } else {
                    let max_idx = self.ordered_visible_tasks().len().saturating_sub(1);
                    self.selected_index = (self.selected_index + 1).min(max_idx);
                    if self.visual_mode
                        && let Some(t) = self.selected_task()
                    {
                        self.visual_selected.insert(t.id);
                    }
                }
                self.dirty = true;
                Vec::new()
            }
            Action::MoveUp => {
                if self.screen == Screen::Settings {
                    self.settings_index = self.settings_index.saturating_sub(1);
                } else {
                    self.selected_index = self.selected_index.saturating_sub(1);
                    if self.visual_mode
                        && let Some(t) = self.selected_task()
                    {
                        self.visual_selected.insert(t.id);
                    }
                }
                self.dirty = true;
                Vec::new()
            }
            Action::GoTop => {
                self.selected_index = 0;
                self.dirty = true;
                Vec::new()
            }
            Action::MoveBottom => {
                self.selected_index = self.ordered_visible_tasks().len().saturating_sub(1);
                self.dirty = true;
                Vec::new()
            }
            Action::OpenDetail => {
                if let Some(task) = self.selected_task().cloned() {
                    let tid = task.id;
                    self.detail_return_focus = None;
                    self.detail = Some(DetailState::for_task(&task));
                    self.focus = FocusPane::Secondary;
                    self.dirty = true;
                    vec![EffectCmd::Db(DbRequest::LoadTaskAudit(tid))]
                } else {
                    Vec::new()
                }
            }
            Action::MarkDone => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let summary = format!("Completed {} task(s){UNDO_HINT}", ids.len());
                vec![
                    EffectCmd::Db(DbRequest::TransitionStatus {
                        task_ids: ids,
                        target: TaskStatus::Done,
                        summary,
                        urgency_config: self.config.config.urgency.clone(),
                    }),
                    EffectCmd::TriggerMotion(MotionEvent::TaskComplete),
                ]
            }
            Action::ToggleTaskTimer => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                vec![EffectCmd::Db(DbRequest::ToggleInProgress {
                    task_ids: ids,
                    urgency_config: self.config.config.urgency.clone(),
                })]
            }
            Action::SetStatusTodo => self.dispatch_status(TaskStatus::Todo),
            Action::SetStatusNext => self.dispatch_status(TaskStatus::Next),
            Action::SetStatusInProgress => self.dispatch_status(TaskStatus::InProgress),
            Action::SetStatusWaiting => self.dispatch_status(TaskStatus::Waiting),
            Action::SetStatusSomeday => self.dispatch_status(TaskStatus::Someday),
            Action::SetStatusCancelled => self.dispatch_status(TaskStatus::Cancelled),
            Action::SetPriority(level) => {
                let priority = match level {
                    0 => Priority::None,
                    1 => Priority::Low,
                    2 => Priority::Medium,
                    3 => Priority::High,
                    _ => Priority::Urgent,
                };
                self.mutate_target_tasks(format!("Set priority to {priority}"), |t| {
                    t.priority = priority
                })
            }
            Action::EditInline => {
                let Some(task) = self.selected_task() else {
                    return Vec::new();
                };
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::EditTitle,
                    target_ids: vec![task.id],
                    input: task.title.clone(),
                    hint: "Enter to save, Esc to cancel".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::EditExternal => {
                let Some(task) = self.selected_task().cloned() else {
                    return Vec::new();
                };
                vec![EffectCmd::OpenExternalEditor(task)]
            }
            Action::SetDue => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let initial = self
                    .selected_task()
                    .and_then(|t| t.due_at)
                    .map(|ts| ts_to_local_zoned(ts).date().to_string())
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetDue,
                    target_ids: ids,
                    input: initial,
                    hint: "e.g. tomorrow, +3d, 2026-12-20, or blank to clear".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::SetScheduled => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let initial = self
                    .selected_task()
                    .and_then(|t| t.scheduled_for)
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetScheduled,
                    target_ids: ids,
                    input: initial,
                    hint: "e.g. today, tomorrow, +2d, 2026-12-20, or blank".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::PushDueForward => self.push_due_days(1),
            Action::PushDueBack => self.push_due_days(-1),
            Action::EditTags => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let initial = self
                    .selected_task()
                    .map(|t| self.tag_names_for(t).join(", "))
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::EditTags,
                    target_ids: ids,
                    input: initial,
                    hint: "Comma/space separated tag names".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::MoveTask => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let initial = self
                    .selected_task()
                    .map(|t| {
                        let ws = self.workspace_slug(t.workspace_id);
                        if let Some(pid) = t.project_id {
                            format!("@{ws} +{}", self.project_name(pid))
                        } else {
                            format!("@{ws}")
                        }
                    })
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::MoveWorkspaceProject,
                    target_ids: ids,
                    input: initial,
                    hint: "Use @workspace and optional +project".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::SetCategory => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                let initial = self
                    .selected_task()
                    .and_then(|t| t.category_id)
                    .map(|cid| self.category_name(cid))
                    .unwrap_or_default();
                let available: Vec<&str> =
                    self.categories.iter().map(|c| c.name.as_str()).collect();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetCategory,
                    target_ids: ids,
                    input: initial,
                    hint: format!("Known: {}", available.join(", ")),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::SnoozeTomorrow => self.snooze_days(1, "Snoozed until tomorrow"),
            Action::SnoozeNextWeek => self.snooze_days(7, "Snoozed until next week"),
            Action::SnoozeNextMonth => self.snooze_days(30, "Snoozed until next month"),
            Action::SnoozeCustom => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SnoozeCustom,
                    target_ids: ids,
                    input: String::new(),
                    hint: "e.g. tomorrow, +3d, 2026-12-25".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            Action::VisualSelect => {
                self.visual_mode = !self.visual_mode;
                if self.visual_mode {
                    if let Some(t) = self.selected_task() {
                        self.visual_selected.insert(t.id);
                    }
                } else {
                    self.visual_selected.clear();
                }
                self.dirty = true;
                Vec::new()
            }
            Action::VisualSelectAll => {
                let ids: Vec<TaskId> = self
                    .ordered_visible_tasks()
                    .into_iter()
                    .map(|t| t.id)
                    .collect();
                if !ids.is_empty() {
                    self.visual_mode = true;
                    for id in ids {
                        self.visual_selected.insert(id);
                    }
                    self.dirty = true;
                }
                Vec::new()
            }
            Action::ReorderDown => self.reorder_selected(1),
            Action::ReorderUp => self.reorder_selected(-1),
            Action::YankTask => {
                let Some(task) = self.selected_task() else {
                    return Vec::new();
                };
                let disp_id = task.display_id.get();
                let line = format_yank_line(task);
                self.last_yanked = Some(line.clone());
                self.push_toast(ToastLevel::Info, format!("Yanked #{disp_id} (OSC 52)"), now);
                vec![
                    EffectCmd::CopyOsc52(line),
                    EffectCmd::TriggerMotion(MotionEvent::ToastAppear),
                ]
            }
            Action::OpenExternalUrl => {
                let Some(task) = self.selected_task() else {
                    return Vec::new();
                };
                if let Some(url) = task.external_ref.as_ref().and_then(|r| r.url.clone()) {
                    self.push_toast(ToastLevel::Info, format!("Opening {url}"), now);
                    vec![EffectCmd::OpenUrl(url)]
                } else {
                    self.push_toast(ToastLevel::Info, "No external URL on this task", now);
                    Vec::new()
                }
            }
            Action::SkipOccurrence => self.skip_occurrence_action(now),
            Action::DeleteTask => {
                let ids = self.target_task_ids();
                if ids.is_empty() {
                    return Vec::new();
                }
                vec![EffectCmd::Db(DbRequest::SoftDeleteTasks {
                    task_ids: ids,
                    urgency_config: self.config.config.urgency.clone(),
                })]
            }
            Action::ToggleTrash => {
                self.show_trash = !self.show_trash;
                self.selected_index = 0;
                self.visual_mode = false;
                self.visual_selected.clear();
                let msg = if self.show_trash {
                    let exit = self
                        .scoped_key(KeyScope::Lists, Action::ToggleTrash)
                        .map_or_else(String::new, |k| format!(", {k} to exit"));
                    format!("Trash view ON - press r to restore{exit}")
                } else {
                    "Trash view OFF".to_owned()
                };
                self.push_toast(ToastLevel::Info, msg, now);
                Vec::new()
            }
            Action::GroupBy => {
                self.group_by = self.group_by.next();
                self.selected_index = 0;
                self.push_toast(
                    ToastLevel::Info,
                    format!("Group by: {}", self.group_by.label()),
                    now,
                );
                Vec::new()
            }
            Action::ShowUrgencyInfo => {
                if let Some(task) = self.selected_task() {
                    self.overlay = Overlay::UrgencyInfo(task.id);
                    self.dirty = true;
                }
                Vec::new()
            }
            Action::ShellShortcut(slot) => {
                let Some(task) = self.selected_task().cloned() else {
                    return Vec::new();
                };
                let key_str = slot.to_string();
                if let Some(command) = self.config.config.shell_shortcuts.get(&key_str).cloned() {
                    vec![EffectCmd::RunShellShortcut {
                        slot,
                        command,
                        task,
                    }]
                } else {
                    self.push_toast(
                        ToastLevel::Warn,
                        format!("Shell shortcut !{slot} not configured in [shell_shortcuts]"),
                        now,
                    );
                    Vec::new()
                }
            }
            other => {
                self.push_toast(
                    ToastLevel::Info,
                    format!("Action `{other:?}` registered for upcoming screen"),
                    now,
                );
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
        }
    }

    fn dispatch_status(&mut self, target: TaskStatus) -> Vec<EffectCmd> {
        let ids = self.target_task_ids();
        if ids.is_empty() {
            return Vec::new();
        }
        let summary = format!("Status -> {} ({} task(s))", target.as_str(), ids.len());
        vec![EffectCmd::Db(DbRequest::TransitionStatus {
            task_ids: ids,
            target,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    fn mutate_target_tasks<F>(&mut self, summary: String, mut f: F) -> Vec<EffectCmd>
    where
        F: FnMut(&mut Task),
    {
        let ids = self.target_task_ids();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut updated = Vec::new();
        for id in ids {
            if let Some(mut task) = self.task_by_id(id).cloned() {
                f(&mut task);
                updated.push(task);
            }
        }
        if updated.is_empty() {
            return Vec::new();
        }
        vec![EffectCmd::Db(DbRequest::UpdateTasks {
            tasks: updated,
            summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    fn push_due_days(&mut self, delta: i64) -> Vec<EffectCmd> {
        let today = self.today_date();
        let preserve_id = (self.screen == Screen::Today)
            .then(|| self.selected_task().map(|t| t.id))
            .flatten();
        let label = if delta > 0 {
            format!("Pushed due +{delta}d")
        } else {
            format!("Pulled due {delta}d")
        };
        let cmds = self.mutate_target_tasks(label, |t| {
            let base_date = t
                .due_at
                .map(|ts| ts_to_local_zoned(ts).date())
                .unwrap_or(today);
            if let Some(next_date) = shift_days(base_date, delta)
                && let Some(ts) = date_to_eod_timestamp(next_date)
            {
                t.due_at = Some(ts);
            }
        });
        self.pending_cursor_task_id = (!cmds.is_empty()).then_some(preserve_id).flatten();
        cmds
    }

    fn snooze_days(&mut self, days: i64, summary: &str) -> Vec<EffectCmd> {
        let today = self.today_date();
        let Some(target_date) = shift_days(today, days) else {
            return Vec::new();
        };
        let Some(until) = date_time_to_timestamp(target_date, 9, 0) else {
            return Vec::new();
        };
        self.mutate_target_tasks(summary.to_owned(), |t| {
            t.defer_until = Some(until);
        })
    }

    fn reorder_selected(&mut self, delta: isize) -> Vec<EffectCmd> {
        let list: Vec<Task> = self.ordered_visible_tasks().into_iter().cloned().collect();
        if list.len() < 2 {
            return Vec::new();
        }
        let cur = self.selected_index;
        let Some(target_idx) = cur.checked_add_signed(delta) else {
            return Vec::new();
        };
        if target_idx >= list.len() {
            return Vec::new();
        }

        let mut moved = list[cur].clone();
        let (before, after) = if delta > 0 {
            let b = Some(list[target_idx].position);
            let a = list.get(target_idx + 1).map(|t| t.position);
            (b, a)
        } else {
            let b = target_idx
                .checked_sub(1)
                .and_then(|i| list.get(i))
                .map(|t| t.position);
            let a = Some(list[target_idx].position);
            (b, a)
        };

        let mut to_update = Vec::new();
        if let Ok(pos) = position_between(before, after) {
            moved.position = pos;
            to_update.push(moved);
        } else {
            // Rebalance all visible tasks cleanly when fractional gap is exhausted.
            let mut reordered = list;
            let item = reordered.remove(cur);
            reordered.insert(target_idx, item);
            let positions = rebalance_positions(reordered.len());
            for (mut t, pos) in reordered.into_iter().zip(positions) {
                t.position = pos;
                to_update.push(t);
            }
        }

        self.selected_index = target_idx;
        self.dirty = true;
        vec![EffectCmd::Db(DbRequest::UpdateTasks {
            tasks: to_update,
            summary: "Reordered task".to_owned(),
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    fn handle_detail_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Some(detail) = &mut self.detail else {
            return Vec::new();
        };

        if detail.editing_description {
            let is_save = (key.code == KeyCode::Char('s')
                && key.modifiers.contains(KeyModifiers::CONTROL))
                || key.code == KeyCode::Esc;
            if is_save {
                detail.editing_description = false;
                let new_desc = detail.description_text();
                let tid = detail.task_id;
                self.dirty = true;
                if let Some(mut task) = self.task_by_id(tid).cloned()
                    && task.description != new_desc
                {
                    task.description = new_desc;
                    return vec![EffectCmd::Db(DbRequest::UpdateTasks {
                        tasks: vec![task],
                        summary: "Updated description".to_owned(),
                        urgency_config: self.config.config.urgency.clone(),
                    })];
                }
                return Vec::new();
            }
            detail.textarea.input(key);
            self.dirty = true;
            return Vec::new();
        }

        let tid = detail.task_id;
        match key.code {
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left => {
                self.detail = None;
                self.focus = self
                    .detail_return_focus
                    .take()
                    .unwrap_or(FocusPane::Primary);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Tab => {
                self.focus = FocusPane::Primary;
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                detail.field_idx = (detail.field_idx + 1).min(DetailField::ALL.len() - 1);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                detail.field_idx = detail.field_idx.saturating_sub(1);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('i') => {
                self.overlay = Overlay::UrgencyInfo(tid);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('T') => self.open_time_entries(tid),
            KeyCode::Char('f') => self.focus_task(tid),
            KeyCode::Char('B') => self.ai_breakdown_task(tid, now),
            KeyCode::Char('E') => {
                if let Some(task) = self.task_by_id(tid).cloned() {
                    vec![EffectCmd::OpenExternalEditor(task)]
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char('o') => {
                if let Some(url) = self
                    .task_by_id(tid)
                    .and_then(|t| t.external_ref.as_ref())
                    .and_then(|r| r.url.clone())
                {
                    self.push_toast(ToastLevel::Info, format!("Opening {url}"), now);
                    vec![EffectCmd::OpenUrl(url)]
                } else {
                    self.push_toast(ToastLevel::Info, "No external URL on this task", now);
                    Vec::new()
                }
            }
            KeyCode::Char('a') => {
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::AddSubtask,
                    target_ids: vec![tid],
                    input: String::new(),
                    hint: "Enter subtask title".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('e') | KeyCode::Char(' ') => {
                let field = detail.current_field();
                self.activate_detail_field(tid, field, now)
            }
            _ => Vec::new(),
        }
    }

    fn activate_detail_field(
        &mut self,
        tid: TaskId,
        field: DetailField,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let Some(task) = self.task_by_id(tid).cloned() else {
            return Vec::new();
        };
        match field {
            DetailField::Title => {
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::EditTitle,
                    target_ids: vec![tid],
                    input: task.title,
                    hint: "Enter to save".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Status => {
                let next = match task.status {
                    TaskStatus::Inbox => TaskStatus::Todo,
                    TaskStatus::Todo => TaskStatus::Next,
                    TaskStatus::Next => TaskStatus::InProgress,
                    TaskStatus::InProgress => TaskStatus::Waiting,
                    TaskStatus::Waiting => TaskStatus::Someday,
                    TaskStatus::Someday => TaskStatus::Done,
                    TaskStatus::Done => TaskStatus::Todo,
                    TaskStatus::Cancelled => TaskStatus::Todo,
                };
                vec![EffectCmd::Db(DbRequest::TransitionStatus {
                    task_ids: vec![tid],
                    target: next,
                    summary: format!("Status -> {}", next.as_str()),
                    urgency_config: self.config.config.urgency.clone(),
                })]
            }
            DetailField::Priority => {
                let mut updated = task;
                updated.priority = match updated.priority {
                    Priority::None => Priority::Low,
                    Priority::Low => Priority::Medium,
                    Priority::Medium => Priority::High,
                    Priority::High => Priority::Urgent,
                    Priority::Urgent => Priority::None,
                };
                let p = updated.priority;
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks: vec![updated],
                    summary: format!("Priority -> {p}"),
                    urgency_config: self.config.config.urgency.clone(),
                })]
            }
            DetailField::Project => {
                self.open_set_project_prompt(&task);
                Vec::new()
            }
            DetailField::Workspace => {
                let ws = self.workspace_slug(task.workspace_id);
                let initial = if let Some(pid) = task.project_id {
                    format!("@{ws} +{}", self.project_name(pid))
                } else {
                    format!("@{ws}")
                };
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::MoveWorkspaceProject,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "Use @workspace and optional +project".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Category => {
                let initial = task
                    .category_id
                    .map(|cid| self.category_name(cid))
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetCategory,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "Category name (a new one asks to create it), blank to clear".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Due => {
                let initial = task
                    .due_at
                    .map(|ts| ts_to_local_zoned(ts).date().to_string())
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetDue,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "YYYY-MM-DD, tomorrow, +3d, or blank".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Scheduled => {
                let initial = task
                    .scheduled_for
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetScheduled,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "YYYY-MM-DD, tomorrow, +1d, or blank".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Estimate => {
                let initial = task.estimate_min.map(|m| m.to_string()).unwrap_or_default();
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::SetEstimate,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "Minutes (e.g. 45, 1h30m) or blank".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Tags => {
                let initial = self.tag_names_for(&task).join(", ");
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::EditTags,
                    target_ids: vec![tid],
                    input: initial,
                    hint: "Comma or space separated tags".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Description => {
                if let Some(d) = &mut self.detail {
                    d.editing_description = true;
                    self.dirty = true;
                }
                Vec::new()
            }
            DetailField::Subtasks => {
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::AddSubtask,
                    target_ids: vec![tid],
                    input: String::new(),
                    hint: "Enter new subtask title".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Dependencies => {
                self.open_inline_prompt(InlinePromptState {
                    kind: InlinePromptKind::AddDependency,
                    target_ids: vec![tid],
                    input: String::new(),
                    hint: "Enter task display ID (e.g. #1 or 1)".to_owned(),
                });
                self.dirty = true;
                Vec::new()
            }
            DetailField::Repeat => self.open_recurrence_prompt(tid, now),
            DetailField::Activity => Vec::new(),
        }
    }

    fn handle_overlay_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        // Handle QuickAdd separately to avoid borrow conflicts with `self.workspaces` etc.
        if matches!(self.overlay, Overlay::QuickAdd(_)) {
            return self.handle_quick_add_key(key, now);
        }
        if matches!(self.overlay, Overlay::InlinePrompt(_)) {
            return self.handle_inline_prompt_key(key, now);
        }
        if matches!(self.overlay, Overlay::SeriesScope(_)) {
            return self.handle_series_scope_key(key, now);
        }
        if let Some(cmds) = self.overlay_search_key(key) {
            return cmds;
        }
        if matches!(
            self.overlay,
            Overlay::TimeEntries(_) | Overlay::TimeReport(_)
        ) {
            return self.handle_time_overlay_key(key, now);
        }

        match &mut self.overlay {
            Overlay::None
            | Overlay::QuickAdd(_)
            | Overlay::InlinePrompt(_)
            | Overlay::SeriesScope(_)
            | Overlay::TimeEntries(_)
            | Overlay::TimeReport(_) => Vec::new(),
            Overlay::UrgencyInfo(_) => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('i') | KeyCode::Char('q') | KeyCode::Enter
                ) {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                }
                Vec::new()
            }
            Overlay::Notifications(state) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    let max = crate::view::notifications::max_scroll(self);
                    if let Overlay::Notifications(state) = &mut self.overlay {
                        state.scroll = state.scroll.saturating_add(1).min(max);
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.scroll = state.scroll.saturating_sub(1);
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('R') | KeyCode::Char('r') => self.refresh_notifications(now),
                // The footer names the refresh key bound in `keys.toml`.
                _ if self
                    .keymap
                    .matches_action(KeyScope::Global, Action::RefreshNow, key) =>
                {
                    self.refresh_notifications(now)
                }
                _ => Vec::new(),
            },
            Overlay::QuitPrompt => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.should_quit = true;
                    vec![EffectCmd::Quit]
                }
                KeyCode::Char('s') | KeyCode::Char('S') if self.timer_active() => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    self.stop_timer_and_quit()
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                _ => Vec::new(),
            },
            Overlay::Help(help) => {
                let outcome = help
                    .search
                    .handle_key(key, || help_search_lines(&self.keymap, self.screen));
                if let crate::pane_search::SearchKeyOutcome::Consumed { jump_to } = outcome {
                    if let Some(line_idx) = jump_to {
                        help.scroll = u16::try_from(line_idx)
                            .unwrap_or(u16::MAX)
                            .min(help.max_scroll.get());
                    }
                    self.dirty = true;
                    return Vec::new();
                }
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                    || self
                        .keymap
                        .matches_action(KeyScope::Global, Action::OpenHelp, key)
                {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    return Vec::new();
                }
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => {
                        help.scroll = help.scroll.saturating_add(1).min(help.max_scroll.get());
                        self.dirty = true;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        help.scroll = help.scroll.saturating_sub(1);
                        self.dirty = true;
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        help.scroll = help.max_scroll.get();
                        self.dirty = true;
                    }
                    KeyCode::Char('g') | KeyCode::Home => {
                        help.scroll = 0;
                        self.dirty = true;
                    }
                    KeyCode::PageDown => {
                        help.scroll = help.scroll.saturating_add(10).min(help.max_scroll.get());
                        self.dirty = true;
                    }
                    KeyCode::PageUp => {
                        help.scroll = help.scroll.saturating_sub(10);
                        self.dirty = true;
                    }
                    _ => {}
                }
                Vec::new()
            }
            Overlay::ContextSwitcher(state) => match key.code {
                KeyCode::Esc => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Down => {
                    let len = filter_contexts(&self.workspaces, &state.query).len();
                    if len > 0 {
                        state.selected = (state.selected + 1) % len;
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Up => {
                    let len = filter_contexts(&self.workspaces, &state.query).len();
                    if len > 0 {
                        state.selected = (state.selected + len - 1) % len;
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Backspace => {
                    state.query.pop();
                    state.selected = 0;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Enter => {
                    let choices = filter_contexts(&self.workspaces, &state.query);
                    let chosen = choices.get(state.selected).copied();
                    self.overlay = Overlay::None;
                    if let Some(ctx) = chosen {
                        self.active_context = ctx;
                        self.selected_index = 0;
                        self.push_glyph_toast(ToastLevel::Success, now, |m| {
                            format!("Context: {}", m.active_context_label())
                        });
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char('u')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    state.query.clear();
                    state.selected = 0;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    state.query.push(c);
                    state.selected = 0;
                    self.dirty = true;
                    Vec::new()
                }
                _ => Vec::new(),
            },
            Overlay::CommandPalette(state) => match crate::overlay_search::palette_nav_code(key) {
                KeyCode::Esc => {
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Down => {
                    if !state.filtered.is_empty() {
                        state.selected = (state.selected + 1) % state.filtered.len();
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Up => {
                    if !state.filtered.is_empty() {
                        state.selected =
                            (state.selected + state.filtered.len() - 1) % state.filtered.len();
                    }
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Backspace => {
                    state.query.pop();
                    state.refilter();
                    self.dirty = true;
                    if let Some(text) = state.query.strip_prefix('/').map(str::to_owned) {
                        return self.request_global_search(&text);
                    }
                    Vec::new()
                }
                KeyCode::Enter => {
                    let cmd = state.current_item().map(|i| i.command.clone());
                    self.overlay = Overlay::None;
                    self.dirty = true;
                    if let Some(c) = cmd {
                        self.run_palette_command(c, now)
                    } else {
                        Vec::new()
                    }
                }
                KeyCode::Char('u')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    state.query.clear();
                    state.refilter();
                    self.dirty = true;
                    Vec::new()
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    state.query.push(c);
                    state.refilter();
                    self.dirty = true;
                    if let Some(text) = state.query.strip_prefix('/').map(str::to_owned) {
                        return self.request_global_search(&text);
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            },
        }
    }

    fn handle_quick_add_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Overlay::QuickAdd(mut qa) = std::mem::take(&mut self.overlay) else {
            return Vec::new();
        };

        // Handle inline confirm prompt for unknown @workspace / +project / ^category.
        if let Some(confirm) = qa.pending_confirm.clone() {
            let confirm_mode = if confirm.open_detail {
                QuickAddSaveMode::SaveAndOpenDetail
            } else if confirm.keep_open {
                QuickAddSaveMode::SaveAndKeepOpen
            } else {
                QuickAddSaveMode::SaveAndClose
            };
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    match confirm.kind {
                        AutocompleteKind::Workspace => qa.confirmed_create_workspace = true,
                        AutocompleteKind::Project => qa.confirmed_create_project = true,
                        AutocompleteKind::Category => qa.confirmed_create_category = true,
                        AutocompleteKind::Tag => {}
                    }
                    qa.pending_confirm = None;
                    return self.try_submit_quick_add(*qa, confirm_mode, now);
                }
                KeyCode::Char('s') | KeyCode::Char('S') if confirm.suggestion.is_some() => {
                    if let Some(sug) = confirm.suggestion {
                        qa.apply_unresolved_suggestion(confirm.kind, &confirm.name, &sug);
                    }
                    qa.pending_confirm = None;
                    return self.try_submit_quick_add(*qa, confirm_mode, now);
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    qa.pending_confirm = None;
                    self.overlay = Overlay::QuickAdd(qa);
                    self.dirty = true;
                    return Vec::new();
                }
                _ => {
                    self.overlay = Overlay::QuickAdd(qa);
                    return Vec::new();
                }
            }
        }

        match key.code {
            KeyCode::Esc => {
                self.overlay = Overlay::None;
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Tab => {
                if qa.accept_suggestion() {
                    qa.reparse(
                        &self.workspaces,
                        &self.projects,
                        &self.categories,
                        &self.tags,
                        &self.tasks,
                        self.now_timestamp(),
                    );
                }
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Down if !qa.suggestions.is_empty() => {
                qa.selected_suggestion = (qa.selected_suggestion + 1) % qa.suggestions.len();
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Up if !qa.suggestions.is_empty() => {
                qa.selected_suggestion =
                    (qa.selected_suggestion + qa.suggestions.len() - 1) % qa.suggestions.len();
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Left => {
                qa.move_left();
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Right => {
                qa.move_right();
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Backspace => {
                qa.backspace();
                qa.reparse(
                    &self.workspaces,
                    &self.projects,
                    &self.categories,
                    &self.tags,
                    &self.tasks,
                    self.now_timestamp(),
                );
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Enter => {
                let mode = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    QuickAddSaveMode::SaveAndOpenDetail
                } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                    QuickAddSaveMode::SaveAndKeepOpen
                } else {
                    QuickAddSaveMode::SaveAndClose
                };
                self.try_submit_quick_add(*qa, mode, now)
            }
            KeyCode::Char('u')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                qa.input.clear();
                qa.cursor = 0;
                qa.reparse(
                    &self.workspaces,
                    &self.projects,
                    &self.categories,
                    &self.tags,
                    &self.tasks,
                    self.now_timestamp(),
                );
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                qa.insert_char(c);
                qa.reparse(
                    &self.workspaces,
                    &self.projects,
                    &self.categories,
                    &self.tags,
                    &self.tasks,
                    self.now_timestamp(),
                );
                self.overlay = Overlay::QuickAdd(qa);
                self.dirty = true;
                Vec::new()
            }
            _ => {
                self.overlay = Overlay::QuickAdd(qa);
                Vec::new()
            }
        }
    }

    fn try_submit_quick_add(
        &mut self,
        mut qa: QuickAddState,
        mode: QuickAddSaveMode,
        now: Instant,
    ) -> Vec<EffectCmd> {
        qa.reparse(
            &self.workspaces,
            &self.projects,
            &self.categories,
            &self.tags,
            &self.tasks,
            self.now_timestamp(),
        );

        let Some(parsed) = qa.parsed.clone() else {
            let msg = qa
                .parse_error
                .clone()
                .unwrap_or_else(|| "Enter a task title".to_owned());
            self.push_toast(ToastLevel::Warn, msg, now);
            self.overlay = Overlay::QuickAdd(Box::new(qa));
            self.dirty = true;
            return Vec::new();
        };

        if let Some(confirm) = qa.next_unconfirmed_entity(mode) {
            qa.pending_confirm = Some(confirm);
            self.overlay = Overlay::QuickAdd(Box::new(qa));
            self.dirty = true;
            return Vec::new();
        }

        let submission = QuickAddSubmission {
            parsed,
            create_workspace: qa.confirmed_create_workspace,
            create_project: qa.confirmed_create_project,
            create_category: qa.confirmed_create_category,
            open_detail: mode == QuickAddSaveMode::SaveAndOpenDetail,
            urgency_config: self.config.config.urgency.clone(),
            config_text: if qa.confirmed_create_workspace {
                self.home
                    .paths
                    .config_file
                    .as_deref()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .unwrap_or_default()
            } else {
                String::new()
            },
        };

        if mode == QuickAddSaveMode::SaveAndKeepOpen {
            qa.clear_for_next();
            self.overlay = Overlay::QuickAdd(Box::new(qa));
        } else {
            self.overlay = Overlay::None;
        }
        self.dirty = true;
        vec![EffectCmd::Db(DbRequest::CreateFromQuickAdd(Box::new(
            submission,
        )))]
    }

    fn handle_inline_prompt_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Overlay::InlinePrompt(mut prompt) = std::mem::take(&mut self.overlay) else {
            return Vec::new();
        };
        if prompt.kind.is_confirm_create() {
            return self.handle_confirm_create_key(prompt, key, now);
        }

        match key.code {
            KeyCode::Esc => {
                if prompt.kind == InlinePromptKind::FilterTasks
                    && let Some(before) = self.views.filter_before_prompt.take()
                {
                    self.set_filter_text(&before);
                }
                self.overlay = Overlay::None;
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Char('u')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                prompt.input.clear();
                self.inline_prompt_select_all = false;
                self.live_filter_update(&mut prompt);
                self.overlay = Overlay::InlinePrompt(prompt);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Backspace => {
                if self.inline_prompt_select_all {
                    prompt.input.clear();
                    self.inline_prompt_select_all = false;
                } else {
                    prompt.input.pop();
                }
                self.live_filter_update(&mut prompt);
                self.overlay = Overlay::InlinePrompt(prompt);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {
                self.inline_prompt_select_all = false;
                self.overlay = Overlay::InlinePrompt(prompt);
                self.dirty = true;
                Vec::new()
            }
            KeyCode::Enter => {
                self.inline_prompt_select_all = false;
                if prompt.kind == InlinePromptKind::FilterTasks && self.views.filter_error.is_some()
                {
                    // Malformed query: keep the prompt open with the inline error.
                    self.overlay = Overlay::InlinePrompt(prompt);
                    self.dirty = true;
                    return Vec::new();
                }
                if let Some(err) = self.inline_prompt_error(&prompt) {
                    // B21: validate before closing; keep the input and show the error inline.
                    prompt.hint = format!("Error: {err}");
                    self.overlay = Overlay::InlinePrompt(prompt);
                    self.dirty = true;
                    return Vec::new();
                }
                self.overlay = Overlay::None;
                self.dirty = true;
                self.submit_inline_prompt(prompt, now)
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if self.inline_prompt_select_all {
                    prompt.input.clear();
                    self.inline_prompt_select_all = false;
                }
                prompt.input.push(c);
                self.live_filter_update(&mut prompt);
                self.overlay = Overlay::InlinePrompt(prompt);
                self.dirty = true;
                Vec::new()
            }
            _ => {
                self.overlay = Overlay::InlinePrompt(prompt);
                Vec::new()
            }
        }
    }

    fn submit_inline_prompt(&mut self, prompt: InlinePromptState, now: Instant) -> Vec<EffectCmd> {
        let raw = prompt.input.trim().to_owned();
        let today = self.today_date();
        let urgency_config = self.config.config.urgency.clone();

        match prompt.kind {
            InlinePromptKind::SetRecurrence => {
                self.submit_recurrence_prompt(&prompt.target_ids, &raw, now)
            }
            InlinePromptKind::AddTimeEntry | InlinePromptKind::EditTimeEntry(_) => {
                self.submit_time_entry_prompt(prompt, now)
            }
            InlinePromptKind::NewTimeBlock => self.submit_new_block(&raw, now),
            InlinePromptKind::JumpToDate => self.submit_jump_date(&raw, now),
            InlinePromptKind::FilterTasks => {
                self.views.filter_before_prompt = None;
                self.set_filter_text(&raw);
                self.selected_index = 0;
                self.dirty = true;
                Vec::new()
            }
            InlinePromptKind::SaveView
            | InlinePromptKind::EditViewQuery
            | InlinePromptKind::RenameView => {
                self.submit_view_prompt(&prompt, now).unwrap_or_default()
            }
            InlinePromptKind::EditTitle => {
                if raw.is_empty() {
                    self.push_toast(ToastLevel::Warn, "Title cannot be empty", now);
                    return Vec::new();
                }
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        t.title = raw.clone();
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: "Updated title".to_owned(),
                    urgency_config,
                })]
            }
            InlinePromptKind::SetDue => {
                let due_ts = if raw.is_empty() {
                    None
                } else if let Some(d) = parse_date_input(&raw, today) {
                    date_to_eod_timestamp(d)
                } else {
                    self.push_toast(ToastLevel::Warn, format!("Invalid date: {raw}"), now);
                    return Vec::new();
                };
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        t.due_at = due_ts;
                        t.due_has_time = false;
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: "Updated due date".to_owned(),
                    urgency_config,
                })]
            }
            InlinePromptKind::SetScheduled => {
                let sched = if raw.is_empty() {
                    None
                } else if let Some(d) = parse_date_input(&raw, today) {
                    Some(d)
                } else {
                    self.push_toast(ToastLevel::Warn, format!("Invalid date: {raw}"), now);
                    return Vec::new();
                };
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        t.scheduled_for = sched;
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: "Updated scheduled date".to_owned(),
                    urgency_config,
                })]
            }
            InlinePromptKind::EditTags => {
                let tag_names: Vec<String> = raw
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .map(|s| s.trim().trim_start_matches('#').to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                vec![EffectCmd::Db(DbRequest::SetTaskTags {
                    task_ids: prompt.target_ids,
                    tag_names,
                    urgency_config,
                })]
            }
            InlinePromptKind::MoveWorkspaceProject => {
                let mut ws_slug: Option<String> = None;
                let mut proj_name: Option<String> = None;
                for token in raw.split_whitespace() {
                    if let Some(w) = token.strip_prefix('@') {
                        ws_slug = Some(w.to_owned());
                    } else if let Some(p) = token.strip_prefix('+') {
                        proj_name = Some(p.to_owned());
                    } else if ws_slug.is_none() {
                        ws_slug = Some(token.to_owned());
                    }
                }
                let ws_id = ws_slug.as_deref().and_then(|slug| {
                    self.workspaces
                        .iter()
                        .find(|w| {
                            w.slug.eq_ignore_ascii_case(slug) || w.name.eq_ignore_ascii_case(slug)
                        })
                        .map(|w| w.id)
                });
                if let Some(warning) = self.move_prompt_refusal(
                    &prompt.target_ids,
                    ws_slug.as_deref(),
                    ws_id,
                    proj_name.as_deref(),
                ) {
                    self.push_toast(ToastLevel::Warn, warning, now);
                    return vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
                }
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        if let Some(wid) = ws_id {
                            t.workspace_id = wid;
                        }
                        if let Some(pn) = &proj_name {
                            t.project_id = self
                                .projects
                                .iter()
                                .find(|p| {
                                    p.workspace_id == t.workspace_id
                                        && (p.name.eq_ignore_ascii_case(pn)
                                            || p.slug.eq_ignore_ascii_case(pn))
                                })
                                .map(|p| p.id);
                        } else if ws_id.is_some() {
                            t.project_id = None;
                        }
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: "Moved task(s)".to_owned(),
                    urgency_config,
                })]
            }
            InlinePromptKind::SetCategory => self.submit_set_category(prompt.target_ids, &raw),
            InlinePromptKind::SetProject => self.submit_set_project(prompt.target_ids, &raw, now),
            InlinePromptKind::ConfirmCreateCategory { .. }
            | InlinePromptKind::ConfirmCreateProject { .. } => self.confirm_create(prompt),
            InlinePromptKind::SnoozeCustom => {
                let Some(d) = parse_date_input(&raw, today) else {
                    self.push_toast(ToastLevel::Warn, format!("Invalid snooze date: {raw}"), now);
                    return Vec::new();
                };
                let Some(until) = date_time_to_timestamp(d, 9, 0) else {
                    return Vec::new();
                };
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        t.defer_until = Some(until);
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: format!("Snoozed until {d}"),
                    urgency_config,
                })]
            }
            InlinePromptKind::SetEstimate => {
                let est = if raw.is_empty() {
                    None
                } else if let Some(m) = parse_estimate_input(&raw) {
                    Some(m)
                } else {
                    self.push_toast(ToastLevel::Warn, format!("Invalid estimate: {raw}"), now);
                    return Vec::new();
                };
                let tasks: Vec<Task> = prompt
                    .target_ids
                    .iter()
                    .filter_map(|id| self.task_by_id(*id).cloned())
                    .map(|mut t| {
                        t.estimate_min = est;
                        t
                    })
                    .collect();
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary: "Updated estimate".to_owned(),
                    urgency_config,
                })]
            }
            InlinePromptKind::AddSubtask => {
                if raw.is_empty() {
                    return Vec::new();
                }
                let Some(parent_id) = prompt.target_ids.first().copied() else {
                    return Vec::new();
                };
                let Some(parent) = self.task_by_id(parent_id) else {
                    return Vec::new();
                };
                vec![EffectCmd::Db(DbRequest::CreateSubtask {
                    parent_id,
                    title: raw,
                    workspace_id: parent.workspace_id,
                    project_id: parent.project_id,
                    urgency_config,
                })]
            }
            InlinePromptKind::AddDependency => {
                let cleaned = raw.trim_start_matches('#');
                let Ok(num) = cleaned.parse::<u64>() else {
                    self.push_toast(ToastLevel::Warn, format!("Invalid display ID: {raw}"), now);
                    return Vec::new();
                };
                let Ok(disp) = DisplayId::new(num) else {
                    return Vec::new();
                };
                let Some(dep_task) = self
                    .tasks
                    .iter()
                    .find(|t| t.display_id == disp && !t.is_deleted())
                else {
                    self.push_toast(ToastLevel::Warn, format!("Task #{num} not found"), now);
                    return Vec::new();
                };
                let dep_id = dep_task.id;
                let Some(target_id) = prompt.target_ids.first().copied() else {
                    return Vec::new();
                };
                if dep_id == target_id {
                    self.push_toast(ToastLevel::Warn, "Task cannot depend on itself", now);
                    return Vec::new();
                }
                let Some(mut task) = self.task_by_id(target_id).cloned() else {
                    return Vec::new();
                };
                if !task.depends_on.contains(&dep_id) {
                    task.depends_on.push(dep_id);
                }
                vec![EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks: vec![task],
                    summary: format!("Added dependency #{num}"),
                    urgency_config,
                })]
            }
        }
    }

    fn run_palette_command(&mut self, cmd: PaletteCommand, now: Instant) -> Vec<EffectCmd> {
        match cmd {
            PaletteCommand::SwitchScreen(s) => self.navigate_to(s),
            PaletteCommand::SetPreset(p) => {
                self.preset = p;
                self.push_toast(ToastLevel::Success, format!("Preset: {p:?}"), now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
            }
            PaletteCommand::SetTheme(name) => {
                self.theme = Theme::load(&name, self.themes_dir.as_deref(), self.theme.capability);
                self.push_toast(
                    ToastLevel::Success,
                    format!("Theme: {}", self.theme.name),
                    now,
                );
                Vec::new()
            }
            PaletteCommand::SetIcons(icons) => {
                self.set_icon_set(icons);
                self.push_toast(ToastLevel::Success, format!("Icons: {icons:?}"), now);
                Vec::new()
            }
            PaletteCommand::SelectContext(ctx) => {
                self.active_context = ctx;
                self.selected_index = 0;
                self.push_glyph_toast(ToastLevel::Success, now, |m| {
                    format!("Context: {}", m.active_context_label())
                });
                Vec::new()
            }
            PaletteCommand::ToggleTrash => self.execute_action(Action::ToggleTrash, now),
            PaletteCommand::ToggleScramble => self.execute_action(Action::ToggleScramble, now),
            PaletteCommand::ToggleRail => self.execute_action(Action::ToggleRail, now),
            PaletteCommand::OpenHelp => self.execute_action(Action::OpenHelp, now),
            PaletteCommand::RefreshNow => self.execute_action(Action::RefreshNow, now),
            PaletteCommand::QuitPrompt => self.execute_action(Action::QuitPrompt, now),
            PaletteCommand::OpenTimeReport => self.open_time_report(),
            PaletteCommand::ExportTimeCsv => self.export_week_csv(None, now),
            PaletteCommand::ApplyView(id) => self.apply_view(id, now),
            PaletteCommand::ClearView => self.clear_view(now),
            PaletteCommand::SetLayout(layout) => {
                if self.screen != Screen::Tasks {
                    self.navigate_to(Screen::Tasks);
                }
                self.set_layout(layout, now)
            }
            PaletteCommand::SaveViewPrompt => {
                self.open_view_prompt(InlinePromptKind::SaveView, now)
            }
            PaletteCommand::EditViewPrompt => {
                self.open_view_prompt(InlinePromptKind::EditViewQuery, now)
            }
            PaletteCommand::RenameViewPrompt => {
                self.open_view_prompt(InlinePromptKind::RenameView, now)
            }
            PaletteCommand::DeleteActiveView => self.delete_active_view(now),
            PaletteCommand::StartSearch => {
                let mut state = self.build_palette_state();
                state.query = "/".to_owned();
                state.refilter();
                self.overlay = Overlay::CommandPalette(state);
                self.dirty = true;
                Vec::new()
            }
            PaletteCommand::OpenSearchHit(hit) => self.open_search_hit(&hit, now),
            PaletteCommand::StartReview(kind) => self.review_start(kind),
            PaletteCommand::OpenNotifications => {
                self.overlay = Overlay::Notifications(NotificationsState::default());
                self.dirty = true;
                vec![EffectCmd::Db(DbRequest::LoadSnapshot)]
            }
        }
    }

    /// Context choices filtered by substring/fuzzy query (`@all` + workspaces).
    #[must_use]
    pub fn filtered_contexts(&self, query: &str) -> Vec<Context> {
        filter_contexts(&self.workspaces, query)
    }

    pub(crate) fn build_palette_state(&self) -> PaletteState {
        // Rows show the key bound in `keys.toml`; an unbound action has no hint.
        let global = |action| self.global_key(action).unwrap_or_default();
        let mut items = Vec::new();
        for screen in [
            Screen::Home,
            Screen::Today,
            Screen::Inbox,
            Screen::Tasks,
            Screen::Projects,
            Screen::Calendar,
            Screen::Feeds,
            Screen::Review,
            Screen::Settings,
        ] {
            items.push(PaletteItem {
                label: format!("Go to {}", screen.title()),
                category: "Screen",
                hint: global(screen.action()),
                command: PaletteCommand::SwitchScreen(screen),
            });
        }
        for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
            items.push(PaletteItem {
                label: format!("Preset: {preset:?}"),
                category: "UI",
                hint: "ui.preset".to_owned(),
                command: PaletteCommand::SetPreset(preset),
            });
        }
        for theme in BUILTIN_THEMES {
            items.push(PaletteItem {
                label: format!("Theme: {theme}"),
                category: "Theme",
                hint: "ui.theme".to_owned(),
                command: PaletteCommand::SetTheme(theme.to_owned()),
            });
        }
        for icon_set in [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii] {
            items.push(PaletteItem {
                label: format!("Icons: {icon_set:?}"),
                category: "Icons",
                hint: "ui.icons".to_owned(),
                command: PaletteCommand::SetIcons(icon_set),
            });
        }
        items.push(PaletteItem {
            label: "Context: All workspaces".to_owned(),
            category: "Context",
            hint: "@all".to_owned(),
            command: PaletteCommand::SelectContext(Context::All),
        });
        for ws in &self.workspaces {
            items.push(PaletteItem {
                label: format!("Context: {}", self.display_text(&ws.name)),
                category: "Context",
                hint: format!("@{}", self.display_text(&ws.slug)),
                command: PaletteCommand::SelectContext(Context::Workspace(ws.id)),
            });
        }
        items.push(PaletteItem {
            label: "Toggle Trash View".to_owned(),
            category: "Action",
            hint: self
                .scoped_key(KeyScope::Lists, Action::ToggleTrash)
                .unwrap_or_default(),
            command: PaletteCommand::ToggleTrash,
        });
        items.push(PaletteItem {
            label: "Toggle Scramble (Privacy) Mode".to_owned(),
            category: "Action",
            hint: global(Action::ToggleScramble),
            command: PaletteCommand::ToggleScramble,
        });
        items.push(PaletteItem {
            label: "Toggle Left Rail".to_owned(),
            category: "Action",
            hint: global(Action::ToggleRail),
            command: PaletteCommand::ToggleRail,
        });
        items.push(PaletteItem {
            label: "Sync / refresh now".to_owned(),
            category: "Action",
            hint: global(Action::RefreshNow),
            command: PaletteCommand::RefreshNow,
        });
        items.push(PaletteItem {
            label: "Open Help".to_owned(),
            category: "Action",
            hint: global(Action::OpenHelp),
            command: PaletteCommand::OpenHelp,
        });
        items.push(PaletteItem {
            label: "Notifications".to_owned(),
            category: "View",
            hint: "GitHub & reminders".to_owned(),
            command: PaletteCommand::OpenNotifications,
        });
        items.push(PaletteItem {
            label: "Time: Weekly report".to_owned(),
            category: "Time",
            hint: "by workspace/project/category".to_owned(),
            command: PaletteCommand::OpenTimeReport,
        });
        items.push(PaletteItem {
            label: "Time: Export this week as CSV".to_owned(),
            category: "Time",
            hint: "exports/".to_owned(),
            command: PaletteCommand::ExportTimeCsv,
        });
        items.push(PaletteItem {
            label: "Quit Muster".to_owned(),
            category: "Action",
            hint: global(Action::QuitPrompt),
            command: PaletteCommand::QuitPrompt,
        });

        items.extend(self.view_palette_items());
        // Shutdown / Weekly review wizards.
        for kind in crate::review::ReviewKind::ALL {
            items.push(PaletteItem {
                label: kind.title().to_owned(),
                category: "Review",
                hint: self.review_keys(kind).unwrap_or_default(),
                command: PaletteCommand::StartReview(kind),
            });
        }

        let mut state = PaletteState {
            query: String::new(),
            selected: 0,
            items,
            filtered: Vec::new(),
            search_items: Vec::new(),
        };
        state.refilter();
        state
    }
}

/// Mask alphanumeric characters while preserving word rhythm and ASCII safety.
#[must_use]
pub fn scramble_string(input: &str, ascii: bool) -> String {
    let mask_char = if ascii { '*' } else { '•' };
    input
        .chars()
        .map(|c| if c.is_alphanumeric() { mask_char } else { c })
        .collect()
}

fn filter_contexts(workspaces: &[Workspace], query: &str) -> Vec<Context> {
    let q = query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    if q.is_empty() || "all".contains(&q) {
        out.push(Context::All);
    }
    for ws in workspaces {
        if q.is_empty()
            || ws.name.to_ascii_lowercase().contains(&q)
            || ws.slug.to_ascii_lowercase().contains(&q)
        {
            out.push(Context::Workspace(ws.id));
        }
    }
    out
}

impl Model {
    /// Why the Move prompt (`@workspace +project`) must not run: an unknown workspace, or a
    /// project name that does not exist in a target task's (new) workspace. Moving with an
    /// unknown project would silently clear the task's project.
    fn move_prompt_refusal(
        &self,
        target_ids: &[TaskId],
        ws_slug: Option<&str>,
        ws_id: Option<muster_core::WorkspaceId>,
        proj_name: Option<&str>,
    ) -> Option<String> {
        if let (Some(slug), None) = (ws_slug, ws_id) {
            return Some(format!("Unknown workspace: @{slug} - nothing moved"));
        }
        let pn = proj_name?;
        target_ids
            .iter()
            .filter_map(|id| self.task_by_id(*id))
            .map(|t| ws_id.unwrap_or(t.workspace_id))
            .find(|wid| {
                !self.projects.iter().any(|p| {
                    p.workspace_id == *wid
                        && (p.name.eq_ignore_ascii_case(pn) || p.slug.eq_ignore_ascii_case(pn))
                })
            })
            .map(|wid| {
                format!(
                    "Unknown project: +{pn} in @{} - nothing moved",
                    self.workspace_slug(wid)
                )
            })
    }
}

fn clock_label_at(ts: Timestamp) -> String {
    // Local (TZ-aware) wall clock, never UTC (§6.3 display rule).
    let now = ts.to_zoned_datetime(jiff::tz::TimeZone::system());
    now.strftime("%a %d %b %H:%M").to_string()
}

impl Model {
    /// Refresh the header clock when the wall-clock minute changes. The redraw also
    /// refreshes relative due labels across local midnight.
    fn clock_tick(&mut self) {
        let ts = self.now_timestamp();
        let minute = ts.as_second().div_euclid(60);
        if minute != self.clock_minute {
            self.clock_minute = minute;
            self.clock_label = clock_label_at(ts);
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::KeysConfig;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn ac1_screen_switching_history_back_and_overlays() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        assert_eq!(model.screen, Screen::Home);

        model.update(Message::Key(key('2')), now);
        assert_eq!(model.screen, Screen::Today);

        model.update(Message::Key(key('4')), now);
        assert_eq!(model.screen, Screen::Tasks);

        // `backspace` navigates history back.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            now,
        );
        assert_eq!(model.screen, Screen::Today);

        // `ctrl-k` opens Command Palette and fuzzy-matches with nucleo.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(matches!(model.overlay, Overlay::CommandPalette(_)));
        for c in "cockpit".chars() {
            model.update(Message::Key(key(c)), now);
        }
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(matches!(model.overlay, Overlay::None));
        assert_eq!(model.preset, UiPreset::Cockpit);
    }

    #[test]
    fn ac2_collision_emits_toast_warning_on_startup() {
        let cfg = MusterConfig {
            keys: KeysConfig::parse_toml(
                r#"
[global]
quick_add = "q"
"#,
                "keys.toml",
            )
            .unwrap(),
            ..MusterConfig::default()
        };
        let model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
        assert_eq!(model.toasts.len(), 1);
        assert_eq!(model.toasts[0].level, ToastLevel::Warn);
        assert!(model.toasts[0].message.contains("collision"));
    }

    #[test]
    fn ac4_quit_prompt_immediate_quit_and_scramble_toggle() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );

        // `q` opens QuitPrompt without exiting immediately.
        model.update(Message::Key(key('q')), now);
        assert!(matches!(model.overlay, Overlay::QuitPrompt));
        assert!(!model.should_quit);

        // `Esc` cancels quit prompt.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        assert!(matches!(model.overlay, Overlay::None));

        // `ctrl-s` toggles scramble mode.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(model.scramble);
        assert_eq!(model.display_text("Secret Task"), "•••••• ••••");

        // `Q` exits immediately.
        let cmds = model.update(Message::Key(key('Q')), now);
        assert!(model.should_quit);
        assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Quit)));
    }

    #[test]
    fn which_key_popup_activates_after_300ms() {
        let t0 = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            t0,
        );
        model.update(Message::Key(key('g')), t0);
        assert!(model.pending_prefix.is_some());
        assert!(!model.pending_prefix.unwrap().show_which_key);

        model.update(
            Message::Tick(t0 + Duration::from_millis(150)),
            t0 + Duration::from_millis(150),
        );
        assert!(!model.pending_prefix.unwrap().show_which_key);

        model.update(
            Message::Tick(t0 + Duration::from_millis(310)),
            t0 + Duration::from_millis(310),
        );
        assert!(model.pending_prefix.unwrap().show_which_key);
    }

    fn b13_fixture_model(now: Instant) -> (Model, ProjectId) {
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ws_id = muster_core::WorkspaceId::default();
        let pid = ProjectId::new();
        let ts = jiff::Timestamp::UNIX_EPOCH;
        model.projects.push(Project {
            id: pid,
            workspace_id: ws_id,
            name: "Launch".to_owned(),
            slug: "launch".to_owned(),
            description: String::new(),
            color: None,
            icon: None,
            archived: false,
            position: 1000.0,
            created_at: ts,
            updated_at: ts,
        });

        let mut inbox_in_proj =
            Task::new(DisplayId::new(1).unwrap(), "Inbox in proj", ws_id, ts).unwrap();
        inbox_in_proj.status = TaskStatus::Inbox;
        inbox_in_proj.project_id = Some(pid);

        let mut inbox_no_proj =
            Task::new(DisplayId::new(2).unwrap(), "Inbox no proj", ws_id, ts).unwrap();
        inbox_no_proj.status = TaskStatus::Inbox;

        let mut todo_no_proj =
            Task::new(DisplayId::new(3).unwrap(), "Todo no proj", ws_id, ts).unwrap();
        todo_no_proj.status = TaskStatus::Todo;

        model.tasks = vec![inbox_in_proj, inbox_no_proj, todo_no_proj];
        (model, pid)
    }

    #[test]
    fn b13_inbox_is_never_project_filtered_after_project_drilldown() {
        let now = Instant::now();
        let (mut model, pid) = b13_fixture_model(now);

        model.update(Message::Key(key('g')), now);
        model.update(Message::Key(key('p')), now);
        assert_eq!(model.screen, Screen::Projects);

        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert_eq!(model.screen, Screen::Tasks);
        assert_eq!(model.project_filter, Some(pid));

        // Switching to Inbox (`3`) must never project-filter Inbox tasks.
        model.update(Message::Key(key('3')), now);
        assert_eq!(model.screen, Screen::Inbox);
        assert_eq!(model.visible_tasks().len(), 2);
        assert_eq!(model.project_filter, None);
    }

    #[test]
    fn b13_backspace_walks_back_to_unfiltered_tasks_without_loop() {
        let now = Instant::now();
        let (mut model, pid) = b13_fixture_model(now);

        // Start on unfiltered Tasks (`4`).
        model.update(Message::Key(key('4')), now);
        assert_eq!(model.screen, Screen::Tasks);
        assert_eq!(model.project_filter, None);
        assert_eq!(model.visible_tasks().len(), 3);

        // `gp` -> Projects -> Enter -> filtered Tasks.
        model.update(Message::Key(key('g')), now);
        model.update(Message::Key(key('p')), now);
        assert_eq!(model.screen, Screen::Projects);
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert_eq!(model.screen, Screen::Tasks);
        assert_eq!(model.project_filter, Some(pid));
        assert_eq!(model.visible_tasks().len(), 1);

        // `backspace` walks back to Projects, then unfiltered Tasks, then Home.
        let bs = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        model.update(Message::Key(bs), now);
        assert_eq!(model.screen, Screen::Projects);

        model.update(Message::Key(bs), now);
        assert_eq!(model.screen, Screen::Tasks);
        assert_eq!(model.project_filter, None);
        assert_eq!(model.visible_tasks().len(), 3);

        model.update(Message::Key(bs), now);
        assert_eq!(model.screen, Screen::Home);
        assert!(model.nav_history.is_empty());
    }

    #[test]
    fn b14_add_subtask_in_detail_keeps_selection_on_parent() {
        let now = Instant::now();
        let (mut model, _pid) = b13_fixture_model(now);
        model.update(Message::Key(key('4')), now);
        assert_eq!(model.screen, Screen::Tasks);

        let parent = model.tasks[0].clone();
        model.select_task(parent.id);
        assert_eq!(model.selected_task().map(|t| t.id), Some(parent.id));

        // Open Detail on `parent` and press `a` to add a subtask.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert_eq!(model.detail.as_ref().map(|d| d.task_id), Some(parent.id));
        model.update(Message::Key(key('a')), now);
        assert!(matches!(model.overlay, Overlay::InlinePrompt(_)));

        // Submit the inline prompt -> produces CreateSubtask.
        model.update(Message::Key(key('c')), now);
        let cmds = model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(cmds.iter().any(|c| matches!(
            c,
            EffectCmd::Db(DbRequest::CreateSubtask { parent_id, .. }) if *parent_id == parent.id
        )));

        // Simulate DbResponse::MutationApplied with the created subtask.
        let mut subtask = Task::new(
            DisplayId::new(99).unwrap(),
            "c",
            parent.workspace_id,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        subtask.status = TaskStatus::Todo;
        subtask.parent_id = Some(parent.id);
        let mut tasks = model.tasks.clone();
        tasks.push(subtask.clone());

        let snap = crate::db::StoreSnapshot {
            workspaces: model.workspaces.clone(),
            projects: model.projects.clone(),
            categories: model.categories.clone(),
            tags: model.tags.clone(),
            tasks,
            recurrence_rules: model.recurrence_rules.clone(),
            recurrence_series: model.recurrence_series.clone(),
            running_timer: None,
            focus_session: None,
            tracked_secs: HashMap::new(),
            data_version: 1,
            calendar: model.calendar.data.clone(),
            sync: Default::default(),
            saved_views: model.views.saved_views.clone(),
            github: Default::default(),
            linear: Default::default(),
            jira: Default::default(),
            fired_reminders: Vec::new(),
            agent_changes: Default::default(),
        };
        model.update(
            Message::Db(DbResponse::MutationApplied {
                snapshot: snap,
                undo_token: muster_store::UndoToken::new("u1"),
                summary: "Added subtask #99 c".to_owned(),
                created_task_id: Some(subtask.id),
                open_detail: false,
            }),
            now,
        );

        // Selection and Detail must remain on the parent task, not jump to the new subtask.
        assert_eq!(model.selected_task().map(|t| t.id), Some(parent.id));
        assert_eq!(model.detail.as_ref().map(|d| d.task_id), Some(parent.id));
    }

    #[test]
    fn agent_batches_written_after_the_first_snapshot_join_the_undo_stack() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let snapshot = |high_water: i64, batches: &[(i64, &str)]| crate::db::StoreSnapshot {
            agent_changes: crate::db::AgentChanges {
                high_water,
                batches: batches
                    .iter()
                    .map(|(r, id)| (*r, (*id).to_owned()))
                    .collect(),
            },
            ..Default::default()
        };
        // What an agent did before this session started is history, not undoable here.
        model.apply_snapshot(snapshot(10, &[(8, "old")]));
        assert!(model.undo_stack.is_empty());
        // Two agent writes arrive; a reload that reports them again adds nothing.
        model.apply_snapshot(snapshot(14, &[(8, "old"), (12, "b1"), (14, "b2")]));
        model.apply_snapshot(snapshot(14, &[(8, "old"), (12, "b1"), (14, "b2")]));
        let tokens: Vec<&str> = model
            .undo_stack
            .iter()
            .map(|e| e.token.batch_id())
            .collect();
        assert_eq!(tokens, ["b1", "b2"]);
        // The undo key takes the newest one back.
        let cmds = model.update(Message::Key(key('u')), now);
        assert!(
            matches!(&cmds[..], [EffectCmd::Db(DbRequest::Undo { token, .. })] if token.batch_id() == "b2"),
            "{cmds:?}"
        );
    }

    #[test]
    fn b14_closing_detail_opened_from_today_timeline_restores_timeline_focus() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ws_id = muster_core::WorkspaceId::default();
        let date = model.today_view_date();
        let start = model
            .calendar
            .tz
            .to_ambiguous_zoned_datetime(date.at(9, 0, 0, 0))
            .compatible()
            .unwrap()
            .timestamp();
        let end = model
            .calendar
            .tz
            .to_ambiguous_zoned_datetime(date.at(9, 30, 0, 0))
            .compatible()
            .unwrap()
            .timestamp();

        let mut list_task =
            Task::new(DisplayId::new(1).unwrap(), "List task", ws_id, start).unwrap();
        list_task.status = TaskStatus::Todo;
        list_task.due_at = Some(start);

        let mut block_task =
            Task::new(DisplayId::new(2).unwrap(), "Block task", ws_id, start).unwrap();
        block_task.status = TaskStatus::Todo;
        block_task.start_at = Some(start);
        block_task.end_at = Some(end);

        model.tasks = vec![list_task, block_task.clone()];
        model.update(Message::Key(key('2')), now);
        assert_eq!(model.screen, Screen::Today);

        // Focus the Today timeline (`Secondary`) and position cursor on the block.
        model.focus = FocusPane::Secondary;
        model.calendar.today_minute = Some(9 * 60);
        assert!(model.timeline_active());

        // Enter opens Detail for the timeline block.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert_eq!(
            model.detail.as_ref().map(|d| d.task_id),
            Some(block_task.id)
        );

        // Esc closes Detail and must restore focus to the Today timeline (`Secondary`), not `Primary`.
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        assert!(model.detail.is_none());
        assert_eq!(model.focus, FocusPane::Secondary);
        assert!(model.timeline_active());
    }

    #[test]
    fn terminal_pane_open_and_toggle_size() {
        let now = Instant::now();
        let mut model = Model::new(MusterConfig::default(), None, ColorCapability::Ansi16, now);
        assert_eq!(model.terminal_size, TerminalPaneSize::Split);

        let fx = model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(matches!(
            fx.as_slice(),
            [EffectCmd::OpenTerminal {
                size: TerminalPaneSize::Split
            }]
        ));

        let fx = model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            now,
        );
        assert_eq!(model.terminal_size, TerminalPaneSize::Full);
        assert!(matches!(
            fx.as_slice(),
            [EffectCmd::ResizeTerminal {
                size: TerminalPaneSize::Full
            }]
        ));

        let fx = model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(matches!(
            fx.as_slice(),
            [EffectCmd::OpenTerminal {
                size: TerminalPaneSize::Full
            }]
        ));
    }

    #[test]
    fn b21_ctrl_u_clears_palette_quick_add_and_inline_prompts() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);

        // 1. Command Palette
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        for c in "cockpit".chars() {
            model.update(Message::Key(key(c)), now);
        }
        model.update(Message::Key(ctrl_u), now);
        match &model.overlay {
            Overlay::CommandPalette(st) => {
                assert!(st.query.is_empty(), "palette query not cleared")
            }
            other => panic!("expected CommandPalette, got {other:?}"),
        }
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // 2. QuickAdd
        model.update(Message::Key(key('a')), now);
        for c in "hello".chars() {
            model.update(Message::Key(key(c)), now);
        }
        model.update(Message::Key(ctrl_u), now);
        match &model.overlay {
            Overlay::QuickAdd(qa) => {
                assert!(qa.input.is_empty(), "quick_add input not cleared");
                assert_eq!(qa.cursor, 0);
            }
            other => panic!("expected QuickAdd, got {other:?}"),
        }
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // 3. InlinePrompt (e.g. SetDue / EditTimeEntry)
        model.overlay = Overlay::InlinePrompt(InlinePromptState {
            kind: InlinePromptKind::SetDue,
            target_ids: vec![TaskId::new()],
            input: "2026-12-25".to_owned(),
            hint: String::new(),
        });
        model.update(Message::Key(ctrl_u), now);
        match &model.overlay {
            Overlay::InlinePrompt(p) => assert!(p.input.is_empty(), "inline prompt not cleared"),
            other => panic!("expected InlinePrompt, got {other:?}"),
        }
    }

    #[test]
    fn b21_prefilled_due_prompt_replaces_on_first_key() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ws = Workspace::new(
            "Work",
            "work",
            muster_core::WorkspaceKind::Company,
            None,
            model.now_timestamp(),
        )
        .unwrap();
        let ws_id = ws.id;
        let mut task = Task::new(
            muster_core::DisplayId::new(1).unwrap(),
            "Ship feature",
            ws_id,
            model.now_timestamp(),
        )
        .unwrap();
        task.due_at = date_to_eod_timestamp(jiff::civil::date(2026, 12, 25));
        model.workspaces = vec![ws];
        model.tasks = vec![task];
        model.screen = Screen::Tasks;
        model.selected_index = 0;

        // Press `d` to open prefilled due-date prompt.
        model.update(Message::Key(key('d')), now);
        match &model.overlay {
            Overlay::InlinePrompt(p) => {
                assert_eq!(p.kind, InlinePromptKind::SetDue);
                assert_eq!(p.input, "2026-12-25");
            }
            other => panic!("expected InlinePrompt, got {other:?}"),
        }

        // Typing `tomorrow` must replace `2026-12-25` rather than appending to it.
        for c in "tomorrow".chars() {
            model.update(Message::Key(key(c)), now);
        }
        match &model.overlay {
            Overlay::InlinePrompt(p) => assert_eq!(p.input, "tomorrow"),
            other => panic!("expected InlinePrompt, got {other:?}"),
        }

        model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(matches!(model.overlay, Overlay::None));
        assert!(
            !model
                .toasts
                .iter()
                .any(|t| t.message.contains("Invalid date")),
            "unexpected Invalid date toast: {:?}",
            model.toasts
        );
    }

    #[test]
    fn b26_today_push_due_preserves_cursor_on_changed_task() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let today = jiff::civil::date(2026, 12, 21);
        model.reference_now = date_time_to_timestamp(today, 10, 0);
        let ws = Workspace::new(
            "Work",
            "work",
            muster_core::WorkspaceKind::Company,
            None,
            model.now_timestamp(),
        )
        .unwrap();
        let ws_id = ws.id;
        let yesterday = jiff::civil::date(2026, 12, 20);
        let mut task_a = Task::new(
            muster_core::DisplayId::new(1).unwrap(),
            "Overdue A",
            ws_id,
            model.now_timestamp(),
        )
        .unwrap();
        task_a.due_at = date_to_eod_timestamp(yesterday);
        let mut task_b = Task::new(
            muster_core::DisplayId::new(2).unwrap(),
            "Overdue B",
            ws_id,
            model.now_timestamp(),
        )
        .unwrap();
        task_b.due_at = date_to_eod_timestamp(yesterday);
        let id_a = task_a.id;

        model.workspaces = vec![ws];
        model.tasks = vec![task_a, task_b];
        model.screen = Screen::Today;
        model.focus = FocusPane::Primary;
        model.selected_index = 0;
        assert_eq!(model.selected_task().map(|t| t.id), Some(id_a));

        // Press `>` to push Overdue A's due date from yesterday to today.
        let cmds = model.update(Message::Key(key('>')), now);
        let updated_tasks = cmds
            .into_iter()
            .find_map(|c| match c {
                EffectCmd::Db(DbRequest::UpdateTasks { tasks, .. }) => Some(tasks),
                _ => None,
            })
            .expect("expected DbRequest::UpdateTasks");
        let mut next_tasks = model.tasks.clone();
        for u in updated_tasks {
            if let Some(slot) = next_tasks.iter_mut().find(|t| t.id == u.id) {
                *slot = u;
            }
        }
        let snap = StoreSnapshot {
            workspaces: model.workspaces.clone(),
            tasks: next_tasks,
            ..Default::default()
        };
        model.update(
            Message::Db(DbResponse::MutationApplied {
                snapshot: snap,
                undo_token: muster_store::UndoToken::new("u1"),
                summary: "Pushed due +1d".to_owned(),
                created_task_id: None,
                open_detail: false,
            }),
            now,
        );
        assert_eq!(
            model.selected_task().map(|t| t.id),
            Some(id_a),
            "cursor must stay on changed task after `>` in Today"
        );

        // Press `<` to pull it back to overdue; cursor must still stay on task A.
        let cmds = model.update(Message::Key(key('<')), now);
        let updated_tasks = cmds
            .into_iter()
            .find_map(|c| match c {
                EffectCmd::Db(DbRequest::UpdateTasks { tasks, .. }) => Some(tasks),
                _ => None,
            })
            .expect("expected DbRequest::UpdateTasks");
        let mut next_tasks = model.tasks.clone();
        for u in updated_tasks {
            if let Some(slot) = next_tasks.iter_mut().find(|t| t.id == u.id) {
                *slot = u;
            }
        }
        let snap = StoreSnapshot {
            workspaces: model.workspaces.clone(),
            tasks: next_tasks,
            ..Default::default()
        };
        model.update(
            Message::Db(DbResponse::MutationApplied {
                snapshot: snap,
                undo_token: muster_store::UndoToken::new("u2"),
                summary: "Pulled due -1d".to_owned(),
                created_task_id: None,
                open_detail: false,
            }),
            now,
        );
        assert_eq!(
            model.selected_task().map(|t| t.id),
            Some(id_a),
            "cursor must stay on changed task after `<` in Today"
        );
    }

    #[test]
    fn b29_quick_add_s_accepts_fuzzy_suggestion_and_saves() {
        let now = Instant::now();
        let ts = Timestamp::from_second(1_797_325_200).unwrap();
        let mut model = Model::new(MusterConfig::default(), None, ColorCapability::NoColor, now);
        let ws = Workspace::new(
            "Personal",
            "personal",
            muster_core::WorkspaceKind::Personal,
            None,
            ts,
        )
        .unwrap();
        let cat = muster_core::Category {
            id: muster_core::CategoryId::new(),
            name: "Hobby".to_owned(),
            color: None,
            icon: None,
            position: muster_core::DEFAULT_STEP,
        };
        model.workspaces = vec![ws];
        model.categories = vec![cat];

        // Open QuickAdd (`a`), type `Test ^Hoby`, press Enter -> prompts with suggestion `Hobby`.
        model.update(Message::Key(key('a')), now);
        for c in "Test ^Hoby".chars() {
            model.update(Message::Key(key(c)), now);
        }
        let cmds = model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(
            cmds.is_empty(),
            "first Enter should prompt for unknown category"
        );
        match &model.overlay {
            Overlay::QuickAdd(qa) => {
                let confirm = qa
                    .pending_confirm
                    .as_ref()
                    .expect("expected pending_confirm");
                assert_eq!(confirm.suggestion.as_deref(), Some("Hobby"));
            }
            other => panic!("expected QuickAdd, got {other:?}"),
        }

        // Pressing `s` should accept the suggestion AND save immediately.
        let cmds = model.update(Message::Key(key('s')), now);
        assert!(
            matches!(model.overlay, Overlay::None),
            "pressing `s` should close QuickAdd and save, got {:?}",
            model.overlay
        );
        let sub = cmds
            .into_iter()
            .find_map(|c| match c {
                EffectCmd::Db(DbRequest::CreateFromQuickAdd(s)) => Some(*s),
                _ => None,
            })
            .expect("expected CreateFromQuickAdd after pressing `s`");
        assert_eq!(sub.parsed.category.as_deref(), Some("Hobby"));
    }

    #[test]
    fn b36_palette_refresh_entry_matches_docs() {
        let model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let state = model.build_palette_state();
        let refresh = state
            .items
            .iter()
            .find(|i| i.command == PaletteCommand::RefreshNow)
            .expect("RefreshNow palette item must exist");
        assert_eq!(refresh.label, "Sync / refresh now");
    }

    #[test]
    fn b33_ctrl_b_in_cockpit_does_not_silently_drop() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.preset = UiPreset::Cockpit;
        let was_collapsed = model.rail_collapsed;

        let ctrl_b = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL);
        let _ = model.update(Message::Key(ctrl_b), now);

        assert_eq!(
            model.rail_collapsed, was_collapsed,
            "ctrl-b should not mutate rail_collapsed outside rail preset"
        );
        assert!(
            model.toasts.iter().any(|t| t.message.contains("rail")),
            "ctrl-b in Cockpit should show an informative toast instead of silently doing nothing; got: {:?}",
            model.toasts.iter().map(|t| &t.message).collect::<Vec<_>>()
        );
    }
}
