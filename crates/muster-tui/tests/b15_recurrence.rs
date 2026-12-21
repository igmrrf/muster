//! Regression tests for B15:
//! 1. `every:weekday` recurrence label must not double the `every:` prefix (`every:weekday`, not `every:every weekday`).
//! 2. Changing the project of a recurring task instance (both existing and newly created projects)
//!    must open the "this instance / this and following" scope prompt and apply the chosen scope.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::{MusterConfig, Task};
use muster_store::{ProjectsRepo, Store, TaskFilter, TasksRepo};
use muster_tui::detail::DetailField;
use muster_tui::tasks_state::{InlinePromptKind, InlinePromptState};
use muster_tui::{ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay};

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn drain(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd]) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(3)) {
                let follow = model.update(Message::Db(resp), Instant::now());
                drain(model, db, &follow);
            }
        }
    }
}

fn send(model: &mut Model, db: &DbWorker, ev: KeyEvent) -> Vec<EffectCmd> {
    let cmds = model.update(Message::Key(ev), Instant::now());
    drain(model, db, &cmds);
    cmds
}

fn type_str(model: &mut Model, db: &DbWorker, text: &str) {
    for c in text.chars() {
        send(model, db, key(c));
    }
}

fn boot() -> (tempfile::TempDir, std::path::PathBuf, Model, DbWorker) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    let mut cfg = MusterConfig::default();
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    let db = DbWorker::spawn_path(path.clone()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(3)).unwrap();
    model.update(Message::Db(resp), Instant::now());
    (dir, path, model, db)
}

fn capture(model: &mut Model, db: &DbWorker, text: &str) {
    send(model, db, key('A'));
    type_str(model, db, text);
    send(model, db, code(KeyCode::Enter));
    for _ in 0..3 {
        if !matches!(model.overlay, Overlay::None) {
            send(model, db, key('y'));
        }
    }
    assert!(
        matches!(model.overlay, Overlay::None),
        "{:?}",
        model.overlay
    );
}

fn task_by_title(path: &std::path::Path, title: &str) -> Task {
    let store = Store::open(path).unwrap();
    TasksRepo::list(store.connection(), &TaskFilter::default())
        .unwrap()
        .into_iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("no task {title}"))
}

fn open_detail_field(model: &mut Model, db: &DbWorker, field: DetailField) {
    send(model, db, key('3')); // Tasks / Inbox? Let's use `4` for Tasks.
    send(model, db, key('4'));
    send(model, db, key('j'));
    send(model, db, code(KeyCode::Enter));
    let idx = DetailField::ALL.iter().position(|f| *f == field).unwrap();
    if let Some(d) = model.detail.as_mut() {
        d.field_idx = idx;
    }
    send(model, db, code(KeyCode::Enter));
}

#[test]
fn b15_every_weekday_label_does_not_double_every_prefix() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Standup every:weekday");
    let standup = task_by_title(&path, "Standup");

    let (label, _dates, active) = model
        .series_preview(&standup)
        .expect("recurring task should have series_preview");
    assert!(active);
    assert_eq!(label, "every:weekday");

    let prompt = InlinePromptState {
        kind: InlinePromptKind::SetRecurrence,
        target_ids: vec![standup.id],
        input: "every:weekday".to_owned(),
        hint: String::new(),
    };
    let (preview_label, _) = model
        .recurrence_prompt_preview(&prompt)
        .expect("every:weekday should parse");
    assert_eq!(preview_label, "every:weekday");

    // Submitting `every:weekday` on a non-recurring task formats the toast summary cleanly.
    capture(&mut model, &db, "Plain task");
    let plain = task_by_title(&path, "Plain task");
    model.overlay = Overlay::InlinePrompt(InlinePromptState {
        kind: InlinePromptKind::SetRecurrence,
        target_ids: vec![plain.id],
        input: "every:weekday".to_owned(),
        hint: String::new(),
    });
    let cmds = model.update(Message::Key(code(KeyCode::Enter)), Instant::now());
    let summary = cmds.iter().find_map(|cmd| match cmd {
        EffectCmd::Db(DbRequest::SetRecurrence { summary, .. }) => Some(summary.clone()),
        _ => None,
    });
    assert_eq!(summary.as_deref(), Some("Repeat set: every:weekday"));
}

#[test]
fn b15_changing_project_on_recurring_instance_prompts_for_scope() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Seed +Alpha");
    capture(&mut model, &db, "Standup every:weekday");
    let orig = task_by_title(&path, "Standup");
    assert!(orig.series_id.is_some());

    // Select Standup in Tasks list and open Detail -> Project.
    send(&mut model, &db, key('4'));
    let standup_idx = model
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.id == orig.id)
        .unwrap();
    for _ in 0..=standup_idx {
        send(&mut model, &db, key('j'));
    }
    send(&mut model, &db, code(KeyCode::Enter));
    let proj_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Project)
        .unwrap();
    model.detail.as_mut().unwrap().field_idx = proj_idx;

    // 1. Changing to an existing project opens SeriesScope.
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(matches!(
        &model.overlay,
        Overlay::InlinePrompt(p) if p.kind == InlinePromptKind::SetProject
    ));
    type_str(&mut model, &db, "Alpha");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(
        matches!(model.overlay, Overlay::SeriesScope(_)),
        "expected SeriesScope for existing project, got {:?}",
        model.overlay
    );
    // Cancel so task remains in original state.
    send(&mut model, &db, code(KeyCode::Esc));

    // 2. Changing to a brand-new project (confirm-to-create) must also open SeriesScope.
    send(&mut model, &db, code(KeyCode::Enter));
    type_str(&mut model, &db, "Beta");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(matches!(
        &model.overlay,
        Overlay::InlinePrompt(p) if matches!(p.kind, InlinePromptKind::ConfirmCreateProject { .. })
    ));
    send(&mut model, &db, key('y'));
    assert!(
        matches!(model.overlay, Overlay::SeriesScope(_)),
        "expected SeriesScope after ConfirmCreateProject, got {:?}",
        model.overlay
    );

    // Confirming "this and following" creates the project and splits the series.
    send(&mut model, &db, key('f'));
    let updated = task_by_title(&path, "Standup");
    assert_ne!(updated.series_id, orig.series_id, "series should split");
    let store = Store::open(&path).unwrap();
    let beta = ProjectsRepo::list_all(store.connection(), true)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Beta")
        .expect("Beta project should be created");
    assert_eq!(updated.project_id, Some(beta.id));
    let _ = open_detail_field;
}
