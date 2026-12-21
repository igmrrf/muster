//! Regression tests for B11:
//! 1. Task Detail pane scrolls to keep the focused field (Subtasks, Dependencies, Activity) visible at 80x24 and 120x40.
//! 2. Activity entries are formatted human-readably (no raw `{"id":` JSON dump for `__create__`).
//! 3. Time-blocked tasks show their block time (`Block: ...`).
//! 4. Wrapped description lines preserve the 2-space indent.

use std::time::Instant;

use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    AuditActor, AuditLog, AuditLogId, DisplayId, MusterConfig, Task, TaskStatus, Workspace,
    WorkspaceKind,
};
use muster_store::AuditLogRecord;
use muster_tui::{
    ColorCapability, DetailField, DetailState, FocusPane, Model, Screen, StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn ref_ts() -> Timestamp {
    // 2026-12-15T09:12:00Z
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn setup_model() -> (Model, Task) {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;

    let now_inst = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::NoColor, now_inst);
    let ts = ref_ts();
    model.reference_now = Some(ts);
    model.clock_label = "Tue 15 Dec 09:12".to_owned();

    let ws = Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();

    let mut dep = Task::new(DisplayId::new(1).unwrap(), "BlockerTask", ws.id, ts).unwrap();
    dep.status = TaskStatus::Todo;

    let mut main_task = Task::new(DisplayId::new(2).unwrap(), "MainDetailTask", ws.id, ts).unwrap();
    main_task.status = TaskStatus::Next;
    main_task.depends_on = vec![dep.id];
    main_task.description = "First paragraph line that is intentionally very long so that it must wrap across multiple lines inside the eighty column detail overlay popup.".to_owned();

    // Time block: today 14:00-16:00 in local time
    let local_base = muster_tui::tasks_state::ts_to_local_zoned(ts);
    let local_start = local_base
        .with()
        .hour(14)
        .minute(0)
        .second(0)
        .build()
        .unwrap();
    let local_end = local_base
        .with()
        .hour(16)
        .minute(0)
        .second(0)
        .build()
        .unwrap();
    main_task.start_at = Some(local_start.timestamp());
    main_task.end_at = Some(local_end.timestamp());

    let mut sub = Task::new(DisplayId::new(3).unwrap(), "ChildSubtaskItem", ws.id, ts).unwrap();
    sub.parent_id = Some(main_task.id);
    sub.status = TaskStatus::Todo;

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![dep, main_task.clone(), sub],
        ..Default::default()
    });
    model.screen = Screen::Tasks;
    model.focus = FocusPane::Secondary;

    let mut detail = DetailState::for_task(&main_task);
    detail.audit_records = vec![
        AuditLogRecord {
            rowid: 1,
            batch_id: "b1".to_owned(),
            entry: AuditLog {
                id: AuditLogId::new(),
                entity_type: "task".to_owned(),
                entity_id: main_task.id.to_string(),
                field: "__create__".to_owned(),
                old_value: None,
                new_value: Some(format!(
                    r#"{{"id":"{}","title":"MainDetailTask"}}"#,
                    main_task.id
                )),
                actor: AuditActor::User,
                timestamp: ts,
            },
        },
        AuditLogRecord {
            rowid: 2,
            batch_id: "b2".to_owned(),
            entry: AuditLog {
                id: AuditLogId::new(),
                entity_type: "task".to_owned(),
                entity_id: main_task.id.to_string(),
                field: "status".to_owned(),
                old_value: Some("\"inbox\"".to_owned()),
                new_value: Some("\"next\"".to_owned()),
                actor: AuditActor::User,
                timestamp: ts,
            },
        },
    ];
    model.detail = Some(detail);

    (model, main_task)
}

fn buffer_text(model: &Model, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::render(f, model)).unwrap();
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn set_field(model: &mut Model, field: DetailField) {
    let idx = DetailField::ALL.iter().position(|f| *f == field).unwrap();
    model.detail.as_mut().unwrap().field_idx = idx;
}

#[test]
fn b11_detail_scrolls_to_subtasks_dependencies_and_activity_at_80x24_and_120x40() {
    let (mut model, _) = setup_model();

    set_field(&mut model, DetailField::Subtasks);
    let r80_sub = buffer_text(&model, 80, 24);
    assert!(
        r80_sub.contains("ChildSubtaskItem"),
        "80x24 Subtasks should be visible when focused:\n{r80_sub}"
    );

    set_field(&mut model, DetailField::Dependencies);
    let r80_dep = buffer_text(&model, 80, 24);
    assert!(
        r80_dep.contains("BlockerTask"),
        "80x24 Dependencies should be visible when focused:\n{r80_dep}"
    );

    set_field(&mut model, DetailField::Activity);
    let r80_act = buffer_text(&model, 80, 24);
    assert!(
        r80_act.contains("Activity (2):"),
        "80x24 Activity header should be visible when focused:\n{r80_act}"
    );

    let r120_act = buffer_text(&model, 120, 40);
    assert!(
        r120_act.contains("Activity (2):"),
        "120x40 Activity header should be visible when focused:\n{r120_act}"
    );
    assert!(
        r120_act.contains("status: inbox -> next"),
        "120x40 Activity entry should be visible when focused:\n{r120_act}"
    );
}

#[test]
fn b11_activity_formats_human_readably_without_raw_json() {
    let (mut model, _) = setup_model();
    set_field(&mut model, DetailField::Activity);
    let rendered = buffer_text(&model, 120, 40);
    assert!(
        !rendered.contains("__create__"),
        "should not show raw __create__:\n{rendered}"
    );
    assert!(
        !rendered.contains("{\"id\":"),
        "should not show raw JSON:\n{rendered}"
    );
    assert!(
        rendered.contains("created"),
        "should show human-readable 'created':\n{rendered}"
    );
    assert!(
        rendered.contains("status: inbox -> next"),
        "should show human-readable field diff 'status: inbox -> next':\n{rendered}"
    );
}

#[test]
fn b11_time_blocked_task_shows_block_time() {
    let (model, _) = setup_model();
    let rendered = buffer_text(&model, 120, 40);
    assert!(
        rendered.contains("Block:") && rendered.contains("14:00-16:00"),
        "expected Block: ... 14:00-16:00 in detail pane:\n{rendered}"
    );
}

#[test]
fn b11_wrapped_description_preserves_two_space_indent() {
    let (mut model, _) = setup_model();
    set_field(&mut model, DetailField::Description);
    let rendered = buffer_text(&model, 80, 24);
    let desc_lines: Vec<&str> = rendered
        .lines()
        .filter(|l| {
            l.contains("First paragraph")
                || l.contains("multiple lines")
                || l.contains("detail overlay")
        })
        .collect();
    assert!(
        desc_lines.len() >= 2,
        "expected description to wrap across at least 2 lines at 80x24, got:\n{rendered}"
    );
    for line in desc_lines {
        // Inside the centered overlay, the left border is `│` followed by content.
        let after_border = line.split_once('│').map(|(_, rest)| rest).unwrap_or(line);
        assert!(
            after_border.starts_with("  "),
            "wrapped description line lost 2-space indent: {line:?}"
        );
    }
}
