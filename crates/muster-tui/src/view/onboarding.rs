//! First-run onboarding wizard view (SPEC §12.5). Chrome is drawn with the theme currently
//! selected on step 1 so every choice previews live; step 1 additionally renders the real
//! preset layout off-screen with sample tasks and blits it into the preview pane.

use muster_core::Priority;
use muster_core::config::IconSet;
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::icons::Glyphs;
use crate::onboarding::{ADDABLE_KINDS, OnboardingState, OnboardingStep, PRESETS, STARTER_TASK};
use crate::shell_setup::MrStatus;
use crate::tasks_state::format_estimate;
use crate::theme::{BUILTIN_THEMES, Theme};

/// Minimum width the real view layer needs to show preset chrome (below it renders Compact).
const PREVIEW_MIN_WIDTH: u16 = 60;

/// Render the wizard into `frame`.
pub fn render(frame: &mut Frame<'_>, state: &mut OnboardingState) {
    let area = frame.area();
    let theme = state.preview_model().theme.clone();
    let glyphs = Glyphs::new(state.icons());
    frame.render_widget(Block::default().style(theme.base_style()), area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, state, &theme, &glyphs, rows[0]);
    let body = inset(rows[2], 1);
    match state.step {
        OnboardingStep::Appearance => render_appearance(frame, state, &theme, body),
        OnboardingStep::Workspaces => render_workspaces(frame, state, &theme, &glyphs, body),
        OnboardingStep::Shell => render_shell(frame, state, &theme, body),
        OnboardingStep::FirstTask => render_first_task(frame, state, &theme, body),
    }
    render_footer(frame, state, &theme, rows[3]);
}

fn inset(r: Rect, dx: u16) -> Rect {
    Rect {
        x: r.x.saturating_add(dx),
        y: r.y,
        width: r.width.saturating_sub(dx * 2),
        height: r.height,
    }
}

fn render_header(
    frame: &mut Frame<'_>,
    state: &OnboardingState,
    theme: &Theme,
    glyphs: &Glyphs,
    area: Rect,
) {
    let mut spans = vec![
        Span::styled(" Muster setup ", theme.reversed_accent_style()),
        Span::styled(
            format!(" Step {}/4 {} ", state.step.number(), glyphs.sep_dot()),
            theme.muted_style(),
        ),
    ];
    let wide = area.width >= 90;
    for (i, step) in OnboardingStep::ALL.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" - ", theme.muted_style()));
        }
        let current = *step == state.step;
        let done = step.number() < state.step.number();
        let marker = if current {
            "[x]"
        } else if done {
            "[v]"
        } else {
            "[ ]"
        };
        let marker = if state.icons() == IconSet::Ascii {
            marker.to_owned()
        } else if current {
            "●".to_owned()
        } else if done {
            "✓".to_owned()
        } else {
            "○".to_owned()
        };
        let label = if wide || current {
            format!("{marker} {}", step.label())
        } else {
            marker
        };
        let style = if current {
            theme.accent_style()
        } else if done {
            theme.ok_style()
        } else {
            theme.muted_style()
        };
        spans.push(Span::styled(label, style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.surface_style()),
        area,
    );
}

fn render_footer(frame: &mut Frame<'_>, state: &OnboardingState, theme: &Theme, area: Rect) {
    let hints: &[(&str, &str)] = match state.step {
        OnboardingStep::Appearance => &[
            ("j/k", "row"),
            ("h/l", "change"),
            ("enter", "next"),
            ("esc", "skip setup"),
        ],
        OnboardingStep::Workspaces => &[
            ("type", "name"),
            ("<-/->", "kind"),
            ("enter", "add / next"),
            ("shift-tab", "back"),
            ("esc", "skip setup"),
        ],
        OnboardingStep::Shell => &[
            ("j/k", "row"),
            ("space", "toggle"),
            ("enter", "next"),
            ("shift-tab", "back"),
            ("esc", "skip setup"),
        ],
        OnboardingStep::FirstTask if !state.env.opens_home => &[
            ("enter", "create & finish"),
            ("tab", "skip task"),
            ("shift-tab", "back"),
            ("esc", "skip setup"),
        ],
        OnboardingStep::FirstTask => &[
            ("enter", "create & open Home"),
            ("tab", "skip task"),
            ("shift-tab", "back"),
            ("esc", "skip setup"),
        ],
    };
    let mut spans = vec![Span::raw(" ")];
    for (i, (k, label)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme.muted_style()));
        }
        spans.push(Span::styled((*k).to_owned(), theme.accent_style()));
        spans.push(Span::styled(format!(" {label}"), theme.muted_style()));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.surface_style()),
        area,
    );
}

fn picker_line(
    theme: &Theme,
    selected: bool,
    label: &str,
    value: &str,
    note: &str,
) -> Line<'static> {
    let cursor = if selected { ">" } else { " " };
    let label_style = if selected {
        theme.accent_style()
    } else {
        theme.base_style()
    };
    Line::from(vec![
        Span::styled(format!("{cursor} {label:<7}"), label_style),
        Span::styled(format!("< {value} >"), theme.selected_style()),
        Span::styled(format!("  {note}"), theme.muted_style()),
    ])
}

fn icon_sample(icons: IconSet) -> String {
    let g = Glyphs::new(icons);
    use muster_core::TaskStatus as S;
    format!(
        "{} todo  {} next  {} doing  {} waiting  {} done",
        g.status(S::Todo, false),
        g.status(S::Next, false),
        g.status(S::InProgress, false),
        g.status(S::Waiting, false),
        g.status(S::Done, false)
    )
}

fn render_appearance(
    frame: &mut Frame<'_>,
    state: &mut OnboardingState,
    theme: &Theme,
    area: Rect,
) {
    let side_by_side = area.width >= 120;
    let (controls, preview) = if side_by_side {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(44), Constraint::Min(20)])
            .split(area);
        (cols[0], cols[1])
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(7), Constraint::Min(0)])
            .split(area);
        (rows[0], rows[1])
    };

    let preset_names: Vec<&str> = PRESETS
        .iter()
        .map(|p| match p {
            muster_core::config::UiPreset::Rail => "rail",
            muster_core::config::UiPreset::Bento => "bento",
            muster_core::config::UiPreset::Cockpit => "cockpit",
        })
        .collect();
    let icon_name = match state.icons() {
        IconSet::Nerd => "nerd",
        IconSet::Unicode => "unicode",
        IconSet::Ascii => "ascii",
    };
    let mut lines = vec![
        Line::from(Span::styled("Pick a look", theme.accent_style())),
        picker_line(
            theme,
            state.appearance_row == 0,
            "Preset",
            preset_names[state.preset_idx],
            "rail / bento / cockpit",
        ),
        picker_line(
            theme,
            state.appearance_row == 1,
            "Theme",
            state.theme(),
            &format!("{}/{}", state.theme_idx + 1, BUILTIN_THEMES.len()),
        ),
        picker_line(
            theme,
            state.appearance_row == 2,
            "Icons",
            icon_name,
            "nerd / unicode / ascii",
        ),
        Line::from(vec![
            Span::styled("  Sample ", theme.muted_style()),
            Span::styled(icon_sample(state.icons()), theme.base_style()),
        ]),
        Line::from(Span::styled(
            "  Boxes or blanks above? Switch Icons to unicode or ascii.",
            theme.muted_style(),
        )),
    ];
    if state.env.existing_config && !state.env.force {
        lines.push(Line::from(Span::styled(
            "  config.toml exists: kept as-is (re-run with --force to apply).",
            theme.warn_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), controls);

    if preview.height < 6 || preview.width < 20 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border_style(true))
        .border_set(Glyphs::new(state.icons()).plain_borders())
        .title(Span::styled(" Live preview ", theme.accent_style()));
    let inner = block.inner(preview);
    frame.render_widget(block, preview);
    blit_preview(frame, state, inner);
}

/// Render the real view layer off-screen at `max(width, 60)` and copy the visible part.
fn blit_preview(frame: &mut Frame<'_>, state: &mut OnboardingState, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let virt_w = area.width.max(PREVIEW_MIN_WIDTH);
    let model = state.preview_model();
    let mut term = match Terminal::new(TestBackend::new(virt_w, area.height)) {
        Ok(term) => term,
        Err(never) => match never {},
    };
    if term.draw(|f| crate::view::render(f, model)).is_err() {
        return;
    }
    let src = term.backend().buffer().clone();
    let dst = frame.buffer_mut();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = src[(x, y)].clone();
            dst[(area.x + x, area.y + y)] = cell;
        }
    }
}

fn render_workspaces(
    frame: &mut Frame<'_>,
    state: &OnboardingState,
    theme: &Theme,
    glyphs: &Glyphs,
    area: Rect,
) {
    let dot = glyphs.context_dot();
    let ai_label = |ai: bool| if ai { "ai on " } else { "ai off" };
    let mut lines = vec![
        Line::from(Span::styled("Your workspaces", theme.accent_style())),
        Line::from(vec![
            Span::styled(format!("  {dot} "), theme.ok_style()),
            Span::styled(format!("{:<18}", "Personal"), theme.base_style()),
            Span::styled(format!("{:<10}", "personal"), theme.muted_style()),
            Span::styled(ai_label(true), theme.info_style()),
            Span::styled("  pre-created", theme.muted_style()),
        ]),
    ];
    for w in &state.workspaces {
        lines.push(Line::from(vec![
            Span::styled(format!("  {dot} "), theme.resolve_style_hex(&w.color)),
            Span::styled(format!("{:<18}", truncate(&w.name, 17)), theme.base_style()),
            Span::styled(format!("{:<10}", kind_name(w.kind)), theme.muted_style()),
            Span::styled(
                ai_label(w.ai),
                if w.ai {
                    theme.info_style()
                } else {
                    theme.warn_style()
                },
            ),
            Span::styled(format!("  @{}", w.slug), theme.muted_style()),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Add a workspace (optional)",
        theme.accent_style(),
    )));
    lines.push(Line::from(vec![
        Span::styled("  Name  ", theme.base_style()),
        Span::styled(format!("{}_", state.ws_input), theme.selected_style()),
    ]));
    let kinds: Vec<Span<'static>> = ADDABLE_KINDS
        .iter()
        .enumerate()
        .flat_map(|(i, k)| {
            let style = if i == state.ws_kind_idx {
                theme.reversed_accent_style()
            } else {
                theme.muted_style()
            };
            [
                Span::styled(format!(" {} ", kind_name(*k)), style),
                Span::raw(" "),
            ]
        })
        .collect();
    let mut kind_line = vec![Span::styled("  Kind  ", theme.base_style())];
    kind_line.extend(kinds);
    lines.push(Line::from(kind_line));
    let kind = state.ws_kind();
    // Two short rows so the explanation never wraps to column 0 at 80 columns.
    lines.push(Line::from(Span::styled(
        format!(
            "  AI privacy default: {}",
            ai_label(kind.default_ai_enabled()).trim()
        ),
        theme.muted_style(),
    )));
    lines.push(Line::from(Span::styled(
        format!(
            "    {} workspaces {} AI features",
            kind_name(kind),
            if kind.default_ai_enabled() {
                "may use"
            } else {
                "never send data to"
            }
        ),
        theme.muted_style(),
    )));
    if let Some(err) = &state.ws_error {
        lines.push(Line::from(Span::styled(
            format!("  {err}"),
            theme.danger_style(),
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "  Press enter on an empty name to continue.",
        theme.muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_shell(frame: &mut Frame<'_>, state: &OnboardingState, theme: &Theme, area: Rect) {
    let probe = &state.env.probe;
    let check = |on: bool| if on { "[x]" } else { "[ ]" };
    let shell_name = probe.shell.map_or("unknown", |s| s.name());
    let mut lines = vec![
        Line::from(Span::styled(
            "Shell alias & completions",
            theme.accent_style(),
        )),
        Line::from(vec![
            Span::styled("  Shell ", theme.muted_style()),
            Span::styled(shell_name.to_owned(), theme.base_style()),
            Span::styled("   rc ", theme.muted_style()),
            Span::styled(probe.rc_display.clone(), theme.base_style()),
        ]),
    ];
    let mr_line = match &probe.mr {
        MrStatus::Free => Span::styled("`mr` is free".to_owned(), theme.ok_style()),
        MrStatus::Muster => Span::styled("`mr` already runs Muster".to_owned(), theme.ok_style()),
        MrStatus::Binary(p) => Span::styled(
            format!("`mr` is taken by {} - left untouched", p.display()),
            theme.warn_style(),
        ),
        MrStatus::Alias { line, .. } => Span::styled(
            format!("`mr` already defined ({line}) - left untouched"),
            theme.warn_style(),
        ),
    };
    lines.push(Line::from(vec![
        Span::styled("  ", theme.muted_style()),
        mr_line,
    ]));

    let row_style = |row: usize| {
        if state.shell_row == row {
            theme.accent_style()
        } else {
            theme.base_style()
        }
    };
    let cursor = |row: usize| if state.shell_row == row { ">" } else { " " };
    if state.env.no_shell {
        lines.push(Line::from(Span::styled(
            format!("{} --no-shell: rc files will not be touched", cursor(0)),
            theme.muted_style(),
        )));
    } else if probe.block_installed {
        lines.push(Line::from(Span::styled(
            format!(
                "{} Shell setup already installed in {}",
                cursor(0),
                probe.rc_display
            ),
            theme.ok_style(),
        )));
    } else if state.shell_toggle_available() {
        lines.push(Line::from(Span::styled(
            format!(
                "{} {} Add to {} (explicit confirm; nothing is written on esc)",
                cursor(0),
                check(state.add_shell_alias),
                probe.rc_display
            ),
            row_style(0),
        )));
        for l in probe.planned_lines(true) {
            lines.push(Line::from(Span::styled(
                format!("      {l}"),
                theme.muted_style(),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            format!(
                "{} Copy-paste instead (rc files are not edited):",
                cursor(0)
            ),
            row_style(0),
        )));
        for l in probe.directives() {
            lines.push(Line::from(Span::styled(
                format!("    {l}"),
                theme.muted_style(),
            )));
        }
    }
    lines.push(Line::from(Span::styled(
        format!(
            "{} {} Background daemon (mr daemon install) - optional, TUI works standalone",
            cursor(1),
            check(state.daemon_opt_in)
        ),
        row_style(1),
    )));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Detected (passive, nothing is sent anywhere)",
        theme.accent_style(),
    )));
    // Pack the signals into indented rows that fit the pane (no wrap back to column 0).
    let max = usize::from(area.width).max(4);
    let mut sig = vec![Span::raw("  ")];
    let mut used = 2;
    for s in &state.env.ai_keys {
        let text = format!("{} {}  ", s.name, if s.present { "ready" } else { "-" });
        let w = text.chars().count();
        if used + w > max && sig.len() > 1 {
            lines.push(Line::from(std::mem::replace(
                &mut sig,
                vec![Span::raw("  ")],
            )));
            used = 2;
        }
        used += w;
        sig.push(Span::styled(
            text,
            if s.present {
                theme.ok_style()
            } else {
                theme.muted_style()
            },
        ));
    }
    lines.push(Line::from(sig));
    let gh = if state.env.gh.ready() {
        ("gh CLI ready", theme.ok_style())
    } else if state.env.gh.binary.is_some() {
        ("gh CLI found (not signed in)", theme.muted_style())
    } else {
        ("gh CLI not found", theme.muted_style())
    };
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(gh.0, gh.1),
        Span::styled(
            "   Full auth later: `muster auth <provider>` (see config.toml)",
            theme.muted_style(),
        ),
    ]));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_first_task(frame: &mut Frame<'_>, state: &OnboardingState, theme: &Theme, area: Rect) {
    let mut lines = vec![
        Line::from(Span::styled(
            "Capture your first task",
            theme.accent_style(),
        )),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  > ", theme.accent_style()),
            Span::styled(
                state.task_input.clone(),
                if state.task_pristine {
                    theme.muted_style()
                } else {
                    theme.base_style()
                },
            ),
            Span::styled("_", theme.accent_style()),
        ]),
    ];
    if let Some((parsed, plan)) = state.first_task_plan() {
        let mut chips = vec![Span::raw("    ")];
        chips.push(Span::styled(
            format!("[{}] ", parsed.title),
            theme.base_style(),
        ));
        // The chip shows where the task is actually filed (an unknown @workspace is not
        // created; see the warning row below).
        chips.push(Span::styled(
            format!("[@{}] ", plan.workspace),
            theme.info_style(),
        ));
        if let Some(p) = &parsed.project {
            let lbl = if plan.new_project.is_some() {
                format!("[+{p} (new)] ")
            } else {
                format!("[+{p}] ")
            };
            chips.push(Span::styled(lbl, theme.accent_style()));
        }
        if let Some(c) = &parsed.category
            && plan.unknown_category.is_none()
        {
            chips.push(Span::styled(format!("[^{c}] "), theme.info_style()));
        }
        if parsed.priority != Priority::None {
            chips.push(Span::styled(
                format!("[!{}] ", parsed.priority.level()),
                theme.warn_style(),
            ));
        }
        if let Some(due) = &parsed.due_at {
            let lbl = if parsed.due_has_time {
                format!(
                    "[due:{} {:02}:{:02}] ",
                    due.date(),
                    due.hour(),
                    due.minute()
                )
            } else {
                format!("[due:{}] ", due.date())
            };
            chips.push(Span::styled(lbl, theme.warn_style()));
        }
        if let Some(s) = &parsed.scheduled_for {
            chips.push(Span::styled(format!("[sched:{s}] "), theme.info_style()));
        }
        if let Some(est) = parsed.estimate_min {
            chips.push(Span::styled(
                format!("[{}] ", format_estimate(est)),
                theme.muted_style(),
            ));
        }
        for t in &parsed.tags {
            chips.push(Span::styled(format!("[#{}] ", t.name), theme.muted_style()));
        }
        lines.push(Line::from(chips));
        if let Some(ws) = &plan.unknown_workspace {
            lines.push(Line::from(Span::styled(
                format!(
                    "    Unknown @{} - not created; filed under @{}",
                    ws.name, plan.workspace
                ),
                theme.warn_style(),
            )));
            let hint = match &ws.suggestion {
                Some(s) => format!("      did you mean @{s}? Add workspaces on step 2 (shift-tab)"),
                None => "      Add workspaces on step 2 (shift-tab)".to_owned(),
            };
            lines.push(Line::from(Span::styled(hint, theme.muted_style())));
        }
        if let Some(c) = &plan.unknown_category {
            lines.push(Line::from(Span::styled(
                format!(
                    "    Unknown ^{} - not created; saved without a category",
                    c.name
                ),
                theme.warn_style(),
            )));
            if let Some(s) = &c.suggestion {
                lines.push(Line::from(Span::styled(
                    format!("      did you mean ^{s}?"),
                    theme.muted_style(),
                )));
            }
        }
        if let Some(p) = &plan.new_project {
            lines.push(Line::from(Span::styled(
                format!(
                    "    New project +{p} will be created in @{}",
                    plan.workspace
                ),
                theme.muted_style(),
            )));
        }
    }
    lines.push(Line::from(Span::styled(
        "    Syntax: Title @ws +proj #tag ^cat p0-p4/!1-!4 due:fri ~45m",
        theme.muted_style(),
    )));
    if let Some(err) = &state.task_error {
        lines.push(Line::from(Span::styled(
            format!("  {err}"),
            theme.danger_style(),
        )));
    }
    lines.push(Line::raw(""));
    let hint = if state.starter_would_be_skipped() {
        "  Existing database: Enter skips the starter task; type to add your own."
    } else if state.task_pristine && state.task_input == STARTER_TASK {
        "  Enter keeps the starter task; start typing to replace it."
    } else if state.env.opens_home {
        "  Enter creates the task, then Muster opens Home."
    } else {
        "  Enter creates the task and finishes setup."
    };
    lines.push(Line::from(Span::styled(hint, theme.muted_style())));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn kind_name(kind: muster_core::WorkspaceKind) -> &'static str {
    match kind {
        muster_core::WorkspaceKind::Personal => "personal",
        muster_core::WorkspaceKind::Company => "company",
        muster_core::WorkspaceKind::Product => "product",
        muster_core::WorkspaceKind::Client => "client",
    }
}

fn truncate(s: &str, max: usize) -> String {
    super::fit::ellipsize_with(s, max, "~")
}

trait HexStyle {
    fn resolve_style_hex(&self, hex: &str) -> ratatui::style::Style;
}

impl HexStyle for Theme {
    fn resolve_style_hex(&self, hex: &str) -> ratatui::style::Style {
        let color = self.resolve_color(Some(hex), self.tokens.accent);
        ratatui::style::Style::default()
            .fg(color)
            .bg(self.tokens.bg)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::onboarding::{ExistingData, OnboardingEnv, OnboardingStep};
    use crate::shell_setup::{GhSignal, MrStatus, ShellKind, ShellProbe};

    #[test]
    fn b33_onboarding_step3_auth_text_agrees_with_settings() {
        let env = OnboardingEnv {
            probe: ShellProbe {
                shell: Some(ShellKind::Zsh),
                rc_path: Some(PathBuf::from("/sandbox/.zshrc")),
                mr: MrStatus::Free,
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
        };
        let mut state = OnboardingState::new(&MusterConfig::default(), env);
        state.step = OnboardingStep::Shell;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(f, &mut state)).unwrap();
        let buf = terminal.backend().buffer();
        let out: String = (0..24)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !out.contains("Settings (,)"),
            "Onboarding should not claim sign-in is in Settings (,); got:\n{out}"
        );
        assert!(
            out.contains("config.toml") && out.contains("muster auth <provider>"),
            "Onboarding should point to CLI auth and config.toml; got:\n{out}"
        );
    }
}
