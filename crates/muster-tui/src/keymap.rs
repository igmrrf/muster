//! 4-layer scoped keymap dispatch engine (`Modal -> Focused Pane -> Screen -> Global`),
//! `keys.toml` overrides/unbinding, same-scope collision validation with default fallback,
//! and 300ms which-key continuation lookup (SPEC §12.4).

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::KeysConfig;

/// Prefix keys that trigger a 300ms which-key popup when active in scope (§12.3).
pub const WHICH_KEY_PREFIXES: [char; 5] = ['g', 'p', 's', 'z', '!'];

/// Scoped keymap tables matching `keys.toml` (§12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KeyScope {
    Global,
    Lists,
    Today,
    Calendar,
    Home,
    Feeds,
    Proposal,
    Triage,
    LayoutEditor,
}

impl KeyScope {
    /// Canonical TOML table name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Lists => "lists",
            Self::Today => "today",
            Self::Calendar => "calendar",
            Self::Home => "home",
            Self::Feeds => "feeds",
            Self::Proposal => "proposal",
            Self::Triage => "triage",
            Self::LayoutEditor => "layout_editor",
        }
    }
}

/// Active 4-layer dispatch context (checked strictly from highest to lowest precedence).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchContext {
    pub modal: Option<KeyScope>,
    pub focused_pane: Option<KeyScope>,
    pub screen: Option<KeyScope>,
}

impl DispatchContext {
    /// Ordered list of active scopes from highest precedence to lowest (`Global`).
    #[must_use]
    pub fn ordered_scopes(self) -> Vec<KeyScope> {
        let mut out = Vec::with_capacity(4);
        for scope in [self.modal, self.focused_pane, self.screen]
            .into_iter()
            .flatten()
        {
            if !out.contains(&scope) {
                out.push(scope);
            }
        }
        if !out.contains(&KeyScope::Global) {
            out.push(KeyScope::Global);
        }
        out
    }
}

/// Normalized single keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyStroke {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyStroke {
    #[must_use]
    pub const fn char(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::NONE,
        }
    }

    #[must_use]
    pub const fn ctrl(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::CONTROL,
        }
    }

    #[must_use]
    pub const fn key(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[must_use]
    pub fn from_event(event: KeyEvent) -> Self {
        // Normalize uppercase ASCII chars so `Shift+Q` and `Char('Q')` match consistently.
        let mut modifiers = event.modifiers;
        if let KeyCode::Char(c) = event.code
            && !modifiers.contains(KeyModifiers::CONTROL)
            && !modifiers.contains(KeyModifiers::ALT)
            && (c.is_ascii_uppercase() || !c.is_ascii_alphabetic())
        {
            modifiers.remove(KeyModifiers::SHIFT);
        }
        // crossterm reports shift-tab as `BackTab` + `SHIFT`; the shift is implied by the code, so
        // the stroke matches the `shift-tab` binding (`KeyStroke::key(BackTab)`).
        if event.code == KeyCode::BackTab {
            modifiers.remove(KeyModifiers::SHIFT);
        }
        Self {
            code: event.code,
            modifiers,
        }
    }
}

impl fmt::Display for KeyStroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            f.write_str("ctrl-")?;
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            f.write_str("alt-")?;
        }
        if self.modifiers.contains(KeyModifiers::SHIFT)
            && !matches!(self.code, KeyCode::Char(_) | KeyCode::BackTab)
        {
            f.write_str("shift-")?;
        }
        match self.code {
            KeyCode::Char(' ') => f.write_str("space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Tab => f.write_str("tab"),
            KeyCode::BackTab => f.write_str("shift-tab"),
            KeyCode::Backspace => f.write_str("backspace"),
            KeyCode::Esc => f.write_str("esc"),
            KeyCode::Enter => f.write_str("enter"),
            KeyCode::Up => f.write_str("up"),
            KeyCode::Down => f.write_str("down"),
            KeyCode::Left => f.write_str("left"),
            KeyCode::Right => f.write_str("right"),
            other => write!(f, "{other:?}"),
        }
    }
}

/// Either a single keystroke or a 2-key prefix chord (e.g. `gg`, `gt`, `p3`, `st`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyChord {
    Single(KeyStroke),
    Prefix(char, KeyStroke),
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Single(k) => write!(f, "{k}"),
            Self::Prefix(p, k) => write!(f, "{p}{k}"),
        }
    }
}

/// Parse a `keys.toml` keybinding string into a [`KeyChord`].
#[must_use]
pub fn parse_chord(raw: &str) -> Option<KeyChord> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(stroke) = parse_single_stroke(s) {
        return Some(KeyChord::Single(stroke));
    }

    // Two-character prefix chord like `gg`, `gt`, `gc`, `p0`, `st`, `zt`, `!1`.
    let mut chars = s.chars();
    let first = chars.next()?;
    let rest: String = chars.collect();
    if WHICH_KEY_PREFIXES.contains(&first)
        && let Some(second) = parse_single_stroke(&rest)
    {
        return Some(KeyChord::Prefix(first, second));
    }

    None
}

fn parse_single_stroke(s: &str) -> Option<KeyStroke> {
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("ctrl-") {
        let mut chars = rest.chars();
        let c = chars.next()?;
        if chars.next().is_none() {
            return Some(KeyStroke::ctrl(c));
        }
        return None;
    }
    if let Some(rest) = lower.strip_prefix("alt-") {
        let mut chars = rest.chars();
        let c = chars.next()?;
        if chars.next().is_none() {
            return Some(KeyStroke {
                code: KeyCode::Char(c),
                modifiers: KeyModifiers::ALT,
            });
        }
        return None;
    }
    match lower.as_str() {
        "tab" => return Some(KeyStroke::key(KeyCode::Tab)),
        "shift-tab" | "backtab" => return Some(KeyStroke::key(KeyCode::BackTab)),
        "backspace" | "bs" => return Some(KeyStroke::key(KeyCode::Backspace)),
        "esc" | "escape" => return Some(KeyStroke::key(KeyCode::Esc)),
        "enter" | "cr" | "return" => return Some(KeyStroke::key(KeyCode::Enter)),
        "space" => return Some(KeyStroke::char(' ')),
        "up" => return Some(KeyStroke::key(KeyCode::Up)),
        "down" => return Some(KeyStroke::key(KeyCode::Down)),
        "left" => return Some(KeyStroke::key(KeyCode::Left)),
        "right" => return Some(KeyStroke::key(KeyCode::Right)),
        _ => {}
    }

    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_none() {
        return Some(KeyStroke::char(c));
    }
    None
}

/// Logical actions dispatched by the keymap engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    // Global
    ScreenHome,
    ScreenToday,
    ScreenInbox,
    ScreenTasks,
    ScreenCalendar,
    ScreenFeeds,
    ScreenReview,
    ScreenSettings,
    CyclePaneNext,
    CyclePanePrev,
    ToggleRail,
    OpenCommandPalette,
    QuickAdd,
    QuickAddBare,
    Filter,
    OpenHelp,
    OpenContextSwitcher,
    OpenDailyBrief,
    RefreshNow,
    Undo,
    Redo,
    ToggleFocusTimer,
    ToggleScramble,
    HistoryBack,
    CloseOrBack,
    QuitPrompt,
    QuitImmediate,
    Suspend,
    OpenTerminal,
    ToggleTerminalSize,
    GoTop,
    GoToday,
    GoInbox,
    GoProject,
    GoWorkspace,
    GoDate,
    GoReview,
    GoViews,
    // Lists
    MoveDown,
    MoveUp,
    MoveLeft,
    MoveRight,
    MoveBottom,
    OpenDetail,
    MarkDone,
    ToggleTaskTimer,
    EditInline,
    EditExternal,
    SetDue,
    SetScheduled,
    PushDueForward,
    PushDueBack,
    EditTags,
    MoveTask,
    SetCategory,
    SetPriority(u8),
    SetStatusTodo,
    SetStatusNext,
    SetStatusInProgress,
    SetStatusWaiting,
    SetStatusSomeday,
    SetStatusCancelled,
    SnoozeTomorrow,
    SnoozeNextWeek,
    SnoozeNextMonth,
    SnoozeCustom,
    /// Skip the selected recurring occurrence (EXDATE + next instance, §6.7).
    SkipOccurrence,
    FoldToggle,
    FoldOpen,
    FoldClose,
    VisualSelect,
    VisualSelectAll,
    ReorderDown,
    ReorderUp,
    BoardLeft,
    BoardRight,
    CycleLayout,
    YankTask,
    OpenExternalUrl,
    DeleteTask,
    ToggleTrash,
    GroupBy,
    ShowUrgencyInfo,
    AiBreakdown,
    ShellShortcut(u8),
    // Today
    PrevDay,
    NextDay,
    JumpToday,
    ScheduleNextSlot,
    RunPlanner,
    // Calendar
    PrevPeriod,
    NextPeriod,
    CycleCalendarView,
    NewCalendarItem,
    MoveBlock,
    ResizeBlockGrow,
    ResizeBlockShrink,
    /// Select the next block among overlapping blocks under the Calendar cursor.
    CycleOverlap,
    // Home
    PrevHomePage,
    NextHomePage,
    EditHomeLayout,
    RefreshWidget,
    SaveReadLater,
    ItemToTask,
    // Feeds
    OpenComments,
    MuteFeed,
    FeedToggleSort,
    // Proposal (modal)
    ProposalAcceptAll,
    ProposalRejectSelected,
    ProposalReroll,
    ProposalToggleSpan,
    // Triage (modal)
    TriageTodo,
    TriageNext,
    TriageSomeday,
    TriageSkip,
    EnterTriage,
    // Layout editor (modal)
    LayoutAddWidget,
    LayoutRemoveWidget,
    LayoutResizeLeft,
    LayoutResizeDown,
    LayoutResizeUp,
    LayoutResizeRight,
}

/// Startup validation warning produced when parsing `keys.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapWarning {
    pub scope: KeyScope,
    pub message: String,
}

/// Entry shown in the 300ms which-key popup or Help overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingEntry {
    pub scope: KeyScope,
    pub action_name: &'static str,
    pub description: &'static str,
    pub chord: KeyChord,
    pub action: Action,
}

/// Logical group of keybindings for the `?` Help overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSection {
    pub title: String,
    pub entries: Vec<HelpEntry>,
}

/// Single row in a [`HelpSection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    pub key: String,
    pub description: &'static str,
}

/// Fixed keys inside the command palette (B6). The typed query is the palette's in-pane
/// filter (no separate `/` search and no `n` / `N`: it is a text input); a leading `/`
/// switches to global FTS search.
fn palette_help_section() -> HelpSection {
    let entry = |key: &str, description: &'static str| HelpEntry {
        key: key.to_owned(),
        description,
    };
    HelpSection {
        title: "Command Palette".to_owned(),
        entries: vec![
            entry("type", "Filter results (the query is the in-pane search)"),
            entry("/words", "Global FTS search: tasks, events, feed items"),
            entry("?question", "Ask Muster (enter sends)"),
            entry("Down / ctrl-n", "Next result"),
            entry("Up / ctrl-p", "Previous result"),
            entry("ctrl-u", "Clear the query"),
            entry("Enter", "Run the selected result"),
            entry("Esc", "Close the palette"),
        ],
    }
}

/// Result of feeding a single [`KeyEvent`] into the keymap resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Matched a concrete action at the given scope.
    Action(Action, KeyScope),
    /// Entered a prefix wait state (`g`, `p`, `s`, `z`, `!`); show which-key after 300ms.
    Prefix(char),
    /// Key was not bound in any active scope.
    Unmatched,
}

#[derive(Debug, Clone)]
struct ActionSpec {
    scope: KeyScope,
    name: &'static str,
    description: &'static str,
    action: Action,
    /// Primary binding (remappable via `keys.toml`).
    default_primary: KeyChord,
    /// Secondary aliases (e.g. arrow keys or `:` alongside `ctrl-k`) kept active unless overridden.
    default_aliases: Vec<KeyChord>,
}

/// Compiled 4-layer keymap.
#[derive(Debug, Clone)]
pub struct Keymap {
    /// Active bindings per scope: `chord -> (action, action_name, description)`.
    bindings: HashMap<KeyScope, HashMap<KeyChord, (Action, &'static str, &'static str)>>,
    /// Primary active chord per `(scope, action)` for hints and Help display.
    primary_chords: HashMap<(KeyScope, Action), KeyChord>,
    /// Startup warnings from `keys.toml` collisions or invalid entries.
    warnings: Vec<KeymapWarning>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::from_config(&KeysConfig::default())
    }
}

impl Keymap {
    /// Build a compiled keymap from `keys.toml`, applying overrides/unbinds and falling back to
    /// defaults on same-scope collisions (recording warnings for toast display).
    #[must_use]
    pub fn from_config(config: &KeysConfig) -> Self {
        let specs = default_action_specs();
        let mut warnings = Vec::new();
        let mut primary_chords = HashMap::new();

        let scope_overrides: [(KeyScope, &BTreeMap<String, String>); 9] = [
            (KeyScope::Global, &config.global),
            (KeyScope::Lists, &config.lists),
            (KeyScope::Today, &config.today),
            (KeyScope::Calendar, &config.calendar),
            (KeyScope::Home, &config.home),
            (KeyScope::Feeds, &config.feeds),
            (KeyScope::Proposal, &config.proposal),
            (KeyScope::Triage, &config.triage),
            (KeyScope::LayoutEditor, &config.layout_editor),
        ];

        let mut bindings: HashMap<
            KeyScope,
            HashMap<KeyChord, (Action, &'static str, &'static str)>,
        > = HashMap::new();

        for (scope, overrides) in scope_overrides {
            let scope_specs: Vec<&ActionSpec> = specs.iter().filter(|s| s.scope == scope).collect();

            // Check for unknown action names in user overrides.
            for action_name in overrides.keys() {
                if !scope_specs.iter().any(|s| s.name == action_name) {
                    warnings.push(KeymapWarning {
                        scope,
                        message: format!(
                            "keys.toml [{}]: unknown action `{action_name}` ignored",
                            scope.as_str()
                        ),
                    });
                }
            }

            // Compute desired bindings for every action in this scope.
            // Each action produces `Vec<KeyChord>` (empty if unbound via `""`).
            let mut desired: Vec<(&ActionSpec, Vec<KeyChord>, bool)> = Vec::new();
            for spec in &scope_specs {
                if let Some(raw) = overrides.get(spec.name) {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        // Explicitly unbound.
                        desired.push((spec, Vec::new(), true));
                    } else if let Some(chord) = parse_chord(trimmed) {
                        desired.push((spec, vec![chord], true));
                    } else {
                        warnings.push(KeymapWarning {
                            scope,
                            message: format!(
                                "keys.toml [{}]: invalid key `{trimmed}` for `{}` - using default `{}`",
                                scope.as_str(),
                                spec.name,
                                spec.default_primary
                            ),
                        });
                        let mut def = vec![spec.default_primary];
                        def.extend_from_slice(&spec.default_aliases);
                        desired.push((spec, def, false));
                    }
                } else {
                    let mut def = vec![spec.default_primary];
                    def.extend_from_slice(&spec.default_aliases);
                    desired.push((spec, def, false));
                }
            }

            // Detect same-scope collisions among desired chords.
            let mut chord_owners: HashMap<KeyChord, Vec<&'static str>> = HashMap::new();
            for (spec, chords, _) in &desired {
                for chord in chords {
                    chord_owners.entry(*chord).or_default().push(spec.name);
                }
            }

            let mut collided_actions: Vec<&'static str> = Vec::new();
            let mut collision_list: Vec<(String, Vec<&'static str>)> = chord_owners
                .into_iter()
                .filter(|(_, owners)| owners.len() > 1)
                .map(|(chord, owners)| (chord.to_string(), owners))
                .collect();
            collision_list.sort_by(|a, b| a.0.cmp(&b.0));

            for (chord_str, owners) in &collision_list {
                warnings.push(KeymapWarning {
                    scope,
                    message: format!(
                        "Key collision in [{}] on `{chord_str}` ({}) - falling back to defaults",
                        scope.as_str(),
                        owners.join(", ")
                    ),
                });
                for owner in owners {
                    if !collided_actions.contains(owner) {
                        collided_actions.push(owner);
                    }
                }
            }

            // Build final scope map: collided actions revert to defaults; non-collided keep desired.
            let mut scope_map = HashMap::new();
            for (spec, chords, _) in desired {
                let effective_chords = if collided_actions.contains(&spec.name) {
                    let mut def = vec![spec.default_primary];
                    def.extend_from_slice(&spec.default_aliases);
                    def
                } else {
                    chords
                };
                if let Some(&first) = effective_chords.first() {
                    primary_chords.insert((scope, spec.action), first);
                }
                for chord in effective_chords {
                    scope_map.insert(chord, (spec.action, spec.name, spec.description));
                }
            }

            bindings.insert(scope, scope_map);
        }

        Self {
            bindings,
            primary_chords,
            warnings,
        }
    }

    /// Startup warnings (same-scope collisions, invalid keys, unknown actions).
    #[must_use]
    pub fn warnings(&self) -> &[KeymapWarning] {
        &self.warnings
    }

    /// Resolve a key event given an optional pending prefix and the active 4-layer context.
    #[must_use]
    pub fn dispatch(
        &self,
        ctx: DispatchContext,
        pending_prefix: Option<char>,
        event: KeyEvent,
    ) -> DispatchOutcome {
        let stroke = KeyStroke::from_event(event);
        let scopes = ctx.ordered_scopes();

        if let Some(prefix) = pending_prefix {
            let chord = KeyChord::Prefix(prefix, stroke);
            for scope in scopes {
                if let Some((action, _, _)) = self.bindings.get(&scope).and_then(|m| m.get(&chord))
                {
                    return DispatchOutcome::Action(*action, scope);
                }
            }
            return DispatchOutcome::Unmatched;
        }

        let single = KeyChord::Single(stroke);
        for scope in &scopes {
            if let Some(map) = self.bindings.get(scope) {
                if let Some((action, _, _)) = map.get(&single) {
                    return DispatchOutcome::Action(*action, *scope);
                }
                if let KeyCode::Char(c) = stroke.code
                    && stroke.modifiers.is_empty()
                    && WHICH_KEY_PREFIXES.contains(&c)
                    && map
                        .keys()
                        .any(|chord| matches!(chord, KeyChord::Prefix(p, _) if *p == c))
                {
                    return DispatchOutcome::Prefix(c);
                }
            }
        }

        DispatchOutcome::Unmatched
    }

    /// Return all active continuations for `prefix` in the given [`DispatchContext`] (for the 300ms which-key popup).
    #[must_use]
    pub fn which_key_entries(&self, ctx: DispatchContext, prefix: char) -> Vec<BindingEntry> {
        let mut seen_chords: HashMap<KeyChord, BindingEntry> = HashMap::new();
        for scope in ctx.ordered_scopes() {
            if let Some(map) = self.bindings.get(&scope) {
                for (chord, (action, action_name, description)) in map {
                    if let KeyChord::Prefix(p, _) = chord
                        && *p == prefix
                    {
                        seen_chords.entry(*chord).or_insert(BindingEntry {
                            scope,
                            action_name,
                            description,
                            chord: *chord,
                            action: *action,
                        });
                    }
                }
            }
        }
        let mut out: Vec<BindingEntry> = seen_chords.into_values().collect();
        out.sort_by_key(|a| a.chord.to_string());
        out
    }

    /// Return all bindings for a specific scope (used by the `?` Help overlay).
    #[must_use]
    pub fn bindings_for_scope(&self, scope: KeyScope) -> Vec<BindingEntry> {
        let Some(map) = self.bindings.get(&scope) else {
            return Vec::new();
        };
        let mut out: Vec<BindingEntry> = map
            .iter()
            .map(|(chord, (action, action_name, description))| BindingEntry {
                scope,
                action_name,
                description,
                chord: *chord,
                action: *action,
            })
            .collect();
        out.sort_by_key(|a| a.chord.to_string());
        out
    }

    /// Return the primary active [`KeyChord`] bound to `action` in `scope`, if any.
    #[must_use]
    pub fn chord_for_action(&self, scope: KeyScope, action: Action) -> Option<KeyChord> {
        self.primary_chords.get(&(scope, action)).copied()
    }

    /// Return `true` if `event` matches any active single-key binding for `action` in `scope`.
    #[must_use]
    pub fn matches_action(&self, scope: KeyScope, action: Action, event: KeyEvent) -> bool {
        let stroke = KeyStroke::from_event(event);
        self.bindings
            .get(&scope)
            .and_then(|map| map.get(&KeyChord::Single(stroke)))
            .is_some_and(|(bound, _, _)| *bound == action)
    }

    /// Return `true` if a two-key binding for `action` in `scope` starts with `prefix`.
    #[must_use]
    pub fn has_prefix_binding(&self, scope: KeyScope, action: Action, prefix: char) -> bool {
        self.bindings.get(&scope).is_some_and(|map| {
            map.iter().any(|(chord, (bound, _, _))| {
                *bound == action && matches!(chord, KeyChord::Prefix(p, _) if *p == prefix)
            })
        })
    }

    /// Grouped sections for the `?` Help overlay, ordered with the active screen first.
    #[must_use]
    pub fn help_sections(&self, screen: crate::model::Screen) -> Vec<HelpSection> {
        use crate::model::Screen;

        let specs = default_action_specs();
        let scope_section = |scope: KeyScope, title: &str, extra: Vec<HelpEntry>| -> HelpSection {
            let mut entries: Vec<HelpEntry> = specs
                .iter()
                .filter(|s| s.scope == scope)
                .filter_map(|s| {
                    self.chord_for_action(scope, s.action)
                        .map(|chord| HelpEntry {
                            key: chord.to_string(),
                            description: s.description,
                        })
                })
                .collect();
            entries.extend(extra);
            HelpSection {
                title: title.to_owned(),
                entries,
            }
        };

        let settings_section = || HelpSection {
            title: "Settings".to_owned(),
            entries: vec![
                HelpEntry {
                    key: "h / l / [ / ]".to_owned(),
                    description: "Switch settings tab",
                },
                HelpEntry {
                    key: "j / k".to_owned(),
                    description: "Move selection",
                },
                HelpEntry {
                    key: "Enter / Space".to_owned(),
                    description: "Activate / edit field",
                },
                HelpEntry {
                    key: "a".to_owned(),
                    description: "Add workspace (Workspaces tab)",
                },
                HelpEntry {
                    key: "r".to_owned(),
                    description: "Rename workspace (Workspaces tab)",
                },
                HelpEntry {
                    key: "#".to_owned(),
                    description: "Delete workspace (Workspaces tab)",
                },
                HelpEntry {
                    key: "e".to_owned(),
                    description: "Edit Home layout (Home Layout tab)",
                },
                HelpEntry {
                    key: "Esc".to_owned(),
                    description: "Exit workspace field edit",
                },
            ],
        };

        let feeds_extra = || {
            vec![
                HelpEntry {
                    key: "j / k".to_owned(),
                    description: "Move selection / scroll preview",
                },
                HelpEntry {
                    key: "Tab / Shift+Tab".to_owned(),
                    description: "Cycle Sources / Items / Preview",
                },
            ]
        };

        let mut sections = Vec::new();
        let mut shown_scopes = Vec::new();
        let mut shown_settings = false;

        // 1. Active screen / list pane sections first.
        if screen == Screen::Settings {
            sections.push(settings_section());
            shown_settings = true;
        } else {
            if screen.has_list_pane() {
                sections.push(scope_section(KeyScope::Lists, "Lists", Vec::new()));
                shown_scopes.push(KeyScope::Lists);
            }
            if let Some(scope) = screen.key_scope() {
                let extra = if scope == KeyScope::Feeds {
                    feeds_extra()
                } else {
                    Vec::new()
                };
                sections.push(scope_section(scope, screen.title(), extra));
                shown_scopes.push(scope);
            }
        }

        // 2. Grouped Global sections.
        let global_groups: [(&str, &[Action]); 3] = [
            (
                "Global: Screens & Navigation",
                &[
                    Action::ScreenHome,
                    Action::ScreenToday,
                    Action::ScreenInbox,
                    Action::ScreenTasks,
                    Action::ScreenCalendar,
                    Action::ScreenFeeds,
                    Action::ScreenReview,
                    Action::ScreenSettings,
                    Action::CyclePaneNext,
                    Action::CyclePanePrev,
                    Action::HistoryBack,
                    Action::CloseOrBack,
                    Action::OpenContextSwitcher,
                    Action::GoTop,
                    Action::GoToday,
                    Action::GoInbox,
                    Action::GoProject,
                    Action::GoWorkspace,
                    Action::GoDate,
                    Action::GoReview,
                    Action::GoViews,
                ],
            ),
            (
                "Global: Actions & Editing",
                &[
                    Action::QuickAdd,
                    Action::QuickAddBare,
                    Action::Filter,
                    Action::Undo,
                    Action::Redo,
                    Action::RefreshNow,
                ],
            ),
            (
                "Global: Overlays & Tools",
                &[
                    Action::OpenCommandPalette,
                    Action::OpenHelp,
                    Action::OpenDailyBrief,
                    Action::ToggleRail,
                    Action::ToggleFocusTimer,
                    Action::ToggleScramble,
                    Action::OpenTerminal,
                    Action::ToggleTerminalSize,
                    Action::QuitPrompt,
                    Action::QuitImmediate,
                    Action::Suspend,
                ],
            ),
        ];

        for (title, actions) in global_groups {
            let mut entries = Vec::new();
            for &action in actions {
                if let Some(spec) = specs
                    .iter()
                    .find(|s| s.scope == KeyScope::Global && s.action == action)
                    && let Some(chord) = self.chord_for_action(KeyScope::Global, action)
                {
                    entries.push(HelpEntry {
                        key: chord.to_string(),
                        description: spec.description,
                    });
                }
            }
            if !entries.is_empty() {
                sections.push(HelpSection {
                    title: title.to_owned(),
                    entries,
                });
            }
        }

        sections.push(palette_help_section());

        // 3. Remaining screen sections (so Settings, Feeds, etc. are always discoverable).
        for (scope, title) in [
            (KeyScope::Home, "Home"),
            (KeyScope::Today, "Today"),
            (KeyScope::Calendar, "Calendar"),
            (KeyScope::Feeds, "Feeds"),
            (KeyScope::Lists, "Lists"),
            (KeyScope::Proposal, "Proposal"),
            (KeyScope::Triage, "Triage"),
            (KeyScope::LayoutEditor, "Layout editor"),
        ] {
            if !shown_scopes.contains(&scope) {
                let extra = if scope == KeyScope::Feeds {
                    feeds_extra()
                } else {
                    Vec::new()
                };
                sections.push(scope_section(scope, title, extra));
            }
        }
        if !shown_settings {
            sections.push(settings_section());
        }

        sections
    }

    /// Unwrapped line count of [`Self::help_sections`] when rendered with blank separators.
    #[must_use]
    pub fn help_line_count(&self, screen: crate::model::Screen) -> usize {
        self.help_sections(screen)
            .into_iter()
            .filter(|s| !s.entries.is_empty())
            .map(|s| 1 + s.entries.len() + 1)
            .sum()
    }
}

fn default_action_specs() -> Vec<ActionSpec> {
    use KeyChord::{Prefix, Single};
    use KeyCode as KC;

    vec![
        // ---------------- [global] ----------------
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_home",
            description: "Switch to Home",
            action: Action::ScreenHome,
            default_primary: Single(KeyStroke::char('1')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_today",
            description: "Switch to Today",
            action: Action::ScreenToday,
            default_primary: Single(KeyStroke::char('2')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_inbox",
            description: "Switch to Inbox",
            action: Action::ScreenInbox,
            default_primary: Single(KeyStroke::char('3')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_tasks",
            description: "Switch to Tasks",
            action: Action::ScreenTasks,
            default_primary: Single(KeyStroke::char('4')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_calendar",
            description: "Switch to Calendar",
            action: Action::ScreenCalendar,
            default_primary: Single(KeyStroke::char('5')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_feeds",
            description: "Switch to Feeds",
            action: Action::ScreenFeeds,
            default_primary: Single(KeyStroke::char('6')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "screen_review",
            description: "Switch to Review",
            action: Action::ScreenReview,
            default_primary: Single(KeyStroke::char('7')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "settings",
            description: "Open Settings",
            action: Action::ScreenSettings,
            default_primary: Single(KeyStroke::char(',')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "cycle_pane_next",
            description: "Cycle focused pane",
            action: Action::CyclePaneNext,
            default_primary: Single(KeyStroke::key(KC::Tab)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "cycle_pane_prev",
            description: "Cycle focused pane backward",
            action: Action::CyclePanePrev,
            default_primary: Single(KeyStroke::key(KC::BackTab)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "toggle_rail",
            description: "Toggle left rail",
            action: Action::ToggleRail,
            default_primary: Single(KeyStroke::ctrl('b')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "command_palette",
            description: "Open command palette",
            action: Action::OpenCommandPalette,
            default_primary: Single(KeyStroke::ctrl('k')),
            default_aliases: vec![Single(KeyStroke::char(':'))],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "quick_add",
            description: "Context-aware quick-add",
            action: Action::QuickAdd,
            default_primary: Single(KeyStroke::char('a')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "quick_add_bare",
            description: "Bare quick-add",
            action: Action::QuickAddBare,
            default_primary: Single(KeyStroke::char('A')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "filter",
            description: "Filter current view",
            action: Action::Filter,
            default_primary: Single(KeyStroke::char('/')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "help",
            description: "Toggle help overlay",
            action: Action::OpenHelp,
            default_primary: Single(KeyStroke::char('?')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "switch_context",
            description: "Switch workspace context",
            action: Action::OpenContextSwitcher,
            default_primary: Single(KeyStroke::char('@')),
            default_aliases: vec![Prefix('g', KeyStroke::char('c'))],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "daily_brief",
            description: "Open Daily Brief",
            action: Action::OpenDailyBrief,
            default_primary: Single(KeyStroke::char('b')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "refresh",
            description: "Sync / refresh now",
            action: Action::RefreshNow,
            default_primary: Single(KeyStroke::char('R')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "undo",
            description: "Undo last change",
            action: Action::Undo,
            default_primary: Single(KeyStroke::char('u')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "redo",
            description: "Redo last change",
            action: Action::Redo,
            default_primary: Single(KeyStroke::ctrl('r')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "focus_timer",
            description: "Toggle focus timer",
            action: Action::ToggleFocusTimer,
            default_primary: Single(KeyStroke::char('f')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "scramble",
            description: "Toggle scramble privacy mode",
            action: Action::ToggleScramble,
            default_primary: Single(KeyStroke::ctrl('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "history_back",
            description: "Navigate history back",
            action: Action::HistoryBack,
            default_primary: Single(KeyStroke::key(KC::Backspace)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "back",
            description: "Back out / close overlay",
            action: Action::CloseOrBack,
            default_primary: Single(KeyStroke::key(KC::Esc)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "quit_prompt",
            description: "Quit confirmation prompt",
            action: Action::QuitPrompt,
            default_primary: Single(KeyStroke::char('q')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "quit_immediate",
            description: "Quit immediately",
            action: Action::QuitImmediate,
            default_primary: Single(KeyStroke::char('Q')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "suspend",
            description: "Suspend to shell",
            action: Action::Suspend,
            default_primary: Single(KeyStroke::ctrl('z')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "open_terminal",
            description: "Open terminal pane",
            action: Action::OpenTerminal,
            default_primary: Single(KeyStroke::ctrl('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "toggle_terminal_size",
            description: "Toggle terminal pane size (split/full)",
            action: Action::ToggleTerminalSize,
            default_primary: Single(KeyStroke::ctrl('y')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_top",
            description: "Jump to top",
            action: Action::GoTop,
            default_primary: Prefix('g', KeyStroke::char('g')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_today",
            description: "Go to Today",
            action: Action::GoToday,
            default_primary: Prefix('g', KeyStroke::char('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_inbox",
            description: "Go to Inbox",
            action: Action::GoInbox,
            default_primary: Prefix('g', KeyStroke::char('i')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_project",
            description: "Project picker",
            action: Action::GoProject,
            default_primary: Prefix('g', KeyStroke::char('p')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_workspace",
            description: "Workspace picker",
            action: Action::GoWorkspace,
            default_primary: Prefix('g', KeyStroke::char('w')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_date",
            description: "Jump to date",
            action: Action::GoDate,
            default_primary: Prefix('g', KeyStroke::char('d')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_review",
            description: "Review picker (then s shutdown, w weekly)",
            action: Action::GoReview,
            default_primary: Prefix('g', KeyStroke::char('r')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Global,
            name: "go_views",
            description: "Go to saved views / smart lists",
            action: Action::GoViews,
            default_primary: Prefix('g', KeyStroke::char('v')),
            default_aliases: vec![],
        },
        // ---------------- [lists] ----------------
        ActionSpec {
            scope: KeyScope::Lists,
            name: "move_down",
            description: "Move selection down",
            action: Action::MoveDown,
            default_primary: Single(KeyStroke::char('j')),
            default_aliases: vec![Single(KeyStroke::key(KC::Down))],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "move_up",
            description: "Move selection up",
            action: Action::MoveUp,
            default_primary: Single(KeyStroke::char('k')),
            default_aliases: vec![Single(KeyStroke::key(KC::Up))],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "move_left",
            description: "Move left",
            action: Action::MoveLeft,
            default_primary: Single(KeyStroke::char('h')),
            default_aliases: vec![Single(KeyStroke::key(KC::Left))],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "move_bottom",
            description: "Jump to bottom",
            action: Action::MoveBottom,
            default_primary: Single(KeyStroke::char('G')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "open_detail",
            description: "Open task detail",
            action: Action::OpenDetail,
            default_primary: Single(KeyStroke::key(KC::Enter)),
            default_aliases: vec![
                Single(KeyStroke::char('l')),
                Single(KeyStroke::key(KC::Right)),
            ],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "mark_done",
            description: "Mark task done",
            action: Action::MarkDone,
            default_primary: Single(KeyStroke::char('x')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "toggle_timer",
            description: "Start / stop task timer",
            action: Action::ToggleTaskTimer,
            default_primary: Single(KeyStroke::char(' ')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "edit_inline",
            description: "Edit title inline",
            action: Action::EditInline,
            default_primary: Single(KeyStroke::char('e')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "edit_external",
            description: "Edit in $EDITOR",
            action: Action::EditExternal,
            default_primary: Single(KeyStroke::char('E')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "set_due",
            description: "Set due date",
            action: Action::SetDue,
            default_primary: Single(KeyStroke::char('d')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "set_scheduled",
            description: "Set scheduled date",
            action: Action::SetScheduled,
            default_primary: Single(KeyStroke::char('D')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "push_due_forward",
            description: "Push due +1 day",
            action: Action::PushDueForward,
            default_primary: Single(KeyStroke::char('>')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "push_due_back",
            description: "Push due -1 day",
            action: Action::PushDueBack,
            default_primary: Single(KeyStroke::char('<')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "edit_tags",
            description: "Edit tags",
            action: Action::EditTags,
            default_primary: Single(KeyStroke::char('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "move_task",
            description: "Move workspace / project",
            action: Action::MoveTask,
            default_primary: Single(KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "set_category",
            description: "Set category",
            action: Action::SetCategory,
            default_primary: Single(KeyStroke::char('c')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "priority_0",
            description: "Priority: none",
            action: Action::SetPriority(0),
            default_primary: Prefix('p', KeyStroke::char('0')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "priority_1",
            description: "Priority: low",
            action: Action::SetPriority(1),
            default_primary: Prefix('p', KeyStroke::char('1')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "priority_2",
            description: "Priority: medium",
            action: Action::SetPriority(2),
            default_primary: Prefix('p', KeyStroke::char('2')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "priority_3",
            description: "Priority: high",
            action: Action::SetPriority(3),
            default_primary: Prefix('p', KeyStroke::char('3')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "priority_4",
            description: "Priority: urgent",
            action: Action::SetPriority(4),
            default_primary: Prefix('p', KeyStroke::char('4')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_todo",
            description: "Status: todo",
            action: Action::SetStatusTodo,
            default_primary: Prefix('s', KeyStroke::char('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_next",
            description: "Status: next",
            action: Action::SetStatusNext,
            default_primary: Prefix('s', KeyStroke::char('n')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_in_progress",
            description: "Status: in-progress",
            action: Action::SetStatusInProgress,
            default_primary: Prefix('s', KeyStroke::char('p')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_waiting",
            description: "Status: waiting",
            action: Action::SetStatusWaiting,
            default_primary: Prefix('s', KeyStroke::char('w')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_someday",
            description: "Status: someday",
            action: Action::SetStatusSomeday,
            default_primary: Prefix('s', KeyStroke::char('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "status_cancelled",
            description: "Status: cancelled",
            action: Action::SetStatusCancelled,
            default_primary: Prefix('s', KeyStroke::char('c')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "snooze_tomorrow",
            description: "Snooze until tomorrow",
            action: Action::SnoozeTomorrow,
            default_primary: Prefix('z', KeyStroke::char('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "snooze_next_week",
            description: "Snooze until next week",
            action: Action::SnoozeNextWeek,
            default_primary: Prefix('z', KeyStroke::char('w')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "snooze_next_month",
            description: "Snooze until next month",
            action: Action::SnoozeNextMonth,
            default_primary: Prefix('z', KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "snooze_custom",
            description: "Snooze until custom date",
            action: Action::SnoozeCustom,
            default_primary: Prefix('z', KeyStroke::char('d')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "skip_occurrence",
            description: "Skip recurring occurrence",
            action: Action::SkipOccurrence,
            default_primary: Prefix('z', KeyStroke::char('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "fold_toggle",
            description: "Toggle fold (Tree view)",
            action: Action::FoldToggle,
            default_primary: Prefix('z', KeyStroke::char('a')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "fold_open",
            description: "Open fold (Tree view)",
            action: Action::FoldOpen,
            default_primary: Prefix('z', KeyStroke::char('o')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "fold_close",
            description: "Close fold (Tree view)",
            action: Action::FoldClose,
            default_primary: Prefix('z', KeyStroke::char('c')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "visual_select",
            description: "Visual select",
            action: Action::VisualSelect,
            default_primary: Single(KeyStroke::char('v')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "visual_select_all",
            description: "Select all",
            action: Action::VisualSelectAll,
            default_primary: Single(KeyStroke::char('V')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "reorder_down",
            description: "Reorder item down",
            action: Action::ReorderDown,
            default_primary: Single(KeyStroke::char('J')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "reorder_up",
            description: "Reorder item up",
            action: Action::ReorderUp,
            default_primary: Single(KeyStroke::char('K')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "board_left",
            description: "Move board column left",
            action: Action::BoardLeft,
            default_primary: Single(KeyStroke::char('H')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "board_right",
            description: "Move board column right",
            action: Action::BoardRight,
            default_primary: Single(KeyStroke::char('L')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "cycle_layout",
            description: "Cycle Tasks layout (List / Board / Tree)",
            action: Action::CycleLayout,
            default_primary: Single(KeyStroke::char('w')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "yank",
            description: "Yank task (OSC 52)",
            action: Action::YankTask,
            default_primary: Single(KeyStroke::char('y')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "open_url",
            description: "Open external URL",
            action: Action::OpenExternalUrl,
            default_primary: Single(KeyStroke::char('o')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "delete",
            description: "Delete task",
            action: Action::DeleteTask,
            default_primary: Single(KeyStroke::char('#')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "toggle_trash",
            description: "Toggle Trash view",
            action: Action::ToggleTrash,
            default_primary: Single(KeyStroke::char('X')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "group_by",
            description: "Group-by selector",
            action: Action::GroupBy,
            default_primary: Single(KeyStroke::ctrl('g')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "urgency_info",
            description: "Urgency breakdown",
            action: Action::ShowUrgencyInfo,
            default_primary: Single(KeyStroke::char('i')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "ai_breakdown",
            description: "AI task breakdown",
            action: Action::AiBreakdown,
            default_primary: Single(KeyStroke::char('B')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_1",
            description: "Run shell shortcut 1",
            action: Action::ShellShortcut(1),
            default_primary: Prefix('!', KeyStroke::char('1')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_2",
            description: "Run shell shortcut 2",
            action: Action::ShellShortcut(2),
            default_primary: Prefix('!', KeyStroke::char('2')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_3",
            description: "Run shell shortcut 3",
            action: Action::ShellShortcut(3),
            default_primary: Prefix('!', KeyStroke::char('3')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_4",
            description: "Run shell shortcut 4",
            action: Action::ShellShortcut(4),
            default_primary: Prefix('!', KeyStroke::char('4')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_5",
            description: "Run shell shortcut 5",
            action: Action::ShellShortcut(5),
            default_primary: Prefix('!', KeyStroke::char('5')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_6",
            description: "Run shell shortcut 6",
            action: Action::ShellShortcut(6),
            default_primary: Prefix('!', KeyStroke::char('6')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_7",
            description: "Run shell shortcut 7",
            action: Action::ShellShortcut(7),
            default_primary: Prefix('!', KeyStroke::char('7')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_8",
            description: "Run shell shortcut 8",
            action: Action::ShellShortcut(8),
            default_primary: Prefix('!', KeyStroke::char('8')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Lists,
            name: "shell_9",
            description: "Run shell shortcut 9",
            action: Action::ShellShortcut(9),
            default_primary: Prefix('!', KeyStroke::char('9')),
            default_aliases: vec![],
        },
        // ---------------- [today] ----------------
        ActionSpec {
            scope: KeyScope::Today,
            name: "prev_day",
            description: "Previous day",
            action: Action::PrevDay,
            default_primary: Single(KeyStroke::char('[')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "next_day",
            description: "Next day",
            action: Action::NextDay,
            default_primary: Single(KeyStroke::char(']')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "jump_today",
            description: "Jump to today",
            action: Action::JumpToday,
            default_primary: Single(KeyStroke::char('T')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "schedule_slot",
            description: "Schedule at next free slot",
            action: Action::ScheduleNextSlot,
            default_primary: Single(KeyStroke::char('S')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "run_planner",
            description: "Run planner",
            action: Action::RunPlanner,
            default_primary: Single(KeyStroke::char('P')),
            default_aliases: vec![],
        },
        // Today timeline pane (focused with `tab`; the task pane keeps `[lists]` bindings).
        ActionSpec {
            scope: KeyScope::Today,
            name: "open_block",
            description: "Open block at cursor (timeline)",
            action: Action::OpenDetail,
            default_primary: Single(KeyStroke::key(KC::Enter)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "move_block",
            description: "Move time block (timeline)",
            action: Action::MoveBlock,
            default_primary: Single(KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "resize_grow",
            description: "Grow time block 15m",
            action: Action::ResizeBlockGrow,
            default_primary: Single(KeyStroke::char('+')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "resize_shrink",
            description: "Shrink time block 15m",
            action: Action::ResizeBlockShrink,
            default_primary: Single(KeyStroke::char('-')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Today,
            name: "open_url",
            description: "Join meeting / open link (timeline)",
            action: Action::OpenExternalUrl,
            default_primary: Single(KeyStroke::char('o')),
            default_aliases: vec![],
        },
        // ---------------- [calendar] ----------------
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "prev_period",
            description: "Previous period",
            action: Action::PrevPeriod,
            default_primary: Single(KeyStroke::char('[')),
            default_aliases: vec![Single(KeyStroke::char('N'))],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "next_period",
            description: "Next period",
            action: Action::NextPeriod,
            default_primary: Single(KeyStroke::char(']')),
            default_aliases: vec![Single(KeyStroke::char('n'))],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "jump_today",
            description: "Jump to today",
            action: Action::JumpToday,
            default_primary: Single(KeyStroke::char('T')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "cycle_view",
            description: "Cycle calendar view",
            action: Action::CycleCalendarView,
            default_primary: Single(KeyStroke::char('v')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "new_item",
            description: "New event/task at cursor",
            action: Action::NewCalendarItem,
            default_primary: Single(KeyStroke::char('a')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "open",
            description: "Open selected event / block",
            action: Action::OpenDetail,
            default_primary: Single(KeyStroke::key(KC::Enter)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "move_block",
            description: "Move time block",
            action: Action::MoveBlock,
            default_primary: Single(KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "resize_grow",
            description: "Grow time block",
            action: Action::ResizeBlockGrow,
            default_primary: Single(KeyStroke::char('+')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "resize_shrink",
            description: "Shrink time block",
            action: Action::ResizeBlockShrink,
            default_primary: Single(KeyStroke::char('-')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "cycle_overlap",
            description: "Select next overlapping block (3-day / Week)",
            action: Action::CycleOverlap,
            default_primary: Single(KeyStroke::char('c')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "open_url",
            description: "Open link / join call",
            action: Action::OpenExternalUrl,
            default_primary: Single(KeyStroke::char('o')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Calendar,
            name: "run_planner",
            description: "Run planner",
            action: Action::RunPlanner,
            default_primary: Single(KeyStroke::char('P')),
            default_aliases: vec![],
        },
        // ---------------- [home] ----------------
        ActionSpec {
            scope: KeyScope::Home,
            name: "prev_page",
            description: "Previous Home page",
            action: Action::PrevHomePage,
            default_primary: Single(KeyStroke::char('[')),
            default_aliases: vec![Single(KeyStroke::char('H'))],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "next_page",
            description: "Next Home page",
            action: Action::NextHomePage,
            default_primary: Single(KeyStroke::char(']')),
            default_aliases: vec![Single(KeyStroke::char('L'))],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "expand",
            description: "Expand widget / open item",
            action: Action::OpenDetail,
            default_primary: Single(KeyStroke::key(KC::Enter)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "edit_layout",
            description: "Edit Home layout",
            action: Action::EditHomeLayout,
            default_primary: Single(KeyStroke::char('e')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "refresh_widget",
            description: "Refresh focused widget",
            action: Action::RefreshWidget,
            default_primary: Single(KeyStroke::char('r')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "open_url",
            description: "Open item link",
            action: Action::OpenExternalUrl,
            default_primary: Single(KeyStroke::char('o')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "save_read_later",
            description: "Save to read-later",
            action: Action::SaveReadLater,
            default_primary: Single(KeyStroke::char('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Home,
            name: "item_to_task",
            description: "Turn item into task",
            action: Action::ItemToTask,
            default_primary: Single(KeyStroke::char('a')),
            default_aliases: vec![],
        },
        // ---------------- [feeds] ----------------
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "open_url",
            description: "Open article in browser",
            action: Action::OpenExternalUrl,
            default_primary: Single(KeyStroke::char('o')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "save_read_later",
            description: "Save to read-later",
            action: Action::SaveReadLater,
            default_primary: Single(KeyStroke::char('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "item_to_task",
            description: "Turn item into task",
            action: Action::ItemToTask,
            default_primary: Single(KeyStroke::char('a')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "comments",
            description: "Open comments",
            action: Action::OpenComments,
            default_primary: Single(KeyStroke::char('c')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "mute",
            description: "Mute source / domain / keyword",
            action: Action::MuteFeed,
            default_primary: Single(KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "refresh_feed",
            description: "Refresh feed",
            action: Action::RefreshWidget,
            default_primary: Single(KeyStroke::char('r')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Feeds,
            name: "toggle_sort",
            description: "Toggle Ranked / Newest sort",
            action: Action::FeedToggleSort,
            default_primary: Single(KeyStroke::char('t')),
            default_aliases: vec![],
        },
        // ---------------- [proposal] (modal) ----------------
        ActionSpec {
            scope: KeyScope::Proposal,
            name: "accept_all",
            description: "Accept all proposed blocks",
            action: Action::ProposalAcceptAll,
            default_primary: Single(KeyStroke::key(KC::Enter)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Proposal,
            name: "reject_selected",
            description: "Reject selected ghost block",
            action: Action::ProposalRejectSelected,
            default_primary: Single(KeyStroke::char('x')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Proposal,
            name: "reroll",
            description: "AI re-roll proposal",
            action: Action::ProposalReroll,
            default_primary: Single(KeyStroke::char('r')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Proposal,
            name: "toggle_span",
            description: "Toggle Day / Week",
            action: Action::ProposalToggleSpan,
            default_primary: Single(KeyStroke::char('w')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Proposal,
            name: "cancel",
            description: "Cancel proposal",
            action: Action::CloseOrBack,
            default_primary: Single(KeyStroke::key(KC::Esc)),
            default_aliases: vec![],
        },
        // ---------------- [triage] (modal) ----------------
        ActionSpec {
            scope: KeyScope::Triage,
            name: "triage_todo",
            description: "Move to todo",
            action: Action::TriageTodo,
            default_primary: Single(KeyStroke::char('t')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "triage_next",
            description: "Move to next",
            action: Action::TriageNext,
            default_primary: Single(KeyStroke::char('n')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "triage_someday",
            description: "Move to someday",
            action: Action::TriageSomeday,
            default_primary: Single(KeyStroke::char('s')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "set_due",
            description: "Set due date",
            action: Action::SetDue,
            default_primary: Single(KeyStroke::char('d')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "move_task",
            description: "Move workspace / project",
            action: Action::MoveTask,
            default_primary: Single(KeyStroke::char('m')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "delete",
            description: "Delete item",
            action: Action::DeleteTask,
            default_primary: Single(KeyStroke::char('#')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "skip",
            description: "Skip item",
            action: Action::TriageSkip,
            default_primary: Single(KeyStroke::key(KC::Right)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "exit",
            description: "Exit triage",
            action: Action::CloseOrBack,
            default_primary: Single(KeyStroke::key(KC::Esc)),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::Triage,
            name: "enter",
            description: "Enter Triage mode (Inbox screen)",
            action: Action::EnterTriage,
            default_primary: Single(KeyStroke::char('T')),
            default_aliases: vec![],
        },
        // ---------------- [layout_editor] (modal) ----------------
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "move_left",
            description: "Move widget left",
            action: Action::MoveLeft,
            default_primary: Single(KeyStroke::char('h')),
            default_aliases: vec![Single(KeyStroke::key(KC::Left))],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "move_down",
            description: "Move widget down",
            action: Action::MoveDown,
            default_primary: Single(KeyStroke::char('j')),
            default_aliases: vec![Single(KeyStroke::key(KC::Down))],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "move_up",
            description: "Move widget up",
            action: Action::MoveUp,
            default_primary: Single(KeyStroke::char('k')),
            default_aliases: vec![Single(KeyStroke::key(KC::Up))],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "move_right",
            description: "Move widget right",
            action: Action::MoveRight,
            default_primary: Single(KeyStroke::char('l')),
            default_aliases: vec![Single(KeyStroke::key(KC::Right))],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "resize_left",
            description: "Shrink widget width",
            action: Action::LayoutResizeLeft,
            default_primary: Single(KeyStroke::char('H')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "resize_down",
            description: "Grow widget height",
            action: Action::LayoutResizeDown,
            default_primary: Single(KeyStroke::char('J')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "resize_up",
            description: "Shrink widget height",
            action: Action::LayoutResizeUp,
            default_primary: Single(KeyStroke::char('K')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "resize_right",
            description: "Grow widget width",
            action: Action::LayoutResizeRight,
            default_primary: Single(KeyStroke::char('L')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "add_widget",
            description: "Add widget from catalog",
            action: Action::LayoutAddWidget,
            default_primary: Single(KeyStroke::char('a')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "remove_widget",
            description: "Remove widget",
            action: Action::LayoutRemoveWidget,
            default_primary: Single(KeyStroke::char('#')),
            default_aliases: vec![],
        },
        ActionSpec {
            scope: KeyScope::LayoutEditor,
            name: "save_exit",
            description: "Save & exit layout editor",
            action: Action::CloseOrBack,
            default_primary: Single(KeyStroke::key(KC::Esc)),
            default_aliases: vec![],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// Crossterm reports shift-tab as `BackTab` + `SHIFT`; it must match `shift-tab`.
    #[test]
    fn p11_backtab_with_shift_matches_shift_tab_binding() {
        let real = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(
            KeyStroke::from_event(real),
            KeyStroke::key(KeyCode::BackTab)
        );
        assert_eq!(KeyStroke::from_event(real).to_string(), "shift-tab");
        assert_eq!(
            parse_chord("shift-tab"),
            Some(KeyChord::Single(KeyStroke::from_event(real)))
        );
        let km = Keymap::default();
        assert_eq!(
            km.dispatch(DispatchContext::default(), None, real),
            DispatchOutcome::Action(Action::CyclePanePrev, KeyScope::Global)
        );
        // Every default `shift-tab` binding is reachable from the real terminal event.
        let mut checked = 0;
        for spec in default_action_specs() {
            let chords = std::iter::once(&spec.default_primary).chain(spec.default_aliases.iter());
            for chord in chords {
                if *chord == KeyChord::Single(KeyStroke::key(KeyCode::BackTab)) {
                    let ctx = DispatchContext {
                        modal: None,
                        focused_pane: None,
                        screen: Some(spec.scope),
                    };
                    let modal_ctx = DispatchContext {
                        modal: Some(spec.scope),
                        ..DispatchContext::default()
                    };
                    let hit = [ctx, modal_ctx].into_iter().any(|c| {
                        km.dispatch(c, None, real)
                            == DispatchOutcome::Action(spec.action, spec.scope)
                    });
                    assert!(hit || spec.scope == KeyScope::Global, "{}", spec.name);
                    checked += 1;
                }
            }
        }
        assert!(checked >= 1);
    }

    #[test]
    fn ac2_four_layer_precedence_modal_pane_screen_global() {
        let km = Keymap::default();

        // `a` in Global -> QuickAdd
        let global_ctx = DispatchContext::default();
        assert_eq!(
            km.dispatch(global_ctx, None, key('a')),
            DispatchOutcome::Action(Action::QuickAdd, KeyScope::Global)
        );

        // `a` in Home screen -> ItemToTask overrides Global QuickAdd
        let home_ctx = DispatchContext {
            modal: None,
            focused_pane: None,
            screen: Some(KeyScope::Home),
        };
        assert_eq!(
            km.dispatch(home_ctx, None, key('a')),
            DispatchOutcome::Action(Action::ItemToTask, KeyScope::Home)
        );

        // `a` in LayoutEditor modal -> LayoutAddWidget overrides Home screen & Global
        let modal_ctx = DispatchContext {
            modal: Some(KeyScope::LayoutEditor),
            focused_pane: None,
            screen: Some(KeyScope::Home),
        };
        assert_eq!(
            km.dispatch(modal_ctx, None, key('a')),
            DispatchOutcome::Action(Action::LayoutAddWidget, KeyScope::LayoutEditor)
        );

        // `x` in Proposal modal overrides Lists focused pane (`MarkDone`)
        let proposal_ctx = DispatchContext {
            modal: Some(KeyScope::Proposal),
            focused_pane: Some(KeyScope::Lists),
            screen: Some(KeyScope::Today),
        };
        assert_eq!(
            km.dispatch(proposal_ctx, None, key('x')),
            DispatchOutcome::Action(Action::ProposalRejectSelected, KeyScope::Proposal)
        );

        // `x` without Proposal modal resolves to FocusedPane (`Lists`)
        let lists_ctx = DispatchContext {
            modal: None,
            focused_pane: Some(KeyScope::Lists),
            screen: Some(KeyScope::Today),
        };
        assert_eq!(
            km.dispatch(lists_ctx, None, key('x')),
            DispatchOutcome::Action(Action::MarkDone, KeyScope::Lists)
        );
    }

    #[test]
    fn ac2_remap_unbind_and_same_scope_collision_fallback() {
        let cfg = KeysConfig::parse_toml(
            r#"
[global]
quick_add = "n"
scramble = ""
"#,
            "keys.toml",
        )
        .unwrap();
        let km = Keymap::from_config(&cfg);
        assert!(km.warnings().is_empty());

        let ctx = DispatchContext::default();
        // Remapped `quick_add` fires on `n`, not `a`.
        assert_eq!(
            km.dispatch(ctx, None, key('n')),
            DispatchOutcome::Action(Action::QuickAdd, KeyScope::Global)
        );
        assert_eq!(km.dispatch(ctx, None, key('a')), DispatchOutcome::Unmatched);
        // Unbound `scramble` no longer fires on `ctrl-s`.
        assert_eq!(
            km.dispatch(
                ctx,
                None,
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
            ),
            DispatchOutcome::Unmatched
        );

        // Same-scope collision: bind `quick_add` to `q` (which collides with `quit_prompt`).
        let colliding = KeysConfig::parse_toml(
            r#"
[global]
quick_add = "q"
"#,
            "keys.toml",
        )
        .unwrap();
        let km_col = Keymap::from_config(&colliding);
        assert_eq!(km_col.warnings().len(), 1);
        assert!(km_col.warnings()[0].message.contains("collision"));
        // Both conflicting actions fall back to their defaults (`a` and `q`).
        assert_eq!(
            km_col.dispatch(ctx, None, key('a')),
            DispatchOutcome::Action(Action::QuickAdd, KeyScope::Global)
        );
        assert_eq!(
            km_col.dispatch(ctx, None, key('q')),
            DispatchOutcome::Action(Action::QuitPrompt, KeyScope::Global)
        );
    }

    #[test]
    fn prefix_chords_and_which_key_entries_work() {
        let km = Keymap::default();
        let ctx = DispatchContext {
            modal: None,
            focused_pane: Some(KeyScope::Lists),
            screen: Some(KeyScope::Today),
        };

        assert_eq!(
            km.dispatch(ctx, None, key('g')),
            DispatchOutcome::Prefix('g')
        );
        assert_eq!(
            km.dispatch(ctx, Some('g'), key('t')),
            DispatchOutcome::Action(Action::GoToday, KeyScope::Global)
        );
        assert_eq!(
            km.dispatch(ctx, Some('g'), key('c')),
            DispatchOutcome::Action(Action::OpenContextSwitcher, KeyScope::Global)
        );

        let g_entries = km.which_key_entries(ctx, 'g');
        assert!(g_entries.len() >= 7);
        let p_entries = km.which_key_entries(ctx, 'p');
        assert_eq!(p_entries.len(), 5);
        let s_entries = km.which_key_entries(ctx, 's');
        assert_eq!(s_entries.len(), 6);
    }
}
