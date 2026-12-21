//! First-run onboarding wizard (SPEC §12.5): a 4-step, skippable, live-preview TUI shared by
//! `muster` (first run) and interactive `muster init`.
//!
//! 1. **Appearance** — preset / theme / icon set with a live preview rendered by the real view
//!    layer.
//! 2. **Workspaces** — `Personal` is pre-created; add company / product / client workspaces with
//!    automatic `ai` privacy defaults.
//! 3. **Shell & optional setup** — conflict-aware `mr` alias + completions (explicit toggle,
//!    preview of the exact rc lines), passive AI-key / `gh` detection, opt-in daemon checkbox.
//! 4. **First task** — the real quick-add parser with live token chips, pre-filled with a starter.
//!
//! The wizard is a pure state machine ([`OnboardingState::handle_key`]); it never touches disk.
//! The caller (`muster-cli`) persists the returned [`OnboardingOutcome`]. `Esc` on any step yields
//! [`OnboardingOutcome::Skipped`]: safe defaults plus choices made so far, with no shell rc edit
//! and no `launchd` install.

use std::io::{self, Stdout};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    Category, CategoryId, DEFAULT_STEP, DisplayId, MusterConfig, ParsedQuickAdd, Priority, Project,
    SEEDED_CATEGORIES, Task, TaskStatus, UnresolvedEntity, Workspace, WorkspaceKind,
    parse_quick_add,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::db::StoreSnapshot;
use crate::model::{Model, Screen};
use crate::quick_add::build_quick_add_context;
use crate::shell_setup::{EnvSignal, GhSignal, ShellProbe};
use crate::theme::{BUILTIN_THEMES, ColorCapability};

/// Starter task pre-filled on step 4 (§12.5).
pub const STARTER_TASK: &str = "Learn Muster shortcuts @personal #muster today";

/// Preset choices in picker order.
pub const PRESETS: [UiPreset; 3] = [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit];
/// Icon set choices in picker order.
pub const ICON_SETS: [IconSet; 3] = [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii];
/// Kinds offered for user-added workspaces.
pub const ADDABLE_KINDS: [WorkspaceKind; 3] = [
    WorkspaceKind::Company,
    WorkspaceKind::Product,
    WorkspaceKind::Client,
];
/// Colours auto-assigned to added workspaces (cycled).
pub const WORKSPACE_COLORS: [&str; 6] = [
    "#7aa2f7", "#e0af68", "#9ece6a", "#bb9af7", "#f7768e", "#2ac3de",
];

/// Wizard steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Appearance,
    Workspaces,
    Shell,
    FirstTask,
}

impl OnboardingStep {
    /// All steps in order.
    pub const ALL: [Self; 4] = [
        Self::Appearance,
        Self::Workspaces,
        Self::Shell,
        Self::FirstTask,
    ];

    /// 1-based step number.
    #[must_use]
    pub const fn number(self) -> usize {
        match self {
            Self::Appearance => 1,
            Self::Workspaces => 2,
            Self::Shell => 3,
            Self::FirstTask => 4,
        }
    }

    /// Short label used in the step indicator.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Workspaces => "Workspaces",
            Self::Shell => "Shell & setup",
            Self::FirstTask => "First task",
        }
    }

    const fn next(self) -> Option<Self> {
        match self {
            Self::Appearance => Some(Self::Workspaces),
            Self::Workspaces => Some(Self::Shell),
            Self::Shell => Some(Self::FirstTask),
            Self::FirstTask => None,
        }
    }

    const fn prev(self) -> Option<Self> {
        match self {
            Self::Appearance => None,
            Self::Workspaces => Some(Self::Appearance),
            Self::Shell => Some(Self::Workspaces),
            Self::FirstTask => Some(Self::Shell),
        }
    }
}

/// A workspace the user added on step 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDraft {
    pub name: String,
    pub slug: String,
    pub kind: WorkspaceKind,
    /// Automatic AI privacy default for `kind` (§5.3).
    pub ai: bool,
    pub color: String,
}

/// Everything the wizard collected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingChoices {
    pub preset: UiPreset,
    pub theme: String,
    pub icons: IconSet,
    /// Workspaces added on step 2 (`Personal` is always seeded separately).
    pub workspaces: Vec<WorkspaceDraft>,
    /// User explicitly confirmed adding the managed rc block (only meaningful when finished).
    pub add_shell_alias: bool,
    /// User opted into the background daemon (unchecked by default).
    pub daemon_opt_in: bool,
    /// Quick-add text to create as the first task (`None` = skipped).
    pub first_task: Option<String>,
}

/// How the wizard ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardingOutcome {
    /// Completed step 4 (`Enter` creates the task, `Tab` skips it).
    Finished(OnboardingChoices),
    /// `Esc` on any step: persist safe defaults + choices so far; never edit rc / launchd.
    Skipped(OnboardingChoices),
}

impl OnboardingOutcome {
    /// Borrow the collected choices.
    #[must_use]
    pub const fn choices(&self) -> &OnboardingChoices {
        match self {
            Self::Finished(c) | Self::Skipped(c) => c,
        }
    }
}

/// Static inputs to the wizard (probed by the caller, injectable in tests).
#[derive(Debug, Clone)]
pub struct OnboardingEnv {
    pub probe: ShellProbe,
    pub ai_keys: Vec<EnvSignal>,
    pub gh: GhSignal,
    /// `--no-shell` was passed: never offer rc edits.
    pub no_shell: bool,
    /// `config.toml` already exists (re-run of `muster init`).
    pub existing_config: bool,
    /// `--force` was passed (existing TOML will be backed up to `*.bak`).
    pub force: bool,
    /// Fixed clock for previews / chips (tests); `None` = system clock.
    pub now: Option<Timestamp>,
    /// Entities already in `muster.db` (interactive `muster init` re-run); empty on first run.
    pub existing: ExistingData,
    /// `true` when finishing the wizard opens Home (first-run `muster`); `false` for
    /// interactive `muster init`, which exits to a summary.
    pub opens_home: bool,
}

/// Entities already stored in `muster.db`. Step 4 resolves its preview against these (plus the
/// seeded categories and step-2 drafts) so it reports exactly what Enter will persist.
#[derive(Debug, Clone, Default)]
pub struct ExistingData {
    /// `muster.db` already exists: the untouched starter task is skipped, not re-created.
    pub db_exists: bool,
    pub workspaces: Vec<Workspace>,
    pub projects: Vec<Project>,
    pub categories: Vec<Category>,
}

/// Workspace an unknown `@workspace` in the first task falls back to.
pub const FALLBACK_WORKSPACE: &str = "personal";

/// What `Enter` on step 4 persists — SPEC §6.1 applied to the wizard (the CLI's
/// `create_onboarding_task` applies the same rules):
/// - a new `+project` is created under the filed workspace; step 4 labels it `(new)` before
///   Enter, which is the wizard's inline confirm-to-create;
/// - an unknown `@workspace` is never created (workspaces are only added on step 2, which sets
///   their kind and AI privacy): the task is filed under `@personal`;
/// - an unknown `^category` is never created: the task is saved without a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstTaskPlan {
    /// Workspace slug the task is filed under.
    pub workspace: String,
    /// `+project` that Enter creates (not yet in the filed workspace).
    pub new_project: Option<String>,
    /// Unknown `@workspace` (not created) with its closest match.
    pub unknown_workspace: Option<UnresolvedEntity>,
    /// Unknown `^category` (not created) with its closest match.
    pub unknown_category: Option<UnresolvedEntity>,
    /// Re-run on an existing database with the starter text: Enter creates no task.
    pub starter_skipped: bool,
}

/// Wizard state machine.
#[derive(Debug)]
pub struct OnboardingState {
    pub step: OnboardingStep,
    pub env: OnboardingEnv,
    // Step 1
    pub appearance_row: usize,
    pub preset_idx: usize,
    pub theme_idx: usize,
    pub icons_idx: usize,
    // Step 2
    pub workspaces: Vec<WorkspaceDraft>,
    pub ws_input: String,
    pub ws_kind_idx: usize,
    pub ws_error: Option<String>,
    // Step 3
    pub shell_row: usize,
    pub add_shell_alias: bool,
    pub daemon_opt_in: bool,
    // Step 4
    pub task_input: String,
    /// Starter text untouched: the first typed character replaces it.
    pub task_pristine: bool,
    pub task_error: Option<String>,
    preview: Option<(PreviewKey, Model)>,
}

type PreviewKey = (usize, usize, usize);

impl OnboardingState {
    /// Start the wizard seeded from `initial` config (defaults on first run).
    #[must_use]
    pub fn new(initial: &MusterConfig, env: OnboardingEnv) -> Self {
        let ui = &initial.config.ui;
        let preset_idx = PRESETS.iter().position(|p| *p == ui.preset).unwrap_or(0);
        let theme_idx = BUILTIN_THEMES
            .iter()
            .position(|t| *t == ui.theme)
            .unwrap_or(0);
        let icons_idx = ICON_SETS.iter().position(|i| *i == ui.icons).unwrap_or(0);
        Self {
            step: OnboardingStep::Appearance,
            env,
            appearance_row: 0,
            preset_idx,
            theme_idx,
            icons_idx,
            workspaces: Vec::new(),
            ws_input: String::new(),
            ws_kind_idx: 0,
            ws_error: None,
            shell_row: 0,
            add_shell_alias: false,
            daemon_opt_in: false,
            task_input: STARTER_TASK.to_owned(),
            task_pristine: true,
            task_error: None,
            preview: None,
        }
    }

    /// Selected preset.
    #[must_use]
    pub fn preset(&self) -> UiPreset {
        PRESETS[self.preset_idx]
    }

    /// Selected theme name.
    #[must_use]
    pub fn theme(&self) -> &'static str {
        BUILTIN_THEMES[self.theme_idx]
    }

    /// Selected icon set.
    #[must_use]
    pub fn icons(&self) -> IconSet {
        ICON_SETS[self.icons_idx]
    }

    /// Kind currently selected in the add-workspace form.
    #[must_use]
    pub fn ws_kind(&self) -> WorkspaceKind {
        ADDABLE_KINDS[self.ws_kind_idx]
    }

    /// `true` when the alias toggle is offered (shell known, `mr` not taken, no `--no-shell`).
    #[must_use]
    pub fn shell_toggle_available(&self) -> bool {
        !self.env.no_shell
            && self.env.probe.shell.is_some()
            && self.env.probe.rc_path.is_some()
            && !self.env.probe.block_installed
            && !self.env.probe.mr.is_taken()
    }

    /// Snapshot the current choices.
    #[must_use]
    pub fn choices(&self, first_task: Option<String>) -> OnboardingChoices {
        OnboardingChoices {
            preset: self.preset(),
            theme: self.theme().to_owned(),
            icons: self.icons(),
            workspaces: self.workspaces.clone(),
            add_shell_alias: self.add_shell_alias && self.shell_toggle_available(),
            daemon_opt_in: self.daemon_opt_in,
            first_task,
        }
    }

    fn now(&self) -> Timestamp {
        self.env.now.unwrap_or_else(Timestamp::now)
    }

    /// Workspaces known to the first-task parser (existing DB workspaces, `Personal`, drafts).
    #[must_use]
    pub fn parser_workspaces(&self) -> Vec<Workspace> {
        let now = self.now();
        let mut out = self.env.existing.workspaces.clone();
        let known =
            |out: &[Workspace], slug: &str| out.iter().any(|w| w.slug.eq_ignore_ascii_case(slug));
        if !known(&out, FALLBACK_WORKSPACE)
            && let Ok(p) = Workspace::new(
                "Personal",
                FALLBACK_WORKSPACE,
                WorkspaceKind::Personal,
                None,
                now,
            )
        {
            out.insert(0, p);
        }
        for d in &self.workspaces {
            if !known(&out, &d.slug)
                && let Ok(w) = Workspace::new(d.name.clone(), d.slug.clone(), d.kind, None, now)
            {
                out.push(w);
            }
        }
        out
    }

    /// Categories known to the first-task parser: the existing DB's categories, or on a fresh
    /// install the seeded defaults `Store::open` creates with the database. A seeded category
    /// deleted from an existing database is not seeded back, so it stays unknown.
    #[must_use]
    pub fn parser_categories(&self) -> Vec<Category> {
        let mut out = self.env.existing.categories.clone();
        if self.env.existing.db_exists {
            return out;
        }
        for seed in &SEEDED_CATEGORIES {
            if !out.iter().any(|c| c.name.eq_ignore_ascii_case(seed.name)) {
                out.push(Category {
                    id: CategoryId::new(),
                    name: seed.name.to_owned(),
                    color: None,
                    icon: None,
                    position: DEFAULT_STEP,
                });
            }
        }
        out
    }

    /// Live parse of the step-4 input (for token chips).
    #[must_use]
    pub fn parsed_task(&self) -> Option<ParsedQuickAdd> {
        if self.task_input.trim().is_empty() {
            return None;
        }
        let ws = self.parser_workspaces();
        let cats = self.parser_categories();
        let ctx = build_quick_add_context(
            None,
            &ws,
            &self.env.existing.projects,
            &cats,
            &[],
            &[],
            self.now(),
        );
        parse_quick_add(&self.task_input, &ctx).ok()
    }

    /// `true` when Enter would re-submit the starter on an existing database (it is skipped).
    #[must_use]
    pub fn starter_would_be_skipped(&self) -> bool {
        self.env.existing.db_exists && self.task_input.trim() == STARTER_TASK
    }

    /// Live parse plus exactly what Enter will persist (see [`FirstTaskPlan`]).
    #[must_use]
    pub fn first_task_plan(&self) -> Option<(ParsedQuickAdd, FirstTaskPlan)> {
        let parsed = self.parsed_task()?;
        let unknown_workspace = parsed.unresolved.workspace.clone();
        let workspace = if unknown_workspace.is_some() {
            FALLBACK_WORKSPACE.to_owned()
        } else {
            parsed.workspace.clone()
        };
        let ws_id = self
            .env
            .existing
            .workspaces
            .iter()
            .find(|w| w.slug.eq_ignore_ascii_case(&workspace))
            .map(|w| w.id);
        let new_project = parsed.project.clone().filter(|name| {
            let slug = slugify(name);
            !self.env.existing.projects.iter().any(|p| {
                Some(p.workspace_id) == ws_id
                    && (p.slug == slug || p.name.eq_ignore_ascii_case(name))
            })
        });
        let unknown_category = parsed.category.as_ref().and_then(|name| {
            let known = self
                .parser_categories()
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(name));
            (!known).then(|| UnresolvedEntity {
                name: name.clone(),
                suggestion: parsed
                    .unresolved
                    .category
                    .as_ref()
                    .and_then(|u| u.suggestion.clone()),
            })
        });
        let plan = FirstTaskPlan {
            workspace,
            new_project,
            unknown_workspace,
            unknown_category,
            starter_skipped: self.starter_would_be_skipped(),
        };
        Some((parsed, plan))
    }

    /// Handle one key press. Returns `Some(outcome)` when the wizard ends.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<OnboardingOutcome> {
        if key.kind != KeyEventKind::Press && key.kind != KeyEventKind::Repeat {
            return None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Some(OnboardingOutcome::Skipped(self.choices(None)));
        }
        match key.code {
            KeyCode::Esc => return Some(OnboardingOutcome::Skipped(self.choices(None))),
            KeyCode::BackTab => {
                if let Some(prev) = self.step.prev() {
                    self.step = prev;
                }
                return None;
            }
            _ => {}
        }
        match self.step {
            OnboardingStep::Appearance => self.key_appearance(key),
            OnboardingStep::Workspaces => self.key_workspaces(key),
            OnboardingStep::Shell => self.key_shell(key),
            OnboardingStep::FirstTask => return self.key_first_task(key),
        }
        None
    }

    fn advance(&mut self) {
        if let Some(next) = self.step.next() {
            self.step = next;
        }
    }

    fn key_appearance(&mut self, key: KeyEvent) {
        let cycle = |idx: &mut usize, len: usize, forward: bool| {
            *idx = if forward {
                (*idx + 1) % len
            } else {
                (*idx + len - 1) % len
            };
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.appearance_row = (self.appearance_row + 2) % 3;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.appearance_row = (self.appearance_row + 1) % 3;
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l' | ' ') => {
                let forward = !matches!(key.code, KeyCode::Left | KeyCode::Char('h'));
                match self.appearance_row {
                    0 => cycle(&mut self.preset_idx, PRESETS.len(), forward),
                    1 => cycle(&mut self.theme_idx, BUILTIN_THEMES.len(), forward),
                    _ => cycle(&mut self.icons_idx, ICON_SETS.len(), forward),
                }
            }
            KeyCode::Enter | KeyCode::Tab => self.advance(),
            _ => {}
        }
    }

    fn key_workspaces(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left => {
                self.ws_kind_idx =
                    (self.ws_kind_idx + ADDABLE_KINDS.len() - 1) % ADDABLE_KINDS.len();
            }
            KeyCode::Right => {
                self.ws_kind_idx = (self.ws_kind_idx + 1) % ADDABLE_KINDS.len();
            }
            KeyCode::Backspace => {
                self.ws_input.pop();
                self.ws_error = None;
            }
            KeyCode::Tab => self.advance(),
            KeyCode::Enter => {
                if self.ws_input.trim().is_empty() {
                    self.advance();
                } else {
                    self.add_workspace();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.ws_input.chars().count() < 40 {
                    self.ws_input.push(c);
                }
                self.ws_error = None;
            }
            _ => {}
        }
    }

    /// Add the workspace typed in the form (validates name and slug uniqueness).
    pub fn add_workspace(&mut self) {
        let name = self.ws_input.trim().to_owned();
        let slug = slugify(&name);
        if slug.is_empty() {
            self.ws_error = Some("Name needs at least one letter or digit".to_owned());
            return;
        }
        if slug == "personal" || self.workspaces.iter().any(|w| w.slug == slug) {
            self.ws_error = Some(format!("Workspace @{slug} already exists"));
            return;
        }
        let kind = self.ws_kind();
        let color = WORKSPACE_COLORS[self.workspaces.len() % WORKSPACE_COLORS.len()].to_owned();
        self.workspaces.push(WorkspaceDraft {
            name,
            slug,
            kind,
            ai: kind.default_ai_enabled(),
            color,
        });
        self.ws_input.clear();
        self.ws_error = None;
    }

    fn key_shell(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') => {
                self.shell_row = 1 - self.shell_row.min(1);
            }
            KeyCode::Char(' ' | 'x') => {
                if self.shell_row == 0 {
                    if self.shell_toggle_available() {
                        self.add_shell_alias = !self.add_shell_alias;
                    }
                } else {
                    self.daemon_opt_in = !self.daemon_opt_in;
                }
            }
            KeyCode::Enter | KeyCode::Tab => self.advance(),
            _ => {}
        }
    }

    fn key_first_task(&mut self, key: KeyEvent) -> Option<OnboardingOutcome> {
        match key.code {
            KeyCode::Tab => return Some(OnboardingOutcome::Finished(self.choices(None))),
            KeyCode::Enter => {
                if self.parsed_task().is_some() {
                    let text = self.task_input.trim().to_owned();
                    return Some(OnboardingOutcome::Finished(self.choices(Some(text))));
                }
                self.task_error = Some("Type a task title (or press Tab to skip)".to_owned());
            }
            KeyCode::Backspace => {
                self.task_pristine = false;
                self.task_input.pop();
                self.task_error = None;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.task_pristine = false;
                self.task_input.clear();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.task_pristine {
                    self.task_input.clear();
                    self.task_pristine = false;
                }
                self.task_input.push(c);
                self.task_error = None;
            }
            _ => {}
        }
        None
    }

    /// The live-preview model for the current appearance choices (rebuilt when they change).
    pub fn preview_model(&mut self) -> &Model {
        let key = (self.preset_idx, self.theme_idx, self.icons_idx);
        let stale = self.preview.as_ref().is_none_or(|(k, _)| *k != key);
        if stale {
            let model =
                build_preview_model_at(self.preset(), self.theme(), self.icons(), self.env.now);
            self.preview = Some((key, model));
        }
        &self.preview.as_ref().expect("preview just built").1
    }
}

/// Build a sample [`Model`] with the selected appearance using the current local clock.
#[must_use]
pub fn build_preview_model(preset: UiPreset, theme: &str, icons: IconSet) -> Model {
    build_preview_model_at(preset, theme, icons, None)
}

/// Build a sample [`Model`] with the selected appearance and an optional fixed clock (for tests).
///
/// When `now` is `None`, the live system clock and local timezone are used. When `Some(at)` is
/// provided, `at` is formatted in UTC so snapshot tests remain timezone-independent.
#[must_use]
pub fn build_preview_model_at(
    preset: UiPreset,
    theme: &str,
    icons: IconSet,
    now: Option<Timestamp>,
) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    let (at, tz) = match now {
        Some(ts) => (ts, jiff::tz::TimeZone::UTC),
        None => (Timestamp::now(), jiff::tz::TimeZone::system()),
    };
    model.reference_now = Some(at);
    model.clock_label = at
        .to_zoned_datetime(tz)
        .strftime("%a %d %b %H:%M")
        .to_string();
    model.sync_status = "local".to_owned();
    let Ok(ws) = Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, at) else {
        return model;
    };
    let samples: [(&str, TaskStatus, Priority); 4] = [
        (
            "Learn Muster shortcuts",
            TaskStatus::InProgress,
            Priority::High,
        ),
        ("Plan the week", TaskStatus::Next, Priority::Medium),
        (
            "Review open pull requests",
            TaskStatus::Todo,
            Priority::None,
        ),
        ("Book dentist", TaskStatus::Inbox, Priority::Low),
    ];
    let mut tasks = Vec::new();
    for (i, (title, status, priority)) in samples.into_iter().enumerate() {
        let Ok(id) = DisplayId::new(i as u64 + 1) else {
            continue;
        };
        if let Ok(mut t) = Task::new(id, title, ws.id, at) {
            t.status = status;
            t.priority = priority;
            tasks.push(t);
        }
    }
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.screen = Screen::Tasks;
    model.toasts.clear();
    model.dirty = true;
    model
}

/// Lowercase slug (`Acme Corp` -> `acme-corp`).
#[must_use]
pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Run the wizard in the real terminal (alternate screen, raw mode) and return its outcome.
pub fn run_onboarding(initial: &MusterConfig, env: OnboardingEnv) -> Result<OnboardingOutcome> {
    let mut state = OnboardingState::new(initial, env);
    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).context("failed to enter alternate screen")?;
    let result = (|| -> Result<OnboardingOutcome> {
        let mut terminal: Terminal<CrosstermBackend<Stdout>> =
            Terminal::new(CrosstermBackend::new(io::stdout()))
                .context("failed to initialize terminal")?;
        terminal.clear()?;
        loop {
            terminal.draw(|frame| crate::view::onboarding::render(frame, &mut state))?;
            if event::poll(Duration::from_millis(250))? {
                match event::read()? {
                    Event::Key(key) => {
                        if let Some(outcome) = state.handle_key(key) {
                            return Ok(outcome);
                        }
                    }
                    Event::Resize(..) => {}
                    _ => {}
                }
            }
        }
    })();
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_setup::{MrStatus, ShellKind};
    use std::path::PathBuf;

    fn env(mr: MrStatus) -> OnboardingEnv {
        OnboardingEnv {
            probe: ShellProbe {
                shell: Some(ShellKind::Zsh),
                rc_path: Some(PathBuf::from("/sandbox/.zshrc")),
                mr,
                block_installed: false,
                rc_display: "~/.zshrc".to_owned(),
            },
            ai_keys: Vec::new(),
            gh: GhSignal {
                binary: None,
                hosts_file: false,
            },
            no_shell: false,
            existing_config: false,
            force: false,
            now: Some(Timestamp::from_second(1_797_325_200).unwrap()),
            existing: ExistingData::default(),
            opens_home: true,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_str(s: &mut OnboardingState, text: &str) {
        for c in text.chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn full_flow_collects_choices_and_first_task() {
        let mut s = OnboardingState::new(&MusterConfig::default(), env(MrStatus::Free));
        assert_eq!(s.step, OnboardingStep::Appearance);
        s.handle_key(key(KeyCode::Right)); // preset -> bento
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Right)); // theme -> light
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Right)); // icons -> unicode
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.step, OnboardingStep::Workspaces);
        type_str(&mut s, "Acme Corp");
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.workspaces.len(), 1);
        assert_eq!(s.workspaces[0].slug, "acme-corp");
        assert!(!s.workspaces[0].ai, "company defaults to ai = false");
        s.handle_key(key(KeyCode::Right)); // product
        type_str(&mut s, "Sideproj");
        s.handle_key(key(KeyCode::Enter));
        assert!(s.workspaces[1].ai, "product defaults to ai = true");
        s.handle_key(key(KeyCode::Enter)); // empty -> next
        assert_eq!(s.step, OnboardingStep::Shell);
        s.handle_key(key(KeyCode::Char(' ')));
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.step, OnboardingStep::FirstTask);
        let parsed = s.parsed_task().unwrap();
        assert_eq!(parsed.title, "Learn Muster shortcuts");
        assert_eq!(parsed.workspace, "personal");
        let out = s.handle_key(key(KeyCode::Enter)).unwrap();
        let OnboardingOutcome::Finished(c) = out else {
            panic!("expected finished");
        };
        assert_eq!(c.preset, UiPreset::Bento);
        assert_eq!(c.theme, "light");
        assert_eq!(c.icons, IconSet::Unicode);
        assert!(c.add_shell_alias);
        assert!(!c.daemon_opt_in);
        assert_eq!(c.first_task.as_deref(), Some(STARTER_TASK));
    }

    #[test]
    fn esc_on_any_step_skips_with_choices_so_far_and_no_shell_edit() {
        for steps in 0..4 {
            let mut s = OnboardingState::new(&MusterConfig::default(), env(MrStatus::Free));
            s.handle_key(key(KeyCode::Right));
            for _ in 0..steps {
                if s.step == OnboardingStep::Shell {
                    s.handle_key(key(KeyCode::Char(' ')));
                }
                s.handle_key(key(KeyCode::Tab));
            }
            let out = s.handle_key(key(KeyCode::Esc)).unwrap();
            let OnboardingOutcome::Skipped(c) = out else {
                panic!("expected skipped");
            };
            assert_eq!(c.preset, UiPreset::Bento);
            assert_eq!(c.first_task, None);
        }
    }

    #[test]
    fn typing_replaces_starter_and_tab_skips_task() {
        let mut s = OnboardingState::new(&MusterConfig::default(), env(MrStatus::Free));
        s.step = OnboardingStep::FirstTask;
        type_str(&mut s, "Pay rent tomorrow");
        assert_eq!(s.task_input, "Pay rent tomorrow");
        let out = s.handle_key(key(KeyCode::Tab)).unwrap();
        assert_eq!(out.choices().first_task, None);
    }

    #[test]
    fn alias_toggle_unavailable_when_mr_taken_or_no_shell() {
        let mut s = OnboardingState::new(
            &MusterConfig::default(),
            env(MrStatus::Binary(PathBuf::from("/usr/local/bin/mr"))),
        );
        s.step = OnboardingStep::Shell;
        s.handle_key(key(KeyCode::Char(' ')));
        assert!(!s.add_shell_alias);
        assert!(!s.choices(None).add_shell_alias);

        let mut e = env(MrStatus::Free);
        e.no_shell = true;
        let mut s = OnboardingState::new(&MusterConfig::default(), e);
        s.step = OnboardingStep::Shell;
        s.handle_key(key(KeyCode::Char(' ')));
        assert!(!s.choices(None).add_shell_alias);
    }

    #[test]
    fn back_tab_returns_to_previous_step_and_duplicate_workspace_rejected() {
        let mut s = OnboardingState::new(&MusterConfig::default(), env(MrStatus::Free));
        s.handle_key(key(KeyCode::Enter));
        type_str(&mut s, "personal");
        s.handle_key(key(KeyCode::Enter));
        assert!(s.ws_error.is_some());
        assert!(s.workspaces.is_empty());
        s.handle_key(key(KeyCode::BackTab));
        assert_eq!(s.step, OnboardingStep::Appearance);
    }

    fn at_first_task_with(e: OnboardingEnv, text: &str) -> OnboardingState {
        let mut s = OnboardingState::new(&MusterConfig::default(), e);
        s.handle_key(key(KeyCode::Enter));
        type_str(&mut s, "Acme Corp");
        s.handle_key(key(KeyCode::Enter));
        s.step = OnboardingStep::FirstTask;
        s.task_input.clear();
        s.task_pristine = false;
        type_str(&mut s, text);
        s
    }

    #[test]
    fn unknown_workspace_is_previewed_as_filed_under_personal_never_created() {
        let s = at_first_task_with(
            env(MrStatus::Free),
            "Invoice client @acme-crp +billing today",
        );
        let (_, plan) = s.first_task_plan().unwrap();
        assert_eq!(plan.workspace, FALLBACK_WORKSPACE);
        let ws = plan.unknown_workspace.unwrap();
        assert_eq!(ws.name, "acme-crp");
        assert_eq!(ws.suggestion.as_deref(), Some("acme-corp"));
        assert_eq!(plan.new_project.as_deref(), Some("billing"));
        // A step-2 workspace is known: filed there, nothing flagged.
        let s = at_first_task_with(env(MrStatus::Free), "Invoice client @acme-corp");
        let (_, plan) = s.first_task_plan().unwrap();
        assert_eq!(plan.workspace, "acme-corp");
        assert!(plan.unknown_workspace.is_none());
    }

    #[test]
    fn unknown_category_is_flagged_with_closest_seeded_match() {
        let s = at_first_task_with(env(MrStatus::Free), "File expenses ^Admn");
        let (_, plan) = s.first_task_plan().unwrap();
        let cat = plan.unknown_category.unwrap();
        assert_eq!(cat.name, "Admn");
        assert_eq!(cat.suggestion.as_deref(), Some("Admin"));
        let s = at_first_task_with(env(MrStatus::Free), "File expenses ^admin");
        let (_, plan) = s.first_task_plan().unwrap();
        assert!(
            plan.unknown_category.is_none(),
            "seeded categories are known"
        );
    }

    #[test]
    fn existing_db_entities_resolve_projects_and_skip_the_starter() {
        let now = Timestamp::from_second(1_797_325_200).unwrap();
        let personal =
            Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
        let globex = Workspace::new("Globex", "globex", WorkspaceKind::Client, None, now).unwrap();
        let project = Project {
            id: muster_core::ProjectId::new(),
            workspace_id: personal.id,
            name: "Billing".to_owned(),
            slug: "billing".to_owned(),
            description: String::new(),
            color: None,
            icon: None,
            archived: false,
            position: DEFAULT_STEP,
            created_at: now,
            updated_at: now,
        };
        let mut e = env(MrStatus::Free);
        e.existing = ExistingData {
            db_exists: true,
            workspaces: vec![personal, globex],
            projects: vec![project],
            categories: Vec::new(),
        };
        let s = at_first_task_with(e.clone(), "Invoice @globex +billing");
        let (_, plan) = s.first_task_plan().unwrap();
        assert!(plan.unknown_workspace.is_none(), "DB workspace is known");
        assert_eq!(plan.workspace, "globex");
        assert_eq!(plan.new_project.as_deref(), Some("billing"));
        let s = at_first_task_with(e.clone(), "Invoice +billing");
        let (_, plan) = s.first_task_plan().unwrap();
        assert!(plan.new_project.is_none(), "existing project is not new");
        let starter = OnboardingState::new(&MusterConfig::default(), e);
        assert!(starter.starter_would_be_skipped());
    }

    #[test]
    fn preview_model_tracks_appearance() {
        let mut s = OnboardingState::new(&MusterConfig::default(), env(MrStatus::Free));
        assert_eq!(s.preview_model().preset, UiPreset::Rail);
        s.handle_key(key(KeyCode::Right));
        assert_eq!(s.preview_model().preset, UiPreset::Bento);
    }

    #[test]
    fn b29_first_task_parses_p0_to_p4_priority() {
        let s = at_first_task_with(env(MrStatus::Free), "Try quick add p1");
        let (parsed, _) = s.first_task_plan().unwrap();
        assert_eq!(parsed.title, "Try quick add");
        assert_eq!(parsed.priority, Priority::Low);
    }

    #[test]
    fn b36_live_preview_uses_current_date_when_now_is_none() {
        let today = Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%a %d %b")
            .to_string();
        let model = build_preview_model(UiPreset::Rail, "dusk", IconSet::Unicode);
        assert!(
            model.clock_label.starts_with(&today),
            "expected live preview clock_label to start with today's date {today:?}, got {:?}",
            model.clock_label
        );
    }
}
