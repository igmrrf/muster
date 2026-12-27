//! Responsive Ratatui view layer supporting `rail`, `bento`, and `cockpit` presets,
//! all screens (`1`–`7` + `,`), and global overlays (SPEC §4.1–§4.3, §12.1).

pub mod ai_interactive;
pub mod ai_panel;
pub mod ai_summary;
pub mod bento;
pub mod board;
pub mod calendar;
pub mod cockpit;
pub mod feeds;
pub mod fit;
pub mod focus;
pub mod github_widgets;
pub mod hints;
pub mod home;
pub mod input_line;
pub mod jira_widget;
pub mod linear_widget;
pub mod notifications;
pub mod onboarding;
pub mod overlays;
pub mod proposal;
pub mod rail;
pub mod recurrence;
pub mod review;
pub mod screens;
pub mod settings;
pub mod sync_panel;
pub mod timeline;
pub mod today;
pub mod tree;
pub mod triage;

use muster_core::config::UiPreset;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::model::{Model, Overlay};

/// Responsive terminal width breakpoints (SPEC §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakpoint {
    /// `>= 160` cols: 3-column Home, side-by-side list + detail pane.
    Wide,
    /// `100..=159` cols: 2-column Home, detail pane as overlay.
    Medium,
    /// `60..=99` cols: 1-column, collapsed rail strip, widget tabs.
    Narrow,
    /// `< 60` cols: Compact mode (active screen + compact header/footer).
    Compact,
}

impl Breakpoint {
    #[must_use]
    pub const fn from_width(width: u16) -> Self {
        match width {
            160.. => Self::Wide,
            100..=159 => Self::Medium,
            60..=99 => Self::Narrow,
            _ => Self::Compact,
        }
    }
}

/// Top-level Elm `view` entry point.
pub fn render(frame: &mut Frame<'_>, model: &Model) {
    let area = frame.area();
    frame.render_widget(Block::default().style(model.theme.base_style()), area);
    model.feeds.news_rects.borrow_mut().clear();

    let bp = Breakpoint::from_width(area.width);
    if model.time.focus_mode {
        // Full-screen Focus / Pomodoro view; modal overlays still render on top.
        focus::render_focus_screen(frame, model, area);
    } else if bp == Breakpoint::Compact {
        render_compact(frame, model, area);
    } else {
        match model.preset {
            UiPreset::Rail => rail::render(frame, model, area, bp),
            UiPreset::Bento => bento::render(frame, model, area, bp),
            UiPreset::Cockpit => cockpit::render(frame, model, area, bp),
        }
    }

    // Detail overlay when viewport < 160 cols (`Medium`/`Narrow`/`Compact`)
    if bp != Breakpoint::Wide
        && !model.time.focus_mode
        && model.detail.is_some()
        && matches!(model.overlay, Overlay::None)
    {
        overlays::render_detail_overlay(frame, model, area);
    }

    // Which-key popup (after 300ms prefix wait)
    if let Some(pending) = model.pending_prefix
        && pending.show_which_key
        && matches!(model.overlay, Overlay::None)
    {
        overlays::render_which_key(frame, model, area, pending.prefix);
    }

    // Active global overlay (Modal layer)
    overlays::render_overlay(frame, model, area);
    // Summary overlay (Brief `b`).
    ai_summary::render_summary_overlay(frame, model, area);
    // Breakdown checklist and Ask Muster modals.
    ai_interactive::render(frame, model, area);
    // AI dialog (consent / preview / streaming) sits above every overlay. Ask Muster
    // streams into its own modal, so the dialog hides while it runs an Ask call.
    if !model.ask_owns_ai_dialog() {
        ai_panel::render_ai_dialog(frame, model, area);
    }

    // Floating toast pill (when not obscured by full modal)
    let toast_visible = matches!(
        model.overlay,
        Overlay::None
            | Overlay::TimeEntries(_)
            | Overlay::TimeReport(_)
            | Overlay::Notifications(_)
    );
    if toast_visible && !model.toasts.is_empty() {
        overlays::render_toasts(frame, model, area);
    }
    // Draw VS16 emoji in a width every terminal agrees on.
    fit::normalize_emoji(frame.buffer_mut());
}

/// Compact mode (`< 60` cols, SPEC §4.3): active screen + compact header/footer.
fn render_compact(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);

    let header = Line::from(vec![
        Span::styled("Muster", model.theme.accent_style()),
        Span::styled(
            format!(" {} {} ", model.glyphs.sep_dot(), model.screen.title()),
            model.theme.muted_style(),
        ),
        Span::styled(
            format!(
                "{} {}",
                model.glyphs.context_dot(),
                model.active_context_label()
            ),
            model.theme.info_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(header).style(model.theme.surface_style()),
        chunks[0],
    );

    screens::render_active_screen(frame, model, chunks[1], Breakpoint::Compact);

    let footer = hints::frame_hint_line(
        model,
        hints::GlobalSet::Compact,
        usize::from(chunks[2].width),
        frame.area().width,
        false,
    );
    frame.render_widget(
        Paragraph::new(footer).style(model.theme.surface_style()),
        chunks[2],
    );
}

/// How much a navigation bar leaves out to fit its row, least first. Each step also applies
/// the ones before it, so no entry is ever cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BarFit {
    /// Every key and title.
    Full,
    /// No key names longer than one character.
    ShortKeys,
    /// Entries closer together, `Set` for Settings.
    Tight,
    /// No key names.
    NoKeys,
    /// No badges either.
    TitlesOnly,
}

/// The fullest navigation bar `build` makes that fits in `width` cells.
fn fitting_bar(width: usize, build: impl Fn(BarFit) -> Vec<Span<'static>>) -> Vec<Span<'static>> {
    [
        BarFit::Full,
        BarFit::ShortKeys,
        BarFit::Tight,
        BarFit::NoKeys,
    ]
    .into_iter()
    .map(&build)
    .find(|bar| spans_width(bar) <= width)
    .unwrap_or_else(|| build(BarFit::TitlesOnly))
}

/// Bound key of `screen` followed by `sep` for the navigation bars (empty when unbound or
/// when `fit` leaves it out).
fn nav_key(model: &Model, screen: crate::model::Screen, sep: &str, fit: BarFit) -> String {
    model
        .screen_key(screen)
        .filter(|k| fit < BarFit::NoKeys && (fit == BarFit::Full || k.chars().count() == 1))
        .map_or_else(String::new, |k| format!("{k}{sep}"))
}

/// Total display width of `spans`.
fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| fit::display_width(&s.content)).sum()
}

/// `key label  key label` line for global actions; unbound actions are left out.
fn key_legend(model: &Model, pairs: &[(crate::keymap::Action, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (action, label) in pairs {
        let Some(key) = model.global_key(*action) else {
            continue;
        };
        let gap = if spans.is_empty() { "" } else { "  " };
        spans.push(Span::styled(gap, model.theme.muted_style()));
        spans.push(Span::styled(key, model.theme.accent_style()));
        spans.push(Span::styled(format!(" {label}"), model.theme.muted_style()));
    }
    Line::from(spans)
}

/// Status-bar text of the running timer or focus session: `<glyph> 12:34 <title>`.
struct TimerStatus {
    /// Glyph and clock. Focus sessions show the remaining countdown, plain timers the elapsed
    /// time.
    clock: String,
    title: String,
    paused: bool,
}

impl TimerStatus {
    fn new(model: &Model) -> Option<Self> {
        let now = model.now_timestamp();
        let (task_id, clock, paused) = if let Some(s) = &model.time.focus_session {
            let left = focus::clock_label(s.remaining_secs(now));
            (s.task_id, left, s.is_paused())
        } else {
            let timer = model.running_timer.as_ref()?;
            let elapsed = now.as_second().saturating_sub(timer.start.as_second());
            (timer.task_id, crate::focus::format_clock(elapsed), false)
        };
        Some(Self {
            clock: format!("{} {clock}", model.glyphs.timer_play()),
            title: model
                .task_by_id(task_id)
                .map_or_else(|| "Focus".to_owned(), |t| model.display_text(&t.title)),
            paused,
        })
    }

    fn label(&self, title: &str) -> String {
        let gap = if title.is_empty() { "" } else { " " };
        let paused = if self.paused { " (paused)" } else { "" };
        format!("{}{gap}{title}{paused}", self.clock)
    }

    /// The label in at most `width` cells with the title shortened, but not below a readable
    /// stub; `None` when that does not fit.
    fn within(&self, width: usize, ellipsis: &str) -> Option<String> {
        const MIN_TITLE: usize = 8;
        let title_width = fit::display_width(&self.title);
        // The label without its title, plus the space before the title.
        let rest = fit::display_width(&self.label("")) + usize::from(title_width > 0);
        let room = width.checked_sub(rest)?;
        (room >= title_width.min(MIN_TITLE))
            .then(|| self.label(&fit::ellipsize_with(&self.title, room, ellipsis)))
    }
}

/// Shared helper to build a status-bar summary line.
pub fn status_bar_line(model: &Model) -> Line<'static> {
    status_bar_line_within(model, usize::MAX)
}

/// [`status_bar_line`] in at most `width` cells. The timer title is shortened first, then the
/// inbox count, the open count and the scramble mark are left out. The clock, the sync state
/// and a pending key prefix stay longest.
fn status_bar_line_within(model: &Model, width: usize) -> Line<'static> {
    let g = model.glyphs;
    let sep = format!(" {} ", g.sep_dot());
    let sep_width = fit::display_width(&sep);
    let timer = TimerStatus::new(model);

    // Each part after the timer, with its turn to go when the row is too narrow.
    let mut parts: Vec<(Option<u8>, Vec<Span<'static>>)> = vec![
        (
            Some(2),
            vec![Span::styled(
                format!("{} open", model.open_count()),
                model.theme.base_style(),
            )],
        ),
        (
            Some(1),
            vec![Span::styled(
                format!("{} inbox", model.inbox_count()),
                model.theme.muted_style(),
            )],
        ),
    ];
    // Sync pill: silent when healthy.
    let pill = sync_panel::pill_spans(model);
    if !pill.is_empty() {
        parts.push((None, pill));
    }
    if model.scramble {
        let mark = Span::styled("SCRAMBLE", model.theme.warn_style());
        parts.push((Some(3), vec![mark]));
    }
    if let Some(pending) = model.pending_prefix {
        let prefix = Span::styled(
            format!("prefix: {}_", pending.prefix),
            model.theme.accent_style(),
        );
        parts.push((None, vec![prefix]));
    }

    let line = |timer: Option<String>, parts: &[(Option<u8>, Vec<Span<'static>>)]| {
        let timer = timer.map(|label| vec![Span::styled(label, model.theme.ok_style())]);
        let mut spans = Vec::new();
        for part in timer.iter().chain(parts.iter().map(|(_, spans)| spans)) {
            if !spans.is_empty() {
                spans.push(Span::styled(sep.clone(), model.theme.muted_style()));
            }
            spans.extend(part.iter().cloned());
        }
        Line::from(spans)
    };
    for turn in 0..=3 {
        parts.retain(|(leaves, _)| leaves.is_none_or(|l| l > turn));
        let others = parts
            .iter()
            .map(|(_, spans)| spans_width(spans) + sep_width)
            .sum::<usize>();
        match &timer {
            Some(timer) => {
                let label = width
                    .checked_sub(others)
                    .and_then(|room| timer.within(room, g.ellipsis()));
                if label.is_some() {
                    return line(label, &parts);
                }
            }
            None if others.saturating_sub(sep_width) <= width => return line(None, &parts),
            None => {}
        }
    }
    let shortest = line(timer.map(|t| t.label("")), &parts);
    fit::fit_line_with(shortest, width, g.ellipsis())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use muster_core::{DisplayId, MusterConfig, Task, TaskStatus, WorkspaceId};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::model::{Message, Screen};
    use crate::theme::ColorCapability;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn render_to_lines(model: &Model, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(f, model)).unwrap();
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn make_task(id: u64, title: &str, status: TaskStatus) -> Task {
        let mut t = Task::new(
            DisplayId::new(id).unwrap(),
            title,
            WorkspaceId::default(),
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        t.status = status;
        t
    }

    #[test]
    fn compact_50x30_renders_each_screen_header_and_view() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.update(Message::Resize(50, 30), now);
        model.tasks = vec![
            make_task(1, "Inbox alpha", TaskStatus::Inbox),
            make_task(2, "Done beta", TaskStatus::Done),
            make_task(3, "Someday gamma", TaskStatus::Someday),
            make_task(4, "Active delta", TaskStatus::Todo),
        ];

        // 1 -> Home
        assert_eq!(model.screen, Screen::Home);
        let lines = render_to_lines(&model, 50, 30);
        assert!(
            lines[0].contains("Home") && !lines[0].contains("Today"),
            "Home header should say Home, got: {:?}",
            lines[0]
        );

        // 2 -> Today
        model.update(Message::Key(key('2')), now);
        assert_eq!(model.screen, Screen::Today);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Today"), "got: {:?}", lines[0]);
        let body = lines[1..29].join("\n");
        assert!(
            !body.contains("Done beta") && !body.contains("Someday gamma"),
            "Today should not show Done/Someday tasks:\n{body}"
        );

        // 3 -> Inbox
        model.update(Message::Key(key('3')), now);
        assert_eq!(model.screen, Screen::Inbox);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Inbox"), "got: {:?}", lines[0]);
        let body = lines[1..29].join("\n");
        assert!(
            body.contains("Inbox alpha"),
            "Inbox should show inbox task:\n{body}"
        );
        assert!(
            !body.contains("Someday gamma"),
            "Inbox should not show someday task:\n{body}"
        );

        // 4 -> Tasks
        model.update(Message::Key(key('4')), now);
        assert_eq!(model.screen, Screen::Tasks);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Tasks"), "got: {:?}", lines[0]);

        // 5 -> Calendar + `v` cycles calendar view
        model.update(Message::Key(key('5')), now);
        assert_eq!(model.screen, Screen::Calendar);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Calendar"), "got: {:?}", lines[0]);
        let before_v = lines[1..29].join("\n");
        assert!(
            before_v.contains("Calendar"),
            "Calendar view should render:\n{before_v}"
        );
        model.update(Message::Key(key('v')), now);
        let after_v = render_to_lines(&model, 50, 30)[1..29].join("\n");
        assert_ne!(before_v, after_v, "v should change Calendar view");

        // 6 -> Feeds
        model.update(Message::Key(key('6')), now);
        assert_eq!(model.screen, Screen::Feeds);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Feeds"), "got: {:?}", lines[0]);

        // 7 -> Review
        model.update(Message::Key(key('7')), now);
        assert_eq!(model.screen, Screen::Review);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Review"), "got: {:?}", lines[0]);
        let body = lines[1..29].join("\n");
        assert!(
            body.contains("Pick a review"),
            "Review should show review picker:\n{body}"
        );

        // , -> Settings
        model.update(Message::Key(key(',')), now);
        assert_eq!(model.screen, Screen::Settings);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Settings"), "got: {:?}", lines[0]);
        let body = lines[1..29].join("\n");
        assert!(
            body.contains("Appearance"),
            "Settings should show Appearance tab:\n{body}"
        );

        // 1 -> back to Home
        model.update(Message::Key(key('1')), now);
        assert_eq!(model.screen, Screen::Home);
        let lines = render_to_lines(&model, 50, 30);
        assert!(lines[0].contains("Home"), "got: {:?}", lines[0]);
    }

    #[test]
    fn compact_50x30_jk_navigation_works_across_screens() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.update(Message::Resize(50, 30), now);
        model.tasks = vec![
            make_task(1, "First task", TaskStatus::Todo),
            make_task(2, "Second task", TaskStatus::Todo),
        ];

        // Tasks: j/k moves selected_index
        model.update(Message::Key(key('4')), now);
        assert_eq!(model.selected_index, 0);
        model.update(Message::Key(key('j')), now);
        assert_eq!(model.selected_index, 1);
        model.update(Message::Key(key('k')), now);
        assert_eq!(model.selected_index, 0);

        // Review: j/k moves picker
        model.update(Message::Key(key('7')), now);
        assert_eq!(model.review.picker, 0);
        model.update(Message::Key(key('j')), now);
        assert_eq!(model.review.picker, 1);
        model.update(Message::Key(key('k')), now);
        assert_eq!(model.review.picker, 0);
    }

    #[test]
    fn b22_help_scroll_is_bounded_and_supports_g_and_shift_g() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.update(Message::Key(key('?')), now);
        let _ = render_to_lines(&model, 100, 30);

        // Jumping to end with `G` lands on the last content line, not 100+ lines of blank space.
        model.update(Message::Key(key('G')), now);
        let at_end = match &model.overlay {
            Overlay::Help(h) => h.scroll,
            _ => panic!("expected Help overlay"),
        };
        assert!(at_end > 0, "help should have more than one page of lines");

        // Pressing `j` repeatedly at the bottom must not scroll past `at_end`.
        for _ in 0..50 {
            model.update(Message::Key(key('j')), now);
        }
        let after_j = match &model.overlay {
            Overlay::Help(h) => h.scroll,
            _ => panic!("expected Help overlay"),
        };
        assert_eq!(after_j, at_end, "j must not scroll past end of help");

        // `g` jumps back to top.
        model.update(Message::Key(key('g')), now);
        let at_top = match &model.overlay {
            Overlay::Help(h) => h.scroll,
            _ => panic!("expected Help overlay"),
        };
        assert_eq!(at_top, 0);
    }

    #[test]
    fn b22_help_shows_grouped_sections_including_settings_and_feeds() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );

        // Open Help on Settings: Settings section must be visible immediately.
        model.update(Message::Key(key(',')), now);
        assert_eq!(model.screen, Screen::Settings);
        model.update(Message::Key(key('?')), now);
        let settings_help = render_to_lines(&model, 100, 30).join("\n");
        assert!(
            settings_help.contains("Settings"),
            "Help on Settings should include Settings section:\n{settings_help}"
        );
        assert!(
            settings_help.contains("Switch settings tab")
                || settings_help.contains("Add workspace"),
            "Help on Settings should list Settings keys:\n{settings_help}"
        );

        // Grouped global sections should appear rather than one flat [global] dump.
        for _ in 0..20 {
            model.update(Message::Key(key('j')), now);
        }
        let scrolled = render_to_lines(&model, 100, 30).join("\n");
        assert!(
            scrolled.contains("Screens & Navigation") || scrolled.contains("Actions & Editing"),
            "Help should group global keys into sections:\n{scrolled}"
        );

        // Every scope has its own section with keys only that scope lists. Scroll through the
        // whole overlay a line at a time and collect what it showed.
        model.update(Message::Key(key('g')), now);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..model.keymap.help_line_count(model.screen) {
            seen.extend(
                render_to_lines(&model, 100, 30)
                    .into_iter()
                    .map(|l| l.trim().to_owned()),
            );
            model.update(Message::Key(key('j')), now);
        }
        let all = seen.into_iter().collect::<Vec<_>>().join("\n");
        for (section, scope_only_key) in [
            ("Feeds", "Open comments"),
            ("Proposal", "AI re-roll proposal"),
            ("Triage", "Move to someday"),
            ("Layout editor", "Add widget from catalog"),
        ] {
            assert!(
                all.contains(&format!("[{section}]")),
                "Help should have a [{section}] section header:\n{all}"
            );
            assert!(
                all.contains(scope_only_key),
                "Help {section} section should list `{scope_only_key}`:\n{all}"
            );
        }
    }

    #[test]
    fn b22_help_sections_cover_proposal_triage_and_layout_editor_scopes() {
        let km = crate::keymap::Keymap::from_config(&muster_core::KeysConfig::default());
        let sections = km.help_sections(Screen::Home);
        for (title, description) in [
            ("Feeds", "Open comments"),
            ("Proposal", "AI re-roll proposal"),
            ("Triage", "Move to someday"),
            ("Layout editor", "Add widget from catalog"),
        ] {
            let section = sections
                .iter()
                .find(|s| s.title == title)
                .unwrap_or_else(|| panic!("no {title} section"));
            assert!(
                section.entries.iter().any(|e| e.description == description),
                "{title}: {:?}",
                section.entries
            );
        }
    }

    #[test]
    fn b22_help_and_status_bar_reflect_keys_toml_remap() {
        let now = Instant::now();
        let cfg = MusterConfig {
            keys: muster_core::KeysConfig::parse_toml(
                r#"
[global]
help = "ctrl-h"
"#,
                "keys.toml",
            )
            .unwrap(),
            ..MusterConfig::default()
        };

        let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);

        // Compact status bar reflects `ctrl-h help` instead of `? help`.
        let compact = render_to_lines(&model, 50, 20).join("\n");
        assert!(
            compact.contains("ctrl-h help"),
            "Compact footer should reflect remapped help key:\n{compact}"
        );

        // Pressing ctrl-h opens Help, title shows Esc/ctrl-h to close, and ctrl-h closes it.
        let ctrl_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        model.update(Message::Key(ctrl_h), now);
        assert!(matches!(model.overlay, Overlay::Help(_)));
        let help_buf = render_to_lines(&model, 100, 30).join("\n");
        assert!(
            help_buf.contains("Esc/ctrl-h to close"),
            "Help title should reflect remapped help key:\n{help_buf}"
        );

        // `?` should NOT close Help when remapped to ctrl-h; ctrl-h should close it.
        model.update(Message::Key(key('?')), now);
        assert!(matches!(model.overlay, Overlay::Help(_)));
        model.update(Message::Key(ctrl_h), now);
        assert!(matches!(model.overlay, Overlay::None));
    }
}
