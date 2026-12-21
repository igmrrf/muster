//! Token-based theme engine with built-in palettes, custom TOML themes,
//! `NO_COLOR` / `--no-color`, and Truecolor -> 256 -> ANSI 16 fallback (SPEC §12.1).

use std::fs;
use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};

/// Detected or forced terminal colour capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorCapability {
    /// Full 24-bit RGB colour (`COLORTERM=truecolor|24bit`).
    TrueColor,
    /// xterm 256-colour palette (`TERM=*256color*`).
    Ansi256,
    /// Standard 16-colour ANSI palette.
    Ansi16,
    /// Colour disabled (`NO_COLOR`, `--no-color`, or `ui.no_color = true`).
    NoColor,
}

impl ColorCapability {
    /// Detect terminal colour capability from environment variables and explicit flags.
    #[must_use]
    pub fn detect(no_color_flag: bool) -> Self {
        let no_color_env = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let colorterm = std::env::var("COLORTERM").ok();
        let term = std::env::var("TERM").ok();
        Self::from_env(
            no_color_flag || no_color_env,
            colorterm.as_deref(),
            term.as_deref(),
        )
    }

    /// Pure detection helper for deterministic unit tests.
    #[must_use]
    pub fn from_env(no_color: bool, colorterm: Option<&str>, term: Option<&str>) -> Self {
        if no_color {
            return Self::NoColor;
        }
        if let Some(ct) = colorterm {
            let lower = ct.to_ascii_lowercase();
            if lower.contains("truecolor") || lower.contains("24bit") {
                return Self::TrueColor;
            }
        }
        if let Some(t) = term {
            let lower = t.to_ascii_lowercase();
            if lower.contains("256color") || lower.contains("kitty") || lower.contains("ghostty") {
                return Self::Ansi256;
            }
            if lower == "dumb" {
                return Self::NoColor;
            }
        }
        Self::Ansi16
    }

    /// Adapt any [`Color`] to this capability level.
    #[must_use]
    pub fn adapt(self, color: Color) -> Color {
        match self {
            Self::NoColor => Color::Reset,
            Self::TrueColor => color,
            Self::Ansi256 => match color {
                Color::Rgb(r, g, b) => Color::Indexed(rgb_to_ansi256(r, g, b)),
                other => other,
            },
            Self::Ansi16 => match color {
                Color::Rgb(r, g, b) => rgb_to_ansi16(r, g, b),
                Color::Indexed(idx) => indexed_to_ansi16(idx),
                other => other,
            },
        }
    }
}

/// Built-in theme names shipped with Muster (§12.1).
pub const BUILTIN_THEMES: [&str; 9] = [
    "dusk",
    "light",
    "terminal",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "gruvbox",
    "rose-pine",
    "nord",
];

/// Semantic colour tokens (`opaline`-style, SPEC §12.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeTokens {
    pub bg: Color,
    pub surface: Color,
    pub border: Color,
    pub border_focus: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub danger: Color,
    pub warn: Color,
    pub ok: Color,
    pub info: Color,
    /// Accent used for external mirrored items (violet by default).
    pub external: Color,
}

/// Resolved runtime theme with active colour capability applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub capability: ColorCapability,
    pub tokens: ThemeTokens,
}

/// Optional TOML file schema for custom user themes (`~/.config/muster/themes/<name>.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeFile {
    pub bg: Option<String>,
    pub surface: Option<String>,
    pub border: Option<String>,
    pub border_focus: Option<String>,
    pub text: Option<String>,
    pub text_muted: Option<String>,
    pub accent: Option<String>,
    pub danger: Option<String>,
    pub warn: Option<String>,
    pub ok: Option<String>,
    pub info: Option<String>,
    pub external: Option<String>,
}

impl Theme {
    /// Resolve a theme by name (built-in or `<themes_dir>/<name>.toml`), applying `capability`.
    /// Falls back to `"dusk"` if the named theme is unknown.
    #[must_use]
    pub fn load(name: &str, themes_dir: Option<&Path>, capability: ColorCapability) -> Self {
        let normalized = name.trim().to_ascii_lowercase();
        let (resolved_name, raw_tokens) = if let Some(tokens) = builtin_tokens(&normalized) {
            (normalized, tokens)
        } else if let Some(dir) = themes_dir
            && let Some(tokens) = load_custom_theme_file(dir, &normalized)
        {
            (normalized, tokens)
        } else {
            ("dusk".to_owned(), builtin_dusk())
        };

        Self {
            name: resolved_name,
            capability,
            tokens: adapt_tokens(raw_tokens, capability),
        }
    }

    /// Construct a built-in theme directly with a given capability (convenient for tests).
    #[must_use]
    pub fn builtin(name: &str, capability: ColorCapability) -> Self {
        Self::load(name, None, capability)
    }

    /// Cycle to the next built-in theme name.
    #[must_use]
    pub fn next_builtin_name(current: &str) -> &'static str {
        let idx = BUILTIN_THEMES
            .iter()
            .position(|&t| t.eq_ignore_ascii_case(current))
            .map_or(0, |i| (i + 1) % BUILTIN_THEMES.len());
        BUILTIN_THEMES[idx]
    }

    /// Parse a workspace/user colour string (`#rrggbb` or named colour), ensure >= 3:1 contrast
    /// against the active theme's backgrounds, and adapt it to capability.
    #[must_use]
    pub fn resolve_color(&self, raw: Option<&str>, fallback: Color) -> Color {
        let base = raw.and_then(parse_color).unwrap_or(fallback);
        if self.capability == ColorCapability::NoColor {
            return Color::Reset;
        }
        let adjusted = if let Some(rgb) = color_to_rgb(base) {
            let mut bgs = Vec::with_capacity(2);
            if let Some(bg) = color_to_rgb(self.tokens.bg) {
                bgs.push(bg);
            }
            if let Some(surf) = color_to_rgb(self.tokens.surface) {
                bgs.push(surf);
            }
            // Quantizing to the 256-colour palette can pull a colour that just passed back
            // under 3:1, so raise the target until the quantized colour itself passes.
            let mut target = 3.1;
            loop {
                let candidate = adjust_contrast_if_needed(rgb, &bgs, target)
                    .map_or(base, |(r, g, b)| Color::Rgb(r, g, b));
                let adapted = self.capability.adapt(candidate);
                let passes = self.capability != ColorCapability::Ansi256
                    || self.ansi256_contrast_ok(adapted, 3.0);
                if passes || target >= 21.0 {
                    return adapted;
                }
                target += 0.25;
            }
        } else {
            base
        };
        self.capability.adapt(adjusted)
    }

    /// Whether `fg` reaches `min_ratio` against both the theme background and surface, measured
    /// on the colours an xterm-compatible terminal actually draws for 256-colour indexes.
    fn ansi256_contrast_ok(&self, fg: Color, min_ratio: f64) -> bool {
        let Some(fg) = xterm256_rgb(fg) else {
            return true;
        };
        [self.tokens.bg, self.tokens.surface]
            .into_iter()
            .filter_map(xterm256_rgb)
            .all(|bg| rgb_contrast(fg, bg) >= min_ratio)
    }

    /// Base canvas style (`fg = text, bg = bg`).
    #[must_use]
    pub fn base_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default();
        }
        Style::default().fg(self.tokens.text).bg(self.tokens.bg)
    }

    /// Elevated surface style (`fg = text, bg = surface`).
    #[must_use]
    pub fn surface_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default();
        }
        Style::default()
            .fg(self.tokens.text)
            .bg(self.tokens.surface)
    }

    /// Muted text style.
    #[must_use]
    pub fn muted_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::DIM);
        }
        Style::default().fg(self.tokens.text_muted)
    }

    /// Border style (focused vs unfocused).
    #[must_use]
    pub fn border_style(&self, focused: bool) -> Style {
        if self.capability == ColorCapability::NoColor {
            return if focused {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::DIM)
            };
        }
        if focused {
            Style::default()
                .fg(self.tokens.border_focus)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.tokens.border)
        }
    }

    /// Accent highlight style.
    #[must_use]
    pub fn accent_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::BOLD);
        }
        Style::default()
            .fg(self.tokens.accent)
            .add_modifier(Modifier::BOLD)
    }

    /// Selected list row / reversed badge style.
    #[must_use]
    pub fn selected_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::REVERSED);
        }
        if self.tokens.bg == Color::Reset && self.tokens.surface == Color::Black {
            return Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        Style::default()
            .fg(self.tokens.text)
            .bg(self.tokens.surface)
            .add_modifier(Modifier::BOLD)
    }

    /// Reversed high-contrast label (used in `cockpit` tiles and active badges).
    #[must_use]
    pub fn reversed_accent_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        Style::default()
            .fg(self.tokens.bg)
            .bg(self.tokens.accent)
            .add_modifier(Modifier::BOLD)
    }

    /// Semantic styles.
    #[must_use]
    pub fn danger_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        }
        Style::default().fg(self.tokens.danger)
    }

    #[must_use]
    pub fn warn_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::BOLD);
        }
        Style::default().fg(self.tokens.warn)
    }

    #[must_use]
    pub fn ok_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default();
        }
        Style::default().fg(self.tokens.ok)
    }

    #[must_use]
    pub fn info_style(&self) -> Style {
        if self.capability == ColorCapability::NoColor {
            return Style::default().add_modifier(Modifier::ITALIC);
        }
        Style::default().fg(self.tokens.info)
    }
}

fn adapt_tokens(tokens: ThemeTokens, cap: ColorCapability) -> ThemeTokens {
    ThemeTokens {
        bg: cap.adapt(tokens.bg),
        surface: cap.adapt(tokens.surface),
        border: cap.adapt(tokens.border),
        border_focus: cap.adapt(tokens.border_focus),
        text: cap.adapt(tokens.text),
        text_muted: cap.adapt(tokens.text_muted),
        accent: cap.adapt(tokens.accent),
        danger: cap.adapt(tokens.danger),
        warn: cap.adapt(tokens.warn),
        ok: cap.adapt(tokens.ok),
        info: cap.adapt(tokens.info),
        external: cap.adapt(tokens.external),
    }
}

fn load_custom_theme_file(themes_dir: &Path, name: &str) -> Option<ThemeTokens> {
    let path = themes_dir.join(format!("{name}.toml"));
    let content = fs::read_to_string(path).ok()?;
    parse_custom_theme_toml(&content)
}

/// Parse custom theme TOML content, layering overrides over `dusk` defaults.
#[must_use]
pub fn parse_custom_theme_toml(content: &str) -> Option<ThemeTokens> {
    let file: CustomThemeFile = toml::from_str(content).ok()?;
    let base = builtin_dusk();
    Some(ThemeTokens {
        bg: file.bg.as_deref().and_then(parse_color).unwrap_or(base.bg),
        surface: file
            .surface
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.surface),
        border: file
            .border
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.border),
        border_focus: file
            .border_focus
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.border_focus),
        text: file
            .text
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.text),
        text_muted: file
            .text_muted
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.text_muted),
        accent: file
            .accent
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.accent),
        danger: file
            .danger
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.danger),
        warn: file
            .warn
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.warn),
        ok: file.ok.as_deref().and_then(parse_color).unwrap_or(base.ok),
        info: file
            .info
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.info),
        external: file
            .external
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(base.external),
    })
}

/// Parse a hex (`#RRGGBB`) or named ANSI colour string.
#[must_use]
pub fn parse_color(raw: &str) -> Option<Color> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#')
        && hex.len() == 6
    {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(Color::Rgb(r, g, b));
    }

    match trimmed.to_ascii_lowercase().as_str() {
        "reset" => Some(Color::Reset),
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" | "amber" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" | "violet" | "purple" => Some(Color::Magenta),
        "cyan" | "teal" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "dark_gray" | "darkgray" | "dark_grey" => Some(Color::DarkGray),
        "light_red" => Some(Color::LightRed),
        "light_green" => Some(Color::LightGreen),
        "light_yellow" => Some(Color::LightYellow),
        "light_blue" => Some(Color::LightBlue),
        "light_magenta" => Some(Color::LightMagenta),
        "light_cyan" => Some(Color::LightCyan),
        "white" => Some(Color::White),
        _ => None,
    }
}

fn builtin_tokens(name: &str) -> Option<ThemeTokens> {
    match name {
        "dusk" => Some(builtin_dusk()),
        "light" => Some(builtin_light()),
        "terminal" => Some(builtin_terminal()),
        "catppuccin-mocha" => Some(builtin_catppuccin_mocha()),
        "catppuccin-latte" => Some(builtin_catppuccin_latte()),
        "tokyo-night" => Some(builtin_tokyo_night()),
        "gruvbox" => Some(builtin_gruvbox()),
        "rose-pine" => Some(builtin_rose_pine()),
        "nord" => Some(builtin_nord()),
        _ => None,
    }
}

const fn builtin_dusk() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(17, 19, 24),
        surface: Color::Rgb(26, 29, 38),
        border: Color::Rgb(54, 60, 74),
        border_focus: Color::Rgb(122, 162, 247),
        text: Color::Rgb(220, 224, 232),
        text_muted: Color::Rgb(128, 136, 152),
        accent: Color::Rgb(122, 162, 247),
        danger: Color::Rgb(235, 111, 128),
        warn: Color::Rgb(236, 184, 102),
        ok: Color::Rgb(138, 196, 146),
        info: Color::Rgb(116, 178, 232),
        external: Color::Rgb(180, 142, 234),
    }
}

const fn builtin_light() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(248, 249, 251),
        surface: Color::Rgb(236, 239, 244),
        border: Color::Rgb(196, 202, 214),
        border_focus: Color::Rgb(37, 99, 235),
        text: Color::Rgb(24, 28, 36),
        text_muted: Color::Rgb(100, 110, 128),
        accent: Color::Rgb(37, 99, 235),
        danger: Color::Rgb(204, 41, 54),
        warn: Color::Rgb(180, 110, 12),
        ok: Color::Rgb(34, 134, 58),
        info: Color::Rgb(29, 112, 184),
        external: Color::Rgb(124, 58, 237),
    }
}

const fn builtin_terminal() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Reset,
        surface: Color::Black,
        border: Color::DarkGray,
        border_focus: Color::Blue,
        text: Color::Reset,
        text_muted: Color::DarkGray,
        accent: Color::Blue,
        danger: Color::Red,
        warn: Color::Yellow,
        ok: Color::Green,
        info: Color::Cyan,
        external: Color::Magenta,
    }
}

const fn builtin_catppuccin_mocha() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(30, 30, 46),
        surface: Color::Rgb(49, 50, 68),
        border: Color::Rgb(88, 91, 112),
        border_focus: Color::Rgb(137, 180, 250),
        text: Color::Rgb(205, 214, 244),
        text_muted: Color::Rgb(147, 153, 178),
        accent: Color::Rgb(137, 180, 250),
        danger: Color::Rgb(243, 139, 168),
        warn: Color::Rgb(249, 226, 175),
        ok: Color::Rgb(166, 227, 161),
        info: Color::Rgb(137, 220, 235),
        external: Color::Rgb(203, 166, 247),
    }
}

const fn builtin_catppuccin_latte() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(239, 241, 245),
        surface: Color::Rgb(220, 224, 232),
        border: Color::Rgb(172, 176, 190),
        border_focus: Color::Rgb(30, 102, 245),
        text: Color::Rgb(76, 79, 105),
        text_muted: Color::Rgb(108, 111, 133),
        accent: Color::Rgb(30, 102, 245),
        danger: Color::Rgb(210, 15, 57),
        warn: Color::Rgb(223, 142, 29),
        ok: Color::Rgb(40, 128, 30),
        info: Color::Rgb(32, 159, 181),
        external: Color::Rgb(136, 57, 239),
    }
}

const fn builtin_tokyo_night() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(26, 27, 38),
        surface: Color::Rgb(36, 40, 59),
        border: Color::Rgb(65, 72, 104),
        border_focus: Color::Rgb(122, 162, 247),
        text: Color::Rgb(192, 202, 245),
        text_muted: Color::Rgb(115, 122, 162),
        accent: Color::Rgb(122, 162, 247),
        danger: Color::Rgb(247, 118, 142),
        warn: Color::Rgb(224, 175, 104),
        ok: Color::Rgb(158, 206, 106),
        info: Color::Rgb(125, 207, 255),
        external: Color::Rgb(187, 154, 247),
    }
}

const fn builtin_gruvbox() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(40, 40, 40),
        surface: Color::Rgb(60, 56, 54),
        border: Color::Rgb(102, 92, 84),
        border_focus: Color::Rgb(250, 189, 47),
        text: Color::Rgb(235, 219, 178),
        text_muted: Color::Rgb(168, 153, 132),
        accent: Color::Rgb(250, 189, 47),
        danger: Color::Rgb(251, 73, 52),
        warn: Color::Rgb(254, 128, 25),
        ok: Color::Rgb(184, 187, 38),
        info: Color::Rgb(131, 165, 152),
        external: Color::Rgb(211, 134, 155),
    }
}

const fn builtin_rose_pine() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(25, 23, 36),
        surface: Color::Rgb(38, 35, 58),
        border: Color::Rgb(82, 79, 103),
        border_focus: Color::Rgb(235, 188, 186),
        text: Color::Rgb(224, 222, 244),
        text_muted: Color::Rgb(144, 140, 170),
        accent: Color::Rgb(235, 188, 186),
        danger: Color::Rgb(235, 111, 146),
        warn: Color::Rgb(246, 193, 119),
        ok: Color::Rgb(156, 207, 216),
        info: Color::Rgb(49, 116, 143),
        external: Color::Rgb(196, 167, 231),
    }
}

const fn builtin_nord() -> ThemeTokens {
    ThemeTokens {
        bg: Color::Rgb(46, 52, 64),
        surface: Color::Rgb(59, 66, 82),
        border: Color::Rgb(76, 86, 106),
        border_focus: Color::Rgb(136, 192, 208),
        text: Color::Rgb(236, 239, 244),
        text_muted: Color::Rgb(156, 166, 184),
        accent: Color::Rgb(136, 192, 208),
        danger: Color::Rgb(191, 97, 106),
        warn: Color::Rgb(235, 203, 139),
        ok: Color::Rgb(163, 190, 140),
        info: Color::Rgb(129, 161, 193),
        external: Color::Rgb(180, 142, 173),
    }
}

/// Quantize 24-bit RGB to xterm 256-colour cube/greyscale index.
fn rgb_to_ansi256(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        if r < 8 {
            return 16;
        }
        if r > 248 {
            return 231;
        }
        return 232 + (((u16::from(r) - 8) * 24) / 247) as u8;
    }
    let ri = (u16::from(r) * 5 / 255) as u8;
    let gi = (u16::from(g) * 5 / 255) as u8;
    let bi = (u16::from(b) * 5 / 255) as u8;
    16 + 36 * ri + 6 * gi + bi
}

/// Quantize 24-bit RGB to nearest standard ANSI 16 colour.
fn rgb_to_ansi16(r: u8, g: u8, b: u8) -> Color {
    let palette: [(Color, u8, u8, u8); 16] = [
        (Color::Black, 0, 0, 0),
        (Color::Red, 180, 40, 40),
        (Color::Green, 40, 160, 60),
        (Color::Yellow, 190, 150, 40),
        (Color::Blue, 50, 90, 200),
        (Color::Magenta, 170, 70, 190),
        (Color::Cyan, 50, 170, 180),
        (Color::Gray, 190, 190, 190),
        (Color::DarkGray, 90, 90, 90),
        (Color::LightRed, 240, 100, 110),
        (Color::LightGreen, 120, 220, 130),
        (Color::LightYellow, 245, 215, 110),
        (Color::LightBlue, 110, 160, 250),
        (Color::LightMagenta, 210, 140, 240),
        (Color::LightCyan, 120, 220, 235),
        (Color::White, 250, 250, 250),
    ];

    let mut best = Color::White;
    let mut best_dist = u32::MAX;
    for (color, pr, pg, pb) in palette {
        let dr = i32::from(r) - i32::from(pr);
        let dg = i32::from(g) - i32::from(pg);
        let db = i32::from(b) - i32::from(pb);
        let dist = (dr * dr + dg * dg + db * db) as u32;
        if dist < best_dist {
            best_dist = dist;
            best = color;
        }
    }
    best
}

fn indexed_to_ansi16(idx: u8) -> Color {
    match idx {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        15 => Color::White,
        16..=231 => {
            let n = idx - 16;
            let r = (n / 36) * 51;
            let g = ((n % 36) / 6) * 51;
            let b = (n % 6) * 51;
            rgb_to_ansi16(r, g, b)
        }
        232..=255 => {
            let v = 8 + (idx - 232) * 10;
            rgb_to_ansi16(v, v, v)
        }
    }
}

/// RGB an xterm-compatible terminal draws for `color`: the 6x6x6 cube uses the levels
/// 0, 95, 135, 175, 215, 255 and the grey ramp `8 + 10n`; other colours use [`color_to_rgb`].
fn xterm256_rgb(color: Color) -> Option<(u8, u8, u8)> {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match color {
        Color::Indexed(idx @ 16..=231) => {
            let n = usize::from(idx - 16);
            Some((LEVELS[n / 36], LEVELS[(n % 36) / 6], LEVELS[n % 6]))
        }
        Color::Indexed(idx @ 232..=255) => {
            let v = 8 + (idx - 232) * 10;
            Some((v, v, v))
        }
        other => color_to_rgb(other),
    }
}

fn color_to_rgb(color: Color) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        Color::Black => Some((0, 0, 0)),
        Color::Red => Some((180, 40, 40)),
        Color::Green => Some((40, 160, 60)),
        Color::Yellow => Some((190, 150, 40)),
        Color::Blue => Some((50, 90, 200)),
        Color::Magenta => Some((170, 70, 190)),
        Color::Cyan => Some((50, 170, 180)),
        Color::Gray => Some((190, 190, 190)),
        Color::DarkGray => Some((90, 90, 90)),
        Color::LightRed => Some((240, 100, 110)),
        Color::LightGreen => Some((120, 220, 130)),
        Color::LightYellow => Some((245, 215, 110)),
        Color::LightBlue => Some((110, 160, 250)),
        Color::LightMagenta => Some((210, 140, 240)),
        Color::LightCyan => Some((120, 220, 235)),
        Color::White => Some((250, 250, 250)),
        Color::Indexed(idx) => match idx {
            0 => color_to_rgb(Color::Black),
            1 => color_to_rgb(Color::Red),
            2 => color_to_rgb(Color::Green),
            3 => color_to_rgb(Color::Yellow),
            4 => color_to_rgb(Color::Blue),
            5 => color_to_rgb(Color::Magenta),
            6 => color_to_rgb(Color::Cyan),
            7 => color_to_rgb(Color::Gray),
            8 => color_to_rgb(Color::DarkGray),
            9 => color_to_rgb(Color::LightRed),
            10 => color_to_rgb(Color::LightGreen),
            11 => color_to_rgb(Color::LightYellow),
            12 => color_to_rgb(Color::LightBlue),
            13 => color_to_rgb(Color::LightMagenta),
            14 => color_to_rgb(Color::LightCyan),
            15 => color_to_rgb(Color::White),
            16..=231 => {
                let n = idx - 16;
                Some((((n / 36) * 51), ((n % 36) / 6) * 51, (n % 6) * 51))
            }
            232..=255 => {
                let v = 8 + (idx - 232) * 10;
                Some((v, v, v))
            }
        },
        Color::Reset => None,
    }
}

fn srgb_to_linear(c: u8) -> f64 {
    let v = f64::from(c) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn rgb_luminance(r: u8, g: u8, b: u8) -> f64 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

fn rgb_contrast(fg: (u8, u8, u8), bg: (u8, u8, u8)) -> f64 {
    let l1 = rgb_luminance(fg.0, fg.1, fg.2);
    let l2 = rgb_luminance(bg.0, bg.1, bg.2);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn adjust_contrast_if_needed(
    fg: (u8, u8, u8),
    bgs: &[(u8, u8, u8)],
    min_ratio: f64,
) -> Option<(u8, u8, u8)> {
    if bgs.is_empty() || bgs.iter().all(|&bg| rgb_contrast(fg, bg) >= min_ratio) {
        return None;
    }
    let avg_bg_lum = bgs
        .iter()
        .map(|&(r, g, b)| rgb_luminance(r, g, b))
        .sum::<f64>()
        / bgs.len() as f64;
    let darken = avg_bg_lum > 0.5;

    let mix = |t: f64| -> (u8, u8, u8) {
        if darken {
            let scale = 1.0 - t;
            (
                (f64::from(fg.0) * scale).round() as u8,
                (f64::from(fg.1) * scale).round() as u8,
                (f64::from(fg.2) * scale).round() as u8,
            )
        } else {
            (
                (f64::from(fg.0) + (255.0 - f64::from(fg.0)) * t).round() as u8,
                (f64::from(fg.1) + (255.0 - f64::from(fg.1)) * t).round() as u8,
                (f64::from(fg.2) + (255.0 - f64::from(fg.2)) * t).round() as u8,
            )
        }
    };

    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        let cand = mix(mid);
        if bgs.iter().all(|&bg| rgb_contrast(cand, bg) >= min_ratio) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(mix(hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_nine_builtin_themes_load_cleanly() {
        for name in BUILTIN_THEMES {
            let theme = Theme::builtin(name, ColorCapability::TrueColor);
            assert_eq!(theme.name, name);
        }
        let terminal = Theme::builtin("terminal", ColorCapability::TrueColor);
        assert_eq!(terminal.tokens.bg, Color::Reset);
        assert_eq!(terminal.tokens.accent, Color::Blue);
    }

    #[test]
    fn no_color_disables_all_token_colors() {
        let cap = ColorCapability::from_env(true, Some("truecolor"), Some("xterm-256color"));
        assert_eq!(cap, ColorCapability::NoColor);

        let theme = Theme::builtin("dusk", cap);
        assert_eq!(theme.tokens.bg, Color::Reset);
        assert_eq!(theme.tokens.surface, Color::Reset);
        assert_eq!(theme.tokens.accent, Color::Reset);
        assert_eq!(theme.tokens.danger, Color::Reset);
        assert_eq!(theme.base_style(), Style::default());
    }

    #[test]
    fn color_fallback_256_and_16_quantize_rgb() {
        let t256 = Theme::builtin("dusk", ColorCapability::Ansi256);
        assert!(matches!(t256.tokens.accent, Color::Indexed(_)));

        let t16 = Theme::builtin("dusk", ColorCapability::Ansi16);
        assert!(!matches!(t16.tokens.accent, Color::Rgb(_, _, _)));
        assert!(!matches!(t16.tokens.accent, Color::Indexed(_)));
    }

    #[test]
    fn custom_theme_toml_overrides_dusk_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ocean.toml");
        fs::write(
            &file,
            r##"
bg = "#0b1220"
accent = "#38bdf8"
danger = "red"
"##,
        )
        .unwrap();

        let theme = Theme::load("ocean", Some(dir.path()), ColorCapability::TrueColor);
        assert_eq!(theme.name, "ocean");
        assert_eq!(theme.tokens.bg, Color::Rgb(11, 18, 32));
        assert_eq!(theme.tokens.accent, Color::Rgb(56, 189, 248));
        assert_eq!(theme.tokens.danger, Color::Red);
        // Unspecified token inherits from dusk.
        assert_eq!(theme.tokens.ok, builtin_dusk().ok);
    }

    fn srgb_channel(c: u8) -> f64 {
        let v = f64::from(c) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn rel_luminance(r: u8, g: u8, b: u8) -> f64 {
        0.2126 * srgb_channel(r) + 0.7152 * srgb_channel(g) + 0.0722 * srgb_channel(b)
    }

    fn wcag_contrast(fg: Color, bg: Color) -> f64 {
        let (Color::Rgb(fr, fg_c, fb), Color::Rgb(br, bg_c, bb)) = (fg, bg) else {
            panic!("expected RGB colors, got fg={fg:?} bg={bg:?}");
        };
        let l1 = rel_luminance(fr, fg_c, fb);
        let l2 = rel_luminance(br, bg_c, bb);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn catppuccin_latte_ok_meets_3_to_1_contrast() {
        let theme = Theme::builtin("catppuccin-latte", ColorCapability::TrueColor);
        let bg_ratio = wcag_contrast(theme.tokens.ok, theme.tokens.bg);
        let surface_ratio = wcag_contrast(theme.tokens.ok, theme.tokens.surface);
        assert!(
            bg_ratio >= 3.0,
            "catppuccin-latte ok vs bg contrast {bg_ratio:.2} < 3.0"
        );
        assert!(
            surface_ratio >= 3.0,
            "catppuccin-latte ok vs surface contrast {surface_ratio:.2} < 3.0"
        );
    }

    #[test]
    fn workspace_colors_meet_3_to_1_contrast_in_every_rgb_theme() {
        let ws_colors = [
            "#7aa2f7", "#e0af68", "#9ece6a", "#bb9af7", "#f7768e", "#2ac3de",
        ];
        for name in BUILTIN_THEMES {
            let theme = Theme::builtin(name, ColorCapability::TrueColor);
            let (Color::Rgb(_, _, _), Color::Rgb(_, _, _)) =
                (theme.tokens.bg, theme.tokens.surface)
            else {
                continue;
            };
            for hex in ws_colors {
                let resolved = theme.resolve_color(Some(hex), theme.tokens.accent);
                let bg_ratio = wcag_contrast(resolved, theme.tokens.bg);
                let surface_ratio = wcag_contrast(resolved, theme.tokens.surface);
                assert!(
                    bg_ratio >= 3.0 && surface_ratio >= 3.0,
                    "theme={name} ws={hex} resolved={resolved:?} bg_ratio={bg_ratio:.2} surface_ratio={surface_ratio:.2}"
                );
            }
        }
    }

    #[test]
    fn workspace_colors_meet_3_to_1_contrast_in_every_ansi256_theme() {
        let ws_colors = [
            "#7aa2f7", "#e0af68", "#9ece6a", "#bb9af7", "#f7768e", "#2ac3de",
        ];
        // Measure what the terminal draws (xterm palette), not the pre-quantization RGB.
        let rgb = |c: Color| xterm256_rgb(c).unwrap_or_else(|| panic!("no rgb for {c:?}"));
        for name in BUILTIN_THEMES {
            let theme = Theme::builtin(name, ColorCapability::Ansi256);
            let (Some(bg), Some(surface)) = (
                xterm256_rgb(theme.tokens.bg),
                xterm256_rgb(theme.tokens.surface),
            ) else {
                continue;
            };
            for hex in ws_colors {
                let resolved = theme.resolve_color(Some(hex), theme.tokens.accent);
                assert!(
                    matches!(resolved, Color::Indexed(_)),
                    "{name} {hex}: {resolved:?}"
                );
                let fg = rgb(resolved);
                let bg_ratio = rgb_contrast(fg, bg);
                let surface_ratio = rgb_contrast(fg, surface);
                assert!(
                    bg_ratio >= 3.0 && surface_ratio >= 3.0,
                    "theme={name} ws={hex} resolved={resolved:?} bg_ratio={bg_ratio:.2} surface_ratio={surface_ratio:.2}"
                );
            }
        }
    }

    #[test]
    fn terminal_theme_selected_style_is_not_bold_only() {
        let theme = Theme::builtin("terminal", ColorCapability::TrueColor);
        let style = theme.selected_style();
        assert!(
            style.add_modifier.contains(Modifier::REVERSED)
                || (style.bg.is_some()
                    && style.bg != Some(Color::Black)
                    && style.bg != Some(Color::Reset)),
            "terminal selected_style should have a visible highlight, got {style:?}"
        );
    }
}
