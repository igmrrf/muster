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
