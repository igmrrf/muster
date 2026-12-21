//! Headless E2E: `Model` + real `DbWorker` on a temp SQLite file. Board `H`/`L` persistence +
//! undo, Triage actions + undo + inbox zero, smart lists, custom SavedView create / edit /
//! rename / delete (+ undo) persisted across reopen, and palette FTS5 search.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::{MusterConfig, TaskStatus, ViewLayout};
use muster_store::{SavedViewsRepo, Store, TaskFilter, TasksRepo};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, Screen, TaskLayout,
    view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn send(model: &mut Model, db: &DbWorker, ev: KeyEvent) -> Vec<EffectCmd> {
    let now = Instant::now();
    let cmds = model.update(Message::Key(ev), now);
    drain(model, db, &cmds);
    cmds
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

/// Capture via bare quick-add (`A`) — lands in the Inbox by default.
fn capture(model: &mut Model, db: &DbWorker, text: &str) {
    send(model, db, key('A'));
    type_str(model, db, text);
    send(model, db, code(KeyCode::Enter));
    assert!(matches!(model.overlay, Overlay::None), "quick-add closed");
}

fn db_status(path: &std::path::Path, title: &str) -> Option<TaskStatus> {
    let store = Store::open(path).unwrap();
    TasksRepo::list(store.connection(), &TaskFilter::default())
        .unwrap()
        .into_iter()
        .find(|t| t.title == title)
        .map(|t| t.status)
}

fn render(model: &Model) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|f| view::render(f, model)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..40 {
        for x in 0..120 {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

/// Open the palette, type `query`, move to the item labelled `label`, and press enter.
fn palette_pick(model: &mut Model, db: &DbWorker, query: &str, label: &str) {
    send(
        model,
        db,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    );
    type_str(model, db, query);
    for _ in 0..64 {
        let Overlay::CommandPalette(state) = &model.overlay else {
            panic!("palette closed while looking for `{label}`");
        };
        if state.current_item().is_some_and(|i| i.label == label) {
            send(model, db, code(KeyCode::Enter));
            return;
        }
        send(model, db, code(KeyCode::Down));
    }
    panic!("palette item `{label}` not found for `{query}`");
}

#[test]
fn board_h_l_moves_persist_and_undo() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Alpha card");
    capture(&mut model, &db, "Beta card");
    send(&mut model, &db, key('4'));
    send(&mut model, &db, key('w'));
    assert_eq!(model.views.layout, TaskLayout::Board);
    assert_eq!(model.views.board.col, 0, "INBOX column");
    assert_eq!(model.selected_task().unwrap().title, "Alpha card");

    // L: inbox -> todo, persisted; cursor follows the card.
    send(&mut model, &db, key('L'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::Todo));
    assert_eq!(model.views.board.col, 1);
    assert_eq!(model.selected_task().unwrap().title, "Alpha card");
    // L L: todo -> next -> in_progress.
    send(&mut model, &db, key('L'));
    send(&mut model, &db, key('L'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::InProgress));
    // H: back to next.
    send(&mut model, &db, key('H'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::Next));
    // u: undo the H move.
    send(&mut model, &db, key('u'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::InProgress));
    assert_eq!(
        model.views.board.col, 3,
        "cursor follows the card undo moved back"
    );
    assert_eq!(model.selected_task().unwrap().title, "Alpha card");
    // ctrl-r: redo.
    send(
        &mut model,
        &db,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
    );
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::Next));
    // Move all the way to DONE and back out (terminal tasks reopen through todo).
    send(&mut model, &db, key('L'));
    send(&mut model, &db, key('L'));
    send(&mut model, &db, key('L'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::Done));
    send(&mut model, &db, key('H'));
    assert_eq!(db_status(&path, "Alpha card"), Some(TaskStatus::Waiting));
    assert_eq!(db_status(&path, "Beta card"), Some(TaskStatus::Inbox));
    let out = render(&model);
    assert!(out.contains("Tasks (2) [Board]"));
    assert!(out.contains("WAITING"));
}

#[test]
fn triage_actions_persist_undo_and_reach_inbox_zero() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "First capture");
    capture(&mut model, &db, "Second capture");
    capture(&mut model, &db, "Third capture");
    send(&mut model, &db, key('3'));
    assert_eq!(model.screen, Screen::Inbox);
    // The title names the count; the `T triage` key is in the bottom hint line.
    let out = render(&model);
    assert!(out.contains("Inbox (3)"), "{out}");
    assert!(out.contains("T triage"), "{out}");
    send(&mut model, &db, key('T'));
    assert!(model.triage_active());
    assert_eq!(model.triage_current().unwrap().title, "First capture");

    // t -> todo (persisted), next card shown.
    send(&mut model, &db, key('t'));
    assert_eq!(db_status(&path, "First capture"), Some(TaskStatus::Todo));
    assert_eq!(model.triage_current().unwrap().title, "Second capture");
    assert_eq!(model.views.triage.as_ref().unwrap().processed, 1);
    // u -> back in the inbox, and the restored item is the current card again.
    send(&mut model, &db, key('u'));
    assert_eq!(db_status(&path, "First capture"), Some(TaskStatus::Inbox));
    assert_eq!(model.triage_current().unwrap().title, "First capture");
    assert!(model.triage_active(), "undo stays in triage");
    // Undo takes the item back off the processed count.
    assert_eq!(
        model.views.triage.as_ref().unwrap().processed,
        0,
        "undo decrements processed"
    );

    // → skip, # delete (soft) + u restore.
    send(&mut model, &db, code(KeyCode::Right));
    assert_eq!(model.triage_current().unwrap().title, "Second capture");
    send(&mut model, &db, key('#'));
    let store = Store::open(&path).unwrap();
    let deleted = TasksRepo::list(
        store.connection(),
        &TaskFilter {
            only_deleted: true,
            ..TaskFilter::default()
        },
    )
    .unwrap();
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].title, "Second capture");
    drop(store);
    assert_eq!(model.views.triage.as_ref().unwrap().processed, 1);
    send(&mut model, &db, key('u'));
    assert_eq!(db_status(&path, "Second capture"), Some(TaskStatus::Inbox));
    assert_eq!(
        model.views.triage.as_ref().unwrap().processed,
        0,
        "undoing a delete decrements processed"
    );

    // d sets a due date on the current card without leaving triage.
    let current = model.triage_current().unwrap().title.clone();
    send(&mut model, &db, key('d'));
    type_str(&mut model, &db, "+3d");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(model.triage_active());
    let store = Store::open(&path).unwrap();
    let due_set = TasksRepo::list(store.connection(), &TaskFilter::default())
        .unwrap()
        .into_iter()
        .find(|t| t.title == current)
        .unwrap()
        .due_at
        .is_some();
    assert!(due_set, "d persisted a due date on `{current}`");
    drop(store);

    // Process everything: n, s, t.
    send(&mut model, &db, key('n'));
    send(&mut model, &db, key('s'));
    send(&mut model, &db, key('t'));
    assert_eq!(model.inbox_count(), 0);
    assert!(model.triage_current().is_none());
    let out = render(&model);
    assert!(out.contains("Inbox zero"), "{out}");
    assert!(out.contains("3 processed"), "{out}");
    let statuses: Vec<_> = ["First capture", "Second capture", "Third capture"]
        .iter()
        .map(|t| db_status(&path, t).unwrap())
        .collect();
    assert!(statuses.iter().all(|s| *s != TaskStatus::Inbox));
    send(&mut model, &db, code(KeyCode::Esc));
    assert!(!model.triage_active());
    assert!(
        render(&model).contains("Inbox zero"),
        "empty inbox list state"
    );
}

#[test]
fn smart_lists_and_custom_saved_views_persist_with_undo() {
    let (_dir, path, mut model, db) = boot();
    assert_eq!(model.views.saved_views.len(), 11, "built-ins seeded");
    capture(&mut model, &db, "Review webhook PR #review");
    capture(&mut model, &db, "Park the piano idea");
    capture(&mut model, &db, "Review docs #review");
    send(&mut model, &db, key('4'));
    // Park one task in someday (`ss`).
    let idx = model
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.title == "Park the piano idea")
        .unwrap();
    model.selected_index = idx;
    send(&mut model, &db, key('s'));
    send(&mut model, &db, key('s'));
    assert_eq!(
        db_status(&path, "Park the piano idea"),
        Some(TaskStatus::Someday)
    );

    // Built-in smart list via `gv` / palette.
    send(&mut model, &db, key('g'));
    send(&mut model, &db, key('v'));
    let Overlay::CommandPalette(state) = &model.overlay else {
        panic!("gv opens the view picker")
    };
    assert!(state.query.starts_with("View"));
    send(&mut model, &db, code(KeyCode::Esc));
    palette_pick(&mut model, &db, "someday", "View: Someday");
    assert_eq!(model.active_view().unwrap().name, "Someday");
    let titles: Vec<String> = model
        .ordered_visible_tasks()
        .iter()
        .map(|t| t.title.clone())
        .collect();
    assert_eq!(titles, vec!["Park the piano idea"]);
    assert!(render(&model).contains("Someday (1)"));
    send(&mut model, &db, code(KeyCode::Esc));
    assert!(model.active_view().is_none(), "esc clears the view");

    // Custom view: `/` filter, then palette "Save current filter as view".
    send(&mut model, &db, key('/'));
    type_str(&mut model, &db, "#review");
    send(&mut model, &db, code(KeyCode::Enter));
    assert_eq!(model.ordered_visible_tasks().len(), 2);
    send(&mut model, &db, key('w')); // Board layout is captured with the view
    palette_pick(
        &mut model,
        &db,
        "save current",
        "View: Save current filter as view...",
    );
    assert!(matches!(model.overlay, Overlay::InlinePrompt(_)));
    type_str(&mut model, &db, "Reviews");
    send(&mut model, &db, code(KeyCode::Enter));
    let active = model.active_view().expect("new view activated").clone();
    assert_eq!(active.name, "Reviews");
    assert_eq!(active.query, "#review");
    assert_eq!(active.layout, ViewLayout::Board);
    assert!(model.text_filter.is_empty(), "filter folded into the view");
    assert_eq!(model.ordered_visible_tasks().len(), 2);

    // Edit the query (live-validated) -> persisted.
    palette_pick(
        &mut model,
        &db,
        "edit active",
        "View: Edit active view query...",
    );
    for _ in 0..active.query.len() {
        send(&mut model, &db, code(KeyCode::Backspace));
    }
    type_str(&mut model, &db, "#review text:\"docs\"");
    send(&mut model, &db, code(KeyCode::Enter));
    assert_eq!(model.active_view().unwrap().query, "#review text:\"docs\"");
    assert_eq!(model.ordered_visible_tasks().len(), 1);

    // Rename -> persisted; built-ins refuse rename/delete.
    palette_pick(
        &mut model,
        &db,
        "rename active",
        "View: Rename active view...",
    );
    for _ in 0.."Reviews".len() {
        send(&mut model, &db, code(KeyCode::Backspace));
    }
    type_str(&mut model, &db, "Doc reviews");
    send(&mut model, &db, code(KeyCode::Enter));
    {
        let store = Store::open(&path).unwrap();
        let v = SavedViewsRepo::get_by_name(store.connection(), "Doc reviews")
            .unwrap()
            .expect("renamed view persisted");
        assert_eq!(v.query, "#review text:\"docs\"");
        assert_eq!(v.layout, ViewLayout::Board);
    }

    // Delete -> gone; u -> restored (AuditLog undo).
    palette_pick(&mut model, &db, "delete active", "View: Delete active view");
    assert!(model.active_view().is_none());
    assert_eq!(model.views.saved_views.len(), 11);
    send(&mut model, &db, key('u'));
    assert_eq!(model.views.saved_views.len(), 12);
    let store = Store::open(&path).unwrap();
    assert!(
        SavedViewsRepo::get_by_name(store.connection(), "Doc reviews")
            .unwrap()
            .is_some()
    );
    drop(store);

    palette_pick(&mut model, &db, "next up", "View: Next up");
    let before = model.views.saved_views.len();
    palette_pick(&mut model, &db, "delete active", "View: Delete active view");
    assert_eq!(model.views.saved_views.len(), before, "built-in protected");
    assert!(
        model
            .toasts
            .iter()
            .any(|t| t.message.contains("cannot be deleted"))
    );

    // Invalid edit is rejected inline, nothing persisted.
    palette_pick(&mut model, &db, "doc reviews", "View: Doc reviews");
    palette_pick(
        &mut model,
        &db,
        "edit active",
        "View: Edit active view query...",
    );
    type_str(&mut model, &db, " (");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(matches!(&model.overlay, Overlay::InlinePrompt(p) if p.hint.starts_with("Error: ")));
    send(&mut model, &db, code(KeyCode::Esc));
    let store = Store::open(&path).unwrap();
    assert_eq!(
        SavedViewsRepo::get_by_name(store.connection(), "Doc reviews")
            .unwrap()
            .unwrap()
            .query,
        "#review text:\"docs\""
    );
}

#[test]
fn palette_global_search_hits_tasks_through_fts5() {
    let (_dir, _path, mut model, db) = boot();
    capture(&mut model, &db, "Fix webhook retry backoff");
    capture(&mut model, &db, "Plan the quarter");
    send(
        &mut model,
        &db,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    );
    type_str(&mut model, &db, "/webh");
    let Overlay::CommandPalette(state) = &model.overlay else {
        panic!("palette")
    };
    let labels: Vec<&str> = state
        .active_items()
        .iter()
        .map(|i| i.label.as_str())
        .collect();
    assert_eq!(labels, vec!["#1 Fix webhook retry backoff"]);
    // Hostile input is harmless.
    type_str(&mut model, &db, "\" OR * NEAR(");
    send(&mut model, &db, code(KeyCode::Esc));
    send(
        &mut model,
        &db,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    );
    type_str(&mut model, &db, "/retry");
    send(&mut model, &db, code(KeyCode::Enter));
    assert_eq!(model.screen, Screen::Tasks);
    assert_eq!(
        model.selected_task().unwrap().title,
        "Fix webhook retry backoff"
    );
    assert!(model.detail.is_some(), "task hit opens the detail pane");
}

/// Regression (SPEC §6.1): in the TUI, the Overdue smart list and the red due label honour
/// `due_has_time`. A date-only due today is in Today (label `today`, not overdue) until 00:00
/// local the next day; a timed due is overdue once it passes.
#[test]
fn overdue_smart_list_honours_date_only_dues_until_local_midnight() {
    let (_dir, _path, mut model, db) = boot();
    let today = muster_tui::tasks_state::ts_to_local_zoned(jiff::Timestamp::now()).date();
    let local = |date: jiff::civil::Date, h: i8, m: i8| {
        muster_tui::tasks_state::date_time_to_timestamp(date, h, m).unwrap()
    };
    let tomorrow = today.tomorrow().unwrap();
    model.reference_now = Some(local(today, 12, 0));
    capture(&mut model, &db, "Pay rent due:today");
    capture(&mut model, &db, "Standup notes due:today 9am");
    capture(&mut model, &db, "Ship release due:today 11pm");
    let task = |model: &Model, title: &str| {
        model
            .tasks
            .iter()
            .find(|t| t.title == title)
            .unwrap()
            .clone()
    };
    assert!(!task(&model, "Pay rent").due_has_time);
    assert!(task(&model, "Standup notes").due_has_time);
    send(&mut model, &db, key('4'));

    let overdue_titles = |model: &mut Model, db: &DbWorker| -> Vec<String> {
        palette_pick(model, db, "overdue", "View: Overdue");
        assert_eq!(model.active_view().unwrap().name, "Overdue");
        let mut titles: Vec<String> = model
            .ordered_visible_tasks()
            .iter()
            .map(|t| t.title.clone())
            .collect();
        titles.sort();
        send(model, db, code(KeyCode::Esc));
        titles
    };

    // Noon today: only the 9am timed due is overdue.
    assert_eq!(overdue_titles(&mut model, &db), vec!["Standup notes"]);
    let rent = task(&model, "Pay rent");
    let now = model.now_timestamp();
    assert_eq!(
        muster_tui::format_relative_due(&rent, now),
        Some(("today".to_owned(), false))
    );
    assert_eq!(muster_tui::due_bucket_label(&rent, now), "Due Today");

    // 23:59 local: the date-only due is still not overdue; the 11pm timed one now is.
    model.reference_now = Some(local(today, 23, 59));
    assert_eq!(
        overdue_titles(&mut model, &db),
        vec!["Ship release", "Standup notes"]
    );

    // 00:00 local tomorrow: the date-only due becomes overdue.
    model.reference_now = Some(local(tomorrow, 0, 0));
    assert_eq!(
        overdue_titles(&mut model, &db),
        vec!["Pay rent", "Ship release", "Standup notes"]
    );
    let rent = task(&model, "Pay rent");
    let (_, red) = muster_tui::format_relative_due(&rent, model.now_timestamp()).unwrap();
    assert!(
        red,
        "overdue date-only due renders red after local midnight"
    );
}

/// Triage `m` with an unknown `+project` refuses with a warning; the project is kept.
#[test]
fn p15_move_with_unknown_project_refuses_and_keeps_project() {
    let (_dir, path, mut model, db) = boot();
    send(&mut model, &db, key('A'));
    type_str(&mut model, &db, "Has a project +alpha");
    send(&mut model, &db, code(KeyCode::Enter));
    if !matches!(model.overlay, Overlay::None) {
        // Unknown-entity prompt: create `+alpha`.
        send(&mut model, &db, key('y'));
    }
    assert!(
        matches!(model.overlay, Overlay::None),
        "{:?}",
        model.overlay
    );
    let project_of = |title: &str| {
        let store = Store::open(&path).unwrap();
        TasksRepo::list(store.connection(), &TaskFilter::default())
            .unwrap()
            .into_iter()
            .find(|t| t.title == title)
            .and_then(|t| t.project_id)
    };
    let before = project_of("Has a project");
    assert!(before.is_some(), "fixture task has a project");

    send(&mut model, &db, key('3'));
    send(&mut model, &db, key('T'));
    assert!(model.triage_active());
    send(&mut model, &db, key('m'));
    let Overlay::InlinePrompt(prompt) = &mut model.overlay else {
        panic!("expected the move prompt, got {:?}", model.overlay);
    };
    prompt.input = "@personal +ops".to_owned();
    let cmds = send(&mut model, &db, code(KeyCode::Enter));
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::UpdateTasks { .. }))),
        "{cmds:?}"
    );
    assert!(
        model
            .toasts
            .iter()
            .any(|t| t.message.contains("Unknown project") && t.message.contains("ops")),
        "{:?}",
        model.toasts
    );
    assert_eq!(project_of("Has a project"), before, "project kept");
}

#[test]
fn b30_triage_skipped_then_processed_counts_once() {
    let (_dir, _path, mut model, db) = boot();
    capture(&mut model, &db, "First");
    capture(&mut model, &db, "Second");
    send(&mut model, &db, key('3'));
    send(&mut model, &db, key('T'));
    assert!(model.triage_active());
    assert_eq!(model.triage_current().unwrap().title, "First");

    // Skip First, then process Second, then process First.
    send(&mut model, &db, code(KeyCode::Right));
    assert_eq!(model.triage_current().unwrap().title, "Second");
    assert_eq!(model.views.triage.as_ref().unwrap().skipped, 1);

    send(&mut model, &db, key('t'));
    assert_eq!(model.triage_current().unwrap().title, "First");
    assert_eq!(model.views.triage.as_ref().unwrap().processed, 1);
    assert_eq!(model.views.triage.as_ref().unwrap().skipped, 1);

    // Processing First must move it out of skipped so the session summary is 2 processed, 0 skipped.
    send(&mut model, &db, key('t'));
    let state = model.views.triage.as_ref().unwrap();
    assert_eq!(state.processed, 2);
    assert_eq!(state.skipped, 0);
    let out = render(&model);
    assert!(out.contains("2 processed, 0 skipped"), "{out}");
}
