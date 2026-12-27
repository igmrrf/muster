//! Home dashboard (`1`) state and behaviour: multi-page 12-column widget grid driven by
//! `home.toml`, widget focus / expand / open, async widget refresh scheduling, the Layout Editor
//! modal (`e`), and the Settings screen (`,`) (SPEC §7.1, §7.2, §11 #17, §12.4).
//!
//! The UI thread never performs network, process, or file I/O for widgets: it emits
//! [`EffectCmd::Widget`] requests handled by [`worker::WidgetWorker`] and applies the
//! [`worker::WidgetResponse`]s it gets back.

pub mod config_watch;
pub mod data;
pub mod editor;
pub mod grid;
pub mod jira;
pub mod persist;
pub mod presets;
pub mod settings;
pub mod weather;
pub mod worker;
pub mod workspace_config;
pub mod workspace_db;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use muster_core::config::HomePageConfig;
use muster_core::config::WidgetConfig;
use muster_core::{Context, HomeConfig};

use crate::home::editor::{LayoutEditorState, catalog};
use crate::home::grid::{Cell, reading_order};
use crate::home::weather::{WeatherOutcome, WeatherQuery};
use crate::home::worker::{
    CommandOutput, DEFAULT_COMMAND_TIMEOUT, SystemSample, WidgetRequest, WidgetResponse,
    expand_home,
};
use crate::keymap::{Action, DispatchContext, DispatchOutcome, KeyScope};
use crate::model::{EffectCmd, Model, Screen, ToastLevel};
use crate::motion::MotionEvent;

/// Number of CPU samples kept for the `system` sparkline.
pub const SYSTEM_HISTORY: usize = 60;

/// Where Home / Settings persist their changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomePaths {
    pub home_file: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    /// Record of `[workspaces.<slug>]` tables removed by workspace deletes (state dir), so `u`
    /// undo restores them verbatim. Cleared at launch, because undo does not survive a restart.
    /// `None` keeps the record in memory.
    pub workspace_trash_file: Option<PathBuf>,
}

/// State of `home.toml` on disk as seen at load time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HomeFileStatus {
    /// No file: the default layout is shown (and written on first save).
    #[default]
    Missing,
    /// Parsed successfully.
    Loaded,
    /// Present but invalid: default layout shown, never overwritten by the editor.
    Invalid(String),
}

/// Results of async widget work, keyed by request key.
#[derive(Debug, Clone, Default)]
pub struct WidgetRuntime {
    pub weather: HashMap<String, Result<WeatherOutcome, String>>,
    pub commands: HashMap<String, CommandOutput>,
    pub files: HashMap<String, Result<String, String>>,
    pub system: Vec<SystemSample>,
    pub in_flight: HashSet<String>,
    pub next_due: HashMap<String, Instant>,
    pub last_clock_minute: i64,
    /// GitHub widget cache (items, notifications, repo pulse) from the last snapshot.
    pub github: muster_store::GithubCache,
    /// Linear issues cache read by the `linear` widget.
    pub linear: muster_store::LinearCache,
    /// Jira widget cache from the last store snapshot.
    pub jira: jira::JiraCache,
}

/// All Home / Layout Editor / Settings UI state carried by [`Model`].
#[derive(Debug, Clone, Default)]
pub struct HomeUiState {
    pub paths: HomePaths,
    pub file_status: HomeFileStatus,
    /// Focused widget (index into the current page's widget list).
    pub focused: usize,
    /// Focused widget expanded to the whole Home area (`enter`).
    pub expanded: bool,
    pub editor: Option<LayoutEditorState>,
    pub settings: settings::SettingsState,
    pub runtime: WidgetRuntime,
    /// Context active before a workspace-bound page took over (restored on unbound pages).
    pub saved_context: Option<Context>,
    /// Page binding applied against loaded workspaces (re-run after the first snapshot).
    pub context_applied: bool,
}

/// Load `home.toml` leniently: missing ⇒ default, invalid ⇒ default + warning (never fatal).
#[must_use]
pub fn load_home_file(path: &Path) -> (HomeConfig, HomeFileStatus) {
    match std::fs::read_to_string(path) {
        Ok(text) => match HomeConfig::parse_toml(&text, path.display().to_string()) {
            Ok(home) => (home, HomeFileStatus::Loaded),
            Err(err) => (
                HomeConfig::default(),
                HomeFileStatus::Invalid(err.to_string()),
            ),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (HomeConfig::default(), HomeFileStatus::Missing)
        }
        Err(err) => (
            HomeConfig::default(),
            HomeFileStatus::Invalid(format!("cannot read {}: {err}", path.display())),
        ),
    }
}

/// Warning for keys of a loaded `home.toml` that nothing reads: a typo such
/// as `x` for `col` is otherwise ignored silently.
fn unknown_home_keys_message(path: &Path, status: &HomeFileStatus) -> Option<String> {
    if !matches!(status, HomeFileStatus::Loaded) {
        return None;
    }
    let unknown = HomeConfig::unknown_keys(&std::fs::read_to_string(path).ok()?);
    let first = unknown.first()?;
    Some(match unknown.len() {
        1 => format!("home.toml: unknown key `{first}` ignored"),
        n => format!("home.toml: {n} unknown keys ignored (`muster doctor` lists them)"),
    })
}

/// Request key for an async widget, or `None` for purely local widgets.
#[must_use]
pub fn widget_request_key(w: &WidgetConfig) -> Option<String> {
    match w.kind.as_str() {
        "weather" => weather_query(w).map(|q| format!("weather:{}", q.key())),
        "command" => w
            .command
            .as_ref()
            .filter(|c| !c.trim().is_empty())
            .map(|c| format!("cmd:{c}")),
        "markdown" | "quote" => w
            .path
            .as_ref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| format!("file:{p}")),
        "system" => Some("system".to_owned()),
        _ => None,
    }
}

/// Integration provider name for a Home widget whose `r` refresh should trigger a real sync.
#[must_use]
pub fn widget_sync_provider(w: &WidgetConfig) -> Option<&'static str> {
    match w.kind.as_str() {
        "github_inbox" | "github_notifications" | "repo_pulse" => Some("github"),
        "linear" => Some("linear"),
        "jira" => Some("jira"),
        _ => None,
    }
}

/// Weather query for a widget; `None` when no location is configured (no network call).
#[must_use]
pub fn weather_query(w: &WidgetConfig) -> Option<WeatherQuery> {
    let (lat, lon) = (w.latitude?.0, w.longitude?.0);
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some(WeatherQuery {
        latitude: lat,
        longitude: lon,
        fahrenheit: w
            .units
            .as_deref()
            .is_some_and(|u| u.eq_ignore_ascii_case("fahrenheit") || u.eq_ignore_ascii_case("f")),
    })
}

fn refresh_interval(w: &WidgetConfig) -> Duration {
    let default = match w.kind.as_str() {
        "weather" => 30 * 60,
        "command" => 60,
        "system" => 2,
        _ => 30,
    };
    let secs = w
        .refresh
        .unwrap_or(default)
        .max(if w.kind == "system" { 1 } else { 2 });
    Duration::from_secs(secs)
}

fn build_request(w: &WidgetConfig, key: String) -> Option<WidgetRequest> {
    match w.kind.as_str() {
        "weather" => weather_query(w).map(|query| WidgetRequest::Weather { key, query }),
        "command" => w.command.clone().map(|command| WidgetRequest::Command {
            key,
            command,
            timeout: w.timeout.map_or(DEFAULT_COMMAND_TIMEOUT, |s| {
                Duration::from_secs(s.clamp(1, 300))
            }),
        }),
        "markdown" | "quote" => w.path.as_deref().map(|p| WidgetRequest::ReadFile {
            key,
            path: expand_home(p),
        }),
        "system" => Some(WidgetRequest::SampleSystem),
        _ => None,
    }
}

impl Model {
    /// Configure where Home / Settings persist changes and load `home.toml` leniently,
    /// surfacing an invalid file as a non-fatal warning toast.
    pub fn init_home(&mut self, home_file: PathBuf, config_file: PathBuf, now: Instant) {
        let (home, status) = load_home_file(&home_file);
        if let HomeFileStatus::Invalid(err) = &status {
            self.push_toast(
                ToastLevel::Warn,
                format!("home.toml invalid, showing default layout: {err}"),
                now,
            );
        }
        if let Some(msg) = unknown_home_keys_message(&home_file, &status) {
            self.push_toast(ToastLevel::Warn, msg, now);
        }
        self.config.home = home;
        self.home.file_status = status;
        self.home.paths = HomePaths {
            home_file: Some(home_file),
            config_file: Some(config_file),
            workspace_trash_file: self.home.paths.workspace_trash_file.take(),
        };
        self.home_page_idx = 0;
        self.home.focused = 0;
        self.apply_page_context();
        self.dirty = true;
    }

    /// Set where deleted `[workspaces.<slug>]` tables are recorded for undo, at launch.
    ///
    /// Undo lives in memory, so a record left by an earlier session can never be restored: it is
    /// removed here instead of piling up stale copies of deleted config. Another TUI that is
    /// still open keeps its own in-memory copy and writes it back on its next delete.
    pub fn set_workspace_trash_file(&mut self, path: Option<PathBuf>) {
        if let Some(file) = &path {
            let _ = std::fs::remove_file(file);
        }
        self.home.settings.deleted_tables = crate::home::workspace_config::DeletedTables::default();
        self.home.paths.workspace_trash_file = path;
    }

    /// Current Home page (clamped).
    #[must_use]
    pub fn current_home_page(&self) -> Option<&HomePageConfig> {
        let pages = &self.config.home.page;
        pages.get(self.home_page_idx).or_else(|| pages.first())
    }

    /// Widget geometry of the current page.
    #[must_use]
    pub fn home_cells(&self) -> Vec<Cell> {
        self.current_home_page()
            .map(|p| {
                p.widget
                    .iter()
                    .map(|w| Cell::new(w.col, w.row, w.w, w.h))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Currently focused widget config.
    #[must_use]
    pub fn focused_widget(&self) -> Option<&WidgetConfig> {
        self.current_home_page()
            .and_then(|p| p.widget.get(self.home.focused))
    }

    fn switch_home_page(&mut self, delta: isize) -> Vec<EffectCmd> {
        let count = self.config.home.page.len().max(1);
        let cur = self.home_page_idx.min(count - 1);
        self.home_page_idx = (cur as isize + delta).rem_euclid(count as isize) as usize;
        self.home.focused = self
            .home_cells()
            .first()
            .map(|_| reading_order(&self.home_cells())[0])
            .unwrap_or(0);
        self.home.expanded = false;
        self.apply_page_context();
        self.dirty = true;
        vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
    }

    /// Apply the current page's optional workspace binding (`context = "<slug>"`).
    pub(crate) fn apply_page_context(&mut self) {
        self.home.context_applied = !self.workspaces.is_empty();
        let bound = self
            .current_home_page()
            .and_then(|p| p.context.clone())
            .and_then(|slug| {
                let slug = slug.trim_start_matches('@').to_ascii_lowercase();
                self.workspaces
                    .iter()
                    .find(|w| w.slug.eq_ignore_ascii_case(&slug))
                    .map(|w| Context::Workspace(w.id))
            });
        match bound {
            Some(ctx) => {
                if self.home.saved_context.is_none() {
                    self.home.saved_context = Some(self.active_context);
                }
                self.active_context = ctx;
            }
            None => {
                if let Some(prev) = self.home.saved_context.take() {
                    self.active_context = prev;
                }
            }
        }
    }

    fn cycle_widget_focus(&mut self, forward: bool) -> Vec<EffectCmd> {
        let order = reading_order(&self.home_cells());
        if order.is_empty() {
            return Vec::new();
        }
        let pos = order
            .iter()
            .position(|&i| i == self.home.focused)
            .unwrap_or(0);
        let next = if forward {
            (pos + 1) % order.len()
        } else {
            (pos + order.len() - 1) % order.len()
        };
        self.home.focused = order[next];
        self.dirty = true;
        Vec::new()
    }

    /// `enter` on Home: open the focused widget's target screen / action, else expand it.
    fn open_focused_widget(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(w) = self.focused_widget().cloned() else {
            return Vec::new();
        };
        match w.kind.as_str() {
            "inbox" => {
                let mut cmds = self.navigate_to(Screen::Inbox);
                if self.inbox_count() > 0 {
                    cmds.extend(self.enter_triage(now));
                }
                cmds
            }
            "tasks" => {
                let (_, id, _, _) = data::resolve_view(self, w.view.as_deref());
                match id {
                    Some(id) => self.apply_view(id, now),
                    None => self.navigate_to(Screen::Tasks),
                }
            }
            "agenda" | "capacity" => self.navigate_to(Screen::Today),
            "focus" => {
                if self.time.focus_session.is_some() {
                    self.time.focus_mode = true;
                    self.dirty = true;
                    return vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)];
                }
                match data::next_up_task(self).map(|t| t.id) {
                    Some(id) => self.start_focus_on(id),
                    None => {
                        self.push_toast(ToastLevel::Info, "No task in Next up to focus on", now);
                        Vec::new()
                    }
                }
            }
            "stats" => self.open_time_report(),
            _ => {
                self.home.expanded = !self.home.expanded;
                self.dirty = true;
                Vec::new()
            }
        }
    }

    /// Home-screen action overrides (runs before the generic action table).
    pub(crate) fn home_action(&mut self, action: Action, now: Instant) -> Option<Vec<EffectCmd>> {
        if action == Action::OpenDailyBrief {
            let target = self
                .config
                .home
                .page
                .iter()
                .enumerate()
                .find_map(|(pi, p)| {
                    p.widget
                        .iter()
                        .position(|w| w.kind == "brief")
                        .map(|wi| (pi, wi))
                });
            let mut cmds = self.navigate_to(Screen::Home);
            if let Some((pi, wi)) = target {
                if pi != self.home_page_idx {
                    self.home_page_idx = pi;
                    self.apply_page_context();
                }
                self.home.focused = wi;
                self.home.expanded = true;
            }
            self.dirty = true;
            if cmds.is_empty() {
                cmds.push(EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch));
            }
            return Some(cmds);
        }
        if self.screen != Screen::Home {
            return None;
        }
        let cmds = match action {
            Action::PrevHomePage => self.switch_home_page(-1),
            Action::NextHomePage => self.switch_home_page(1),
            Action::CyclePaneNext => self.cycle_widget_focus(true),
            Action::CyclePanePrev => self.cycle_widget_focus(false),
            Action::OpenDetail => self.open_focused_widget(now),
            Action::EditHomeLayout => self.open_layout_editor(now),
            Action::CloseOrBack if self.home.expanded => {
                self.home.expanded = false;
                self.dirty = true;
                Vec::new()
            }
            Action::RefreshWidget => {
                if let Some(provider) = self.focused_widget().and_then(widget_sync_provider) {
                    self.push_toast(ToastLevel::Info, format!("Syncing {provider}..."), now);
                    vec![EffectCmd::Daemon(crate::daemon_link::LinkCmd::Sync {
                        provider: Some(provider.to_owned()),
                        full: false,
                    })]
                } else {
                    if let Some(key) = self.focused_widget().and_then(widget_request_key) {
                        self.home.runtime.next_due.remove(&key);
                        self.home.runtime.in_flight.remove(&key);
                    }
                    self.push_toast(ToastLevel::Info, "Refreshing widget...", now);
                    let mut cmds = vec![EffectCmd::Db(crate::db::DbRequest::LoadSnapshot)];
                    cmds.extend(self.home_tick(now));
                    cmds
                }
            }
            // News widgets handle `o` / `s` / `a` in `feeds_action`; elsewhere `a` adds a task.
            Action::ItemToTask => return Some(self.execute_action(Action::QuickAdd, now)),
            Action::SaveReadLater | Action::OpenExternalUrl => {
                self.push_toast(
                    ToastLevel::Info,
                    "No linked item in this widget (focus a news widget)",
                    now,
                );
                Vec::new()
            }
            _ => return None,
        };
        Some(cmds)
    }

    /// Schedule due async widget refreshes for the visible Home page; re-render the clock.
    pub(crate) fn home_tick(&mut self, now: Instant) -> Vec<EffectCmd> {
        if !self.home.context_applied && !self.workspaces.is_empty() {
            self.apply_page_context();
        }
        if self.screen == Screen::Settings {
            self.settings_follow_selection();
        }
        if self.screen != Screen::Home || self.time.focus_mode {
            return Vec::new();
        }
        let widgets: Vec<WidgetConfig> = self
            .current_home_page()
            .map(|p| p.widget.clone())
            .unwrap_or_default();
        let mut cmds = Vec::new();
        let mut seen = HashSet::new();
        for w in &widgets {
            if w.kind == "clock" {
                let minute = self.now_timestamp().as_second() / 60;
                if minute != self.home.runtime.last_clock_minute {
                    self.home.runtime.last_clock_minute = minute;
                    self.dirty = true;
                }
            }
            let Some(key) = widget_request_key(w) else {
                continue;
            };
            if !seen.insert(key.clone()) || self.home.runtime.in_flight.contains(&key) {
                continue;
            }
            let due = self
                .home
                .runtime
                .next_due
                .get(&key)
                .is_none_or(|t| now >= *t);
            if !due {
                continue;
            }
            if let Some(req) = build_request(w, key.clone()) {
                self.home.runtime.in_flight.insert(key.clone());
                self.home
                    .runtime
                    .next_due
                    .insert(key, now + refresh_interval(w));
                cmds.push(EffectCmd::Widget(req));
            }
        }
        cmds
    }

    /// Apply a [`WidgetResponse`] from the background worker.
    pub fn apply_widget_response(&mut self, resp: WidgetResponse) {
        let rt = &mut self.home.runtime;
        match resp {
            WidgetResponse::Weather { key, result } => {
                rt.in_flight.remove(&key);
                rt.weather.insert(key, result);
            }
            WidgetResponse::Command { key, output } => {
                rt.in_flight.remove(&key);
                rt.commands.insert(key, output);
            }
            WidgetResponse::File { key, result } => {
                rt.in_flight.remove(&key);
                rt.files.insert(key, result);
            }
            WidgetResponse::System(sample) => {
                rt.in_flight.remove("system");
                rt.system.push(sample);
                if rt.system.len() > SYSTEM_HISTORY {
                    let excess = rt.system.len() - SYSTEM_HISTORY;
                    rt.system.drain(..excess);
                }
            }
        }
        self.dirty = true;
    }

    // -----------------------------------------------------------------------
    // Layout Editor (modal)
    // -----------------------------------------------------------------------

    /// Open the Layout Editor on the current Home page (`e`).
    pub fn open_layout_editor(&mut self, now: Instant) -> Vec<EffectCmd> {
        if self.config.home.page.is_empty() {
            self.config.home.page.push(HomePageConfig {
                name: "Home".to_owned(),
                context: None,
                widget: Vec::new(),
            });
        }
        if self.screen != Screen::Home {
            self.navigate_to(Screen::Home);
        }
        let page = self.home_page_idx.min(self.config.home.page.len() - 1);
        let widgets = self.config.home.page[page].widget.clone();
        let mut editor = LayoutEditorState::new(page, &widgets);
        editor.selected = self.home.focused.min(widgets.len().saturating_sub(1));
        editor.add_key = self.scoped_key(KeyScope::LayoutEditor, Action::LayoutAddWidget);
        self.home.editor = Some(editor);
        self.home.expanded = false;
        // The entry toast names the bound editor keys; the footer hides them while it shows.
        let keys: Vec<String> = crate::view::hints::screen_hints(self)
            .iter()
            .map(|h| format!("{} {}", h.key, h.label))
            .collect();
        self.push_toast(
            ToastLevel::Info,
            format!("Layout editor: {}", keys.join("  ")),
            now,
        );
        let toast_id = self.toasts.last().map(|t| t.id);
        if let Some(ed) = &mut self.home.editor {
            ed.hint_toast = toast_id;
        }
        self.dirty = true;
        vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
    }

    /// Keys while the Layout Editor modal is open (highest dispatch precedence).
    fn layout_editor_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        let Some(mut ed) = self.home.editor.take() else {
            return Vec::new();
        };
        self.dirty = true;
        if let Some(cursor) = ed.catalog {
            let cat = catalog();
            if let crate::pane_search::SearchKeyOutcome::Consumed { jump_to } =
                ed.catalog_search.handle_key(key, || {
                    cat.iter()
                        .map(|e| format!("{} {}", e.kind, e.description))
                        .collect::<Vec<_>>()
                })
            {
                if let Some(idx) = jump_to {
                    ed.catalog = Some(idx);
                }
                self.home.editor = Some(ed);
                return Vec::new();
            }
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    ed.catalog = Some((cursor + 1).min(cat.len().saturating_sub(1)));
                }
                KeyCode::Char('k') | KeyCode::Up => ed.catalog = Some(cursor.saturating_sub(1)),
                KeyCode::Enter => {
                    if let Some(entry) = cat.get(cursor) {
                        ed.add(*entry);
                    }
                    ed.catalog = None;
                    ed.catalog_search.clear();
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    ed.catalog = None;
                    ed.catalog_search.clear();
                }
                _ => {}
            }
            self.home.editor = Some(ed);
            return Vec::new();
        }
        {
            let LayoutEditorState {
                widget_search,
                widgets,
                ..
            } = &mut ed;
            if let crate::pane_search::SearchKeyOutcome::Consumed { jump_to } = widget_search
                .handle_key(key, || {
                    widgets.iter().map(|w| {
                        format!(
                            "{} {} {}",
                            w.config.kind,
                            w.config.title.as_deref().unwrap_or(""),
                            w.config.view.as_deref().unwrap_or("")
                        )
                    })
                })
            {
                if let Some(idx) = jump_to {
                    ed.selected = idx;
                }
                self.home.editor = Some(ed);
                return Vec::new();
            }
        }
        match key.code {
            KeyCode::Tab => {
                ed.cycle(true);
                self.home.editor = Some(ed);
                return Vec::new();
            }
            KeyCode::BackTab => {
                ed.cycle(false);
                self.home.editor = Some(ed);
                return Vec::new();
            }
            _ => {}
        }
        let ctx = DispatchContext {
            modal: Some(KeyScope::LayoutEditor),
            focused_pane: None,
            screen: None,
        };
        let action = match self.keymap.dispatch(ctx, None, key) {
            DispatchOutcome::Action(a, KeyScope::LayoutEditor) => a,
            _ => {
                self.home.editor = Some(ed);
                return Vec::new();
            }
        };
        match action {
            Action::MoveLeft => {
                ed.move_by(-1, 0);
            }
            Action::MoveRight => {
                ed.move_by(1, 0);
            }
            Action::MoveUp => {
                ed.move_by(0, -1);
            }
            Action::MoveDown => {
                ed.move_by(0, 1);
            }
            Action::LayoutResizeLeft => {
                ed.resize_by(-1, 0);
            }
            Action::LayoutResizeRight => {
                ed.resize_by(1, 0);
            }
            Action::LayoutResizeUp => {
                ed.resize_by(0, -1);
            }
            Action::LayoutResizeDown => {
                ed.resize_by(0, 1);
            }
            Action::LayoutAddWidget => ed.catalog = Some(0),
            Action::LayoutRemoveWidget => {
                ed.remove();
            }
            Action::CloseOrBack => return self.save_layout_editor(ed, now),
            _ => {}
        }
        self.home.editor = Some(ed);
        Vec::new()
    }

    /// `esc` in the Layout Editor: apply in memory and write `home.toml` (comments preserved).
    fn save_layout_editor(&mut self, ed: LayoutEditorState, now: Instant) -> Vec<EffectCmd> {
        self.home.editor = None;
        self.dirty = true;
        if !ed.changed {
            self.push_toast(ToastLevel::Info, "Layout unchanged", now);
            return Vec::new();
        }
        let page = ed.page;
        if let Some(p) = self.config.home.page.get_mut(page) {
            p.widget = ed.configs();
        }
        self.home.focused = ed.selected.min(ed.widgets.len().saturating_sub(1));
        let result = match (&self.home.paths.home_file, &self.home.file_status) {
            (None, _) => {
                Err("no home.toml path configured; layout kept for this session".to_owned())
            }
            (Some(_), HomeFileStatus::Invalid(_)) => Err(
                "home.toml has errors; fix it by hand (layout kept for this session)".to_owned(),
            ),
            (Some(path), HomeFileStatus::Missing) => persist::render_home(&self.config.home)
                .and_then(|text| persist::atomic_write(path, &text)),
            (Some(path), HomeFileStatus::Loaded) => persist::update_file(path, |text| {
                persist::edit_home_page(text, page, ed.original_count, &ed.widgets)
            }),
        };
        match result {
            Ok(()) => {
                self.home.file_status = HomeFileStatus::Loaded;
                self.push_toast(ToastLevel::Success, "Layout saved to home.toml", now);
            }
            Err(err) => self.push_toast(ToastLevel::Error, format!("Layout not saved: {err}"), now),
        }
        vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
    }

    /// Modal / screen key interception for Home (Layout Editor) and Settings.
    pub(crate) fn home_pre_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        if self.home.editor.is_some() {
            self.pending_prefix = None;
            return Some(self.layout_editor_key(key, now));
        }
        if self.screen == Screen::Settings && self.pending_prefix.is_none() && self.detail.is_none()
        {
            return self.settings_key(key, now);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_loader_handles_missing_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("home.toml");
        let (home, status) = load_home_file(&missing);
        assert_eq!(status, HomeFileStatus::Missing);
        assert_eq!(home, HomeConfig::default());

        std::fs::write(
            &missing,
            "[[page]]\nname = \"X\"\n[[page.widget]]\ntype = \"brief\"\ncol = 10\nw = 6\nh = 2\n",
        )
        .unwrap();
        let (home, status) = load_home_file(&missing);
        assert!(matches!(status, HomeFileStatus::Invalid(ref e) if e.contains("12-column")));
        assert_eq!(home, HomeConfig::default());

        std::fs::write(&missing, "[[page]\nbroken").unwrap();
        assert!(matches!(
            load_home_file(&missing).1,
            HomeFileStatus::Invalid(_)
        ));
    }

    #[test]
    fn request_keys_only_for_async_widgets() {
        let mut w = WidgetConfig::new("weather", 0, 0, 4, 4);
        assert_eq!(
            widget_request_key(&w),
            None,
            "no location ⇒ no network call"
        );
        w.latitude = Some(muster_core::config::Coordinate(52.52));
        w.longitude = Some(muster_core::config::Coordinate(13.40));
        assert_eq!(
            widget_request_key(&w).as_deref(),
            Some("weather:52.520,13.400,c")
        );
        w.latitude = Some(muster_core::config::Coordinate(123.0));
        assert_eq!(widget_request_key(&w), None, "out-of-range latitude");
        assert_eq!(
            widget_request_key(&WidgetConfig::new("brief", 0, 0, 1, 1)),
            None
        );
        let mut c = WidgetConfig::new("command", 0, 0, 1, 1);
        assert_eq!(widget_request_key(&c), None);
        c.command = Some("date".into());
        assert_eq!(widget_request_key(&c).as_deref(), Some("cmd:date"));
        assert_eq!(
            widget_request_key(&WidgetConfig::new("system", 0, 0, 1, 1)).as_deref(),
            Some("system")
        );
    }

    /// A loaded `home.toml` with an unknown widget key raises a warning toast
    /// naming it; a clean file raises none.
    #[test]
    fn p85_unknown_widget_key_in_home_toml_warns_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("home.toml");
        std::fs::write(
            &path,
            "[[page]]\nname = \"Home\"\n[[page.widget]]\ntype = \"brief\"\nx = 7\nw = 4\nh = 3\n",
        )
        .unwrap();
        let (_, status) = load_home_file(&path);
        let msg = unknown_home_keys_message(&path, &status).expect("warned");
        assert!(msg.contains("`page[0].widget[0].x`"), "{msg}");
        std::fs::write(
            &path,
            "[[page]]\nname = \"Home\"\n[[page.widget]]\ntype = \"brief\"\ncol = 7\nw = 4\nh = 3\n",
        )
        .unwrap();
        let (_, status) = load_home_file(&path);
        assert_eq!(unknown_home_keys_message(&path, &status), None);
    }

    #[test]
    fn refresh_widget_on_provider_widget_triggers_provider_sync() {
        let now = Instant::now();
        let mut model = Model::new(
            muster_core::MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            now,
        );
        model.screen = Screen::Home;
        model.config.home = HomeConfig {
            page: vec![HomePageConfig {
                name: "Dev".to_owned(),
                context: None,
                widget: vec![
                    WidgetConfig::new("github_inbox", 0, 0, 6, 6),
                    WidgetConfig::new("linear", 6, 0, 6, 6),
                    WidgetConfig::new("jira", 0, 6, 6, 6),
                ],
            }],
        };
        for (idx, expected) in [(0, "github"), (1, "linear"), (2, "jira")] {
            model.home.focused = idx;
            let cmds = model.home_action(Action::RefreshWidget, now).unwrap();
            assert!(
                cmds.iter().any(|c| matches!(c, EffectCmd::Daemon(_))),
                "widget {expected} (idx {idx}) should emit EffectCmd::Daemon sync, got: {cmds:?}"
            );
        }
    }
}
