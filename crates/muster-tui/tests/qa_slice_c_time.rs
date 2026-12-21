//! Regression tests for B25 follow-ups: the time-entry list kept behind an add/edit prompt
//! is dropped when the prompt closes, and editing a focus entry keeps its source.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_core::{AuditActor, MusterConfig, TimeEntrySource};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, NewTask, Store, TasksRepo, TimeEntriesRepo, WorkspacesRepo,
};
use muster_tui::time_db::TimeRequest;
use muster_tui::{ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay};

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn drain(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd], now: Instant) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(3)) {
                let follow = model.update(Message::Db(resp), now);
                drain(model, db, &follow, now);
            }
        }
    }
}

fn send(model: &mut Model, db: &DbWorker, ev: KeyEvent, now: Instant) -> Vec<EffectCmd> {
    let cmds = model.update(Message::Key(ev), now);
    drain(model, db, &cmds, now);
    cmds
}

fn type_str(model: &mut Model, db: &DbWorker, text: &str, now: Instant) {
    for ch in text.chars() {
        send(model, db, key(ch), now);
    }
}

/// Seed tasks directly in SQLite (before the worker opens the file).
fn seed(path: &Path, titles: &[&str]) {
    let mut store = Store::open(path).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    for t in titles {
        let mut input = NewTask::new(*t, ws);
        input.status = muster_core::TaskStatus::Todo;
        input.estimate_min = Some(45);
        store
            .batch(AuditActor::User, Timestamp::now(), |b| {
                TasksRepo::create(b, input)
            })
            .unwrap();
    }
}

fn launch(cfg: MusterConfig, path: &Path) -> (Model, DbWorker, Instant) {
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    let db = DbWorker::spawn_path(path.to_path_buf()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(3)).unwrap();
    model.update(Message::Db(resp), now);
    (model, db, now)
}

fn select_task(model: &mut Model, db: &DbWorker, title: &str, now: Instant) {
    send(model, db, key('4'), now);
    let idx = model
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.title == title)
        .expect("task visible");
    model.selected_index = idx;
}

/// Seed one focus-session time entry for the only task.
fn seed_focus_entry(path: &Path) {
    let mut store = Store::open(path).unwrap();
    let tid = TasksRepo::list(store.connection(), &Default::default()).unwrap()[0].id;
    let now = Timestamp::now();
    let entry = muster_core::TimeEntry {
        id: muster_core::TimeEntryId::new(),
        task_id: tid,
        start: now.checked_sub(SignedDuration::from_mins(50)).unwrap(),
        end: Some(now.checked_sub(SignedDuration::from_mins(25)).unwrap()),
        source: TimeEntrySource::Focus,
        note: Some("deep work".to_owned()),
    };
    store
        .batch(AuditActor::User, now, |b| {
            TimeEntriesRepo::create(b, &entry)
        })
        .unwrap();
}

fn open_entries(path: &Path) -> (Model, DbWorker, Instant) {
    let (mut model, db, now) = launch(MusterConfig::default(), path);
    select_task(&mut model, &db, "Focused task", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    send(&mut model, &db, key('T'), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("expected time entries overlay, got {:?}", model.overlay);
    };
    assert_eq!(state.entries.len(), 1);
    (model, db, now)
}

#[test]
fn c9_esc_on_time_entry_prompt_drops_the_backdrop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Focused task"]);
    seed_focus_entry(&path);
    let (mut model, db, now) = open_entries(&path);

    for open in [key('a'), key('e')] {
        send(&mut model, &db, open, now);
        assert!(matches!(model.overlay, Overlay::InlinePrompt(_)));
        assert!(
            model.time.entries_backdrop.is_some(),
            "list kept behind prompt"
        );
        send(&mut model, &db, code(KeyCode::Esc), now);
        assert!(
            model.time.entries_backdrop.is_none(),
            "esc must drop the stale backdrop (overlay now {:?})",
            model.overlay
        );
        // Re-open the list for the next prompt kind.
        if !matches!(model.overlay, Overlay::TimeEntries(_)) {
            send(&mut model, &db, key('T'), now);
        }
    }
}

#[test]
fn c9_editing_a_focus_entry_keeps_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Focused task"]);
    seed_focus_entry(&path);
    let (mut model, db, now) = open_entries(&path);

    send(&mut model, &db, key('e'), now);
    let Overlay::InlinePrompt(p) = &model.overlay else {
        panic!("edit prompt");
    };
    for _ in 0..p.input.chars().count() {
        send(&mut model, &db, code(KeyCode::Backspace), now);
    }
    type_str(&mut model, &db, "2026-12-14 09:00-10:30 edited", now);
    let cmds = send(&mut model, &db, code(KeyCode::Enter), now);
    assert!(model.time.entries_backdrop.is_none());
    let sent_source = cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::Time(TimeRequest::UpdateEntry(e))) => Some(e.source),
        _ => None,
    });
    assert_eq!(
        sent_source,
        Some(TimeEntrySource::Focus),
        "the update request must carry the entry's original source: {cmds:?}"
    );

    let store = Store::open(&path).unwrap();
    let tid = TasksRepo::list(store.connection(), &Default::default()).unwrap()[0].id;
    let entries = TimeEntriesRepo::list_by_task(store.connection(), tid).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].note.as_deref(), Some("edited"));
    assert_eq!(
        entries[0].source,
        TimeEntrySource::Focus,
        "edit must not convert to Manual"
    );
}
