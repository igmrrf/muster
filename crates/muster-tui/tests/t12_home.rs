//! Home widget grid, Productivity / Ambient widgets, Layout Editor, Settings.
//!
//! Headless `Model::update` tests (page switching, focus, enter targets, async scheduling,
//! editor bounds + `home.toml` write-back, Settings persistence + workspace CRUD against a temp
//! SQLite) and `insta` snapshots for Home, the Layout Editor, and Settings. No network.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{Coordinate, HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::timeblock::local_ts;
use muster_core::{
    AuditActor, Context, DisplayId, Event, EventId, EventStatus, EventTransparency, HomeConfig,
    MusterConfig, Priority, Task, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, Workspace,
    WorkspaceKind,
};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, NewLocalEvent, NewTask, Store, TasksRepo, TimeBlocksRepo,
    TimeEntriesRepo, WorkspacesRepo,
};
use muster_tui::home::data;
use muster_tui::home::weather::{WeatherOutcome, WeatherReport, WeatherSource};
use muster_tui::home::worker::{
    CommandOutput, CommandStatus, SystemSample, WidgetRequest, WidgetResponse,
};
use muster_tui::home::{HomeFileStatus, widget_request_key};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, Screen,
    StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const DAY: Date = date(2025, 12, 15);

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), &TimeZone::UTC).unwrap()
}

fn render(model: &Model, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::render(f, model)).unwrap();
    let buf = term.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < h {
            out.push('\n');
        }
    }
    out
}

fn event(ws: &Workspace, title: &str, start: Timestamp, end: Timestamp) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws.id,
        calendar_id: "local".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start,
        end,
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: start,
        visible: true,
    }
}

/// Page with every local widget (plus an unknown kind) for the widget catalog snapshots.
fn all_widgets_page() -> HomePageConfig {
    let mut countdown = WidgetConfig::new("countdown", 8, 4, 4, 3);
    countdown
        .dates
        .insert("Launch".to_owned(), "2025-12-19".to_owned());
    countdown
        .dates
        .insert("Vacation".to_owned(), "2026-01-30".to_owned());
    let mut clock = WidgetConfig::new("clock", 0, 7, 4, 4);
    clock.timezones = vec!["America/New_York".to_owned(), "Asia/Tokyo".to_owned()];
    let mut weather = WidgetConfig::new("weather", 4, 7, 4, 4);
    weather.latitude = Some(Coordinate(52.52));
    weather.longitude = Some(Coordinate(13.41));
    weather.location = Some("Berlin".to_owned());
    let mut command = WidgetConfig::new("command", 4, 11, 4, 3);
    command.command = Some("printf status".to_owned());
    let mut markdown = WidgetConfig::new("markdown", 8, 11, 4, 3);
    markdown.path = Some("/fixtures/goals.md".to_owned());
    HomePageConfig {
        name: "All".to_owned(),
        context: None,
        widget: vec![
            WidgetConfig::new("brief", 0, 0, 4, 4),
            WidgetConfig::new("agenda", 4, 0, 4, 4),
            WidgetConfig {
                view: Some("Next up".to_owned()),
                ..WidgetConfig::new("tasks", 8, 0, 4, 4)
            },
            WidgetConfig::new("inbox", 0, 4, 2, 3),
            WidgetConfig::new("focus", 2, 4, 2, 3),
            WidgetConfig::new("capacity", 4, 4, 4, 3),
            countdown,
            clock,
            weather,
            WidgetConfig::new("system", 8, 7, 4, 4),
            WidgetConfig::new("stats", 0, 11, 4, 3),
            command,
            markdown,
            WidgetConfig::new("tip", 0, 14, 6, 2),
            WidgetConfig::new("mystery_widget", 6, 14, 6, 2),
        ],
    }
}

/// Deterministic model: fixed clock (Mon 15 Dec 2025 09:12 UTC), workspaces, tasks, events,
/// time entries, and pre-filled async widget results.
fn fixture(preset: UiPreset, theme: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();
    model.reference_now = Some(at(DAY, 9, 12));
    model.calendar.tz = TimeZone::UTC;

    let ts = at(date(2025, 12, 1), 8, 0);
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let mk = |n: u64, title: &str, ws: &Workspace, status: TaskStatus, urgency: f64| {
        let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, ts).unwrap();
        t.status = status;
        t.urgency = urgency;
        t
    };
    let mut t1 = mk(
        1,
        "Ship webhook retry backoff",
        &acme,
        TaskStatus::InProgress,
        14.0,
    );
    t1.priority = Priority::High;
    t1.estimate_min = Some(90);
    t1.scheduled_for = Some(DAY);
    let mut t2 = mk(2, "Review Q1 roadmap", &acme, TaskStatus::Next, 9.0);
    t2.due_at = Some(at(DAY, 17, 0));
    t2.estimate_min = Some(60);
    let mut t3 = mk(3, "Renew passport", &personal, TaskStatus::Todo, 7.0);
    t3.due_at = Some(at(date(2025, 12, 12), 17, 0));
    let t4 = mk(4, "Call the plumber", &personal, TaskStatus::Inbox, 2.0);
    let mut t5 = mk(5, "Idea: weekly digest", &acme, TaskStatus::Inbox, 1.0);
    t5.created_at = at(DAY, 8, 0);
    let mut t6 = mk(6, "Write changelog", &acme, TaskStatus::Done, 0.0);
    t6.completed_at = Some(at(date(2025, 12, 14), 16, 0));
    let mut t7 = mk(7, "Fix flaky test", &acme, TaskStatus::Done, 0.0);
    t7.completed_at = Some(at(DAY, 8, 30));
    let mut t8 = mk(8, "Plan sprint", &acme, TaskStatus::Todo, 5.0);
    t8.start_at = Some(at(DAY, 13, 0));
    t8.end_at = Some(at(DAY, 14, 0));

    let entries = vec![
        TimeEntry {
            id: TimeEntryId::new(),
            task_id: t1.id,
            start: at(DAY, 7, 0),
            end: Some(at(DAY, 8, 30)),
            source: TimeEntrySource::Focus,
            note: None,
        },
        TimeEntry {
            id: TimeEntryId::new(),
            task_id: t3.id,
            start: at(DAY, 6, 30),
            end: Some(at(DAY, 7, 0)),
            source: TimeEntrySource::Manual,
            note: None,
        },
    ];
    let events = vec![
        event(&acme, "Standup", at(DAY, 9, 30), at(DAY, 9, 45)),
        event(&acme, "Design review", at(DAY, 15, 0), at(DAY, 16, 0)),
    ];
    let mut snap = StoreSnapshot {
        workspaces: vec![personal, acme],
        tasks: vec![t1, t2, t3, t4, t5, t6, t7, t8],
        data_version: 1,
        ..StoreSnapshot::default()
    };
    snap.calendar.events = events;
    snap.calendar.time_entries = entries;
    model.apply_snapshot(snap);

    // Async widget results as the worker would deliver them.
    model.apply_widget_response(WidgetResponse::Weather {
        key: "weather:52.520,13.410,c".to_owned(),
        result: Ok(WeatherOutcome {
            report: WeatherReport {
                temperature: 3.4,
                weather_code: 61,
                wind_speed: 14.0,
                high: Some(5.0),
                low: Some(-1.0),
                precipitation_probability: Some(80.0),
                fahrenheit: false,
                fetched_at: 0,
            },
            source: WeatherSource::Fresh,
        }),
    });
    for cpu in [12.0, 35.0, 22.0, 60.0, 41.0, 18.0] {
        model.apply_widget_response(WidgetResponse::System(SystemSample {
            cpu,
            mem_used: 8 * 1_073_741_824,
            mem_total: 16 * 1_073_741_824,
            battery: Some(76),
        }));
    }
    model.apply_widget_response(WidgetResponse::Command {
        key: "cmd:printf status".to_owned(),
        output: CommandOutput {
            status: CommandStatus::Success,
            stdout: "\u{1b}[32m✓ main\u{1b}[0m clean\n2 PRs open".to_owned(),
            stderr: String::new(),
        },
    });
    model.apply_widget_response(WidgetResponse::File {
        key: "file:/fixtures/goals.md".to_owned(),
        result: Ok("# Q4 goals\n- [x] Ship v1\n- [ ] Write docs\n> stay calm".to_owned()),
    });
    model.dirty = false;
    model
}

fn with_page(mut model: Model, page: HomePageConfig) -> Model {
    model.config.home = HomeConfig { page: vec![page] };
    model.home_page_idx = 0;
    model.home.focused = 0;
    model
}

// ---------------------------------------------------------------------------
// Pages, focus, enter targets, responsive degrade, invalid home.toml
// ---------------------------------------------------------------------------

#[test]
fn ac1_page_switching_wraps_with_brackets_and_hl() {
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    assert_eq!(m.config.home.page.len(), 2);
    m.update(Message::Key(key(']')), now);
    assert_eq!(m.home_page_idx, 1);
    m.update(Message::Key(key(']')), now);
    assert_eq!(m.home_page_idx, 0, "wraps");
    m.update(Message::Key(key('H')), now);
    assert_eq!(m.home_page_idx, 1);
    m.update(Message::Key(key('L')), now);
    assert_eq!(m.home_page_idx, 0);
    m.update(Message::Key(key('[')), now);
    assert_eq!(m.home_page_idx, 1);
    assert!(render(&m, 120, 40).contains("Digest"));
}

#[test]
fn ac1_tab_cycles_widget_focus_in_reading_order() {
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    // Default page: brief(0,0) agenda(8,0) tasks(0,4) trending(0,10) feed(6,10).
    let mut seen = vec![m.home.focused];
    for _ in 0..5 {
        m.update(Message::Key(code(KeyCode::Tab)), now);
        seen.push(m.home.focused);
    }
    assert_eq!(seen, vec![0, 1, 2, 3, 4, 0]);
    m.update(Message::Key(code(KeyCode::BackTab)), now);
    assert_eq!(m.home.focused, 4);
    assert_eq!(m.screen, Screen::Home, "tab never leaves Home");
}

/// A real terminal sends shift-tab as `BackTab` with `SHIFT` (crossterm); focus must move back.
#[test]
fn p11_shift_tab_from_a_real_terminal_moves_home_focus_back() {
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    assert_eq!(m.home.focused, 0);
    let real_shift_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    m.update(Message::Key(real_shift_tab), now);
    assert_eq!(m.home.focused, 4, "shift-tab wraps to the last widget");
    m.update(Message::Key(real_shift_tab), now);
    assert_eq!(m.home.focused, 3);
    assert_eq!(m.screen, Screen::Home);
}

#[test]
fn ac1_enter_on_inbox_widget_launches_triage() {
    let now = Instant::now();
    let mut m = with_page(fixture(UiPreset::Rail, "dusk"), all_widgets_page());
    m.home.focused = 3; // inbox
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert_eq!(m.screen, Screen::Inbox);
    assert!(m.triage_active(), "enter on inbox starts triage");
}

#[test]
fn ac1_enter_on_tasks_and_agenda_and_focus_and_stats() {
    let now = Instant::now();
    let mut m = with_page(fixture(UiPreset::Rail, "dusk"), all_widgets_page());
    m.home.focused = 2; // tasks
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert_eq!(m.screen, Screen::Tasks);

    m.update(Message::Key(key('1')), now);
    m.home.focused = 1; // agenda
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert_eq!(m.screen, Screen::Today);

    m.update(Message::Key(key('1')), now);
    m.home.focused = 10; // stats -> weekly time report
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert!(matches!(m.overlay, Overlay::TimeReport(_)));
    m.update(Message::Key(code(KeyCode::Esc)), now);

    m.update(Message::Key(key('1')), now);
    m.home.focused = 4; // focus: starts a session on the top Next up task
    let cmds = m.update(Message::Key(code(KeyCode::Enter)), now);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::Time(_)))),
        "focus widget enter starts a Pomodoro: {cmds:?}"
    );
}

#[test]
fn ac1_enter_expands_and_esc_collapses() {
    let now = Instant::now();
    let mut m = fixture(UiPreset::Bento, "dusk");
    m.update(Message::Key(code(KeyCode::Enter)), now); // brief
    assert!(m.home.expanded);
    let out = render(&m, 120, 40);
    assert!(out.contains("expanded"));
    m.update(Message::Key(code(KeyCode::Esc)), now);
    assert!(!m.home.expanded);
    // `b` (Daily Brief) jumps to the brief and expands it from anywhere.
    m.update(Message::Key(key('4')), now);
    m.update(Message::Key(key('b')), now);
    assert_eq!(m.screen, Screen::Home);
    assert!(m.home.expanded);
}

#[test]
fn ac1_page_workspace_binding_sets_context() {
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.config.home.page[1].context = Some("acme".to_owned());
    let acme = m.workspaces.iter().find(|w| w.slug == "acme").unwrap().id;
    m.update(Message::Key(key(']')), now);
    assert_eq!(m.active_context, Context::Workspace(acme));
    assert!(render(&m, 120, 40).contains("News @acme"));
    m.update(Message::Key(key(']')), now);
    assert_eq!(
        m.active_context,
        Context::All,
        "unbound page restores context"
    );
}

#[test]
fn ac1_invalid_home_toml_falls_back_with_warning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home.toml");
    std::fs::write(&home, "[[page]]\nname = \"\"\n").unwrap();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(home, dir.path().join("config.toml"), Instant::now());
    assert!(matches!(m.home.file_status, HomeFileStatus::Invalid(_)));
    assert_eq!(m.config.home, HomeConfig::default());
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("home.toml invalid"))
    );
    let out = render(&m, 120, 40);
    assert!(out.contains("home.toml invalid - default layout"));
}

/// Focus is not shown by colour alone. The focused tile title, the active Home page, the
/// active Settings tab and the selected Settings rows carry a `▸` marker (`>` with ASCII
/// icons), which `tab` / `]` / `j` move.
#[test]
fn p21_focus_and_selection_have_a_marker_besides_colour() {
    let marker_rows = |out: &str| -> Vec<String> {
        out.lines()
            .filter(|l| l.contains('▸'))
            .map(str::to_owned)
            .collect()
    };
    let mut m = fixture(UiPreset::Rail, "dusk");
    let out = render(&m, 120, 40);
    let rows = marker_rows(&out);
    assert!(
        rows.iter().any(|r| r.contains("▸Home ")),
        "active page: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("▸ Daily Brief")),
        "focused tile: {rows:?}"
    );
    m.update(Message::Key(code(KeyCode::Tab)), Instant::now());
    let rows = marker_rows(&render(&m, 120, 40));
    assert!(
        !rows.iter().any(|r| r.contains("▸ Daily Brief")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("▸ Agenda")),
        "focus moved: {rows:?}"
    );
    m.update(Message::Key(key(']')), Instant::now());
    let rows = marker_rows(&render(&m, 120, 40));
    assert!(
        rows.iter().any(|r| r.contains("▸News ")),
        "page moved: {rows:?}"
    );

    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key(',')), Instant::now());
    let rows = marker_rows(&render(&m, 120, 40));
    assert!(
        rows.iter().any(|r| r.contains("▸Appearance ")),
        "tab: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("▸UI preset ")),
        "row: {rows:?}"
    );
    m.update(Message::Key(key('j')), Instant::now());
    let rows = marker_rows(&render(&m, 120, 40));
    assert!(
        rows.iter().any(|r| r.contains("▸Theme ")),
        "row moved: {rows:?}"
    );
    m.update(Message::Key(key('l')), Instant::now());
    m.update(Message::Key(key('l')), Instant::now());
    let rows = marker_rows(&render(&m, 120, 40));
    assert!(
        rows.iter().any(|r| r.contains("▸Default ")),
        "preset row: {rows:?}"
    );

    // ASCII icons use `>`.
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.config.config.ui.icons = IconSet::Ascii;
    m.glyphs = muster_tui::icons::Glyphs::new(IconSet::Ascii);
    let out = render(&m, 120, 40);
    assert!(
        out.contains(">Home ") && out.contains("> Daily Brief"),
        "{out}"
    );
}

/// At 80x24 a toast does not cover the layout editor's footer (key hints and
/// the `Cannot move` / `No room for …` message); it sits above it.
#[test]
fn p22_toast_does_not_cover_the_layout_editor_footer() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key('e')), Instant::now());
    m.update(Message::Key(key('l')), Instant::now()); // blocked by agenda
    m.toasts.clear();
    m.push_toast(
        muster_tui::ToastLevel::Warn,
        "Cannot move widget",
        Instant::now(),
    );
    let out = render(&m, 80, 24);
    let foot = out
        .lines()
        .find(|l| l.contains(" EDIT "))
        .unwrap_or_default();
    assert!(foot.contains("Cannot move"), "footer row visible: {out}");
    // The editor keys are in the bottom hint line, also not covered by the toast.
    let hints = out.lines().last().unwrap_or_default();
    assert!(hints.contains("hjkl move"), "hint line visible: {out}");
    assert!(out.contains("Cannot move"), "editor message visible: {out}");
}

/// Home text that does not fit ends with `…` instead of being cut mid-word: the 80-column
/// editor footer, the unknown-widget hint, the Settings glyph legend and a long toast.
#[test]
fn p22_home_text_is_ellipsized_not_hard_clipped() {
    // `stem` is on the row and directly followed by the screen edge (cut mid-word).
    let ends_cut = |row: &str, stem: &str| {
        row.find(stem)
            .is_some_and(|i| row[i + stem.len()..].trim_end().is_empty())
    };
    // Editor key hints at 80 columns (bottom hint line): whole hints only.
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key('e')), Instant::now());
    m.toasts.clear();
    let out = render(&m, 80, 24);
    let foot = out.lines().find(|l| l.contains("hjkl")).unwrap();
    assert!(foot.contains("esc save"), "{foot}");
    assert!(!ends_cut(foot, "esc save & exi"), "{foot}");
    // Unknown-widget hint in a narrow tile ends with an ellipsis.
    let m = with_page(fixture(UiPreset::Rail, "dusk"), all_widgets_page());
    let out = render(&m, 120, 40);
    let hint = out.lines().find(|l| l.contains("Check `type`")).unwrap();
    if !hint.contains("home-widgets.md).") {
        assert!(hint.contains('…'), "{hint}");
    }
    // Settings glyph legend at 80 columns: wrapped, every status visible.
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key(',')), Instant::now());
    let out = render(&m, 80, 24);
    assert!(out.contains("× cancelled"), "{out}");
    assert!(out.contains("blocked"), "{out}");
    // A toast longer than the screen ends with an ellipsis.
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.push_toast(
        muster_tui::model::ToastLevel::Warn,
        format!(
            "home.toml invalid, showing default layout: {}",
            "x ".repeat(60)
        ),
        Instant::now(),
    );
    let out = render(&m, 80, 24);
    let toast_lines: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("home.toml invalid") || l.contains("x x x x x"))
        .collect();
    assert!(toast_lines.len() >= 2, "expected wrapped toast:\n{out}");
}

#[test]
fn ac1_unknown_widget_renders_contained_message() {
    let m = with_page(fixture(UiPreset::Bento, "dusk"), all_widgets_page());
    let out = render(&m, 200, 60);
    assert!(out.contains("unknown widget `mystery_widget`"));
    assert!(out.contains("Daily Brief"), "other tiles unaffected");
}

#[test]
fn ac1_every_breakpoint_and_preset_renders_without_panic() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for (w, h) in [
            (60, 16),
            (80, 24),
            (100, 30),
            (120, 40),
            (160, 45),
            (200, 60),
        ] {
            let m = with_page(fixture(preset, "dusk"), all_widgets_page());
            let out = render(&m, w, h);
            assert!(out.lines().count() == usize::from(h));
            let m = fixture(preset, "light");
            render(&m, w, h);
        }
    }
}

// ---------------------------------------------------------------------------
// Widget data mapping and async scheduling (no network blocking)
// ---------------------------------------------------------------------------

#[test]
fn ac2_widget_data_mapping_from_snapshot() {
    let m = fixture(UiPreset::Rail, "dusk");
    let b = data::brief(&m);
    assert_eq!(b.greeting, "Good morning");
    assert_eq!(b.meetings, 2);
    assert_eq!(
        b.next_meeting,
        Some(("09:30".to_owned(), "Standup".to_owned()))
    );
    assert_eq!(b.top3[0], "Ship webhook retry backoff");
    assert_eq!(b.overdue, 1, "passport was due on the 12th");
    assert_eq!(b.due_today, 1);
    assert_eq!(b.wins_yesterday, 1);

    let a = data::agenda(&m, 1);
    let titles: Vec<&str> = a.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, vec!["Standup", "Plan sprint", "Design review"]);
    assert_eq!(a.next, Some(("Standup".to_owned(), 18)));
    assert!(!a.items[1].is_event, "time block");

    let inbox = data::inbox(&m);
    assert_eq!(inbox.count, 2);
    assert_eq!(inbox.latest[0], "Idea: weekly digest", "newest first");

    let (name, id, q, sort) = data::resolve_view(&m, Some("next up"));
    assert_eq!(name, "Next up");
    assert!(
        id.is_none(),
        "no DB views in this fixture: built-in fallback"
    );
    let tasks = data::view_tasks(&m, &q, sort);
    assert_eq!(tasks[0].title, "Ship webhook retry backoff");
    assert!(tasks.iter().all(|t| t.status.is_open()));
    let (unknown, ..) = data::resolve_view(&m, Some("Nope"));
    assert!(unknown.contains("unknown view"));

    let f = data::focus(&m);
    assert_eq!(f.today_min, 120);
    assert!(f.session.is_none());
    assert_eq!(f.suggested.as_deref(), Some("Ship webhook retry backoff"));

    let s = data::stats(&m);
    assert_eq!(
        s.completed_week, 1,
        "Mon: only today's completion is this week"
    );
    assert_eq!(s.completed_today, 1);
    assert_eq!(s.streak_days, 2);
    assert_eq!(
        s.per_workspace,
        vec![("Acme Corp".to_owned(), 90), ("Personal".to_owned(), 30)]
    );

    let c = data::capacity(&m);
    assert_eq!(c.today_index, 0);
    assert_eq!(c.burndown.len(), 7);
    assert!(
        c.today.planned_min >= 150,
        "scheduled + due today estimates"
    );
    assert_eq!(
        c.burndown[0],
        u64::try_from(c.week_planned_min).unwrap(),
        "starts at the week total"
    );
    assert_eq!(
        *c.burndown.last().unwrap(),
        0,
        "all planned work is on Monday"
    );

    let page = all_widgets_page();
    let cd = data::countdown(&m, &page.widget[6]);
    assert_eq!(cd[0].name, "Launch");
    assert_eq!(cd[0].days, Some(4));
    assert_eq!(cd[1].days, Some(46));
    let clocks = data::world_clocks(&m, &page.widget[7].timezones);
    assert_eq!(clocks[0], ("New York".to_owned(), "04:12".to_owned()));
    assert_eq!(clocks[1], ("Tokyo".to_owned(), "18:12".to_owned()));
    assert_eq!(data::local_clock(&m).0, "09:12");
}

#[test]
fn ac2_tick_schedules_async_widgets_only_on_visible_home() {
    let mut m = with_page(fixture(UiPreset::Rail, "dusk"), all_widgets_page());
    m.home.runtime = Default::default();
    let t0 = Instant::now();
    let cmds = m.update(Message::Tick(t0), t0);
    let reqs: Vec<&WidgetRequest> = cmds
        .iter()
        .filter_map(|c| match c {
            EffectCmd::Widget(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(
        reqs.len(),
        4,
        "weather, system, command, markdown: {reqs:?}"
    );
    assert!(
        reqs.iter()
            .any(|r| matches!(r, WidgetRequest::Weather { .. }))
    );
    assert!(reqs.iter().any(|r| matches!(r, WidgetRequest::Command { timeout, .. } if *timeout == Duration::from_secs(10))));

    // In flight: no duplicates on the next tick.
    let again = m.update(Message::Tick(t0), t0);
    assert!(!again.iter().any(|c| matches!(c, EffectCmd::Widget(_))));

    // System answers -> due again after its 2 s interval only.
    m.update(
        Message::Widget(WidgetResponse::System(SystemSample {
            cpu: 1.0,
            mem_used: 1,
            mem_total: 2,
            battery: None,
        })),
        t0,
    );
    let soon = m.update(Message::Tick(t0 + Duration::from_millis(500)), t0);
    assert!(!soon.iter().any(|c| matches!(c, EffectCmd::Widget(_))));
    let later = m.update(Message::Tick(t0 + Duration::from_secs(3)), t0);
    assert!(
        later
            .iter()
            .any(|c| matches!(c, EffectCmd::Widget(WidgetRequest::SampleSystem)))
    );

    // Other screens never trigger widget work.
    m.update(Message::Key(key('4')), t0);
    let off = m.update(Message::Tick(t0 + Duration::from_secs(3600)), t0);
    assert!(!off.iter().any(|c| matches!(c, EffectCmd::Widget(_))));
}

#[test]
fn ac2_weather_without_location_is_prompt_free_and_never_requests() {
    let mut m = with_page(
        fixture(UiPreset::Bento, "dusk"),
        HomePageConfig {
            name: "W".into(),
            context: None,
            widget: vec![WidgetConfig::new("weather", 0, 0, 12, 4)],
        },
    );
    let t0 = Instant::now();
    let cmds = m.update(Message::Tick(t0), t0);
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Widget(_))));
    assert_eq!(widget_request_key(&m.config.home.page[0].widget[0]), None);
    let out = render(&m, 120, 40);
    assert!(out.contains("Weather is off: no location set."));
}

#[test]
fn ac2_widget_errors_render_inline() {
    let mut m = with_page(fixture(UiPreset::Bento, "dusk"), all_widgets_page());
    m.apply_widget_response(WidgetResponse::Weather {
        key: "weather:52.520,13.410,c".to_owned(),
        result: Err("offline".to_owned()),
    });
    m.apply_widget_response(WidgetResponse::Command {
        key: "cmd:printf status".to_owned(),
        output: CommandOutput {
            status: CommandStatus::TimedOut,
            stdout: String::new(),
            stderr: String::new(),
        },
    });
    m.apply_widget_response(WidgetResponse::File {
        key: "file:/fixtures/goals.md".to_owned(),
        result: Err("file not found: /fixtures/goals.md".to_owned()),
    });
    let out = render(&m, 200, 60);
    assert!(out.contains("Offline - weather unavailable"));
    assert!(out.contains("timed out after 10s"));
    assert!(out.contains("file not found"));
    assert!(
        out.contains("Daily Brief"),
        "errors stay inside their tiles"
    );
}

// ---------------------------------------------------------------------------
// Layout Editor
// ---------------------------------------------------------------------------

const COMMENTED_HOME: &str = r#"# My hand-written dashboard (keep me)
[[page]]
name = "Work" # main page

  # Brief first
  [[page.widget]]
  type = "brief"
  col = 0
  row = 0
  w = 6 # half width
  h = 4
  flavour = "unknown keys survive"

  [[page.widget]]
  type = "inbox"
  col = 6
  row = 0
  w = 3
  h = 4

[[page]]
name = "Later"

  [[page.widget]]
  type = "tip"
  col = 0
  row = 0
  w = 12
  h = 2
"#;

#[test]
fn ac3_editor_move_resize_add_remove_saves_with_comments() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home.toml");
    std::fs::write(&home, COMMENTED_HOME).unwrap();
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(home.clone(), dir.path().join("config.toml"), now);
    assert_eq!(m.home.file_status, HomeFileStatus::Loaded);

    m.update(Message::Key(key('e')), now);
    assert!(m.home.editor.is_some());
    // brief: move down 1, shrink width by 1 (6 -> 5), grow height (4 -> 5).
    m.update(Message::Key(key('j')), now);
    m.update(Message::Key(key('H')), now);
    m.update(Message::Key(key('J')), now);
    // Moving right is blocked by the inbox widget.
    m.update(Message::Key(key('l')), now);
    m.update(Message::Key(key('l')), now);
    let ed = m.home.editor.as_ref().unwrap();
    assert!(
        ed.message.as_deref().unwrap_or("").contains("in the way"),
        "{:?}",
        ed.message
    );
    assert_eq!(ed.widgets[0].config.col, 1);
    // `q` does not quit inside the modal.
    m.update(Message::Key(key('q')), now);
    assert!(matches!(m.overlay, Overlay::None));
    // Add a clock from the catalog (j x8 -> clock), then remove the inbox.
    m.update(Message::Key(key('a')), now);
    for _ in 0..8 {
        m.update(Message::Key(key('j')), now);
    }
    m.update(Message::Key(code(KeyCode::Enter)), now);
    let ed = m.home.editor.as_ref().unwrap();
    assert_eq!(ed.widgets.last().unwrap().config.kind, "clock");
    m.update(Message::Key(code(KeyCode::Tab)), now);
    let sel = m.home.editor.as_ref().unwrap().selected;
    assert_eq!(
        m.home.editor.as_ref().unwrap().widgets[sel].config.kind,
        "inbox"
    );
    m.update(Message::Key(key('#')), now);
    m.update(Message::Key(code(KeyCode::Esc)), now);
    assert!(m.home.editor.is_none());

    let text = std::fs::read_to_string(&home).unwrap();
    assert!(text.contains("# My hand-written dashboard (keep me)"));
    assert!(text.contains("name = \"Work\" # main page"));
    assert!(text.contains("# Brief first"));
    assert!(text.contains("w = 5 # half width"));
    assert!(text.contains("flavour = \"unknown keys survive\""));
    assert!(!text.contains("type = \"inbox\""));
    let parsed = HomeConfig::parse_toml(&text, "home.toml").unwrap();
    let kinds: Vec<&str> = parsed.page[0]
        .widget
        .iter()
        .map(|w| w.kind.as_str())
        .collect();
    assert_eq!(kinds, vec!["brief", "clock"]);
    let b = &parsed.page[0].widget[0];
    assert_eq!((b.col, b.row, b.w, b.h), (1, 1, 5, 5));
    assert_eq!(parsed.page[1].widget[0].kind, "tip");
    assert_eq!(m.config.home, parsed, "in-memory layout matches the file");
    assert!(m.toasts.iter().any(|t| t.message.contains("Layout saved")));
}

#[test]
fn ac3_editor_creates_missing_home_toml_and_refuses_invalid_one() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home.toml");
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(home.clone(), dir.path().join("config.toml"), now);
    assert_eq!(m.home.file_status, HomeFileStatus::Missing);
    m.update(Message::Key(key('e')), now);
    m.update(Message::Key(key('#')), now);
    m.update(Message::Key(code(KeyCode::Esc)), now);
    let parsed = HomeConfig::parse_toml(&std::fs::read_to_string(&home).unwrap(), "h").unwrap();
    assert_eq!(parsed.page[0].widget.len(), 4);

    let bad = "[[page]]\nname = \"\"\n";
    std::fs::write(&home, bad).unwrap();
    m.init_home(home.clone(), dir.path().join("config.toml"), now);
    m.update(Message::Key(key('e')), now);
    m.update(Message::Key(key('#')), now);
    m.update(Message::Key(code(KeyCode::Esc)), now);
    assert_eq!(
        std::fs::read_to_string(&home).unwrap(),
        bad,
        "invalid file never overwritten"
    );
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("Layout not saved"))
    );
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[test]
fn ac4_settings_live_switch_persists_config_toml_with_comments() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "# my muster config\n[ui]\npreset = \"rail\" # calm\ntheme = \"dusk\"\n\n[ai]\nenabled = false\n",
    )
    .unwrap();
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(dir.path().join("home.toml"), config.clone(), now);
    m.update(Message::Key(key(',')), now);
    m.update(Message::Key(code(KeyCode::Enter)), now); // preset rail -> bento
    assert_eq!(m.preset, UiPreset::Bento);
    m.update(Message::Key(key('j')), now);
    m.update(Message::Key(code(KeyCode::Enter)), now); // theme dusk -> light
    m.update(Message::Key(key('j')), now);
    m.update(Message::Key(key(' ')), now); // icons unicode -> ascii
    m.update(Message::Key(key('j')), now);
    m.update(Message::Key(key(' ')), now); // animations false -> true
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("# my muster config"));
    assert!(text.contains("preset = \"bento\" # calm"));
    assert!(text.contains("theme = \"light\""));
    assert!(text.contains("icons = \"ascii\""));
    assert!(text.contains("animations = true"));
    assert!(text.contains("[ai]\nenabled = false"));
    let cfg = muster_core::Config::parse_toml(&text, "config.toml").unwrap();
    assert_eq!(cfg.ui.preset, UiPreset::Bento);
    assert_eq!(cfg.ui.icons, IconSet::Ascii);
    assert!(render(&m, 120, 40).is_ascii() || m.glyphs.icon_set == IconSet::Ascii);
}

#[test]
fn ac4_settings_write_failure_is_a_status_message_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::create_dir_all(&config).unwrap(); // a directory: unreadable as a file
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(dir.path().join("home.toml"), config, now);
    m.update(Message::Key(key(',')), now);
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert_eq!(m.preset, UiPreset::Bento, "live switch still applies");
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.starts_with("Settings not saved"))
    );
}

#[test]
fn ac4_settings_tabs_and_layout_preset_apply() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home.toml");
    std::fs::write(&home, COMMENTED_HOME).unwrap();
    let now = Instant::now();
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.init_home(home.clone(), dir.path().join("config.toml"), now);
    m.update(Message::Key(key(',')), now);
    m.update(Message::Key(key('l')), now);
    m.update(Message::Key(key(']')), now);
    assert_eq!(
        m.home.settings.tab,
        muster_tui::home::settings::SettingsTab::HomeLayout
    );
    m.update(Message::Key(key('j')), now); // Daily driver
    let preview = render(&m, 120, 40);
    assert!(preview.contains("Live preview"));
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert!(m.home.settings.confirm_preset);
    m.update(Message::Key(key('y')), now);
    assert_eq!(m.config.home.page[0].name, "Today");
    let text = std::fs::read_to_string(&home).unwrap();
    assert!(text.contains("# My hand-written dashboard (keep me)"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("home.toml.bak")).unwrap(),
        COMMENTED_HOME
    );
    // `e` from the Home layout tab opens the editor on Home.
    m.update(Message::Key(key(',')), now);
    m.update(Message::Key(key('e')), now);
    assert_eq!(m.screen, Screen::Home);
    assert!(m.home.editor.is_some());
}

/// Seed a temp SQLite store with tasks, an event, and time entries around a fixed noon.
fn seed_store(path: &Path, noon: Timestamp) {
    let mut store = Store::open(path).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let hours = |h: i64| {
        noon.checked_add(jiff::SignedDuration::from_hours(h))
            .unwrap()
    };
    let create = |store: &mut Store, title: &str, status: TaskStatus, at: Timestamp| {
        let mut input = NewTask::new(title, ws);
        input.status = status;
        store
            .batch(AuditActor::User, at, |b| TasksRepo::create(b, input))
            .unwrap()
            .0
    };
    create(&mut store, "Inbox capture", TaskStatus::Inbox, hours(-2));
    let next = create(&mut store, "Next thing", TaskStatus::Next, hours(-30));
    let y = create(&mut store, "Done yesterday", TaskStatus::Todo, hours(-30));
    store
        .batch(AuditActor::User, hours(-24), |b| {
            TasksRepo::transition_status(b, y.id, TaskStatus::Done)
        })
        .unwrap();
    let t = create(&mut store, "Done today", TaskStatus::Todo, hours(-30));
    store
        .batch(AuditActor::User, hours(-1), |b| {
            TasksRepo::transition_status(b, t.id, TaskStatus::Done)
        })
        .unwrap();
    store
        .batch(AuditActor::User, hours(-3), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: "Sync call".to_owned(),
                    block: muster_core::Interval::new(hours(2), hours(3)).unwrap(),
                    meet_url: None,
                },
            )
        })
        .unwrap();
    store
        .batch(AuditActor::User, hours(-1), |b| {
            TimeEntriesRepo::create(
                b,
                &TimeEntry {
                    id: TimeEntryId::new(),
                    task_id: next.id,
                    start: hours(-3),
                    end: Some(hours(-2)),
                    source: TimeEntrySource::Manual,
                    note: None,
                },
            )
        })
        .unwrap();
}

fn drain(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd], now: Instant) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                let follow = model.update(Message::Db(resp), now);
                drain(model, db, &follow, now);
            }
        }
    }
}

fn press(model: &mut Model, db: &DbWorker, ev: KeyEvent, now: Instant) {
    let cmds = model.update(Message::Key(ev), now);
    drain(model, db, &cmds, now);
}

#[test]
fn ac2_ac4_seeded_sqlite_widgets_and_workspace_crud() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    let tz = TimeZone::system();
    let today = Timestamp::now().to_zoned_datetime(tz.clone()).date();
    let noon = local_ts(today, Time::constant(12, 0, 0, 0), &tz).unwrap();
    seed_store(&db_path, noon);

    let now = Instant::now();
    let mut cfg = MusterConfig::default();
    cfg.config.ui.animations = false;
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, now);
    m.reference_now = Some(noon);
    let db = DbWorker::spawn_path(db_path.clone()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), now);

    // Widget data straight from the seeded store.
    assert_eq!(data::inbox(&m).count, 1);
    let b = data::brief(&m);
    assert_eq!(b.meetings, 1);
    assert_eq!(b.wins_yesterday, 1);
    let a = data::agenda(&m, 1);
    assert_eq!(
        a.next.as_ref().map(|(t, mins)| (t.as_str(), *mins)),
        Some(("Sync call", 120))
    );
    let s = data::stats(&m);
    assert_eq!(s.completed_today, 1);
    assert!(s.streak_days >= 2);
    assert_eq!(s.per_workspace.len(), 1);
    assert_eq!(s.per_workspace[0].1, 60);
    let (name, id, q, sort) = data::resolve_view(&m, Some("Next up"));
    assert_eq!(name, "Next up");
    assert!(id.is_some(), "built-in smart lists are stored views");
    assert_eq!(data::view_tasks(&m, &q, sort)[0].title, "Next thing");

    // Enter on the default tasks widget applies the stored Next up view.
    m.home.focused = 2;
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert_eq!(m.screen, Screen::Tasks);
    assert_eq!(m.views.active_view, id);

    // Settings -> Workspaces: create, edit kind / AI / work hours, rename, delete.
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    for ch in "Side Project".chars() {
        press(&mut m, &db, key(ch), now);
    }
    press(&mut m, &db, code(KeyCode::Enter), now);
    let created = m
        .workspaces
        .iter()
        .find(|w| w.slug == "side-project")
        .cloned();
    let created = created.expect("workspace created via Settings");
    assert_eq!(created.kind, WorkspaceKind::Company);

    let row = m
        .settings_workspaces()
        .iter()
        .position(|w| w.id == created.id)
        .unwrap();
    m.home.settings.ws_row = row;
    press(&mut m, &db, code(KeyCode::Enter), now); // field mode
    press(&mut m, &db, key('j'), now); // Kind
    press(&mut m, &db, code(KeyCode::Enter), now); // company -> product
    press(&mut m, &db, key('j'), now); // Parent
    press(&mut m, &db, code(KeyCode::Enter), now); // first top-level workspace
    press(&mut m, &db, key('j'), now); // Work hours
    press(&mut m, &db, code(KeyCode::Enter), now);
    for ch in "10:00-16:00".chars() {
        press(&mut m, &db, key(ch), now);
    }
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, key('j'), now); // AI
    press(&mut m, &db, code(KeyCode::Enter), now); // inherit -> on
    press(&mut m, &db, code(KeyCode::Esc), now);
    let out = render(&m, 120, 40);
    assert!(out.contains("Side Project"));

    // Confirm persisted state by reopening the SQLite file directly.
    let store = Store::open(&db_path).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "side-project")
        .unwrap()
        .unwrap();
    assert_eq!(ws.kind, WorkspaceKind::Product);
    assert!(ws.parent_id.is_some());
    assert_eq!(ws.ai_enabled, Some(true));
    let hours = ws.work_hours.expect("work hours stored");
    assert_eq!(hours.days.len(), 5);
    drop(store);

    // Delete (confirm with y) -> gone from SQLite.
    let row = m
        .settings_workspaces()
        .iter()
        .position(|w| w.slug == "side-project")
        .unwrap();
    m.home.settings.ws_row = row;
    press(&mut m, &db, key('#'), now);
    press(&mut m, &db, key('y'), now);
    assert!(!m.workspaces.iter().any(|w| w.slug == "side-project"));
    let store = Store::open(&db_path).unwrap();
    assert!(
        WorkspacesRepo::get_by_slug(store.connection(), "side-project")
            .unwrap()
            .is_none()
    );
    db.send(DbRequest::Shutdown);
}

/// Model + DB worker on a fresh temp SQLite file with `config.toml` mirroring enabled.
fn settings_harness(dir: &Path, config_text: &str) -> (Model, DbWorker, std::path::PathBuf) {
    let db_path = dir.join("muster.db");
    drop(Store::open(&db_path).unwrap());
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, config_text).unwrap();
    let now = Instant::now();
    let mut cfg = MusterConfig::default();
    cfg.config.ui.animations = false;
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, now);
    m.home.paths.config_file = Some(config_path.clone());
    let db = DbWorker::spawn_path(db_path.clone()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), now);
    (m, db, db_path)
}

fn type_text(m: &mut Model, db: &DbWorker, text: &str, now: Instant) {
    for ch in text.chars() {
        press(m, db, key(ch), now);
    }
}

fn db_workspace(db_path: &Path, slug: &str) -> Workspace {
    let store = Store::open(db_path).unwrap();
    WorkspacesRepo::get_by_slug(store.connection(), slug)
        .unwrap()
        .unwrap_or_else(|| panic!("workspace {slug} in SQLite"))
}

/// Every DB workspace that has a `[workspaces.<slug>]` table agrees with it on the mirrored keys,
/// and no table exists for a workspace the DB does not have (except hand-written `keep`).
fn assert_config_matches_db(db_path: &Path, config_path: &Path, keep: &[&str]) {
    let text = std::fs::read_to_string(config_path).unwrap();
    let cfg = muster_core::Config::parse_toml(&text, "config.toml").unwrap();
    let store = Store::open(db_path).unwrap();
    let all = WorkspacesRepo::list(store.connection()).unwrap();
    for (slug, t) in &cfg.workspaces {
        let Some(ws) = all.iter().find(|w| &w.slug == slug) else {
            assert!(keep.contains(&slug.as_str()), "stale table {slug}");
            continue;
        };
        let kind = muster_tui::home::workspace_config::kind_name(ws.kind);
        assert_eq!(t.kind.as_deref(), Some(kind), "{slug} kind");
        // A missing `ai` key / NULL column means "inherit": the kind default for a top-level
        // workspace (what `muster init` writes explicitly), the parent's value for a child.
        let default = ws.parent_id.is_none().then(|| ws.kind.default_ai_enabled());
        assert_eq!(
            t.ai.or(default),
            ws.ai_enabled.or(default),
            "{slug} effective ai"
        );
        if ws.ai_enabled.is_some() {
            assert_eq!(t.ai, ws.ai_enabled, "{slug} explicit ai");
        }
        let parent = ws
            .parent_id
            .and_then(|p| all.iter().find(|w| w.id == p))
            .map(|p| p.slug.clone());
        assert_eq!(t.parent, parent, "{slug} parent");
        let hours = ws
            .work_hours
            .as_ref()
            .map(muster_tui::home::workspace_config::work_hours_value);
        assert_eq!(t.work_hours, hours, "{slug} work_hours");
    }
}

/// Regression: an edit that reorders the Settings workspace list (reparent, un-parent, rename)
/// must leave the cursor on the same workspace, so the next field edit hits it and not
/// whatever row it used to occupy.
#[test]
fn ac4_settings_workspace_edits_follow_the_workspace_after_reorder() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, db, db_path) = settings_harness(dir.path(), "");
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now); // Workspaces tab
    for name in ["Client X", "Zeta"] {
        press(&mut m, &db, key('a'), now);
        type_text(&mut m, &db, name, now);
        press(&mut m, &db, code(KeyCode::Enter), now);
    }
    let names = |m: &Model| -> Vec<String> {
        m.settings_workspaces()
            .iter()
            .map(|w| w.name.clone())
            .collect()
    };
    assert_eq!(names(&m), ["Client X", "Personal", "Zeta"]);
    let personal_before = db_workspace(&db_path, "personal");

    // Select Client X (row 0) and enter field mode.
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now);
    assert_eq!(m.home.settings.ws_row, 0);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, key('j'), now); // Parent
    press(&mut m, &db, code(KeyCode::Enter), now); // -> Personal: Client X moves to row 1
    assert_eq!(names(&m), ["Personal", "Client X", "Zeta"]);
    assert_eq!(m.home.settings.ws_row, 1, "cursor follows Client X");
    let out = render(&m, 120, 40);
    assert!(out.contains("Client X"));

    press(&mut m, &db, key('j'), now); // Work hours
    press(&mut m, &db, code(KeyCode::Enter), now);
    type_text(&mut m, &db, "10:00-16:00", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, key('j'), now); // AI
    press(&mut m, &db, code(KeyCode::Enter), now); // inherit -> on

    let client = db_workspace(&db_path, "client-x");
    let personal = db_workspace(&db_path, "personal");
    assert_eq!(client.parent_id, Some(personal.id));
    assert_eq!(client.ai_enabled, Some(true), "AI edit hit Client X");
    assert!(client.work_hours.is_some(), "work-hours edit hit Client X");
    assert_eq!(
        personal.ai_enabled, personal_before.ai_enabled,
        "Personal untouched"
    );
    assert_eq!(
        personal.work_hours, personal_before.work_hours,
        "Personal untouched"
    );

    // Un-parent (Parent cycles Personal -> Zeta -> none) moves Client X back to row 0.
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now); // Parent
    press(&mut m, &db, code(KeyCode::Enter), now); // -> Zeta
    press(&mut m, &db, code(KeyCode::Enter), now); // -> top level
    assert_eq!(names(&m), ["Client X", "Personal", "Zeta"]);
    assert_eq!(m.home.settings.ws_row, 0);
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now); // Name
    press(&mut m, &db, code(KeyCode::Enter), now);
    for _ in 0.."Client X".len() {
        press(&mut m, &db, code(KeyCode::Backspace), now);
    }
    type_text(&mut m, &db, "Zulu", now); // rename sorts it last
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert_eq!(names(&m), ["Personal", "Zeta", "Zulu"]);
    assert_eq!(
        m.home.settings.ws_row, 2,
        "cursor follows the renamed workspace"
    );
    press(&mut m, &db, key('j'), now); // Kind
    press(&mut m, &db, code(KeyCode::Enter), now); // company -> product

    let client = db_workspace(&db_path, "client-x");
    assert_eq!(client.name, "Zulu");
    assert_eq!(client.parent_id, None);
    assert_eq!(
        client.kind,
        WorkspaceKind::Product,
        "kind edit hit the renamed workspace"
    );
    assert_eq!(db_workspace(&db_path, "zeta").kind, WorkspaceKind::Company);
    assert_eq!(
        db_workspace(&db_path, "personal").kind,
        WorkspaceKind::Personal
    );
    db.send(DbRequest::Shutdown);
}

const COMMENTED_CONFIG: &str = "# My muster config - keep this comment\n[ui]\npreset = \"rail\" # chosen preset\n\n\
[workspaces.personal]\nkind = \"personal\"\nai = true\n\n\
# hand-written, not in the DB\n[workspaces.archive]\nkind = \"company\"\nai = false\n";

/// Settings workspace create / edit / reparent / rename / delete (and undo) is mirrored to
/// `config.toml` `[workspaces.<slug>]` with comments and foreign tables kept, agreeing with SQLite
/// after every step.
#[test]
fn ac4_settings_workspace_crud_mirrors_config_toml() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, db, db_path) = settings_harness(dir.path(), COMMENTED_CONFIG);
    let config_path = dir.path().join("config.toml");
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        COMMENTED_CONFIG,
        "loading the first snapshot writes nothing"
    );
    let now = Instant::now();
    let keep = ["archive"];
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Side Gig", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert_config_matches_db(&db_path, &config_path, &keep);
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("[workspaces.side-gig]\nkind = \"company\"\n"));

    // Select Side Gig (sorted after Personal) and edit every mirrored field.
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, code(KeyCode::Enter), now); // kind -> product
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, code(KeyCode::Enter), now); // parent -> personal
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    type_text(&mut m, &db, "10:00-16:00", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, key('j'), now);
    press(&mut m, &db, code(KeyCode::Enter), now); // ai -> on
    assert_config_matches_db(&db_path, &config_path, &keep);
    let cfg = muster_core::Config::parse_toml(
        &std::fs::read_to_string(&config_path).unwrap(),
        "config.toml",
    )
    .unwrap();
    let side = &cfg.workspaces["side-gig"];
    assert_eq!(side.kind.as_deref(), Some("product"));
    assert_eq!(side.parent.as_deref(), Some("personal"));
    assert_eq!(side.work_hours.as_deref(), Some("10:00-16:00"));
    assert_eq!(side.ai, Some(true));

    // Rename keeps the slug, so the table stays put.
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now);
    press(&mut m, &db, key('k'), now); // Name
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::End), now);
    type_text(&mut m, &db, " LLC", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert_eq!(db_workspace(&db_path, "side-gig").name, "Side Gig LLC");
    assert_config_matches_db(&db_path, &config_path, &keep);

    // Delete removes the table; undo brings both back.
    press(&mut m, &db, code(KeyCode::Esc), now);
    press(&mut m, &db, key('#'), now);
    press(&mut m, &db, key('y'), now);
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text.contains("side-gig"), "deleted table removed:\n{text}");
    assert_config_matches_db(&db_path, &config_path, &keep);
    press(&mut m, &db, key('u'), now);
    assert!(
        m.workspaces.iter().any(|w| w.slug == "side-gig"),
        "undo restores"
    );
    assert_config_matches_db(&db_path, &config_path, &keep);
    assert!(
        std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("[workspaces.side-gig]")
    );

    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.starts_with("# My muster config - keep this comment\n"));
    assert!(text.contains("preset = \"rail\" # chosen preset"));
    assert!(text.contains("# hand-written, not in the DB\n[workspaces.archive]"));
    db.send(DbRequest::Shutdown);
}

/// Regression: deleting a workspace in Settings and pressing `u` gives back the user's
/// `[workspaces.<slug>]` table exactly — the `ai_provider` privacy pin, comments, key order and
/// position — not just the keys Muster mirrors (also across redo / undo again).
#[test]
fn ac4_settings_workspace_delete_undo_restores_user_table_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, db, db_path) = settings_harness(dir.path(), "");
    let config_path = dir.path().join("config.toml");
    let trash = dir.path().join("state").join("workspace-config-trash.toml");
    m.home.paths.workspace_trash_file = Some(trash.clone());
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Acme", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert_eq!(
        m.workspaces
            .iter()
            .find(|w| Some(w.id) == m.home.settings.ws_selected)
            .map(|w| w.slug.as_str()),
        Some("acme")
    );

    // The user hand-edits the table: a privacy pin, comments, reordered keys, a table after it.
    let hand = "# My muster config - keep this comment\n[ui]\npreset = \"rail\"\n\n\
# Acme: local models only, never a cloud provider\n[workspaces.acme]\n\
ai_provider = \"ollama\" # privacy pin\nkind = \"company\" # set by Settings\n\n\
[notifications]\nbackend = \"log\"\n";
    std::fs::write(&config_path, hand).unwrap();

    press(&mut m, &db, key('#'), now);
    press(&mut m, &db, key('y'), now);
    assert!(!m.workspaces.iter().any(|w| w.slug == "acme"), "deleted");
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        !text.contains("[workspaces.acme]") && !text.contains("ollama"),
        "{text}"
    );
    assert_config_matches_db(&db_path, &config_path, &[]);
    assert!(trash.exists(), "undo record persisted in the state dir");

    press(&mut m, &db, key('u'), now);
    assert!(
        m.workspaces.iter().any(|w| w.slug == "acme"),
        "undo restores"
    );
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), hand);
    assert_config_matches_db(&db_path, &config_path, &[]);
    let cfg = muster_core::Config::parse_toml(hand, "config.toml").unwrap();
    assert_eq!(
        cfg.workspaces["acme"].ai_provider.as_deref(),
        Some("ollama")
    );

    // Redo deletes again (record re-taken), undo restores again: still lossless.
    press(
        &mut m,
        &db,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        now,
    );
    assert!(
        !m.workspaces.iter().any(|w| w.slug == "acme"),
        "redo deletes"
    );
    assert!(
        !std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("ollama")
    );
    press(&mut m, &db, key('u'), now);
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), hand);
    assert_config_matches_db(&db_path, &config_path, &[]);
    db.send(DbRequest::Shutdown);
}

/// A child workspace's `inherit (…)` labels show what it resolves to through its parent (here
/// a client under a product: AI on, the product's work hours), not its own kind default.
#[test]
fn p26_settings_inherit_labels_follow_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let hand = "[workspaces.prod]\nkind = \"product\"\nwork_hours = \"10:00-16:00\"\n\n\
[workspaces.cli]\nparent = \"prod\"\nkind = \"client\"\n";
    let (mut m, db, db_path) = settings_harness(dir.path(), hand);
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    for name in ["Prod", "Cli"] {
        press(&mut m, &db, key('a'), now);
        type_text(&mut m, &db, name, now);
        press(&mut m, &db, code(KeyCode::Enter), now);
    }
    let cli = db_workspace(&db_path, "cli");
    assert_eq!((cli.ai_enabled, cli.work_hours.is_none()), (None, true));
    assert!(cli.parent_id.is_some());
    let screen = render(&m, 120, 40);
    let line = |label: &str| {
        screen
            .lines()
            .find(|l| l.contains(label) && l.contains("inherit"))
            .unwrap_or_else(|| panic!("{label} row:\n{screen}"))
            .to_owned()
    };
    assert!(line("AI    ").contains("inherit (on)"), "{screen}");
    assert!(
        line("Work hours").contains("inherit (Mon-Fri 10:00-16:00)"),
        "{screen}"
    );
    db.send(DbRequest::Shutdown);
}

/// Undo lives in memory, so a launch drops the deleted-table record a previous session left
/// behind (it could never be restored); deletes and undo in the new session still work.
#[test]
fn p25_launch_clears_the_stale_workspace_trash_record() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, db, db_path) = settings_harness(dir.path(), "");
    let config_path = dir.path().join("config.toml");
    let trash = dir.path().join("state").join("workspace-config-trash.toml");
    std::fs::create_dir_all(trash.parent().unwrap()).unwrap();
    std::fs::write(
        &trash,
        "[[entry]]\nid = \"01J000000000000000000000ZZ\"\nslug = \"zeta\"\nmirrored = \"\"\n\
toml = \"[workspaces.zeta]\\nai_provider = \\\"ollama\\\"\\n\"\n",
    )
    .unwrap();
    m.set_workspace_trash_file(Some(trash.clone()));
    assert!(!trash.exists(), "stale record removed at launch");
    assert!(m.home.settings.deleted_tables.entry.is_empty());

    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Acme", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    let hand = std::fs::read_to_string(&config_path).unwrap();
    press(&mut m, &db, key('#'), now);
    press(&mut m, &db, key('y'), now);
    let record = std::fs::read_to_string(&trash).unwrap();
    assert!(
        record.contains("acme") && !record.contains("zeta"),
        "{record}"
    );
    press(&mut m, &db, key('u'), now);
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), hand);
    assert_config_matches_db(&db_path, &config_path, &[]);
    db.send(DbRequest::Shutdown);
}

/// Regression: creating a workspace whose slug has a hand-written config table (no DB row) seeds
/// the row from it — `ai = false` stays off — and leaves the table untouched; a table that
/// Settings could not represent faithfully makes Settings pick another slug instead.
#[test]
fn ac4_settings_create_over_handwritten_table_keeps_user_values() {
    let dir = tempfile::tempdir().unwrap();
    let hand = "# hand-written before the DB knew it\n[workspaces.client-q]\nkind = \"client\" # mine\n\
ai = false # never send Client Q to AI\nai_provider = \"ollama\"\n\n\
[workspaces.client-r]\nkind = \"agency\"\n";
    let (mut m, db, db_path) = settings_harness(dir.path(), hand);
    let config_path = dir.path().join("config.toml");
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Client Q", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    let q = db_workspace(&db_path, "client-q");
    assert_eq!(q.kind, WorkspaceKind::Client);
    assert_eq!(q.ai_enabled, Some(false), "privacy default kept");
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), hand);
    assert_config_matches_db(&db_path, &config_path, &["client-r"]);

    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Client R", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    let r = db_workspace(&db_path, "client-r-2");
    assert_eq!(r.name, "Client R");
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        text.starts_with(hand),
        "hand-written tables untouched:\n{text}"
    );
    assert_config_matches_db(&db_path, &config_path, &["client-r"]);
    db.send(DbRequest::Shutdown);
}

/// A hand-written table whose `parent` is itself a child workspace cannot seed a create
/// (ADR-0001 allows one level of nesting), so Settings picks `<slug>-2` instead of failing.
#[test]
fn p24_handwritten_nested_parent_falls_back_to_next_slug() {
    let dir = tempfile::tempdir().unwrap();
    let hand = "[workspaces.alpha]\nkind = \"company\"\n\n[workspaces.sub]\nparent = \"alpha\"\n\n\
[workspaces.deep]\nparent = \"sub\"\n";
    let (mut m, db, db_path) = settings_harness(dir.path(), hand);
    let config_path = dir.path().join("config.toml");
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    for name in ["Alpha", "Sub", "Deep"] {
        press(&mut m, &db, key('a'), now);
        type_text(&mut m, &db, name, now);
        press(&mut m, &db, code(KeyCode::Enter), now);
    }
    let alpha = db_workspace(&db_path, "alpha");
    assert_eq!(db_workspace(&db_path, "sub").parent_id, Some(alpha.id));
    let deep = db_workspace(&db_path, "deep-2");
    assert_eq!((deep.name.as_str(), deep.parent_id), ("Deep", None));
    assert!(
        !m.toasts.iter().any(|t| t.message.contains("not changed")),
        "no failure toast"
    );
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        text.contains("[workspaces.deep]\nparent = \"sub\"\n"),
        "the conflicting table is untouched:\n{text}"
    );
    assert_config_matches_db(&db_path, &config_path, &["deep"]);
    db.send(DbRequest::Shutdown);
}

/// Failure path: an unparsable `config.toml` refuses the workspace change up front, so
/// SQLite and config.toml never drift; the user gets a status toast, not a panic.
#[test]
fn ac4_settings_workspace_change_refused_when_config_toml_is_broken() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, db, db_path) = settings_harness(dir.path(), "[ui\npreset = ");
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Client Y", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert!(!m.workspaces.iter().any(|w| w.slug == "client-y"));
    let store = Store::open(&db_path).unwrap();
    assert!(
        WorkspacesRepo::get_by_slug(store.connection(), "client-y")
            .unwrap()
            .is_none()
    );
    // The cause comes first and names config.toml, not its full path.
    let toast = m
        .toasts
        .iter()
        .find(|t| t.message.contains("workspace not changed"))
        .expect("status toast");
    assert!(
        toast.message.starts_with("config.toml:1:"),
        "{}",
        toast.message
    );
    assert!(!toast.message.contains('\n'), "{}", toast.message);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        "[ui\npreset = "
    );
    db.send(DbRequest::Shutdown);
}

/// A workspace change refused because config.toml does not load shows the cause (file,
/// line and parser message) in the toast at 80 and 120 columns, not a long path.
#[test]
fn refusal_toast_shows_the_cause_at_80_and_120_columns() {
    let dir = tempfile::tempdir().unwrap();
    let ok = "[workspaces.personal]\nkind = \"personal\"\nai = true\n";
    let (mut m, db, _) = settings_harness(dir.path(), ok);
    let now = Instant::now();
    // Valid TOML that does not load: the refusal comes from the config check, not the
    // syntax pre-check.
    std::fs::write(
        dir.path().join("config.toml"),
        ok.replace("ai = true", "ai = \"no\""),
    )
    .unwrap();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    type_text(&mut m, &db, " Y", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    let toast = &m.toasts.last().expect("toast").message;
    assert!(
        toast.starts_with("config.toml:3:6: invalid type: string \"no\", expected a boolean"),
        "{toast}"
    );
    assert!(toast.ends_with("workspace not changed"), "{toast}");
    for (w, h, shown) in [
        (
            120,
            40,
            "config.toml:3:6: invalid type: string \"no\", expected a boolean - workspace not changed",
        ),
        (
            80,
            24,
            "config.toml:3:6: invalid type: string \"no\", expected a boolean",
        ),
    ] {
        let out = render(&m, w, h);
        assert!(out.contains(shown), "{w}x{h}:\n{out}");
    }
    db.send(DbRequest::Shutdown);
}

/// Failure path: a `config.toml` write that fails after SQLite changed is a status toast, and
/// the missed change is mirrored on the next reload once the file is writable again.
#[cfg(unix)]
#[test]
fn ac4_failed_workspace_mirror_write_is_retried_on_next_reload() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let conf_dir = dir.path().join("conf");
    std::fs::create_dir_all(&conf_dir).unwrap();
    let (mut m, db, db_path) = settings_harness(&conf_dir, COMMENTED_CONFIG);
    let config_path = conf_dir.join("config.toml");
    let now = Instant::now();
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    // Readable but not writable: the pre-check passes, the atomic write cannot create its temp file.
    std::fs::set_permissions(&conf_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    press(&mut m, &db, key('a'), now);
    type_text(&mut m, &db, "Client Z", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    std::fs::set_permissions(&conf_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        m.workspaces.iter().any(|w| w.slug == "client-z"),
        "SQLite changed"
    );
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("config.toml not updated")),
        "status toast"
    );
    assert!(
        !std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("client-z")
    );

    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), now);
    assert!(
        std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("[workspaces.client-z]"),
        "missed change mirrored on the next reload"
    );
    assert_config_matches_db(&db_path, &config_path, &["archive"]);
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];

#[test]
fn snapshot_home_pages_rail() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let mut m = fixture(UiPreset::Rail, theme);
            insta::assert_snapshot!(
                format!("home_p1_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
            m.update(Message::Key(key(']')), Instant::now());
            insta::assert_snapshot!(
                format!("home_news_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}

#[test]
fn snapshot_home_all_widgets() {
    for (w, h) in SIZES {
        let m = with_page(fixture(UiPreset::Rail, "dusk"), all_widgets_page());
        insta::assert_snapshot!(
            format!("home_widgets_rail_{w}x{h}_dusk"),
            muster_tui::snapshot::styled(render(&m, w, h))
        );
    }
    let m = with_page(fixture(UiPreset::Rail, "light"), all_widgets_page());
    insta::assert_snapshot!(
        "home_widgets_rail_200x60_light",
        muster_tui::snapshot::styled(render(&m, 200, 60))
    );
    let m = with_page(fixture(UiPreset::Bento, "dusk"), all_widgets_page());
    insta::assert_snapshot!(
        "home_widgets_bento_200x60_dusk",
        muster_tui::snapshot::styled(render(&m, 200, 60))
    );
}

#[test]
fn snapshot_home_bento_and_cockpit() {
    let m = fixture(UiPreset::Bento, "dusk");
    insta::assert_snapshot!(
        "home_bento_80x24_tabs",
        muster_tui::snapshot::styled(render(&m, 80, 24))
    );
    insta::assert_snapshot!(
        "home_bento_120x40",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let m = fixture(UiPreset::Cockpit, "dusk");
    insta::assert_snapshot!(
        "home_cockpit_80x24_kpis",
        muster_tui::snapshot::styled(render(&m, 80, 24))
    );
    insta::assert_snapshot!(
        "home_cockpit_200x60",
        muster_tui::snapshot::styled(render(&m, 200, 60))
    );
}

#[test]
fn snapshot_layout_editor() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let mut m = fixture(UiPreset::Rail, theme);
            m.update(Message::Key(key('e')), Instant::now());
            m.update(Message::Key(key('l')), Instant::now()); // blocked by agenda
            m.toasts.clear();
            insta::assert_snapshot!(
                format!("layout_editor_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key('e')), Instant::now());
    m.update(Message::Key(key('a')), Instant::now());
    m.toasts.clear();
    insta::assert_snapshot!(
        "layout_editor_catalog_120x40",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
}

#[test]
fn snapshot_settings() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let mut m = fixture(UiPreset::Rail, theme);
            m.update(Message::Key(key(',')), Instant::now());
            insta::assert_snapshot!(
                format!("settings_appearance_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
    for (w, h, theme) in [(120, 40, "dusk"), (80, 24, "light")] {
        let mut m = fixture(UiPreset::Rail, theme);
        m.update(Message::Key(key(',')), Instant::now());
        m.update(Message::Key(key('l')), Instant::now());
        m.update(Message::Key(code(KeyCode::Enter)), Instant::now());
        insta::assert_snapshot!(
            format!("settings_workspaces_{w}x{h}_{theme}"),
            muster_tui::snapshot::styled(render(&m, w, h))
        );
        m.update(Message::Key(code(KeyCode::Esc)), Instant::now());
        m.update(Message::Key(key('l')), Instant::now());
        insta::assert_snapshot!(
            format!("settings_layouts_{w}x{h}_{theme}"),
            muster_tui::snapshot::styled(render(&m, w, h))
        );
    }
}

/// All-day items (holidays, trips) are not meetings: the Daily Brief counts
/// timed events only, and never picks an all-day item as the next meeting.
#[test]
fn p79_brief_does_not_count_all_day_events_as_meetings() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    let ws = m.workspaces[0].clone();
    let mut snap_events = m.calendar.data.events.clone();
    for title in ["Public holiday", "Team offsite"] {
        let mut e = event(&ws, title, at(DAY, 0, 0), at(date(2025, 12, 16), 0, 0));
        e.all_day = true;
        snap_events.push(e);
    }
    m.calendar.data.events = snap_events;
    let b = data::brief(&m);
    assert_eq!(b.meetings, 2, "Standup and Design review only");
    assert_eq!(
        b.next_meeting,
        Some(("09:30".to_owned(), "Standup".to_owned()))
    );
}

/// A hand edit to `config.toml` made while the TUI is open is applied before the next Settings
/// workspace write, so the mirror never writes the stale database value back over it: the first
/// edit is refused while the file is applied, and the retried edit keeps the hand-written value.
#[test]
fn hand_edit_while_open_is_applied_before_a_settings_write() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&db_path).unwrap();
        let mut acme = Workspace::new(
            "Acme",
            "acme",
            WorkspaceKind::Company,
            None,
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        acme.ai_enabled = Some(true);
        store
            .batch(AuditActor::User, Timestamp::now(), |b| {
                WorkspacesRepo::create(b, &acme).map(|_| ())
            })
            .unwrap();
    }
    let open_text = "[workspaces.personal]\nkind = \"personal\"\nai = true\n\n\
                     [workspaces.acme]\nkind = \"company\"\nai = true\n";
    let (mut m, db, _) = settings_harness(dir.path(), open_text);
    let config_path = dir.path().join("config.toml");
    let now = Instant::now();

    // Hand edit while the TUI is open.
    let edited = open_text.replace(
        "[workspaces.acme]\nkind = \"company\"\nai = true\n",
        "[workspaces.acme]\nkind = \"company\"\nai = false\n",
    );
    std::fs::write(&config_path, &edited).unwrap();

    // Settings -> Workspaces -> Acme (first row) -> rename.
    press(&mut m, &db, key(','), now);
    press(&mut m, &db, key('l'), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::End), now);
    type_text(&mut m, &db, " Inc", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    assert!(
        m.toasts.iter().any(|t| t
            .message
            .contains("applying hand edits to config.toml first")),
        "{:?}",
        m.toasts.iter().map(|t| &t.message).collect::<Vec<_>>()
    );
    let acme = db_workspace(&db_path, "acme");
    assert_eq!(acme.name, "Acme", "the edit was refused");
    assert_eq!(acme.ai_enabled, Some(false), "the hand edit was applied");
    let cfg = |p: &Path| {
        muster_core::Config::parse_toml(&std::fs::read_to_string(p).unwrap(), "config.toml")
            .unwrap()
    };
    assert_eq!(cfg(&config_path).workspaces["acme"].ai, Some(false));

    // Retried: the rename goes through and the file keeps `ai = false`.
    press(&mut m, &db, code(KeyCode::Esc), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    press(&mut m, &db, code(KeyCode::End), now);
    type_text(&mut m, &db, " Inc", now);
    press(&mut m, &db, code(KeyCode::Enter), now);
    let acme = db_workspace(&db_path, "acme");
    assert_eq!(acme.name, "Acme Inc");
    assert_eq!(acme.ai_enabled, Some(false));
    assert_eq!(cfg(&config_path).workspaces["acme"].ai, Some(false));
    db.send(DbRequest::Shutdown);
}

#[test]
fn b10_medium_home_respects_saved_grid_columns() {
    let m = fixture(UiPreset::Bento, "dusk");
    let plain = render(&m, 120, 40);

    let find_pos = |needle: &str| -> (usize, usize) {
        for (y, line) in plain.lines().enumerate() {
            if let Some(byte_x) = line.find(needle) {
                let col_x = line[..byte_x].chars().count();
                return (col_x, y);
            }
        }
        panic!("missing {needle:?} in rendered output:\n{plain}");
    };

    let (brief_x, brief_y) = find_pos("Daily Brief");
    let (agenda_x, agenda_y) = find_pos("Agenda");
    assert_eq!(brief_y, agenda_y, "brief and agenda share row 0");
    assert!(brief_x < 10, "brief at col=0, got x={brief_x}");
    assert!(
        agenda_x >= 75,
        "agenda at col=8 (8/12 of 120 = 80), got x={agenda_x}"
    );

    let (gh_x, gh_y) = find_pos("╭ GitHub Trending");
    let (feed_x, feed_y) = find_pos("╭ Feed");
    assert_eq!(gh_y, feed_y, "github_trending and feed share row 10");
    assert!(
        gh_x < feed_x,
        "github_trending (col=0) must be left of feed (col=6): gh_x={gh_x}, feed_x={feed_x}"
    );
}

#[test]
fn b18_layout_editor_and_cockpit_home_no_duplicate_hints() {
    let mut m = fixture(UiPreset::Rail, "dusk");
    m.update(Message::Key(key('e')), Instant::now());
    let ed_out = render(&m, 120, 40);
    assert_eq!(
        ed_out.matches("hjkl move").count(),
        1,
        "layout editor should show hjkl move once:\n{ed_out}"
    );

    let cockpit = fixture(UiPreset::Cockpit, "dusk");
    let ch_out = render(&cockpit, 120, 40);
    assert_eq!(
        ch_out.matches("tab ").count(),
        1,
        "cockpit home should not duplicate tab hint:\n{ch_out}"
    );
}
