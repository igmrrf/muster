//! Regression tests for B28 (Tasks list content, Projects counts, Detail format & focus).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    Category, CategoryId, DEFAULT_STEP, DisplayId, MusterConfig, Project, ProjectId, Task,
    TaskStatus, Workspace, WorkspaceKind,
};
use muster_tui::{
    ColorCapability, DetailField, FocusPane, Message, Model, Screen, StoreSnapshot, TaskLayout,
    view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn ref_ts() -> Timestamp {
    // 2026-12-15T09:12:00Z
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn render_text(model: &Model, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < height {
            out.push('\n');
        }
    }
    out
}

fn base_model(preset: UiPreset) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;

    let mut model = Model::new(cfg, None, ColorCapability::NoColor, Instant::now());
    let ts = ref_ts();
    model.reference_now = Some(ts);
    model.clock_label = "Tue 15 Dec 09:12".to_owned();
    model.viewport = (120, 40);
    model.screen = Screen::Tasks;
    model
}

#[test]
fn b28_tasks_list_hides_done_by_default_and_shows_when_queried() {
    let mut model = base_model(UiPreset::Rail);
    let ts = ref_ts();
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ts).unwrap();

    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Open todo", ws.id, ts).unwrap();
    t1.status = TaskStatus::Todo;
    let mut t2 = Task::new(DisplayId::new(2).unwrap(), "Active work", ws.id, ts).unwrap();
    t2.status = TaskStatus::InProgress;
    let mut t3 = Task::new(DisplayId::new(3).unwrap(), "Finished task", ws.id, ts).unwrap();
    t3.status = TaskStatus::Done;
    let mut t4 = Task::new(DisplayId::new(4).unwrap(), "Dropped task", ws.id, ts).unwrap();
    t4.status = TaskStatus::Cancelled;

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1, t2, t3, t4],
        data_version: 1,
        ..StoreSnapshot::default()
    });

    // Default Tasks list hides Done and Cancelled, matching open_count().
    assert_eq!(model.open_count(), 2);
    let visible = model.ordered_visible_tasks();
    assert_eq!(visible.len(), 2);
    assert!(visible.iter().all(|t| t.status.is_open()));

    let out = render_text(&model, 120, 40);
    assert!(out.contains("Tasks (2)"), "expected Tasks (2) in:\n{out}");
    assert!(!out.contains("Finished task"));

    // Explicit `status:done` filter shows done tasks.
    model.set_filter_text("status:done");
    let done_visible = model.ordered_visible_tasks();
    assert_eq!(done_visible.len(), 1);
    assert_eq!(done_visible[0].title, "Finished task");

    // Board layout still includes Done column tasks.
    model.set_filter_text("");
    model.views.layout = TaskLayout::Board;
    let board_done = model
        .board_columns()
        .into_iter()
        .find(|(s, _)| *s == TaskStatus::Done)
        .map(|(_, tasks)| tasks.len())
        .unwrap_or(0);
    assert_eq!(board_done, 1);
}

#[test]
fn b28_task_rows_show_category_across_presets() {
    let ts = ref_ts();
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ts).unwrap();
    let cat = Category {
        id: CategoryId::new(),
        name: "eng".to_owned(),
        color: None,
        icon: None,
        position: DEFAULT_STEP,
    };

    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Ship feature", ws.id, ts).unwrap();
    t1.status = TaskStatus::Todo;
    t1.category_id = Some(cat.id);

    for (preset, width) in [
        (UiPreset::Rail, 120),
        (UiPreset::Bento, 120),
        (UiPreset::Cockpit, 150),
    ] {
        let mut model = base_model(preset);
        model.viewport = (width, 40);
        model.apply_snapshot(StoreSnapshot {
            workspaces: vec![ws.clone()],
            categories: vec![cat.clone()],
            tasks: vec![t1.clone()],
            data_version: 1,
            ..StoreSnapshot::default()
        });
        let out = render_text(&model, width, 40);
        assert!(
            out.contains("^eng"),
            "expected ^eng on {preset:?} task row in:\n{out}"
        );
    }
}

#[test]
fn b28_projects_counts_exclude_snoozed_matching_drilldown() {
    let mut model = base_model(UiPreset::Rail);
    let ts = ref_ts();
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ts).unwrap();
    let proj = Project {
        id: ProjectId::new(),
        workspace_id: ws.id,
        name: "web".to_owned(),
        slug: "web".to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: ts,
        updated_at: ts,
    };

    let mut tasks = Vec::new();
    for i in 1..=4 {
        let mut t = Task::new(
            DisplayId::new(i).unwrap(),
            format!("Web task {i}"),
            ws.id,
            ts,
        )
        .unwrap();
        t.status = TaskStatus::Todo;
        t.project_id = Some(proj.id);
        tasks.push(t);
    }
    let mut snoozed = Task::new(DisplayId::new(5).unwrap(), "Snoozed web task", ws.id, ts).unwrap();
    snoozed.status = TaskStatus::Todo;
    snoozed.project_id = Some(proj.id);
    snoozed.defer_until = Some(Timestamp::from_second(ts.as_second() + 86_400 * 3).unwrap());
    tasks.push(snoozed);

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        projects: vec![proj.clone()],
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });

    model.screen = Screen::Projects;
    let out = render_text(&model, 120, 40);
    assert!(
        out.contains("0/4"),
        "expected +web 0/4 (excluding snoozed) in:\n{out}"
    );
    assert!(
        !out.contains("0/5"),
        "should not count snoozed task:\n{out}"
    );

    // Drill-down lists the same 4 tasks.
    model.project_filter = Some(proj.id);
    model.screen = Screen::Tasks;
    assert_eq!(model.ordered_visible_tasks().len(), 4);
}

#[test]
fn b28_detail_due_and_scheduled_use_consistent_date_format() {
    let mut model = base_model(UiPreset::Rail);
    let ts = ref_ts();
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ts).unwrap();

    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Dated task", ws.id, ts).unwrap();
    t1.status = TaskStatus::Todo;
    t1.due_at = Some(ts);
    t1.scheduled_for = Some(Date::constant(2026, 12, 16));

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1],
        data_version: 1,
        ..StoreSnapshot::default()
    });

    let now = Instant::now();
    model.update(Message::Key(key(KeyCode::Enter)), now);
    let out = render_text(&model, 120, 40);

    assert!(
        out.contains("Due:       Tue 15 Dec 2026"),
        "expected Due in `%a %-d %b %Y` format in:\n{out}"
    );
    assert!(
        out.contains("Scheduled: Wed 16 Dec 2026"),
        "expected Scheduled in `%a %-d %b %Y` format in:\n{out}"
    );
    assert!(
        !out.contains("Scheduled: 2026-12-16"),
        "Scheduled should not use raw ISO format:\n{out}"
    );
}

#[test]
fn b28_detail_focus_marker_is_visible_and_resets_on_open() {
    let mut model = base_model(UiPreset::Rail);
    let ts = ref_ts();
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ts).unwrap();
    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Focus task", ws.id, ts).unwrap();
    t1.status = TaskStatus::Todo;

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1],
        data_version: 1,
        ..StoreSnapshot::default()
    });

    let now = Instant::now();
    // Open detail and move focus down twice to Priority.
    model.update(Message::Key(key(KeyCode::Enter)), now);
    assert_eq!(model.focus, FocusPane::Secondary);
    model.update(Message::Key(key(KeyCode::Char('j'))), now);
    model.update(Message::Key(key(KeyCode::Char('j'))), now);
    assert_eq!(
        model.detail.as_ref().unwrap().current_field(),
        DetailField::Priority
    );

    let out = render_text(&model, 120, 40);
    assert!(
        out.contains("▸ Priority:"),
        "expected explicit focus marker `▸ ` on Priority field in:\n{out}"
    );

    // Close with Esc and reopen with Enter: focus resets to Title.
    model.update(Message::Key(key(KeyCode::Esc)), now);
    assert!(model.detail.is_none());
    model.update(Message::Key(key(KeyCode::Enter)), now);
    assert_eq!(
        model.detail.as_ref().unwrap().current_field(),
        DetailField::Title
    );

    // Move down again, close with h, reopen with l: focus resets to Title.
    model.update(Message::Key(key(KeyCode::Char('j'))), now);
    assert_eq!(
        model.detail.as_ref().unwrap().current_field(),
        DetailField::Status
    );
    model.update(Message::Key(key(KeyCode::Char('h'))), now);
    assert!(model.detail.is_none());
    model.update(Message::Key(key(KeyCode::Char('l'))), now);
    assert_eq!(
        model.detail.as_ref().unwrap().current_field(),
        DetailField::Title
    );
}
