//! Regression test for B7: Tasks list scrolls to keep the selected row visible.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::UiPreset;
use muster_core::{
    DEFAULT_STEP, DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn model_with_35_tasks(preset: UiPreset) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.animations = false;

    let now_inst = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::NoColor, now_inst);
    let ref_ts = Timestamp::from_second(1_797_325_920).unwrap();
    model.reference_now = Some(ref_ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();

    let ws = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        ref_ts,
    )
    .unwrap();

    let tasks: Vec<Task> = (1..=35u32)
        .map(|i| {
            let mut t = Task::new(
                DisplayId::new(u64::from(i)).unwrap(),
                format!("ScrollTarget-{i:02}"),
                ws.id,
                ref_ts,
            )
            .unwrap();
            t.status = TaskStatus::Todo;
            t.position = DEFAULT_STEP * f64::from(i);
            t
        })
        .collect();

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks,
        ..Default::default()
    });
    model.screen = Screen::Tasks;
    model.update(
        Message::Key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT)),
        now_inst,
    );
    model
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

#[test]
fn b7_tasks_list_scrolls_to_last_task_on_g() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for (w, h) in [(120, 40), (80, 24)] {
            let model = model_with_35_tasks(preset);
            assert_eq!(model.selected_index, 34);
            let rendered = buffer_text(&model, w, h);
            assert!(
                rendered.contains("ScrollTarget-35"),
                "preset={preset:?} {w}x{h}: expected ScrollTarget-35 to be visible, got:\n{rendered}"
            );
            assert!(
                !rendered.contains("ScrollTarget-01"),
                "preset={preset:?} {w}x{h}: expected ScrollTarget-01 to be scrolled out of view"
            );
        }
    }
}
