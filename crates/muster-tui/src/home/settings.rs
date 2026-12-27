//! Settings screen (`,`): Appearance (live `ui.preset` / `theme` / `icons` / `animations`,
//! persisted to `config.toml` via `toml_edit`), Workspaces (CRUD, kind, parent, work hours,
//! AI toggle; stored in SQLite and mirrored to `config.toml` `[workspaces.<slug>]`, see
//! [`crate::home::workspace_config`]), and Home layout presets with a live preview (SPEC §4.1,
//! §5.3, §11 #17, §12.1). Write failures surface as status toasts, never panics.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::civil::Time;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DaySchedule, TimeWindow, Weekday, WorkHours, Workspace, WorkspaceId, WorkspaceKind,
};
use toml_edit::Value;

use crate::db::DbRequest;
use crate::home::config_watch::{CONFIG_LABEL, ConfigWrite, WorkspaceConfigState};
use crate::home::persist;
use crate::home::presets::presets;
use crate::home::workspace_config;
use crate::home::workspace_db::WorkspaceOp;
use crate::icons::Glyphs;
use crate::model::{EffectCmd, Model, Screen, ToastLevel};
use crate::motion::MotionEvent;
use crate::pane_search::{PaneSearch, SearchKeyOutcome};
use crate::theme::Theme;

/// Settings tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Appearance,
    Workspaces,
    HomeLayout,
    /// Sync accounts, conflicts and outbox recovery.
    Sync,
    /// AI providers, routing, usage and budget.
    Ai,
}

impl SettingsTab {
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Workspaces,
        Self::HomeLayout,
        Self::Sync,
        Self::Ai,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Workspaces => "Workspaces",
            Self::HomeLayout => "Home layout",
            Self::Sync => "Sync",
            Self::Ai => "AI",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Appearance => 0,
            Self::Workspaces => 1,
            Self::HomeLayout => 2,
            Self::Sync => 3,
            Self::Ai => 4,
        }
    }
}

/// Appearance rows in display order.
pub const APPEARANCE_ROWS: [&str; 5] = ["UI preset", "Theme", "Icons", "Animations", "Scramble"];

/// Editable workspace fields in display order.
pub const WORKSPACE_FIELDS: [&str; 5] = ["Name", "Kind", "Parent", "Work hours", "AI"];

/// What a pending text input is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputPurpose {
    NewWorkspace,
    RenameWorkspace,
    WorkHours,
}

/// Single-line text input shown at the bottom of the Workspaces tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInput {
    pub purpose: InputPurpose,
    pub buffer: String,
    /// True when opened with a prefilled value that has not yet been edited.
    pub select_all: bool,
}

/// Settings screen UI state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsState {
    pub tab: SettingsTab,
    pub appearance_row: usize,
    /// Display row of the workspace cursor; derived from `ws_selected` whenever the list reloads.
    pub ws_row: usize,
    /// Workspace the cursor is on. Edits always target this id, never a row index, so a reload
    /// that reorders the list (reparent, rename) cannot redirect the next edit.
    pub ws_selected: Option<WorkspaceId>,
    /// `Some(field)` while editing the selected workspace's fields.
    pub ws_field: Option<usize>,
    pub input: Option<TextInput>,
    pub confirm_delete: bool,
    pub preset_row: usize,
    pub confirm_preset: bool,
    /// Newly created workspace to select once a snapshot contains it.
    pub pending_select: Option<WorkspaceId>,
    /// Workspace list last mirrored to `config.toml`, kept only after a failed mirror write so
    /// the next reload diffs from it and retries the missed changes.
    pub mirror_base: Option<Vec<Workspace>>,
    /// Tables removed from `config.toml` by workspace deletes, restored verbatim on undo
    /// (in-memory copy of [`crate::home::HomePaths::workspace_trash_file`]).
    pub deleted_tables: workspace_config::DeletedTables,
    /// Hand edits to `config.toml` workspace privacy keys while the TUI runs.
    pub config_watch: crate::home::config_watch::WorkspaceConfigWatch,
    /// Incremental in-pane search (`/`).
    pub search: PaneSearch,
}

/// Toast for a workspace change refused because of `config.toml`: the cause comes first, so it
/// stays readable when a narrow terminal cuts the toast.
fn refusal(cause: &str) -> String {
    format!("{cause} - workspace not changed")
}

/// Derive a slug from a display name (`"Acme Corp"` -> `"acme-corp"`).
#[must_use]
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        "workspace".to_owned()
    } else {
        out
    }
}

/// Parse `HH:MM-HH:MM` into Mon–Fri work hours (empty input clears the override).
pub fn parse_work_hours(input: &str) -> Result<Option<WorkHours>, String> {
    let s = input.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("inherit") {
        return Ok(None);
    }
    let (a, b) = s
        .split_once('-')
        .ok_or_else(|| "use HH:MM-HH:MM (e.g. 09:00-17:30)".to_owned())?;
    let parse = |t: &str| -> Result<Time, String> {
        let t = t.trim();
        let (h, m) = t.split_once(':').unwrap_or((t, "0"));
        let h: i8 = h.parse().map_err(|_| format!("bad hour in `{t}`"))?;
        let m: i8 = m.parse().map_err(|_| format!("bad minute in `{t}`"))?;
        Time::new(h, m, 0, 0).map_err(|_| format!("invalid time `{t}`"))
    };
    let (start, end) = (parse(a)?, parse(b)?);
    let window = TimeWindow::new(start, end).map_err(|e| e.to_string())?;
    let mins_of = |t: Time| i32::from(t.hour()) * 60 + i32::from(t.minute());
    let minutes = mins_of(end) - mins_of(start);
    let cap = u16::try_from(minutes.clamp(0, 24 * 60)).unwrap_or(0);
    let mut hours = WorkHours::default();
    for day in [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
    ] {
        hours.days.insert(
            day,
            DaySchedule {
                windows: vec![window],
                daily_focus_cap_min: cap,
            },
        );
    }
    Ok(Some(hours))
}

/// Short label for a workspace's explicit work hours (`inherit` when unset).
#[must_use]
pub fn work_hours_label(hours: Option<&WorkHours>) -> String {
    let Some(h) = hours else {
        return "inherit".to_owned();
    };
    let Some(first) = h.days.values().next().and_then(|d| d.windows.first()) else {
        return "none".to_owned();
    };
    format!(
        "{} {}-{}",
        days_label(h),
        first.start.strftime("%H:%M"),
        first.end.strftime("%H:%M")
    )
}

/// Short name of a weekday (`Mon` … `Sun`).
const fn weekday_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

/// The schedule's days: `Daily` for all 7, a range such as `Mon-Fri` or `Sat-Sun` when they are
/// consecutive, otherwise a list such as `Mon,Wed,Fri`.
fn days_label(h: &WorkHours) -> String {
    let days: Vec<Weekday> = h.days.keys().copied().collect();
    if days.len() == 7 {
        return "Daily".to_owned();
    }
    // `Weekday` orders Mon..Sun, so consecutive days have consecutive positions.
    let consecutive = days.windows(2).all(|w| w[1] as u8 == w[0] as u8 + 1);
    match (days.first(), days.last()) {
        (Some(a), Some(b)) if consecutive && a != b => {
            format!("{}-{}", weekday_name(*a), weekday_name(*b))
        }
        _ => days
            .iter()
            .map(|d| weekday_name(*d))
            .collect::<Vec<_>>()
            .join(","),
    }
}

const fn next_kind(kind: WorkspaceKind) -> WorkspaceKind {
    match kind {
        WorkspaceKind::Personal => WorkspaceKind::Company,
        WorkspaceKind::Company => WorkspaceKind::Product,
        WorkspaceKind::Product => WorkspaceKind::Client,
        WorkspaceKind::Client => WorkspaceKind::Personal,
    }
}

/// Lowercase config spelling of a preset.
#[must_use]
pub const fn preset_name(p: UiPreset) -> &'static str {
    match p {
        UiPreset::Rail => "rail",
        UiPreset::Bento => "bento",
        UiPreset::Cockpit => "cockpit",
    }
}

/// Lowercase config spelling of an icon set.
#[must_use]
pub const fn icons_name(i: IconSet) -> &'static str {
    match i {
        IconSet::Nerd => "nerd",
        IconSet::Unicode => "unicode",
        IconSet::Ascii => "ascii",
    }
}

impl Model {
    /// Workspaces in Settings display order (top-level, each followed by its children).
    #[must_use]
    pub fn settings_workspaces(&self) -> Vec<&Workspace> {
        let mut out = Vec::new();
        for top in self.workspaces.iter().filter(|w| w.parent_id.is_none()) {
            out.push(top);
            out.extend(
                self.workspaces
                    .iter()
                    .filter(|w| w.parent_id == Some(top.id)),
            );
        }
        // Orphans (parent missing) last so nothing disappears.
        for w in &self.workspaces {
            if !out.iter().any(|o| o.id == w.id) {
                out.push(w);
            }
        }
        out
    }

    fn selected_settings_workspace(&self) -> Option<Workspace> {
        let list = self.settings_workspaces();
        let by_id = self
            .home
            .settings
            .ws_selected
            .and_then(|id| list.iter().find(|w| w.id == id));
        by_id
            .or_else(|| list.get(self.home.settings.ws_row))
            .map(|w| (*w).clone())
    }

    /// Move the Workspaces cursor to display row `row` (clamped) and remember that workspace.
    fn settings_select_row(&mut self, row: usize) {
        let list = self.settings_workspaces();
        let row = row.min(list.len().saturating_sub(1));
        let id = list.get(row).map(|w| w.id);
        self.home.settings.ws_row = row;
        self.home.settings.ws_selected = id;
    }

    /// After a snapshot replaced the workspace list: re-resolve the Settings cursor by id and
    /// mirror changes between `previous` and the current list into `config.toml`.
    ///
    /// Called from [`Model::apply_snapshot`]. The first snapshot (empty `previous`) only loads
    /// state and never writes. Failures are a status toast; the next change retries the mirror.
    pub(crate) fn after_workspaces_reload(&mut self, previous: &[Workspace]) {
        if previous != self.workspaces.as_slice() {
            // An AI request prepared under the old list is not sent (config_watch).
            self.home.settings.config_watch.generation += 1;
        }
        self.settings_follow_selection();
        let base = self
            .home
            .settings
            .mirror_base
            .take()
            .unwrap_or_else(|| previous.to_vec());
        if base.is_empty() || base == self.workspaces {
            return;
        }
        self.mirror_workspaces(base, true);
    }

    /// Write the differences between `base` and the current workspace list into `config.toml`.
    ///
    /// Over a hand edit not applied yet the write waits ([`ConfigWrite::Deferred`]): with `peek`,
    /// an edit that changed no privacy key is accepted and the mirror written right away;
    /// otherwise the next config check applies the edit first and then writes the mirror.
    fn mirror_workspaces(&mut self, base: Vec<Workspace>, peek: bool) {
        let Some(path) = self.home.paths.config_file.clone() else {
            return;
        };
        let current = self.workspaces.clone();
        let trash_file = self.home.paths.workspace_trash_file.clone();
        let mut deleted = match trash_file.as_deref().map(std::fs::read_to_string) {
            Some(Ok(text)) => workspace_config::DeletedTables::parse(&text),
            _ => self.home.settings.deleted_tables.clone(),
        };
        let before = deleted.clone();
        let written = self.write_config_file(&path, true, |text| {
            workspace_config::sync_workspaces_recording(text, &base, &current, &mut deleted)
        });
        match written {
            Ok(ConfigWrite::Written) => {}
            Ok(ConfigWrite::Deferred) => {
                if peek && self.workspace_config_settled(Instant::now()) {
                    self.mirror_workspaces(base, false);
                } else {
                    self.home.settings.mirror_base = Some(base);
                    self.home.settings.config_watch.mirror_deferred = true;
                }
                return;
            }
            Err(err) => {
                self.home.settings.mirror_base = Some(base);
                self.push_toast(
                    ToastLevel::Error,
                    format!("Workspace saved, but config.toml not updated: {err}"),
                    Instant::now(),
                );
                return;
            }
        }
        if deleted != before
            && let Some(file) = trash_file
            && let Err(err) = deleted.render().and_then(|text| {
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                }
                persist::atomic_write(&file, &text)
            })
        {
            self.push_toast(
                ToastLevel::Warn,
                format!("Undo record for config.toml not saved (kept for this session): {err}"),
                Instant::now(),
            );
        }
        self.home.settings.deleted_tables = deleted;
    }

    /// Write a mirror that waited for a hand edit ([`Self::mirror_workspaces`]), once.
    pub(crate) fn retry_deferred_mirror(&mut self) {
        let watch = &mut self.home.settings.config_watch;
        if !std::mem::take(&mut watch.mirror_deferred) {
            return;
        }
        let Some(base) = self.home.settings.mirror_base.take() else {
            return;
        };
        if base != self.workspaces {
            self.mirror_workspaces(base, true);
        }
    }

    /// Refuse a workspace change up front when `config.toml` could not take the mirror write.
    fn workspace_config_blocker(&self) -> Option<String> {
        let path = self.home.paths.config_file.as_ref()?;
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Some(format!("cannot read {CONFIG_LABEL}: {e}")),
        };
        workspace_config::check_writable(&text).err()
    }

    /// Persist `[ui] key = value` to `config.toml`; returns a suffix for the status toast.
    fn persist_ui(&mut self, key: &str, value: Value, now: Instant) -> Option<String> {
        let Some(path) = self.home.paths.config_file.clone() else {
            return Some(" (session only)".to_owned());
        };
        let written = self.write_config_file(&path, false, |text| {
            persist::set_config_value(text, &["ui", key], value)
        });
        match written {
            Ok(_) => Some(" - saved to config.toml".to_owned()),
            Err(err) => {
                self.push_toast(ToastLevel::Error, format!("Settings not saved: {err}"), now);
                None
            }
        }
    }

    fn appearance_activate(&mut self, now: Instant) -> Vec<EffectCmd> {
        let (msg, suffix, motion) = match self.home.settings.appearance_row {
            0 => {
                self.preset = match self.preset {
                    UiPreset::Rail => UiPreset::Bento,
                    UiPreset::Bento => UiPreset::Cockpit,
                    UiPreset::Cockpit => UiPreset::Rail,
                };
                self.config.config.ui.preset = self.preset;
                let suffix = self.persist_ui("preset", Value::from(preset_name(self.preset)), now);
                (
                    format!("UI preset: {}", preset_name(self.preset)),
                    suffix,
                    true,
                )
            }
            1 => {
                let next = Theme::next_builtin_name(&self.theme.name);
                self.theme = Theme::load(next, self.themes_dir.as_deref(), self.theme.capability);
                self.config.config.ui.theme = self.theme.name.clone();
                let suffix = self.persist_ui("theme", Value::from(self.theme.name.as_str()), now);
                (format!("Theme: {}", self.theme.name), suffix, false)
            }
            2 => {
                let next = Glyphs::next_icon_set(self.glyphs.icon_set);
                self.set_icon_set(next);
                self.config.config.ui.icons = next;
                let suffix = self.persist_ui("icons", Value::from(icons_name(next)), now);
                (format!("Icons: {}", icons_name(next)), suffix, false)
            }
            3 => {
                let on = !self.config.config.ui.animations;
                self.config.config.ui.animations = on;
                let suffix = self.persist_ui("animations", Value::from(on), now);
                (
                    format!("Animations: {}", if on { "on" } else { "off" }),
                    suffix,
                    false,
                )
            }
            _ => {
                self.scramble = !self.scramble;
                (
                    format!("Scramble: {}", if self.scramble { "ON" } else { "OFF" }),
                    Some(" (session only)".to_owned()),
                    false,
                )
            }
        };
        if let Some(suffix) = suffix {
            self.push_toast(ToastLevel::Success, format!("{msg}{suffix}"), now);
        }
        self.dirty = true;
        if motion {
            vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)]
        } else {
            Vec::new()
        }
    }

    fn workspace_request(&mut self, op: WorkspaceOp, now: Instant) -> Vec<EffectCmd> {
        if let Some(err) = self.workspace_config_blocker() {
            self.push_toast(ToastLevel::Error, refusal(&err), now);
            return Vec::new();
        }
        // A hand edit to config.toml made while the TUI is open is applied before an update, so
        // the update (and its mirror write of that table) never puts the stale database value
        // back in the file. A create seeds from the file as it is now, and a delete only removes
        // its own table (recorded verbatim for undo), so neither can revert a hand edit.
        let (state, cmds) = if matches!(op, WorkspaceOp::Update(_)) {
            self.workspace_config_check(now)
        } else {
            (WorkspaceConfigState::Current, Vec::new())
        };
        match state {
            WorkspaceConfigState::Current => {}
            WorkspaceConfigState::Applying => {
                self.push_toast(
                    ToastLevel::Warn,
                    "Workspace not changed: applying hand edits to config.toml first; check it, \
                     then retry"
                        .to_owned(),
                    now,
                );
                return cmds;
            }
            WorkspaceConfigState::Invalid(err) => {
                self.push_toast(ToastLevel::Error, refusal(&err), now);
                return cmds;
            }
        }
        match &op {
            WorkspaceOp::Create(ws) => self.home.settings.pending_select = Some(ws.id),
            WorkspaceOp::Update(ws) => self.home.settings.ws_selected = Some(ws.id),
            WorkspaceOp::Delete { .. } | WorkspaceOp::ApplyConfig(_) => {}
        }
        vec![EffectCmd::Db(DbRequest::Workspace(op))]
    }

    /// Keep the Settings workspace cursor on the selected workspace (by id) after a reload.
    ///
    /// A just-created workspace is selected once it appears; a deleted one hands the cursor to
    /// whatever now sits at its row.
    pub(crate) fn settings_follow_selection(&mut self) {
        let before = (self.home.settings.ws_row, self.home.settings.ws_selected);
        let list: Vec<WorkspaceId> = self.settings_workspaces().iter().map(|w| w.id).collect();
        let st = &mut self.home.settings;
        if let Some(id) = st.pending_select
            && list.contains(&id)
        {
            st.ws_selected = Some(id);
            st.pending_select = None;
        }
        match st
            .ws_selected
            .and_then(|id| list.iter().position(|w| *w == id))
        {
            Some(pos) => st.ws_row = pos,
            None => {
                st.ws_row = st.ws_row.min(list.len().saturating_sub(1));
                st.ws_selected = list.get(st.ws_row).copied();
            }
        }
        if (st.ws_row, st.ws_selected) != before {
            self.dirty = true;
        }
    }

    fn workspace_field_activate(&mut self, field: usize, now: Instant) -> Vec<EffectCmd> {
        let Some(mut ws) = self.selected_settings_workspace() else {
            return Vec::new();
        };
        match field {
            0 => {
                self.home.settings.input = Some(TextInput {
                    purpose: InputPurpose::RenameWorkspace,
                    buffer: ws.name.clone(),
                    select_all: !ws.name.is_empty(),
                });
                Vec::new()
            }
            1 => {
                ws.kind = next_kind(ws.kind);
                self.workspace_request(WorkspaceOp::Update(Box::new(ws)), now)
            }
            2 => {
                if self.workspaces.iter().any(|w| w.parent_id == Some(ws.id)) {
                    self.push_toast(
                        ToastLevel::Warn,
                        "A workspace with children cannot get a parent (max 2 levels)",
                        now,
                    );
                    return Vec::new();
                }
                let candidates: Vec<WorkspaceId> = self
                    .workspaces
                    .iter()
                    .filter(|w| w.parent_id.is_none() && w.id != ws.id)
                    .map(|w| w.id)
                    .collect();
                let pos = ws
                    .parent_id
                    .and_then(|p| candidates.iter().position(|c| *c == p));
                ws.parent_id = match pos {
                    None => candidates.first().copied(),
                    Some(i) => candidates.get(i + 1).copied(),
                };
                self.workspace_request(WorkspaceOp::Update(Box::new(ws)), now)
            }
            3 => {
                self.home.settings.input = Some(TextInput {
                    purpose: InputPurpose::WorkHours,
                    buffer: String::new(),
                    select_all: false,
                });
                Vec::new()
            }
            _ => {
                ws.ai_enabled = match ws.ai_enabled {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                self.workspace_request(WorkspaceOp::Update(Box::new(ws)), now)
            }
        }
    }

    fn submit_settings_input(&mut self, input: TextInput, now: Instant) -> Vec<EffectCmd> {
        let text = input.buffer.trim().to_owned();
        match input.purpose {
            InputPurpose::NewWorkspace => {
                if text.is_empty() {
                    return Vec::new();
                }
                let base = slugify(&text);
                let config_text = self
                    .home
                    .paths
                    .config_file
                    .as_deref()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .unwrap_or_default();
                // Only a top-level workspace can be a parent (ADR-0001 allows one level of
                // nesting), so a table naming a child as parent is a conflict.
                let parent_exists = |p: &str| {
                    self.workspaces
                        .iter()
                        .any(|w| w.slug == p && w.parent_id.is_none())
                };
                let mut slug = base.clone();
                let mut n = 2;
                // A slug is free when no DB workspace has it and any hand-written config table
                // under it can seed the new row faithfully (its values win).
                let seed = loop {
                    let in_db = self
                        .workspaces
                        .iter()
                        .any(|w| w.slug.eq_ignore_ascii_case(&slug));
                    if !in_db {
                        match workspace_config::handwritten_table(
                            &config_text,
                            &slug,
                            parent_exists,
                        ) {
                            workspace_config::Handwritten::Absent => break None,
                            workspace_config::Handwritten::Seed(seed) => break Some(seed),
                            workspace_config::Handwritten::Conflict => {}
                        }
                    }
                    slug = format!("{base}-{n}");
                    n += 1;
                };
                let parent_id = seed
                    .as_ref()
                    .and_then(|s| s.parent.as_deref())
                    .and_then(|p| self.workspaces.iter().find(|w| w.slug == p))
                    .map(|w| w.id);
                let kind = seed
                    .as_ref()
                    .and_then(|s| s.kind)
                    .unwrap_or(WorkspaceKind::Company);
                match Workspace::new(text, slug, kind, parent_id, self.now_timestamp()) {
                    Ok(mut ws) => {
                        if let Some(seed) = seed {
                            ws.ai_enabled = seed.ai;
                            ws.ai_provider = seed.ai_provider;
                            ws.work_hours = seed.work_hours;
                            ws.color = seed.color;
                        }
                        self.workspace_request(WorkspaceOp::Create(Box::new(ws)), now)
                    }
                    Err(err) => {
                        self.push_toast(
                            ToastLevel::Error,
                            format!("Workspace not created: {err}"),
                            now,
                        );
                        Vec::new()
                    }
                }
            }
            InputPurpose::RenameWorkspace => {
                let Some(mut ws) = self.selected_settings_workspace() else {
                    return Vec::new();
                };
                if text.is_empty() || text == ws.name {
                    return Vec::new();
                }
                ws.name = text;
                self.workspace_request(WorkspaceOp::Update(Box::new(ws)), now)
            }
            InputPurpose::WorkHours => {
                let Some(mut ws) = self.selected_settings_workspace() else {
                    return Vec::new();
                };
                match parse_work_hours(&text) {
                    Ok(hours) => {
                        ws.work_hours = hours;
                        self.workspace_request(WorkspaceOp::Update(Box::new(ws)), now)
                    }
                    Err(err) => {
                        self.push_toast(ToastLevel::Error, format!("Work hours: {err}"), now);
                        self.home.settings.input = Some(input);
                        Vec::new()
                    }
                }
            }
        }
    }

    fn apply_layout_preset(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(preset) = presets().into_iter().nth(self.home.settings.preset_row) else {
            return Vec::new();
        };
        let result = match &self.home.paths.home_file {
            None => Err("no home.toml path configured".to_owned()),
            Some(path) => {
                if path.exists() {
                    let backup = path.with_extension("toml.bak");
                    std::fs::copy(path, &backup)
                        .map_err(|e| format!("cannot back up home.toml: {e}"))
                        .and_then(|_| {
                            persist::update_file(path, |t| persist::replace_pages(t, &preset.home))
                        })
                } else {
                    persist::render_home(&preset.home).and_then(|t| persist::atomic_write(path, &t))
                }
            }
        };
        self.config.home = preset.home.clone();
        self.home_page_idx = 0;
        self.home.focused = 0;
        self.home.expanded = false;
        self.apply_page_context();
        match result {
            Ok(()) => {
                self.home.file_status = crate::home::HomeFileStatus::Loaded;
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "Applied layout preset {} (backup: home.toml.bak)",
                        preset.name
                    ),
                    now,
                );
            }
            Err(err) => self.push_toast(
                ToastLevel::Error,
                format!(
                    "Preset {} applied for this session only: {err}",
                    preset.name
                ),
                now,
            ),
        }
        self.dirty = true;
        vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
    }

    /// Rows the Settings `/` search runs over: the list the current tab (or the workspace
    /// field editor) shows, in display order.
    fn settings_search_items(&self) -> Vec<String> {
        let st = &self.home.settings;
        match st.tab {
            SettingsTab::Appearance => APPEARANCE_ROWS.iter().map(|s| (*s).to_owned()).collect(),
            SettingsTab::Workspaces if st.ws_field.is_some() => {
                WORKSPACE_FIELDS.iter().map(|s| (*s).to_owned()).collect()
            }
            SettingsTab::Workspaces => self
                .settings_workspaces()
                .iter()
                .map(|w| format!("{} {}", self.display_text(&w.name), w.slug))
                .collect(),
            SettingsTab::HomeLayout => presets()
                .iter()
                .map(|p| format!("{} {}", p.name, p.description))
                .collect(),
            SettingsTab::Sync => self
                .sync_rows()
                .iter()
                .map(|r| self.sync_row_search_text(r))
                .collect(),
            SettingsTab::Ai => Vec::new(),
        }
    }

    /// `/` search, `n` / `N`, `esc` on the Settings list panes. Matches are recomputed against
    /// the rows on screen before every key, so a stale index (list reloaded, tab or field
    /// editor changed elsewhere) can never select a row that does not exist.
    fn settings_search_key(&mut self, key: KeyEvent) -> Option<Vec<EffectCmd>> {
        let items = self.settings_search_items();
        let search = &mut self.home.settings.search;
        search.refresh_matches(&items);
        let SearchKeyOutcome::Consumed { jump_to } = search.handle_key(key, || &items) else {
            return None;
        };
        if let Some(idx) = jump_to.filter(|i| *i < items.len()) {
            let st = &mut self.home.settings;
            match st.tab {
                SettingsTab::Appearance => st.appearance_row = idx,
                SettingsTab::Workspaces if st.ws_field.is_some() => st.ws_field = Some(idx),
                SettingsTab::Workspaces => self.settings_select_row(idx),
                SettingsTab::HomeLayout => st.preset_row = idx,
                SettingsTab::Sync => {
                    self.sync.row = idx;
                    self.sync.inspect = false;
                }
                SettingsTab::Ai => {}
            }
        }
        Some(Vec::new())
    }

    fn settings_switch_tab(&mut self, delta: isize) {
        let n = SettingsTab::ALL.len() as isize;
        let idx = (self.home.settings.tab.index() as isize + delta).rem_euclid(n) as usize;
        self.home.settings.tab = SettingsTab::ALL[idx];
        self.home.settings.ws_field = None;
        // B6: a query and its row indices belong to the tab they were typed on.
        self.home.settings.search.clear();
        self.home.settings.confirm_delete = false;
        self.home.settings.confirm_preset = false;
    }

    /// Settings screen keys; `None` lets global bindings (screens, quit, help...) run.
    pub(crate) fn settings_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        // Text input captures every key (including `ctrl-u` to clear).
        if let Some(mut input) = self.home.settings.input.take() {
            self.dirty = true;
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => return Some(self.submit_settings_input(input, now)),
                KeyCode::Char('u')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    input.buffer.clear();
                    input.select_all = false;
                    self.home.settings.input = Some(input);
                }
                KeyCode::Backspace => {
                    if input.select_all {
                        input.buffer.clear();
                        input.select_all = false;
                    } else {
                        input.buffer.pop();
                    }
                    self.home.settings.input = Some(input);
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {
                    input.select_all = false;
                    self.home.settings.input = Some(input);
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if input.select_all {
                        input.buffer.clear();
                        input.select_all = false;
                    }
                    if input.buffer.chars().count() < 64 {
                        input.buffer.push(c);
                    }
                    self.home.settings.input = Some(input);
                }
                _ => self.home.settings.input = Some(input),
            }
            return Some(Vec::new());
        }
        // The AI tab has nothing to search: `/` and the bound filter key do nothing there
        // instead of opening the task filter over Settings.
        if self.home.settings.tab == SettingsTab::Ai
            && self.keymap.matches_action(
                crate::keymap::KeyScope::Global,
                crate::keymap::Action::Filter,
                key,
            )
        {
            return Some(Vec::new());
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        self.dirty = true;
        let st = &mut self.home.settings;
        if st.confirm_delete {
            st.confirm_delete = false;
            if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                let Some(ws) = self.selected_settings_workspace() else {
                    return Some(Vec::new());
                };
                let tasks = self
                    .tasks
                    .iter()
                    .filter(|t| t.workspace_id == ws.id && !t.is_deleted())
                    .count();
                let children = self.workspaces.iter().any(|w| w.parent_id == Some(ws.id));
                if tasks > 0 || children {
                    self.push_toast(
                        ToastLevel::Warn,
                        format!(
                            "{} still has {tasks} task(s){}; move them first",
                            ws.name,
                            if children {
                                " and child workspaces"
                            } else {
                                ""
                            }
                        ),
                        now,
                    );
                    return Some(Vec::new());
                }
                return Some(self.workspace_request(
                    WorkspaceOp::Delete {
                        id: ws.id,
                        name: ws.name,
                    },
                    now,
                ));
            }
            return Some(Vec::new());
        }
        if st.confirm_preset {
            st.confirm_preset = false;
            if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                return Some(self.apply_layout_preset(now));
            }
            return Some(Vec::new());
        }

        if st.tab != SettingsTab::Ai {
            if let Some(cmds) = self.settings_search_key(key) {
                return Some(cmds);
            }
        } else {
            // The AI tab is a status panel with single-key actions, not a list pane.
            self.home.settings.search.clear();
            if key.code == KeyCode::Char('/') {
                return Some(Vec::new());
            }
        }
        let st = &mut self.home.settings;

        // Tab switching (not while editing workspace fields).
        if st.ws_field.is_none() {
            match key.code {
                KeyCode::Char('[') | KeyCode::Char('h') | KeyCode::Left => {
                    self.settings_switch_tab(-1);
                    return Some(Vec::new());
                }
                KeyCode::Char(']') | KeyCode::Char('l') | KeyCode::Right => {
                    self.settings_switch_tab(1);
                    return Some(Vec::new());
                }
                _ => {}
            }
        }

        if st.tab == SettingsTab::Sync {
            return self.sync_panel_key(key, now);
        }
        if st.tab == SettingsTab::Ai {
            return self.ai_panel_key(key, now);
        }
        let ws_count = self.settings_workspaces().len();
        let st = &mut self.home.settings;
        let down = matches!(key.code, KeyCode::Char('j') | KeyCode::Down);
        let up = matches!(key.code, KeyCode::Char('k') | KeyCode::Up);
        let activate = matches!(key.code, KeyCode::Enter | KeyCode::Char(' '));
        match st.tab {
            SettingsTab::Appearance => {
                if down {
                    st.appearance_row = (st.appearance_row + 1).min(APPEARANCE_ROWS.len() - 1);
                } else if up {
                    st.appearance_row = st.appearance_row.saturating_sub(1);
                } else if activate {
                    return Some(self.appearance_activate(now));
                } else {
                    return None;
                }
                Some(Vec::new())
            }
            SettingsTab::Workspaces => {
                if let Some(field) = st.ws_field {
                    if down {
                        st.ws_field = Some((field + 1).min(WORKSPACE_FIELDS.len() - 1));
                    } else if up {
                        st.ws_field = Some(field.saturating_sub(1));
                    } else if activate {
                        return Some(self.workspace_field_activate(field, now));
                    } else if matches!(key.code, KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left)
                    {
                        st.ws_field = None;
                        st.search.clear();
                    } else {
                        return None;
                    }
                    return Some(Vec::new());
                }
                let row = st.ws_row;
                match key.code {
                    _ if down => self.settings_select_row(row + 1),
                    _ if up => self.settings_select_row(row.saturating_sub(1)),
                    KeyCode::Enter => {
                        if ws_count > 0 {
                            st.ws_field = Some(0);
                            st.search.clear();
                        }
                    }
                    KeyCode::Char('a') => {
                        st.input = Some(TextInput {
                            purpose: InputPurpose::NewWorkspace,
                            buffer: String::new(),
                            select_all: false,
                        });
                    }
                    KeyCode::Char('r') => {
                        if let Some(ws) = self.selected_settings_workspace() {
                            self.home.settings.input = Some(TextInput {
                                purpose: InputPurpose::RenameWorkspace,
                                select_all: !ws.name.is_empty(),
                                buffer: ws.name,
                            });
                        }
                    }
                    KeyCode::Char('#') => {
                        if ws_count > 0 {
                            st.confirm_delete = true;
                        }
                    }
                    _ => return None,
                }
                Some(Vec::new())
            }
            SettingsTab::Sync | SettingsTab::Ai => None,
            SettingsTab::HomeLayout => {
                let n = presets().len();
                if down {
                    st.preset_row = (st.preset_row + 1).min(n - 1);
                } else if up {
                    st.preset_row = st.preset_row.saturating_sub(1);
                } else if activate {
                    st.confirm_preset = true;
                } else if key.code == KeyCode::Char('e') {
                    let cmds = self.navigate_to(Screen::Home);
                    let mut out = cmds;
                    out.extend(self.open_layout_editor(now));
                    return Some(out);
                } else {
                    return None;
                }
                Some(Vec::new())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_names() {
        assert_eq!(slugify("Acme Corp"), "acme-corp");
        assert_eq!(slugify("  R&D -- Lab!! "), "r-d-lab");
        assert_eq!(slugify("???"), "workspace");
    }

    #[test]
    fn work_hours_parse_and_label() {
        let h = parse_work_hours("09:00-17:30").unwrap().unwrap();
        assert_eq!(h.days.len(), 5);
        assert_eq!(h.days[&Weekday::Mon].daily_focus_cap_min, 510);
        assert_eq!(work_hours_label(Some(&h)), "Mon-Fri 09:00-17:30");
        assert_eq!(parse_work_hours("").unwrap(), None);
        assert_eq!(work_hours_label(None), "inherit");
        assert!(parse_work_hours("17:00-09:00").is_err());
        assert!(parse_work_hours("nine to five").is_err());
        assert!(parse_work_hours("25:00-26:00").is_err());
    }

    /// A 7-day schedule reads `Daily`, other day sets name their days, never
    /// `custom`.
    #[test]
    fn r1_4_work_hours_label_names_the_days() {
        let window = TimeWindow {
            start: Time::constant(18, 30, 0, 0),
            end: Time::constant(21, 30, 0, 0),
        };
        let with = |days: &[Weekday]| WorkHours {
            days: days
                .iter()
                .map(|d| {
                    (
                        *d,
                        DaySchedule {
                            windows: vec![window],
                            daily_focus_cap_min: 180,
                        },
                    )
                })
                .collect(),
        };
        use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
        let all = [Mon, Tue, Wed, Thu, Fri, Sat, Sun];
        assert_eq!(work_hours_label(Some(&with(&all))), "Daily 18:30-21:30");
        assert_eq!(
            work_hours_label(Some(&with(&[Mon, Tue, Wed, Thu, Fri]))),
            "Mon-Fri 18:30-21:30"
        );
        assert_eq!(
            work_hours_label(Some(&with(&[Tue, Wed, Thu, Fri, Sat]))),
            "Tue-Sat 18:30-21:30",
            "five days that are not Mon-Fri"
        );
        assert_eq!(
            work_hours_label(Some(&with(&[Sat, Sun]))),
            "Sat-Sun 18:30-21:30"
        );
        assert_eq!(
            work_hours_label(Some(&with(&[Mon, Wed, Fri]))),
            "Mon,Wed,Fri 18:30-21:30"
        );
        assert_eq!(work_hours_label(Some(&with(&[Wed]))), "Wed 18:30-21:30");
        assert_eq!(
            work_hours_label(Some(&WorkHours::default_personal())),
            "Daily 18:30-21:30",
            "the personal kind default"
        );
    }

    #[test]
    fn b21_settings_ctrl_u_prefilled_rename_and_invalid_work_hours() {
        let now = Instant::now();
        let mut model = crate::model::Model::new(
            muster_core::MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            now,
        );
        let ws = muster_core::Workspace::new(
            "Side Gig",
            "side-gig",
            WorkspaceKind::Personal,
            None,
            model.now_timestamp(),
        )
        .unwrap();
        let ws_id = ws.id;
        model.workspaces = vec![ws];
        model.screen = crate::model::Screen::Settings;
        model.home.settings.tab = SettingsTab::Workspaces;
        model.home.settings.ws_selected = Some(ws_id);

        let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);

        // 1. `r` opens prefilled rename; `ctrl-u` clears it.
        model.update(crate::model::Message::Key(key('r')), now);
        assert_eq!(
            model
                .home
                .settings
                .input
                .as_ref()
                .map(|i| i.buffer.as_str()),
            Some("Side Gig")
        );
        model.update(crate::model::Message::Key(ctrl_u), now);
        assert_eq!(
            model
                .home
                .settings
                .input
                .as_ref()
                .map(|i| i.buffer.as_str()),
            Some("")
        );
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // 2. `r` opens prefilled rename; typing replaces "Side Gig" instead of appending.
        model.update(crate::model::Message::Key(key('r')), now);
        for c in "Side Hustle".chars() {
            model.update(crate::model::Message::Key(key(c)), now);
        }
        assert_eq!(
            model
                .home
                .settings
                .input
                .as_ref()
                .map(|i| i.buffer.as_str()),
            Some("Side Hustle")
        );
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // 3. Invalid work-hours keeps the prompt open with the input and error toast.
        model.home.settings.ws_field = Some(3);
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        for c in "bad".chars() {
            model.update(crate::model::Message::Key(key(c)), now);
        }
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(
            model.home.settings.input.is_some(),
            "work-hours prompt closed on invalid input"
        );
        assert_eq!(
            model
                .home
                .settings
                .input
                .as_ref()
                .map(|i| i.buffer.as_str()),
            Some("bad")
        );
        assert!(
            model
                .toasts
                .iter()
                .any(|t| t.level == ToastLevel::Error && t.message.contains("Work hours"))
        );
        // Subsequent key still goes into the input instead of firing shortcuts.
        model.update(crate::model::Message::Key(key('x')), now);
        assert_eq!(
            model
                .home
                .settings
                .input
                .as_ref()
                .map(|i| i.buffer.as_str()),
            Some("badx")
        );
    }

    fn settings_model_with_workspaces(n: usize) -> (crate::model::Model, Instant) {
        let now = Instant::now();
        let mut model = crate::model::Model::new(
            muster_core::MusterConfig::default(),
            None,
            crate::theme::ColorCapability::TrueColor,
            now,
        );
        let ts = model.now_timestamp();
        model.workspaces = (0..n)
            .map(|i| {
                muster_core::Workspace::new(
                    format!("ws-{i:02}"),
                    format!("ws-{i:02}"),
                    WorkspaceKind::Company,
                    None,
                    ts,
                )
                .unwrap()
            })
            .collect();
        model.screen = crate::model::Screen::Settings;
        model.home.settings.tab = SettingsTab::Workspaces;
        (model, now)
    }

    fn press(model: &mut crate::model::Model, code: KeyCode, now: Instant) {
        model.update(
            crate::model::Message::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            now,
        );
    }

    fn search(model: &mut crate::model::Model, query: &str, now: Instant) {
        press(model, KeyCode::Char('/'), now);
        for c in query.chars() {
            press(model, KeyCode::Char(c), now);
        }
        press(model, KeyCode::Enter, now);
    }

    /// AC-S1: switching tab clears the search; `n` afterwards never selects a row index that
    /// came from the previous tab's list.
    #[test]
    fn b6_settings_search_cleared_on_tab_switch() {
        let (mut model, now) = settings_model_with_workspaces(14);
        search(&mut model, "ws-1", now);
        assert_eq!(model.home.settings.search.matches, vec![10, 11, 12, 13]);
        press(&mut model, KeyCode::Char(']'), now);
        assert_eq!(model.home.settings.tab, SettingsTab::HomeLayout);
        assert!(
            !model.home.settings.search.is_visible(),
            "search survived tab switch"
        );
        let before = model.home.settings.preset_row;
        press(&mut model, KeyCode::Char('n'), now);
        assert_eq!(model.home.settings.preset_row, before);
        assert!(model.home.settings.preset_row < presets().len());
    }

    /// AC-S1: entering and leaving the workspace field editor clears the search, so `n`
    /// never jumps to a field index taken from the workspace list (or the reverse).
    #[test]
    fn b6_settings_search_cleared_on_ws_field_enter_and_leave() {
        let (mut model, now) = settings_model_with_workspaces(14);
        search(&mut model, "ws-11", now);
        assert_eq!(model.home.settings.ws_row, 11);
        press(&mut model, KeyCode::Enter, now);
        assert_eq!(model.home.settings.ws_field, Some(0));
        assert!(!model.home.settings.search.is_visible());
        press(&mut model, KeyCode::Char('n'), now);
        assert_eq!(model.home.settings.ws_field, Some(0));

        // Search the field list, then leave the editor: the field query is gone.
        search(&mut model, "hours", now);
        assert_eq!(model.home.settings.ws_field, Some(3));
        press(&mut model, KeyCode::Esc, now); // clears the search
        press(&mut model, KeyCode::Esc, now); // leaves the field editor
        assert_eq!(model.home.settings.ws_field, None);
        search(&mut model, "kind", now);
        press(&mut model, KeyCode::Esc, now);
        press(&mut model, KeyCode::Enter, now);
        press(&mut model, KeyCode::Char('h'), now);
        assert_eq!(model.home.settings.ws_field, None);
        assert!(!model.home.settings.search.is_visible());
    }

    /// AC-S1: a workspace reload that shrinks the list never lets `n` select a missing row.
    #[test]
    fn b6_settings_n_stays_in_range_after_list_shrinks() {
        let (mut model, now) = settings_model_with_workspaces(14);
        search(&mut model, "ws-0", now);
        for _ in 0..5 {
            press(&mut model, KeyCode::Char('n'), now);
        }
        assert_eq!(model.home.settings.ws_row, 5);
        model.workspaces.truncate(3);
        press(&mut model, KeyCode::Char('n'), now);
        assert!(
            model.home.settings.ws_row < 3,
            "row {}",
            model.home.settings.ws_row
        );
        assert!(model.home.settings.search.matches.iter().all(|m| *m < 3));
    }

    /// AC-S2: the Sync tab's outbox / conflict list takes `/`, `n` / `N` and `esc`.
    #[test]
    fn b6_settings_sync_tab_search() {
        let (mut model, now) = settings_model_with_workspaces(1);
        let ts = model.now_timestamp();
        model.sync.health.ops = (0..14)
            .map(|i| muster_store::OutboxOp {
                id: format!("op-{i}"),
                provider: if i % 6 == 5 { "jira" } else { "github" }.to_owned(),
                account_id: None,
                entity_type: "task".to_owned(),
                entity_id: format!("entity-{i}"),
                operation: "update".to_owned(),
                payload_json: "{}".to_owned(),
                status: muster_store::OutboxStatus::Pending,
                attempts: 0,
                retries: 0,
                next_retry_at: None,
                last_error: None,
                created_at: ts,
                updated_at: ts,
            })
            .collect();
        model.home.settings.tab = SettingsTab::Sync;
        search(&mut model, "jira", now);
        assert_eq!(model.sync.row, 5);
        press(&mut model, KeyCode::Char('n'), now);
        assert_eq!(model.sync.row, 11);
        model.update(
            crate::model::Message::Key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)),
            now,
        );
        assert_eq!(model.sync.row, 5);
        press(&mut model, KeyCode::Esc, now);
        assert!(!model.home.settings.search.is_visible());
        assert_eq!(model.home.settings.tab, SettingsTab::Sync);
    }
}
