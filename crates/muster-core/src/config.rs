//! Typed configuration schemas and pure TOML parsing/validation for Muster.
//!
//! Covers `config.toml`, `home.toml`, `keys.toml`, and `feeds.toml`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

pub use crate::config_time::{FocusConfig, NotificationsConfig, NotifierBackend};

/// Structured configuration parsing and validation errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Invalid TOML syntax or schema mismatch with file path and 1-based line context.
    #[error("{path}{}: {message}", format_location(*.line, *.column))]
    Parse {
        /// Display path of the offending configuration file.
        path: String,
        /// 1-based line number, when available from the TOML parser span.
        line: Option<usize>,
        /// 1-based column number, when available from the TOML parser span.
        column: Option<usize>,
        /// Underlying parser diagnostic message.
        message: String,
    },

    /// Semantically invalid configuration value.
    #[error("{path}: invalid value for `{field}`: {message}")]
    Validation {
        /// Display path of the offending configuration file.
        path: String,
        /// Dotted field path.
        field: String,
        /// Explanation of why the value is invalid.
        message: String,
    },
}

fn format_location(line: Option<usize>, column: Option<usize>) -> String {
    match (line, column) {
        (Some(l), Some(c)) => format!(":{l}:{c}"),
        (Some(l), None) => format!(":{l}"),
        _ => String::new(),
    }
}

/// Complete set of Muster configuration documents.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MusterConfig {
    /// Main application settings (`config.toml`).
    pub config: Config,
    /// Home dashboard pages and widget grid (`home.toml`).
    pub home: HomeConfig,
    /// Scoped keybinding overrides (`keys.toml`).
    pub keys: KeysConfig,
    /// News/discovery feed sources, interests, and mutes (`feeds.toml`).
    pub feeds: FeedsConfig,
}

// ---------------------------------------------------------------------------
// config.toml
// ---------------------------------------------------------------------------

/// Top-level `config.toml` schema.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Visual preset, theme, icon set, and motion settings.
    pub ui: UiConfig,
    /// Terminal launcher and autostart settings.
    pub launch: LaunchConfig,
    /// Multi-provider AI settings, privacy, and monthly token budget.
    pub ai: AiConfig,
    /// Urgency score coefficients (§5.5).
    pub urgency: UrgencyConfig,
    /// Per-workspace overrides keyed by workspace slug.
    pub workspaces: BTreeMap<String, WorkspaceConfig>,
    /// User shell shortcuts (`!1`–`!9`) keyed by `"1"`..`"9"` (§11 #16).
    /// Executed with `MR_TASK_ID` and `MR_TASK_URL` environment variables.
    pub shell_shortcuts: BTreeMap<String, String>,
    /// Focus / Pomodoro durations and optional macOS DND toggle (§11 #1).
    pub focus: FocusConfig,
    /// Reminder leads and desktop notification delivery (§6.8).
    pub notifications: NotificationsConfig,
    /// Kanban Board layout settings (§6.4).
    pub board: BoardConfig,
    /// Deterministic planner settings (§6.6).
    pub planner: crate::planner::PlannerConfig,
    /// Background scheduler cadences for `muster daemon` and the lease-holding TUI (§6.8).
    pub daemon: DaemonConfig,
    /// Sync engine timing: full reconcile cadence and outbox debounce (§9.4).
    pub sync: crate::sync_config::SyncConfig,
    /// External work integrations keyed by provider (`[integrations.github.accounts.work]`, §9).
    pub integrations: BTreeMap<String, crate::sync_config::ProviderIntegration>,
    /// What `muster mcp` exposes to MCP clients and whether they may write.
    pub mcp: McpConfig,
}

/// `[mcp]` section of `config.toml`: the stdio MCP server started by `muster mcp`.
///
/// An absent section equals the defaults: read-only, and only workspaces whose effective AI
/// setting is on are exposed. Unknown keys are an error, so a misspelt `excluded_workspaces`
/// cannot silently expose a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// `true` (default): only read tools and `propose_plan` exist. `false` adds the write tools.
    pub read_only: bool,
    /// When non-empty, exactly these workspaces (by slug) and their children are exposed,
    /// whatever their AI setting.
    pub allowed_workspaces: Vec<String>,
    /// Workspaces (by slug) that are never exposed, with their children. Wins over
    /// `allowed_workspaces` and over the default.
    pub excluded_workspaces: Vec<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            read_only: true,
            allowed_workspaces: Vec::new(),
            excluded_workspaces: Vec::new(),
        }
    }
}

impl McpConfig {
    /// Parse only the `[mcp]` table of `config.toml` content, so its state can be reported even
    /// when another section is invalid. `Ok(None)` when the section is absent.
    pub fn parse_section(content: &str) -> Result<Option<Self>, String> {
        let doc: toml::Table = toml::from_str(content).map_err(|e| e.message().to_owned())?;
        match doc.get("mcp") {
            None => Ok(None),
            Some(section) => section
                .clone()
                .try_into::<Self>()
                .map(Some)
                .map_err(|e| e.message().to_owned()),
        }
    }
}

/// `[daemon]` section of `config.toml`: background scheduler cadences (§6.8, §13.2).
///
/// The same scheduler runs inside `muster daemon` or, without a daemon, inside the TUI that
/// holds the scheduler lease. Feed cadences live in `feeds.toml` `[refresh]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    /// Incremental integration pull cadence under `muster daemon` (minutes, default 15, §9.4).
    pub sync_minutes: u64,
    /// Incremental pull cadence while the lease-holding TUI runs the scheduler (default 5).
    pub tui_sync_minutes: u64,
    /// Reminder poll interval in seconds (default 30).
    pub reminder_poll_secs: u64,
    /// How often feed sources are checked for due refreshes (minutes, default 5).
    pub feed_check_minutes: u64,
    /// Ask launchd to restart the daemon after a crash (`KeepAlive`, default `true`).
    pub keep_alive: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            sync_minutes: 15,
            tui_sync_minutes: 5,
            reminder_poll_secs: 30,
            feed_check_minutes: 5,
            keep_alive: true,
        }
    }
}

impl DaemonConfig {
    /// Reject zero cadences, which would make the scheduler spin.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        for (field, value) in [
            ("daemon.sync_minutes", self.sync_minutes),
            ("daemon.tui_sync_minutes", self.tui_sync_minutes),
            ("daemon.reminder_poll_secs", self.reminder_poll_secs),
            ("daemon.feed_check_minutes", self.feed_check_minutes),
        ] {
            if value == 0 {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: field.to_owned(),
                    message: "must be greater than 0".to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// `[board]` section of `config.toml`: optional per-status WIP limits for the Board layout (§6.4).
///
/// Keys are stored status names (`todo`, `next`, `in_progress`, `waiting`, ...); a column whose
/// task count exceeds its limit renders an amber header. A limit of `0` disables the check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardConfig {
    pub wip_limits: BTreeMap<String, u32>,
}

impl Default for BoardConfig {
    fn default() -> Self {
        Self {
            wip_limits: BTreeMap::from([("in_progress".to_owned(), 3)]),
        }
    }
}

impl BoardConfig {
    /// Effective WIP limit for `status` (`None` when unset or `0`).
    #[must_use]
    pub fn wip_limit(&self, status: crate::status::TaskStatus) -> Option<u32> {
        self.wip_limits
            .get(status.as_str())
            .copied()
            .filter(|limit| *limit > 0)
    }
}

impl Config {
    /// Parse `config.toml` content with structured diagnostics and validate it.
    pub fn parse_toml(content: &str, path: impl Into<String>) -> Result<Self, ConfigError> {
        let path = path.into();
        let cfg: Self = parse_toml_with_context(content, &path)?;
        cfg.validate(&path)?;
        Ok(cfg)
    }

    /// Validate semantic invariants on `Config`.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        if self.ui.theme.trim().is_empty() {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "ui.theme".to_owned(),
                message: "theme name must not be empty".to_owned(),
            });
        }
        if !(0.0..=1.0).contains(&self.ai.cache_read_weight) {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "ai.cache_read_weight".to_owned(),
                message: "must be between 0.0 and 1.0".to_owned(),
            });
        }
        for (model, price) in &self.ai.prices {
            let values = [
                price.input_per_mtok,
                price.output_per_mtok,
                price.cache_read_per_mtok.unwrap_or(0.0),
            ];
            if values.iter().any(|v| !v.is_finite() || *v < 0.0) {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: format!("ai.prices.\"{model}\""),
                    message: "prices must be non-negative numbers (USD per million tokens)"
                        .to_owned(),
                });
            }
        }
        self.focus.validate(path)?;
        self.notifications.validate(path)?;
        self.planner.validate(path)?;
        self.daemon.validate(path)?;
        self.sync.validate(path)?;
        crate::sync_config::validate_integrations(&self.integrations, path)?;
        Ok(())
    }
}

/// UI preset options (§12.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiPreset {
    /// Borderless, calm left-rail layout (default).
    #[default]
    Rail,
    /// Rounded card grid.
    Bento,
    /// High-density shared-wall grid.
    Cockpit,
}

/// Icon glyph fallback mode (§12.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconSet {
    /// Nerd Font glyphs (default).
    #[default]
    Nerd,
    /// Standard Unicode geometric glyphs.
    Unicode,
    /// Plain ASCII fallback.
    Ascii,
}

/// `[ui]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Active UI preset (`rail`, `bento`, or `cockpit`).
    pub preset: UiPreset,
    /// Active theme name (`dusk`, `light`, `terminal`, etc.).
    pub theme: String,
    /// Glyph rendering set (`nerd`, `unicode`, or `ascii`).
    pub icons: IconSet,
    /// Enable subtle ≤200 ms `tachyonfx` transitions.
    pub animations: bool,
    /// Disable colour output when `true`.
    pub no_color: bool,
    /// Draw article images inline in the Feeds reader when the terminal supports a graphics
    /// protocol (Kitty, Sixel or iTerm2). `false` always uses the `[image: alt]` text fallback.
    /// Independent of `animations` / `NO_MOTION`.
    pub images: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            preset: UiPreset::Rail,
            theme: "dusk".to_owned(),
            icons: IconSet::Nerd,
            animations: true,
            no_color: false,
            images: true,
        }
    }
}

/// `[launch]` section of `config.toml` (§13.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchConfig {
    /// Install login LaunchAgent to launch the TUI automatically (default `false`).
    pub autostart_tui: bool,
    /// Optional macOS terminal application name (e.g. `"Ghostty"`, `"WezTerm"`).
    pub terminal_app: Option<String>,
    /// Optional arguments passed to the terminal application.
    pub terminal_args: Vec<String>,
}

/// `[ai]` section of `config.toml` (§10.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    /// Master toggle for on-demand AI features when credentials are present.
    pub enabled: bool,
    /// Active provider (`"auto"`, `"anthropic"`, `"openai"`, `"gemini"`, etc.).
    pub provider: String,
    /// Optional global model override.
    pub model: Option<String>,
    /// Global monthly cloud token budget (default 5,000,000).
    pub monthly_token_budget: u64,
    /// Weight applied to `cache_read_tokens` against the monthly budget (default 0.1).
    pub cache_read_weight: f64,
    /// Automatically generate Daily Brief on launch (default `false`).
    pub brief_on_launch: bool,
    /// Automatically generate Feed Digest in background (default `false`).
    pub digest_auto: bool,
    /// Always show redacted payload preview before sending (default `false`).
    pub always_preview: bool,
    /// Custom or overridden provider definitions (`[ai.providers.<id>]`).
    pub providers: BTreeMap<String, AiProviderConfig>,
    /// Per-feature overrides (`[ai.features.<name>]`).
    pub features: BTreeMap<String, AiFeatureConfig>,
    /// Informational price table overrides per model (`[ai.prices."<model>"]`, USD per
    /// million tokens; no network price fetches).
    pub prices: BTreeMap<String, AiPriceConfig>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: "auto".to_owned(),
            model: None,
            monthly_token_budget: 5_000_000,
            cache_read_weight: 0.1,
            brief_on_launch: false,
            digest_auto: false,
            always_preview: false,
            providers: BTreeMap::new(),
            features: BTreeMap::new(),
            prices: BTreeMap::new(),
        }
    }
}

/// `[ai.prices."<model>"]` entry: USD per million tokens (§10.2 static, overridable table).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiPriceConfig {
    /// Uncached input tokens.
    pub input_per_mtok: f64,
    /// Output tokens.
    pub output_per_mtok: f64,
    /// Cache-read tokens (defaults to the input price).
    pub cache_read_per_mtok: Option<f64>,
}

/// `[ai.providers.<id>]` entry (§10.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiProviderConfig {
    /// Wire protocol adapter (`anthropic`, `openai_compat`, `gemini`).
    pub kind: Option<String>,
    /// Optional base URL override.
    pub base_url: Option<String>,
    /// Authentication mode (`api_key` or `none`).
    pub auth: Option<String>,
    /// Optional environment variable name holding the API key.
    pub api_key_env: Option<String>,
    /// Default model identifier for this provider.
    pub default_model: Option<String>,
    /// Whether token usage counts toward the global monthly budget.
    pub count_toward_budget: Option<bool>,
    /// Structured output mode (`json_schema` or `json_object`).
    pub structured_outputs: Option<String>,
    /// Whether this endpoint accepts `reasoning_effort`.
    pub supports_reasoning_effort: Option<bool>,
}

/// `[ai.features.<name>]` entry (§10.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiFeatureConfig {
    /// Whether this specific AI feature is enabled.
    pub enabled: Option<bool>,
    /// Logical reasoning effort (`low`, `medium`, `high`).
    pub effort: Option<String>,
    /// Optional provider override for this feature.
    pub provider: Option<String>,
    /// Optional model override for this feature.
    pub model: Option<String>,
}

/// `[urgency]` coefficients (§5.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UrgencyConfig {
    pub priority: f64,
    pub due_proximity: f64,
    pub is_next: f64,
    pub is_scheduled_today: f64,
    pub age: f64,
    pub has_estimate: f64,
    pub is_blocking: f64,
    pub is_blocked: f64,
    pub is_waiting: f64,
    pub external_assigned: f64,
    pub tag_coefficients: BTreeMap<String, f64>,
}

impl Default for UrgencyConfig {
    fn default() -> Self {
        Self {
            priority: 6.0,
            due_proximity: 12.0,
            is_next: 4.0,
            is_scheduled_today: 3.0,
            age: 2.0,
            has_estimate: 1.0,
            is_blocking: 5.0,
            is_blocked: -5.0,
            is_waiting: -3.0,
            external_assigned: 1.5,
            tag_coefficients: BTreeMap::new(),
        }
    }
}

/// `[workspaces.<slug>]` privacy and display settings (§5.3, §10.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    /// Workspace kind (`personal`, `company`, `product`, `client`).
    pub kind: Option<String>,
    /// Whether AI features may include tasks/events from this workspace.
    pub ai: Option<bool>,
    /// Optional AI provider pin (e.g. `"ollama"`).
    pub ai_provider: Option<String>,
    /// Accent color name or hex code.
    pub color: Option<String>,
    /// Parent workspace slug (child workspaces only). Mirrored from the DB by Settings.
    pub parent: Option<String>,
    /// Explicit work hours (`"09:00-17:30"` = Mon–Fri, or per day
    /// `"mon 09:00-12:00 13:00-17:00, sat 10:00-14:00"`). Mirrored from the DB by Settings.
    pub work_hours: Option<String>,
}

// ---------------------------------------------------------------------------
// home.toml
// ---------------------------------------------------------------------------

/// Top-level `home.toml` schema (§7.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeConfig {
    /// Ordered list of Home dashboard pages (`[[page]]`).
    pub page: Vec<HomePageConfig>,
}

impl Default for HomeConfig {
    fn default() -> Self {
        Self {
            page: vec![
                HomePageConfig {
                    name: "Home".to_owned(),
                    context: None,
                    widget: vec![
                        WidgetConfig::new("brief", 0, 0, 8, 4),
                        WidgetConfig::new("agenda", 8, 0, 4, 8),
                        WidgetConfig {
                            view: Some("Next up".to_owned()),
                            ..WidgetConfig::new("tasks", 0, 4, 8, 6)
                        },
                        WidgetConfig {
                            since: Some("daily".to_owned()),
                            ..WidgetConfig::new("github_trending", 0, 10, 6, 6)
                        },
                        WidgetConfig {
                            sources: vec![
                                "hn:top".to_owned(),
                                "lobsters:hottest".to_owned(),
                                "devto:top".to_owned(),
                            ],
                            ..WidgetConfig::new("feed", 6, 10, 6, 6)
                        },
                    ],
                },
                HomePageConfig {
                    name: "News".to_owned(),
                    context: None,
                    widget: vec![
                        WidgetConfig::new("digest", 0, 0, 12, 4),
                        WidgetConfig {
                            sources: vec![
                                "hn:top".to_owned(),
                                "lobsters:hottest".to_owned(),
                                "devto:top".to_owned(),
                            ],
                            ..WidgetConfig::new("feed", 0, 4, 6, 8)
                        },
                        WidgetConfig::new("oss_news", 6, 4, 6, 8),
                        WidgetConfig {
                            since: Some("daily".to_owned()),
                            ..WidgetConfig::new("github_trending", 0, 12, 12, 6)
                        },
                    ],
                },
            ],
        }
    }
}

impl HomeConfig {
    /// Parse `home.toml` content with structured diagnostics and validate it.
    pub fn parse_toml(content: &str, path: impl Into<String>) -> Result<Self, ConfigError> {
        let path = path.into();
        let cfg: Self = parse_toml_with_context(content, &path)?;
        cfg.validate(&path)?;
        Ok(cfg)
    }

    /// Keys of `[[page]]` and `[[page.widget]]` tables in `home.toml` text that no field
    /// reads, as `page[0].widget[2].x`. Parsing ignores them silently, so a typo such as `x`
    /// for `col` would otherwise leave the widget at column 0 with no message. The keys stay
    /// in the file: the layout editor round-trips them untouched. Text that is not valid
    /// TOML gives an empty list (the parse error is reported instead).
    #[must_use]
    pub fn unknown_keys(content: &str) -> Vec<String> {
        let Ok(doc) = content.parse::<toml::Table>() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let tables = |v: Option<&toml::Value>| -> Vec<toml::Table> {
            v.and_then(toml::Value::as_array)
                .map(|a| a.iter().filter_map(|t| t.as_table().cloned()).collect())
                .unwrap_or_default()
        };
        for (pi, page) in tables(doc.get("page")).iter().enumerate() {
            for key in page
                .keys()
                .filter(|k| !HOME_PAGE_KEYS.contains(&k.as_str()))
            {
                out.push(format!("page[{pi}].{key}"));
            }
            for (wi, widget) in tables(page.get("widget")).iter().enumerate() {
                for key in widget.keys().filter(|k| !WIDGET_KEYS.contains(&k.as_str())) {
                    out.push(format!("page[{pi}].widget[{wi}].{key}"));
                }
            }
        }
        out
    }

    /// Validate widget coordinates on the 12-column grid.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        for (pi, page) in self.page.iter().enumerate() {
            if page.name.trim().is_empty() {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: format!("page[{pi}].name"),
                    message: "page name must not be empty".to_owned(),
                });
            }
            for (wi, widget) in page.widget.iter().enumerate() {
                if widget.w == 0 || widget.h == 0 {
                    return Err(ConfigError::Validation {
                        path: path.to_owned(),
                        field: format!("page[{pi}].widget[{wi}]"),
                        message: "widget width and height must be greater than 0".to_owned(),
                    });
                }
                if widget.col + widget.w > 12 {
                    return Err(ConfigError::Validation {
                        path: path.to_owned(),
                        field: format!("page[{pi}].widget[{wi}]"),
                        message: format!(
                            "widget exceeds 12-column grid (col={} + w={})",
                            widget.col, widget.w
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

/// A single Home page (`[[page]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomePageConfig {
    /// Display name of the page.
    pub name: String,
    /// Optional workspace context bound to this page.
    pub context: Option<String>,
    /// Widgets placed on this page (`[[page.widget]]`).
    pub widget: Vec<WidgetConfig>,
}

/// Keys a `[[page]]` table may hold ([`HomePageConfig`]).
const HOME_PAGE_KEYS: [&str; 3] = ["name", "context", "widget"];

/// Keys a `[[page.widget]]` table may hold ([`WidgetConfig`] fields by their TOML names).
const WIDGET_KEYS: [&str; 21] = [
    "type",
    "title",
    "col",
    "row",
    "w",
    "h",
    "refresh",
    "view",
    "language",
    "since",
    "sources",
    "path",
    "command",
    "timeout",
    "dates",
    "timezones",
    "latitude",
    "longitude",
    "location",
    "units",
    "days",
];

/// A single Home widget entry (`[[page.widget]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetConfig {
    /// Widget type identifier (`brief`, `agenda`, `tasks`, `feed`, `oss_news`, `github_trending`, `digest`, etc.).
    #[serde(rename = "type")]
    pub kind: String,
    /// Optional display title override.
    pub title: Option<String>,
    /// 0-based grid column (0..12).
    pub col: u16,
    /// 0-based grid row.
    pub row: u16,
    /// Width in grid columns (1..=12).
    pub w: u16,
    /// Height in grid rows.
    pub h: u16,
    /// Optional refresh interval override in seconds.
    pub refresh: Option<u64>,
    /// Optional saved view name (for `tasks` widget).
    pub view: Option<String>,
    /// Optional language filter (for `github_trending` widget).
    pub language: Vec<String>,
    /// Optional trending window (`daily`, `weekly`, `monthly`).
    pub since: Option<String>,
    /// Optional source list (for `feed` widget).
    pub sources: Vec<String>,
    /// Pinned file path (`markdown` widget; custom quotes file for `quote`). `~/` expands to `$HOME`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Shell command run on an interval (`command` widget, `sh -c`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Command timeout in seconds (`command` widget, default 10).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Named dates `name = "YYYY-MM-DD"` (`countdown` widget).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dates: BTreeMap<String, String>,
    /// IANA time zones shown as world clocks (`clock` widget, e.g. `"Asia/Tokyo"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub timezones: Vec<String>,
    /// Latitude in decimal degrees (`weather` widget; no location ⇒ no network call).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<Coordinate>,
    /// Longitude in decimal degrees (`weather` widget).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<Coordinate>,
    /// Display label for the weather location (e.g. `"Berlin"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Temperature units for `weather`: `"celsius"` (default) or `"fahrenheit"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units: Option<String>,
    /// Number of days shown by `agenda` (default 1 = today only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<u16>,
}

/// Decimal-degree coordinate stored in `home.toml` (bitwise equality keeps configs `Eq`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Coordinate(pub f64);

impl PartialEq for Coordinate {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Coordinate {}

/// Productivity + Ambient widget kinds implemented by the Home grid (§7.2), in catalog order.
pub const LOCAL_WIDGET_KINDS: [&str; 15] = [
    "brief",
    "agenda",
    "tasks",
    "inbox",
    "focus",
    "capacity",
    "stats",
    "countdown",
    "clock",
    "weather",
    "system",
    "quote",
    "tip",
    "command",
    "markdown",
];

/// News & discovery widget kinds rendered from the feed cache (`digest` stays a placeholder
/// until the AI digest lands).
pub const NEWS_WIDGET_KINDS: [&str; 6] = [
    "feed",
    "github_trending",
    "oss_news",
    "releases",
    "arxiv",
    "digest",
];

/// Work-integration widget kinds rendered from the GitHub sync cache.
pub const GITHUB_WIDGET_KINDS: [&str; 3] = ["github_inbox", "github_notifications", "repo_pulse"];
/// Work-integration widget kinds rendered from the Linear sync cache.
pub const LINEAR_WIDGET_KINDS: [&str; 1] = ["linear"];
/// Jira work-integration widget kind, rendered from the Jira sync cache.
pub const JIRA_WIDGET_KINDS: [&str; 1] = ["jira"];

impl WidgetConfig {
    /// Construct a widget with basic grid coordinates.
    pub fn new(kind: impl Into<String>, col: u16, row: u16, w: u16, h: u16) -> Self {
        Self {
            kind: kind.into(),
            col,
            row,
            w,
            h,
            ..Self::default()
        }
    }
}

// ---------------------------------------------------------------------------
// keys.toml
// ---------------------------------------------------------------------------

/// Same-scope keybinding collision detected during validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCollision {
    /// Keymap scope name (e.g. `"global"`, `"lists"`).
    pub scope: &'static str,
    /// Conflicting key chord.
    pub key: String,
    /// Action names bound to the same key chord.
    pub actions: Vec<String>,
}

/// Top-level `keys.toml` schema (§12.4).
///
/// Each table maps `action_name -> key_chord` (`""` unbinds the action).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    pub global: BTreeMap<String, String>,
    pub lists: BTreeMap<String, String>,
    pub today: BTreeMap<String, String>,
    pub calendar: BTreeMap<String, String>,
    pub home: BTreeMap<String, String>,
    pub feeds: BTreeMap<String, String>,
    pub proposal: BTreeMap<String, String>,
    pub triage: BTreeMap<String, String>,
    pub layout_editor: BTreeMap<String, String>,
}

impl KeysConfig {
    /// Parse `keys.toml` content with structured diagnostics.
    pub fn parse_toml(content: &str, path: impl Into<String>) -> Result<Self, ConfigError> {
        let path = path.into();
        parse_toml_with_context(content, &path)
    }

    /// Detect any duplicate non-empty key bindings within the same scope.
    pub fn find_collisions(&self) -> Vec<KeyCollision> {
        let scopes: [(&'static str, &BTreeMap<String, String>); 9] = [
            ("global", &self.global),
            ("lists", &self.lists),
            ("today", &self.today),
            ("calendar", &self.calendar),
            ("home", &self.home),
            ("feeds", &self.feeds),
            ("proposal", &self.proposal),
            ("triage", &self.triage),
            ("layout_editor", &self.layout_editor),
        ];

        let mut collisions = Vec::new();
        for (scope, map) in scopes {
            let mut by_key: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for (action, key) in map {
                let trimmed = key.trim();
                if trimmed.is_empty() {
                    continue;
                }
                by_key.entry(trimmed).or_default().push(action.clone());
            }
            for (key, actions) in by_key {
                if actions.len() > 1 {
                    collisions.push(KeyCollision {
                        scope,
                        key: key.to_owned(),
                        actions,
                    });
                }
            }
        }
        collisions
    }
}

// ---------------------------------------------------------------------------
// feeds.toml
// ---------------------------------------------------------------------------

/// Top-level `feeds.toml` schema (§7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedsConfig {
    /// Interest keywords boosted and badged in merged feeds (default `["ai", "tui"]`).
    pub interests: Vec<String>,
    /// Enabled public aggregator presets.
    pub aggregators: Vec<String>,
    /// GitHub Trending scraper settings.
    pub github_trending: GithubTrendingConfig,
    /// Curated open-source RSS/Atom bundle (`oss_news`).
    pub oss_news: Vec<FeedSourceConfig>,
    /// User-added custom RSS/Atom/JSON Feed sources.
    pub custom: Vec<FeedSourceConfig>,
    /// Watched GitHub release repositories (`"owner/repo"`).
    pub releases: Vec<String>,
    /// Whether the opt-in arXiv preset is enabled (default `false`).
    pub arxiv_enabled: bool,
    /// arXiv RSS categories polled when `arxiv_enabled` is set (default `["cs.AI"]`).
    pub arxiv_categories: Vec<String>,
    /// Mute rules (`[[mute]]`).
    pub mute: Vec<FeedMuteConfig>,
    /// Refresh intervals, fetch caps, and retention settings.
    pub refresh: FeedRefreshConfig,
    /// Optional API base-URL overrides (`[endpoints]`, for mirrors and local testing). Omitted
    /// from the rendered file while every value is unset.
    #[serde(skip_serializing_if = "FeedEndpoints::is_unset")]
    pub endpoints: FeedEndpoints,
}

impl Default for FeedsConfig {
    fn default() -> Self {
        Self {
            interests: vec!["ai".to_owned(), "tui".to_owned()],
            aggregators: vec![
                "hn:top".to_owned(),
                "lobsters:hottest".to_owned(),
                "devto:top".to_owned(),
            ],
            github_trending: GithubTrendingConfig::default(),
            oss_news: vec![
                FeedSourceConfig::new("This Week in Rust", "https://this-week-in-rust.org/rss.xml"),
                FeedSourceConfig::new("The Rust Blog", "https://blog.rust-lang.org/feed.xml"),
                FeedSourceConfig::new("GitHub Blog", "https://github.blog/feed/"),
                FeedSourceConfig::new("Changelog News", "https://changelog.com/news/feed"),
                FeedSourceConfig::new("LWN Headlines", "https://lwn.net/headlines/rss"),
                FeedSourceConfig::new("OpenSSF Blog", "https://openssf.org/feed/"),
            ],
            custom: Vec::new(),
            releases: Vec::new(),
            arxiv_enabled: false,
            arxiv_categories: vec!["cs.AI".to_owned()],
            mute: Vec::new(),
            refresh: FeedRefreshConfig::default(),
            endpoints: FeedEndpoints::default(),
        }
    }
}

impl FeedsConfig {
    /// Parse `feeds.toml` content with structured diagnostics and validate it.
    pub fn parse_toml(content: &str, path: impl Into<String>) -> Result<Self, ConfigError> {
        let path = path.into();
        let cfg: Self = parse_toml_with_context(content, &path)?;
        cfg.validate(&path)?;
        Ok(cfg)
    }

    /// Validate feed refresh intervals and trending window settings.
    pub fn validate(&self, path: &str) -> Result<(), ConfigError> {
        match self.github_trending.since.as_str() {
            "daily" | "weekly" | "monthly" => {}
            other => {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: "github_trending.since".to_owned(),
                    message: format!("expected daily|weekly|monthly, got `{other}`"),
                });
            }
        }
        if self.refresh.aggregator_minutes < 5 {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "refresh.aggregator_minutes".to_owned(),
                message: "must be at least 5 minutes".to_owned(),
            });
        }
        if self.refresh.max_items_per_poll == 0 {
            return Err(ConfigError::Validation {
                path: path.to_owned(),
                field: "refresh.max_items_per_poll".to_owned(),
                message: "must be at least 1".to_owned(),
            });
        }
        for (idx, rule) in self.mute.iter().enumerate() {
            if !matches!(rule.kind.as_str(), "source" | "domain" | "keyword") {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: format!("mute[{idx}].kind"),
                    message: format!("expected source|domain|keyword, got `{}`", rule.kind),
                });
            }
            if rule.value.trim().is_empty() {
                return Err(ConfigError::Validation {
                    path: path.to_owned(),
                    field: format!("mute[{idx}].value"),
                    message: "must not be empty".to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// `[endpoints]` section of `feeds.toml`: base-URL overrides for the built-in fetchers.
///
/// Every field defaults to the public endpoint when unset (`None`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedEndpoints {
    /// Hacker News Algolia API base (default `https://hn.algolia.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hn_algolia: Option<String>,
    /// Hacker News Firebase API base (default `https://hacker-news.firebaseio.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hn_firebase: Option<String>,
    /// Lobsters base (default `https://lobste.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lobsters: Option<String>,
    /// dev.to base (default `https://dev.to`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devto: Option<String>,
    /// GitHub web base for Trending and `releases.atom` (default `https://github.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_web: Option<String>,
    /// GitHub REST API base for the Trending fallback (default `https://api.github.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_api: Option<String>,
    /// arXiv RSS base (default `https://rss.arxiv.org`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arxiv: Option<String>,
}

impl FeedEndpoints {
    /// `true` when no override is set (the section is then omitted when rendering).
    #[must_use]
    pub fn is_unset(&self) -> bool {
        self == &Self::default()
    }
}

/// `[github_trending]` section of `feeds.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubTrendingConfig {
    pub enabled: bool,
    pub languages: Vec<String>,
    pub since: String,
}

impl Default for GithubTrendingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            languages: Vec::new(),
            since: "daily".to_owned(),
        }
    }
}

/// A single RSS/Atom/JSON feed source entry. A missing `enabled` key means enabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedSourceConfig {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub refresh_minutes: Option<u64>,
}

impl Default for FeedSourceConfig {
    fn default() -> Self {
        Self::new("", "")
    }
}

impl FeedSourceConfig {
    /// Construct an enabled feed source entry.
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            enabled: true,
            refresh_minutes: None,
        }
    }
}

/// A feed mute rule (`[[mute]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedMuteConfig {
    /// Rule type: `"source"`, `"domain"`, or `"keyword"`.
    pub kind: String,
    /// Value matched by the rule.
    pub value: String,
}

/// `[refresh]` section of `feeds.toml` (§7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedRefreshConfig {
    /// Aggregator refresh interval in minutes when TUI is open (default 15, floor 5).
    pub aggregator_minutes: u64,
    /// RSS/Atom & GitHub releases refresh interval in minutes (default 60).
    pub rss_minutes: u64,
    /// Daemon-only minimum floor in minutes (default 30).
    pub daemon_floor_minutes: u64,
    /// Maximum items ingested per source per poll (default 50).
    pub max_items_per_poll: usize,
    /// Retention in days for unsaved items (default 30).
    pub retention_days: u64,
    /// Readability cache retention in days for unsaved items (default 7).
    pub readability_cache_days: u64,
}

impl Default for FeedRefreshConfig {
    fn default() -> Self {
        Self {
            aggregator_minutes: 15,
            rss_minutes: 60,
            daemon_floor_minutes: 30,
            max_items_per_poll: 50,
            retention_days: 30,
            readability_cache_days: 7,
        }
    }
}

// ---------------------------------------------------------------------------
// Internal TOML parsing helper with 1-based line/column diagnostics
// ---------------------------------------------------------------------------

fn parse_toml_with_context<T>(content: &str, path: &str) -> Result<T, ConfigError>
where
    T: for<'de> Deserialize<'de>,
{
    toml::from_str(content).map_err(|err| {
        let (line, column) = err
            .span()
            .map(|span| byte_offset_to_line_col(content, span.start))
            .map_or((None, None), |(l, c)| (Some(l), Some(c)));

        ConfigError::Parse {
            path: path.to_owned(),
            line,
            column,
            message: err.message().to_owned(),
        }
    })
}

fn byte_offset_to_line_col(content: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(content.len());
    let prefix = &content[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = prefix
        .rfind('\n')
        .map_or(prefix.chars().count() + 1, |idx| {
            prefix[idx + 1..].chars().count() + 1
        });
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_section_defaults_to_read_only_and_rejects_unknown_keys() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.mcp, McpConfig::default());
        assert!(config.mcp.read_only);
        assert!(config.mcp.allowed_workspaces.is_empty());
        assert!(config.mcp.excluded_workspaces.is_empty());

        let config: Config = toml::from_str(
            "[mcp]\nread_only = false\nallowed_workspaces = [\"personal\"]\nexcluded_workspaces = [\"northwind\"]\n",
        )
        .unwrap();
        assert!(!config.mcp.read_only);
        assert_eq!(config.mcp.allowed_workspaces, ["personal"]);
        assert_eq!(config.mcp.excluded_workspaces, ["northwind"]);

        // A misspelt key must not silently fall back to "nothing excluded".
        assert!(toml::from_str::<Config>("[mcp]\nexcluded_workspace = [\"northwind\"]\n").is_err());
        assert!(toml::from_str::<Config>("[mcp]\nread_only = \"no\"\n").is_err());
    }

    #[test]
    fn mcp_section_parses_on_its_own_even_when_another_section_is_invalid() {
        assert_eq!(
            McpConfig::parse_section("[ui]\ntheme = \"dusk\"\n"),
            Ok(None)
        );
        let parsed =
            McpConfig::parse_section("[ui]\nanimations = \"nope\"\n\n[mcp]\nread_only = false\n");
        assert_eq!(parsed.unwrap().map(|m| m.read_only), Some(false));
        assert!(McpConfig::parse_section("[mcp]\nread_only = 3\n").is_err());
        assert!(McpConfig::parse_section("[mcp]\nallowed = []\n").is_err());
        assert!(McpConfig::parse_section("[mcp\n").is_err());
    }

    #[test]
    fn defaults_are_valid() {
        let config = Config::default();
        config.validate("config.toml").unwrap();
        assert_eq!(config.ui.preset, UiPreset::Rail);
        assert_eq!(config.ui.theme, "dusk");
        assert!(!config.launch.autostart_tui);
        assert_eq!(config.ai.provider, "auto");
        assert_eq!(config.ai.monthly_token_budget, 5_000_000);

        let home = HomeConfig::default();
        home.validate("home.toml").unwrap();
        assert_eq!(home.page.len(), 2);
        assert_eq!(home.page[0].name, "Home");
        assert_eq!(home.page[1].name, "News");

        let feeds = FeedsConfig::default();
        feeds.validate("feeds.toml").unwrap();
        assert_eq!(feeds.interests, vec!["ai", "tui"]);
        assert_eq!(feeds.oss_news.len(), 6);
    }

    #[test]
    fn partial_toml_fills_defaults() {
        let cfg = Config::parse_toml(
            r#"
[ui]
preset = "cockpit"
animations = false
"#,
            "/tmp/config.toml",
        )
        .unwrap();

        assert_eq!(cfg.ui.preset, UiPreset::Cockpit);
        assert!(!cfg.ui.animations);
        assert_eq!(cfg.ui.theme, "dusk");
        assert_eq!(cfg.ai.provider, "auto");
        assert!(cfg.ui.images, "inline reader images default on");
    }

    #[test]
    fn ui_images_toggle_parses_independently_of_animations() {
        let cfg = Config::parse_toml("[ui]\nimages = false\n", "/tmp/config.toml").unwrap();
        assert!(!cfg.ui.images);
        assert!(cfg.ui.animations);
    }

    #[test]
    fn invalid_toml_reports_path_and_line() {
        let bad_toml = "[ui]\npreset = \"rail\"\ntheme = [unclosed\n";
        let err = Config::parse_toml(bad_toml, "/etc/muster/config.toml").unwrap_err();
        match &err {
            ConfigError::Parse { path, line, .. } => {
                assert_eq!(path, "/etc/muster/config.toml");
                assert_eq!(*line, Some(3));
            }
            other => panic!("expected Parse error, got {other:?}"),
        }
        let rendered = err.to_string();
        assert!(rendered.contains("/etc/muster/config.toml:3:"));
    }

    #[test]
    fn validation_catches_bad_values() {
        let err = Config::parse_toml(
            r#"
[ai]
cache_read_weight = 1.5
"#,
            "config.toml",
        )
        .unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation { field, .. } if field == "ai.cache_read_weight")
        );

        let err = FeedsConfig::parse_toml(
            r#"
[refresh]
aggregator_minutes = 2
"#,
            "feeds.toml",
        )
        .unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation { field, .. } if field == "refresh.aggregator_minutes")
        );
    }

    #[test]
    fn widget_options_parse_and_round_trip_without_touching_defaults() {
        let home = HomeConfig::parse_toml(
            r#"
[[page]]
name = "Ambient"
context = "acme"

  [[page.widget]]
  type = "weather"
  col = 0
  row = 0
  w = 4
  h = 4
  latitude = 52.52
  longitude = 13.41
  location = "Berlin"
  units = "fahrenheit"
  refresh = 900

  [[page.widget]]
  type = "countdown"
  col = 4
  row = 0
  w = 4
  h = 3
  dates = { launch = "2027-03-01" }

  [[page.widget]]
  type = "command"
  col = 8
  row = 0
  w = 4
  h = 4
  command = "gh pr status"
  timeout = 5
  unknown_future_key = true
"#,
            "home.toml",
        )
        .unwrap();
        let w = &home.page[0].widget;
        assert_eq!(w[0].latitude, Some(Coordinate(52.52)));
        assert_eq!(w[0].units.as_deref(), Some("fahrenheit"));
        assert_eq!(w[1].dates["launch"], "2027-03-01");
        assert_eq!(w[2].command.as_deref(), Some("gh pr status"));
        assert_eq!(w[2].timeout, Some(5));
        let text = toml::to_string(&home).unwrap();
        assert_eq!(HomeConfig::parse_toml(&text, "home.toml").unwrap(), home);

        // New optional keys are skipped when unset: the default seed renders as before.
        let default_text = toml::to_string(&HomeConfig::default()).unwrap();
        for key in ["latitude", "command", "timezones", "dates", "path", "days"] {
            assert!(
                !default_text.contains(key),
                "{key} leaked into default home.toml"
            );
        }
        assert!(LOCAL_WIDGET_KINDS.contains(&"markdown"));
        assert!(NEWS_WIDGET_KINDS.contains(&"feed"));
    }

    #[test]
    fn keymap_detects_same_scope_collisions_and_ignores_unbinds() {
        let keys = KeysConfig::parse_toml(
            r#"
[global]
quit = "q"
quick_add = "q"
help = ""
settings = ""
"#,
            "keys.toml",
        )
        .unwrap();

        let collisions = keys.find_collisions();
        assert_eq!(collisions.len(), 1);
        assert_eq!(collisions[0].scope, "global");
        assert_eq!(collisions[0].key, "q");
        assert_eq!(collisions[0].actions, vec!["quick_add", "quit"]);
    }
    #[test]
    fn feeds_mute_kinds_and_endpoints_validate() {
        let err =
            FeedsConfig::parse_toml("[[mute]]\nkind = \"author\"\nvalue = \"x\"\n", "feeds.toml")
                .unwrap_err();
        assert!(matches!(err, ConfigError::Validation { field, .. } if field == "mute[0].kind"));

        let err = FeedsConfig::parse_toml(
            "[[mute]]\nkind = \"keyword\"\nvalue = \"  \"\n",
            "feeds.toml",
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Validation { field, .. } if field == "mute[0].value"));

        let cfg = FeedsConfig::parse_toml(
            "[endpoints]\nlobsters = \"http://127.0.0.1:9\"\n\n[[mute]]\nkind = \"domain\"\nvalue = \"example.com\"\n",
            "feeds.toml",
        )
        .unwrap();
        assert_eq!(
            cfg.endpoints.lobsters.as_deref(),
            Some("http://127.0.0.1:9")
        );
        assert!(cfg.endpoints.hn_algolia.is_none());
        assert_eq!(cfg.arxiv_categories, vec!["cs.AI"]);

        // Unset endpoints are omitted from the rendered default file.
        let rendered = toml::to_string(&FeedsConfig::default()).unwrap();
        assert!(!rendered.contains("[endpoints]"));
    }

    #[test]
    fn daemon_section_defaults_and_validation() {
        let cfg = Config::parse_toml("", "config.toml").unwrap();
        assert_eq!(cfg.daemon, DaemonConfig::default());
        assert_eq!(cfg.daemon.sync_minutes, 15);
        assert_eq!(cfg.daemon.tui_sync_minutes, 5);

        let cfg = Config::parse_toml(
            "[daemon]\nsync_minutes = 20\nkeep_alive = false\n",
            "config.toml",
        )
        .unwrap();
        assert_eq!(cfg.daemon.sync_minutes, 20);
        assert!(!cfg.daemon.keep_alive);

        let err =
            Config::parse_toml("[daemon]\nreminder_poll_secs = 0\n", "config.toml").unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation { field, .. } if field == "daemon.reminder_poll_secs")
        );
    }

    /// Unknown `[[page.widget]]` (and `[[page]]`) keys are listed, known keys
    /// are not, and every field `WidgetConfig` serialises is a known key.
    #[test]
    fn p85_home_toml_unknown_widget_keys_are_reported() {
        let text = r#"
[[page]]
name = "Home"
colour = "blue"

[[page.widget]]
type = "brief"
x = 7
y = 0
w = 4
h = 3

[[page.widget]]
type = "agenda"
col = 4
row = 0
w = 4
h = 3
"#;
        assert!(
            HomeConfig::parse_toml(text, "home.toml").is_ok(),
            "still valid"
        );
        assert_eq!(
            HomeConfig::unknown_keys(text),
            [
                "page[0].colour",
                "page[0].widget[0].x",
                "page[0].widget[0].y"
            ]
        );
        assert!(HomeConfig::unknown_keys("not = [valid").is_empty());
        let full = WidgetConfig {
            title: Some("t".into()),
            refresh: Some(1),
            view: Some("v".into()),
            language: vec!["rust".into()],
            since: Some("daily".into()),
            sources: vec!["hn:top".into()],
            path: Some("p".into()),
            command: Some("c".into()),
            timeout: Some(1),
            dates: [("a".to_owned(), "2027-01-01".to_owned())].into(),
            timezones: vec!["UTC".into()],
            latitude: Some(Coordinate(1.0)),
            longitude: Some(Coordinate(1.0)),
            location: Some("l".into()),
            units: Some("celsius".into()),
            days: Some(2),
            ..WidgetConfig::new("weather", 0, 0, 1, 1)
        };
        let home = HomeConfig {
            page: vec![HomePageConfig {
                name: "P".into(),
                context: Some("acme".into()),
                widget: vec![full],
            }],
        };
        let text = toml::to_string(&home).unwrap();
        assert_eq!(
            HomeConfig::unknown_keys(&text),
            Vec::<String>::new(),
            "{text}"
        );
    }
}
