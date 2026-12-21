//! Regression tests for B12: Due bucket local date & chronological/workflow group sorting.

use std::time::Instant;

use jiff::civil::date;
use muster_core::{
    DEFAULT_STEP, DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_tui::tasks_state::date_time_to_timestamp;
use muster_tui::{ColorCapability, GroupBy, Model, Screen, StoreSnapshot};

fn make_model(tasks: Vec<Task>, ws: Workspace, now_ts: jiff::Timestamp) -> Model {
    let mut model = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::NoColor,
        Instant::now(),
    );
    model.reference_now = Some(now_ts);
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks,
        ..Default::default()
    });
    model.screen = Screen::Tasks;
    model
}

#[test]
fn b12_due_bucket_groups_sort_chronologically() {
    let now_ts = date_time_to_timestamp(date(2026, 12, 19), 23, 0).unwrap();
    let ws = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        now_ts,
    )
    .unwrap();

    let mut t_later = Task::new(DisplayId::new(1).unwrap(), "Later", ws.id, now_ts).unwrap();
    t_later.status = TaskStatus::Todo;
    t_later.due_at = date_time_to_timestamp(date(2026, 12, 30), 0, 0);
    t_later.position = DEFAULT_STEP;

    let mut t_none = Task::new(DisplayId::new(2).unwrap(), "None", ws.id, now_ts).unwrap();
    t_none.status = TaskStatus::Todo;
    t_none.position = DEFAULT_STEP * 2.0;

    let mut t_overdue = Task::new(DisplayId::new(3).unwrap(), "Overdue", ws.id, now_ts).unwrap();
    t_overdue.status = TaskStatus::Todo;
    t_overdue.due_at = date_time_to_timestamp(date(2026, 12, 18), 0, 0);
    t_overdue.position = DEFAULT_STEP * 3.0;

    let mut t_week = Task::new(DisplayId::new(4).unwrap(), "Tomorrow", ws.id, now_ts).unwrap();
    t_week.status = TaskStatus::Todo;
    t_week.due_at = date_time_to_timestamp(date(2026, 12, 20), 0, 0);
    t_week.position = DEFAULT_STEP * 4.0;

    let mut t_today = Task::new(DisplayId::new(5).unwrap(), "Today", ws.id, now_ts).unwrap();
    t_today.status = TaskStatus::Todo;
    t_today.due_at = date_time_to_timestamp(date(2026, 12, 19), 0, 0);
    t_today.position = DEFAULT_STEP * 5.0;

    let mut model = make_model(
        vec![t_later, t_none, t_overdue, t_week, t_today],
        ws,
        now_ts,
    );
    model.group_by = GroupBy::DueBucket;

    let keys: Vec<String> = model
        .grouped_visible_tasks()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(
        keys,
        vec!["Overdue", "Due Today", "This Week", "Later", "No Due Date"]
    );
}

#[test]
fn b12_status_groups_sort_in_workflow_order() {
    let now_ts = date_time_to_timestamp(date(2026, 12, 19), 12, 0).unwrap();
    let ws = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        now_ts,
    )
    .unwrap();

    // Insert in reverse workflow order to ensure sorting is not insertion-order accidental.
    let tasks: Vec<Task> = TaskStatus::ALL
        .iter()
        .rev()
        .enumerate()
        .map(|(idx, &status)| {
            let mut t = Task::new(
                DisplayId::new((idx + 1) as u64).unwrap(),
                format!("Task-{}", status.as_str()),
                ws.id,
                now_ts,
            )
            .unwrap();
            t.status = status;
            t.position = DEFAULT_STEP * ((idx + 1) as f64);
            t
        })
        .collect();

    let mut model = make_model(tasks, ws, now_ts);
    model.set_filter_text("status:open or status:done or status:cancelled");
    model.group_by = GroupBy::Status;

    let keys: Vec<String> = model
        .grouped_visible_tasks()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    let expected: Vec<String> = TaskStatus::ALL
        .iter()
        .map(|s| s.as_str().to_owned())
        .collect();
    assert_eq!(keys, expected);
}
