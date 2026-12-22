//! Regression tests for the QA follow-ups in B15, B28, B29, B34 (TUI side).

use std::time::Instant;

use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DEFAULT_STEP, DisplayId, MusterConfig, Project, ProjectId, Task, TaskStatus, Workspace,
    WorkspaceKind,
};
use muster_tui::{ColorCapability, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn ref_ts() -> Timestamp {
    // 2026-12-15T09:12:00Z
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn render_text(model: &Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn model_with(preset: UiPreset, icons: IconSet) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::NoColor, Instant::now());
    model.reference_now = Some(ref_ts());
    model.clock_label = "Tue 15 Dec 09:12".to_owned();
    model.viewport = (120, 40);
    model
}

fn workspace() -> Workspace {
    Workspace::new("Work", "work", WorkspaceKind::Personal, None, ref_ts()).unwrap()
}

fn task(id: u64, title: &str, ws: &Workspace, status: TaskStatus) -> Task {
    let mut t = Task::new(DisplayId::new(id).unwrap(), title, ws.id, ref_ts()).unwrap();
    t.status = status;
    t
}

fn project(ws: &Workspace, name: &str) -> Project {
    Project {
        id: ProjectId::new(),
        workspace_id: ws.id,
        name: name.to_owned(),
        slug: name.to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: ref_ts(),
        updated_at: ref_ts(),
    }
}

/// AC-C2: `st:` and `completed:` are status predicates, so done tasks are not hidden.
#[test]
fn c2_status_alias_and_completed_filters_show_done_tasks() {
    let ws = workspace();
    let open = task(1, "Open todo", &ws, TaskStatus::Todo);
    let mut done = task(2, "Finished task", &ws, TaskStatus::Done);
    done.completed_at = Some(ref_ts());
    let mut model = model_with(UiPreset::Rail, IconSet::Unicode);
    model.screen = Screen::Tasks;
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![open, done],
        data_version: 1,
        ..StoreSnapshot::default()
    });

    for q in ["st:done", "completed:>=-7d", "status:done", "-st:open"] {
        model.set_filter_text(q);
        let titles: Vec<&str> = model
            .ordered_visible_tasks()
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, vec!["Finished task"], "query {q:?}");
    }
    // A text search that merely contains the word `status:` inside a phrase is not a
    // status predicate; the default open-only list stays in force.
    model.set_filter_text("\"status:done\"");
    assert!(
        model
            .ordered_visible_tasks()
            .iter()
            .all(|t| t.status.is_open()),
        "quoted text must not count as a status filter"
    );
}

/// AC-C3: the Projects row's open count equals what the drill-down lists, with done,
/// cancelled and snoozed tasks present.
#[test]
fn c3_project_row_open_count_matches_drill_down() {
    let ws = workspace();
    let proj = project(&ws, "web");
    let mut tasks = Vec::new();
    for (i, status) in [
        TaskStatus::Todo,
        TaskStatus::InProgress,
        TaskStatus::Todo,
        TaskStatus::Done,
        TaskStatus::Done,
        TaskStatus::Cancelled,
    ]
    .into_iter()
    .enumerate()
    {
        let mut t = task(i as u64 + 1, &format!("Web task {i}"), &ws, status);
        t.project_id = Some(proj.id);
        tasks.push(t);
    }
    let mut snoozed = task(10, "Snoozed web task", &ws, TaskStatus::Todo);
    snoozed.project_id = Some(proj.id);
    snoozed.defer_until = Some(Timestamp::from_second(ref_ts().as_second() + 86_400 * 3).unwrap());
    tasks.push(snoozed);

    let mut model = model_with(UiPreset::Rail, IconSet::Unicode);
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        projects: vec![proj.clone()],
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.screen = Screen::Projects;
    let out = render_text(&model, 120, 40);
    let row = out
        .lines()
        .find(|l| l.contains("+web"))
        .unwrap_or_else(|| panic!("no +web row:\n{out}"));
    assert!(row.contains("3 open"), "row: {row}");
    assert!(row.contains("2/5 done (40%)"), "row: {row}");

    model.project_filter = Some(proj.id);
    model.screen = Screen::Tasks;
    assert_eq!(model.ordered_visible_tasks().len(), 3);
}

/// AC-C5: ASCII icon mode draws only ASCII, even where text is truncated, on Home, Tasks,
/// Projects and Settings at 80x24 and 120x40, for every preset.
#[test]
fn c5_ascii_mode_renders_only_ascii_when_truncating() {
    let ws = workspace();
    let proj = project(
        &ws,
        "a-very-long-project-name-that-will-not-fit-anywhere-at-all",
    );
    let long = "An extremely long task title that will certainly be truncated on narrow \
                terminals because it goes on and on and on and on and on";
    let mut tasks = Vec::new();
    for i in 1..=12 {
        let mut t = task(i, &format!("{long} {i}"), &ws, TaskStatus::Todo);
        t.project_id = Some(proj.id);
        t.due_at = Some(ref_ts());
        tasks.push(t);
    }
    let mut done = task(
        20,
        "Done yesterday with a very long title as well",
        &ws,
        TaskStatus::Done,
    );
    done.completed_at = Some(Timestamp::from_second(ref_ts().as_second() - 86_400).unwrap());
    tasks.push(done);

    let mut truncated = Vec::new();
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for (w, h) in [(80u16, 24u16), (120, 40)] {
            for screen in [
                Screen::Home,
                Screen::Today,
                Screen::Tasks,
                Screen::Inbox,
                Screen::Projects,
                Screen::Calendar,
                Screen::Feeds,
                Screen::Review,
                Screen::Settings,
            ] {
                let mut model = model_with(preset, IconSet::Ascii);
                model.viewport = (w, h);
                model.apply_snapshot(StoreSnapshot {
                    workspaces: vec![ws.clone()],
                    projects: vec![proj.clone()],
                    tasks: tasks.clone(),
                    data_version: 1,
                    ..StoreSnapshot::default()
                });
                model.screen = screen;
                let out = render_text(&model, w, h);
                let bad: Vec<(usize, char)> = out
                    .lines()
                    .enumerate()
                    .flat_map(|(y, l)| l.chars().filter(|c| !c.is_ascii()).map(move |c| (y, c)))
                    .collect();
                assert!(
                    bad.is_empty(),
                    "{preset:?} {screen:?} {w}x{h}: non-ASCII {bad:?}\n{out}"
                );
                if out.contains('~') {
                    truncated.push(screen);
                }
            }
        }
    }
    // Truncation really happened (with the ASCII marker) on Home and at least one other screen.
    assert!(truncated.contains(&Screen::Home), "{truncated:?}");
    assert!(
        truncated.iter().any(|s| *s != Screen::Home),
        "{truncated:?}"
    );
}

/// Every non-ASCII char in a rendered frame, with its row.
fn non_ascii(out: &str) -> Vec<(usize, char)> {
    out.lines()
        .enumerate()
        .flat_map(|(y, l)| l.chars().filter(|c| !c.is_ascii()).map(move |c| (y, c)))
        .collect()
}

fn press(model: &mut Model, code: crossterm::event::KeyCode) {
    use crossterm::event::{KeyEvent, KeyModifiers};
    model.update(
        muster_tui::Message::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        Instant::now(),
    );
}

/// AC-C5: ASCII icon mode also draws only ASCII in overlays and sub-panels: the
/// Notifications modal (with and without its `/` search bar), the time-entry list and its
/// add prompt, the command palette, Settings Sync / AI, and the Shutdown review stale step.
#[test]
fn c5_ascii_mode_overlays_render_only_ascii() {
    use crossterm::event::KeyCode;
    use muster_core::{Context, TimeEntry, TimeEntryId, TimeEntrySource};
    use muster_store::{GithubNotification, NotificationLogEntry, Store};
    use muster_tui::focus::TimeEntriesState;
    use muster_tui::home::settings::SettingsTab;
    use muster_tui::model::{NotificationsState, Overlay};
    use muster_tui::review::db::{ReviewDbOp, load};
    use muster_tui::review::{ReviewKind, Wizard};

    let ws = workspace();
    let t = task(1, "Write the quarterly report", &ws, TaskStatus::Todo);
    let snapshot = StoreSnapshot {
        workspaces: vec![ws.clone()],
        tasks: vec![t.clone()],
        data_version: 1,
        ..StoreSnapshot::default()
    };
    let base = |w: u16, h: u16| {
        let mut m = model_with(UiPreset::Rail, IconSet::Ascii);
        m.viewport = (w, h);
        m.apply_snapshot(snapshot.clone());
        m
    };
    let check = |label: &str, m: &Model, w: u16, h: u16, expect: &str| {
        let out = render_text(m, w, h);
        assert!(
            out.contains(expect),
            "{label} {w}x{h}: `{expect}` missing\n{out}"
        );
        let bad = non_ascii(&out);
        assert!(bad.is_empty(), "{label} {w}x{h}: non-ASCII {bad:?}\n{out}");
    };

    // A real (empty) store for the Shutdown wizard's data.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    drop(Store::open(&path).unwrap());
    let store = Store::open(&path).unwrap();
    let shutdown = load(
        &store,
        &ReviewDbOp {
            seq: 1,
            kind: ReviewKind::Shutdown,
            context: Context::All,
            now: ref_ts(),
            tz: jiff::tz::TimeZone::UTC,
        },
    )
    .unwrap();
    drop(store);

    for (w, h) in [(80u16, 24u16), (120, 40)] {
        // Notifications modal: GitHub rows + fired reminders, then with the `/` bar open.
        let mut m = base(w, h);
        m.home.runtime.github.notifications = (0..6)
            .map(|i| GithubNotification {
                account_id: "gh-1".to_owned(),
                thread_id: format!("t-{i}"),
                repo: "acme/muster".to_owned(),
                subject_type: "PullRequest".to_owned(),
                title: format!("A long pull request title that will be clipped {i}"),
                reason: "review_requested".to_owned(),
                unread: true,
                api_url: None,
                updated_at: Some(ref_ts()),
            })
            .collect();
        m.fired_reminders = (0..18)
            .map(|i| NotificationLogEntry {
                key: format!("due:t:{i}"),
                kind: "task_due".to_owned(),
                fired_at: Timestamp::from_second(ref_ts().as_second() - i * 60).unwrap(),
                title: Some(format!("Reminder {i:02}")),
            })
            .collect();
        m.overlay = Overlay::Notifications(NotificationsState::default());
        check("notifications", &m, w, h, "Esc close");
        press(&mut m, KeyCode::Char('/'));
        for c in "01".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        check("notifications search", &m, w, h, "/01");

        // Time-entry list, then its add prompt.
        let mut m = base(w, h);
        let mut st = TimeEntriesState::new(t.id);
        st.loaded = true;
        st.entries = vec![TimeEntry {
            id: TimeEntryId::new(),
            task_id: t.id,
            start: Timestamp::from_second(ref_ts().as_second() - 3_600).unwrap(),
            end: Some(Timestamp::from_second(ref_ts().as_second() - 1_800).unwrap()),
            source: TimeEntrySource::Focus,
            note: Some("deep work".to_owned()),
        }];
        m.overlay = Overlay::TimeEntries(st);
        check("time entries", &m, w, h, "deep work");
        press(&mut m, KeyCode::Char('a'));
        assert!(
            matches!(m.overlay, Overlay::InlinePrompt(_)),
            "`a` opens the add prompt, got {:?}",
            m.overlay
        );
        check("time-entry prompt", &m, w, h, "--");

        // Command palette.
        let mut m = base(w, h);
        press(&mut m, KeyCode::Char(':'));
        assert!(
            matches!(m.overlay, Overlay::CommandPalette(_)),
            "`:` opens the palette, got {:?}",
            m.overlay
        );
        check("palette", &m, w, h, "Command Palette");

        // Settings Sync and AI panels.
        for (tab, expect) in [(SettingsTab::Sync, "Sync"), (SettingsTab::Ai, "Routing")] {
            let mut m = base(w, h);
            m.screen = Screen::Settings;
            m.home.settings.tab = tab;
            check(&format!("settings {tab:?}"), &m, w, h, expect);
        }

        // Shutdown review, stale-task step (the `right` Keep key).
        let mut m = base(w, h);
        m.screen = Screen::Review;
        m.review.wizard = Some(Wizard {
            kind: ReviewKind::Shutdown,
            step: 1,
            selected: 0,
            data: Some(shutdown.clone()),
            loading: false,
            stale: false,
            seq: 1,
            context: Some(Context::All),
            kept: std::collections::HashSet::new(),
            pending: None,
            confirm_delete: None,
            summary: None,
            summary_stale: false,
        });
        check("shutdown stale step", &m, w, h, "[right] Keep");
    }
}

fn type_keys(model: &mut Model, text: &str) {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for c in text.chars() {
        model.update(
            muster_tui::Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
            Instant::now(),
        );
    }
}

/// AC-C1: the quick-add recurrence chip uses the shared formatter (`every:weekday`).
#[test]
fn c1_quick_add_recurrence_chip_does_not_double_every() {
    let ws = workspace();
    let mut model = model_with(UiPreset::Rail, IconSet::Unicode);
    model.screen = Screen::Tasks;
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    type_keys(&mut model, "a");
    assert!(
        matches!(model.overlay, muster_tui::Overlay::QuickAdd(_)),
        "{:?}",
        model.overlay
    );
    type_keys(&mut model, "Standup every:weekday");
    let out = render_text(&model, 120, 40);
    assert!(out.contains("[every:weekday]"), "chip missing:\n{out}");
    assert!(!out.contains("every:every"), "doubled prefix:\n{out}");
}

/// AC-C10: uppercase `P2` stays in the title; lowercase `p2` sets priority.
#[test]
fn c10_uppercase_p_is_title_text() {
    let now = jiff::Timestamp::from_second(1_797_325_920)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let ctx = muster_core::QuickAddContext::new(now);
    let parsed = muster_core::parse_quick_add("Review P2 incident", &ctx).unwrap();
    assert_eq!(parsed.title, "Review P2 incident");
    assert_eq!(parsed.priority, muster_core::Priority::None);
    let parsed = muster_core::parse_quick_add("Review incident p2", &ctx).unwrap();
    assert_eq!(parsed.title, "Review incident");
    assert_eq!(parsed.priority, muster_core::Priority::Medium);
}

/// AC-C5: ASCII icon mode draws only ASCII on the surfaces that have their own glyphs: the
/// Weather widget (condition glyph and `°C` unit), the layout editor grid guide and the Focus
/// timer's countdown (big digits, or plain text where they do not fit).
#[test]
fn c5_ascii_mode_weather_editor_focus_render_only_ascii() {
    use crossterm::event::KeyCode;
    use muster_core::config::{Coordinate, HomePageConfig, WidgetConfig};
    use muster_core::{HomeConfig, TimeEntry, TimeEntryId, TimeEntrySource};
    use muster_store::{FocusKind, FocusSession};
    use muster_tui::home::weather::{WeatherOutcome, WeatherReport, WeatherSource};
    use muster_tui::home::worker::WidgetResponse;

    let check = |label: &str, m: &Model, w: u16, h: u16, expect: &str| {
        let out = render_text(m, w, h);
        assert!(
            out.contains(expect),
            "{label} {w}x{h}: `{expect}` missing\n{out}"
        );
        let bad = non_ascii(&out);
        assert!(bad.is_empty(), "{label} {w}x{h}: non-ASCII {bad:?}\n{out}");
    };

    let ws = workspace();
    let t = task(1, "Write the focus spec", &ws, TaskStatus::Todo);
    let start = Timestamp::from_second(ref_ts().as_second() - 630).unwrap();
    let snapshot = StoreSnapshot {
        workspaces: vec![ws.clone()],
        tasks: vec![t.clone()],
        running_timer: Some(TimeEntry {
            id: TimeEntryId::new(),
            task_id: t.id,
            start,
            end: None,
            source: TimeEntrySource::Focus,
            note: None,
        }),
        focus_session: Some(FocusSession {
            id: "01JFOCUSSESSION000000000000".to_owned(),
            task_id: t.id,
            kind: FocusKind::Work,
            planned_secs: 25 * 60,
            cycle_index: 1,
            started_at: start,
            segment_start: Some(start),
            accumulated_secs: 0,
            ended_at: None,
            completed: false,
        }),
        data_version: 1,
        ..StoreSnapshot::default()
    };

    for (w, h) in [(80, 24), (120, 40)] {
        for (code, fahrenheit) in [(3, false), (61, true), (71, false), (95, false), (0, true)] {
            let mut weather = WidgetConfig::new("weather", 0, 0, 6, 4);
            weather.latitude = Some(Coordinate(52.52));
            weather.longitude = Some(Coordinate(13.41));
            weather.location = Some("Berlin".to_owned());
            if fahrenheit {
                weather.units = Some("fahrenheit".to_owned());
            }
            let mut m = model_with(UiPreset::Rail, IconSet::Ascii);
            m.viewport = (w, h);
            m.apply_snapshot(snapshot.clone());
            m.config.home = HomeConfig {
                page: vec![HomePageConfig {
                    name: "Notes".to_owned(),
                    context: None,
                    widget: vec![
                        weather,
                        WidgetConfig::new("clock", 6, 0, 6, 4),
                        WidgetConfig::new("system", 0, 4, 6, 4),
                        WidgetConfig::new("stats", 6, 4, 6, 4),
                    ],
                }],
            };
            m.home_page_idx = 0;
            m.home.focused = 0;
            m.screen = Screen::Home;
            let key = if fahrenheit {
                "weather:52.520,13.410,f"
            } else {
                "weather:52.520,13.410,c"
            };
            m.apply_widget_response(WidgetResponse::Weather {
                key: key.to_owned(),
                result: Ok(WeatherOutcome {
                    report: WeatherReport {
                        temperature: 5.2,
                        weather_code: code,
                        wind_speed: 14.0,
                        high: Some(7.0),
                        low: Some(-1.0),
                        precipitation_probability: Some(80.0),
                        fahrenheit,
                        fetched_at: 0,
                    },
                    source: WeatherSource::Fresh,
                }),
            });
            let unit = if fahrenheit { "5.2F" } else { "5.2C" };
            check(&format!("home weather {code}"), &m, w, h, unit);

            if code == 3 {
                // Layout editor: the 12-column grid guide.
                press(&mut m, KeyCode::Char('e'));
                check("layout editor", &m, w, h, "EDIT");
                press(&mut m, KeyCode::Char('a'));
                check("layout editor catalog", &m, w, h, "EDIT");
            }
        }

        // Focus timer: big countdown digits.
        let mut m = model_with(UiPreset::Rail, IconSet::Ascii);
        m.viewport = (w, h);
        m.apply_snapshot(snapshot.clone());
        m.screen = Screen::Tasks;
        m.time.focus_mode = true;
        m.toasts.clear();
        let out = render_text(&m, w, h);
        assert!(
            out.lines().filter(|l| l.contains("##")).count() >= 3,
            "focus {w}x{h}: big digits drawn with `#`\n{out}"
        );
        check("focus timer", &m, w, h, "Write the focus spec");
        // Too small for full-size digits: plain text, not half-height blocks.
        for (w, h) in [(80, 16), (46, 24)] {
            check("focus timer small", &m, w, h, " 14:30 ");
        }
    }
}
