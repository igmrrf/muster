//! Regression tests for B16: global undo (`u`) and redo (`ctrl-r`) while the Detail pane is open.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::{MusterConfig, Priority};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, DetailField, EffectCmd, FocusPane, Message, Model,
    Overlay, Screen,
};

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn key_code(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn send_key(model: &mut Model, db: &DbWorker, ev: KeyEvent, now: Instant) -> Vec<EffectCmd> {
    let cmds = model.update(Message::Key(ev), now);
    drain_db_effects(model, db, &cmds, now);
    cmds
}

fn drain_db_effects(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd], now: Instant) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(3)) {
                let follow = model.update(Message::Db(resp), now);
                if !follow.is_empty() {
                    drain_db_effects(model, db, &follow, now);
                }
            }
        }
    }
}

fn type_str(model: &mut Model, db: &DbWorker, text: &str, now: Instant) {
    for ch in text.chars() {
        send_key(model, db, key(ch), now);
    }
}

fn bootstrap_temp_db(cfg: MusterConfig) -> (tempfile::TempDir, Model, DbWorker, Instant) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    let db = DbWorker::spawn_path(db_path).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db
        .recv_timeout(Duration::from_secs(3))
        .expect("initial snapshot");
    model.update(Message::Db(resp), now);
    (dir, model, db, now)
}

#[test]
fn b16_undo_and_redo_work_while_detail_pane_is_open() {
    let (_dir, mut model, db, now) = bootstrap_temp_db(MusterConfig::default());
    model.viewport = (120, 40);

    // Go to Tasks (`4`) and create a task via QuickAdd (`a`).
    send_key(&mut model, &db, key('4'), now);
    assert_eq!(model.screen, Screen::Tasks);
    send_key(&mut model, &db, key('a'), now);
    assert!(matches!(model.overlay, Overlay::QuickAdd(_)));
    type_str(&mut model, &db, "Inspect undo in detail", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert!(matches!(model.overlay, Overlay::None));

    let tid = model
        .tasks
        .iter()
        .find(|t| t.title == "Inspect undo in detail")
        .expect("created task")
        .id;
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::None);

    // Open Detail pane (`enter`).
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert!(model.detail.is_some());
    assert_eq!(model.focus, FocusPane::Secondary);

    // Move to Priority field and cycle it from None -> Low.
    let priority_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Priority)
        .unwrap();
    for _ in 0..priority_idx {
        send_key(&mut model, &db, key('j'), now);
    }
    assert_eq!(
        DetailField::ALL[model.detail.as_ref().unwrap().field_idx],
        DetailField::Priority
    );
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::Low);

    // Press `u` (Undo) while Detail is open: priority reverts to None and Detail stays open.
    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::None);
    assert!(model.detail.is_some());

    // Press `ctrl-r` (Redo) while Detail is open: priority becomes Low again and Detail stays open.
    send_key(&mut model, &db, ctrl('r'), now);
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::Low);
    assert!(model.detail.is_some());
}

#[test]
fn b16_undo_is_not_triggered_while_editing_description_in_detail() {
    let (_dir, mut model, db, now) = bootstrap_temp_db(MusterConfig::default());
    model.viewport = (120, 40);

    send_key(&mut model, &db, key('4'), now);
    send_key(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "Desc edit task", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);

    let tid = model
        .tasks
        .iter()
        .find(|t| t.title == "Desc edit task")
        .expect("created task")
        .id;

    // Open Detail and mutate priority so undo_stack is non-empty.
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    let priority_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Priority)
        .unwrap();
    for _ in 0..priority_idx {
        send_key(&mut model, &db, key('j'), now);
    }
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::Low);

    // Navigate to Description and enter edit mode.
    let desc_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Description)
        .unwrap();
    for _ in priority_idx..desc_idx {
        send_key(&mut model, &db, key('j'), now);
    }
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert!(model.detail.as_ref().unwrap().editing_description);

    // Typing `u` should insert 'u' into description, NOT undo priority.
    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.task_by_id(tid).unwrap().priority, Priority::Low);
    assert_eq!(model.detail.as_ref().unwrap().description_text(), "u");
}
