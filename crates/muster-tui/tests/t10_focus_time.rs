//! Headless E2E: Focus mode, timer-aware quit, re-attach on relaunch, single active timer,
//! manual time-entry CRUD, weekly report + CSV export, and reminder polling.
//!
//! Drives `Model::update` + a real `DbWorker` on a temp SQLite file. Notification and macOS
//! Shortcut effects are only asserted, never executed (no real notifications are posted).

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_core::{AuditActor, MusterConfig, TimeEntrySource};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, FocusRepo, NewTask, Store, TasksRepo, TimeEntriesRepo, WorkspacesRepo,
};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, Screen, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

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

fn render(model: &Model, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::render(f, model)).unwrap();
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn open_store(path: &Path) -> Store {
    Store::open(path).unwrap()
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

#[test]
fn focus_start_pause_quit_keep_running_and_reattach() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Write the spec", "Other task"]);

    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Write the spec", now);

    // `f` starts a focus session and opens the full-screen view.
    let cmds = send(&mut model, &db, key('f'), now);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::RunMacShortcut(_))),
        "DND shortcut is off by default"
    );
    assert!(model.time.focus_mode);
    let session = model.time.focus_session.clone().expect("active session");
    assert_eq!(session.planned_secs, 25 * 60);
    let screen = render(&model, 120, 40);
    assert!(screen.contains("Write the spec"), "{screen}");
    assert!(
        screen.contains('█'),
        "big-text countdown rendered:\n{screen}"
    );
    assert!(screen.contains("RUNNING"));

    {
        let store = open_store(&path);
        let run = TimeEntriesRepo::get_running(store.connection())
            .unwrap()
            .unwrap();
        assert_eq!(run.source, TimeEntrySource::Focus);
        assert!(
            run.end.is_none(),
            "active TimeEntry persisted with end NULL"
        );
    }

    // Pause / resume.
    send(&mut model, &db, key(' '), now);
    assert!(model.time.focus_session.as_ref().unwrap().is_paused());
    assert!(render(&model, 120, 40).contains("PAUSED"));
    send(&mut model, &db, key(' '), now);
    assert!(!model.time.focus_session.as_ref().unwrap().is_paused());

    // `q` opens the 3-way timer-aware prompt; Esc cancels.
    send(&mut model, &db, key('q'), now);
    assert!(matches!(model.overlay, Overlay::QuitPrompt));
    let prompt = render(&model, 120, 40);
    assert!(prompt.contains("[y] Quit (keep timer running)"), "{prompt}");
    assert!(prompt.contains("[s] Stop timer & quit"));
    assert!(prompt.contains("[Esc] Cancel"));
    send(&mut model, &db, code(KeyCode::Esc), now);
    assert!(matches!(model.overlay, Overlay::None));
    assert!(!model.should_quit);
    assert!(model.time.focus_mode, "cancel returns to the focus view");

    // `y` quits while keeping the timer running in SQLite.
    send(&mut model, &db, key('q'), now);
    let cmds = send(&mut model, &db, key('y'), now);
    assert!(model.should_quit);
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Quit)));
    drop(db);
    {
        let store = open_store(&path);
        assert!(
            TimeEntriesRepo::get_running(store.connection())
                .unwrap()
                .is_some()
        );
        assert!(FocusRepo::active(store.connection()).unwrap().is_some());
    }

    // Relaunch re-attaches to the running session.
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    assert!(model.time.focus_mode, "re-attached to focus view");
    assert_eq!(model.time.focus_session.as_ref().unwrap().id, session.id);
    assert!(
        model
            .toasts
            .iter()
            .any(|t| t.message.contains("Re-attached")),
        "{:?}",
        model.toasts
    );

    // `s` stops the session and logs the elapsed time (source = focus).
    send(&mut model, &db, key('s'), now);
    assert!(model.time.focus_session.is_none());
    assert!(!model.time.focus_mode);
    let store = open_store(&path);
    assert!(
        TimeEntriesRepo::get_running(store.connection())
            .unwrap()
            .is_none()
    );
    let tid = model
        .tasks
        .iter()
        .find(|t| t.title == "Write the spec")
        .unwrap()
        .id;
    let entries = TimeEntriesRepo::list_by_task(store.connection(), tid).unwrap();
    assert!(
        entries.is_empty(),
        "sub-minute focus segments are dropped, got {entries:?}"
    );
}

#[test]
fn quit_prompt_stop_and_quit_and_capital_q_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Timed task"]);

    // `space` starts a plain task timer; `Q` exits immediately leaving it running.
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Timed task", now);
    send(&mut model, &db, key(' '), now);
    assert!(model.running_timer.is_some());
    let cmds = send(&mut model, &db, key('Q'), now);
    assert!(model.should_quit);
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Quit)));
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
    drop(db);
    assert!(
        TimeEntriesRepo::get_running(open_store(&path).connection())
            .unwrap()
            .is_some(),
        "`Q` leaves the timer running"
    );

    // Relaunch: toast re-attaches to the running timer; `q` then `s` stops it and quits.
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    assert!(model.running_timer.is_some());
    assert!(
        model
            .toasts
            .iter()
            .any(|t| t.message.contains("Timer running"))
    );
    send(&mut model, &db, key('q'), now);
    send(&mut model, &db, key('s'), now);
    assert!(model.should_quit);
    assert!(
        TimeEntriesRepo::get_running(open_store(&path).connection())
            .unwrap()
            .is_none()
    );
}

#[test]
fn starting_focus_on_another_task_auto_stops_previous_timer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let mut cfg = MusterConfig::default();
    cfg.config.focus.dnd_on_shortcut = Some("Focus On".to_owned());
    let (mut model, db, now) = launch(cfg, &path);

    select_task(&mut model, &db, "Task A", now);
    send(&mut model, &db, key(' '), now);
    let a = model.running_timer.clone().unwrap();

    select_task(&mut model, &db, "Task B", now);
    let cmds = send(&mut model, &db, key('f'), now);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::RunMacShortcut(n) if n == "Focus On")),
        "configured DND shortcut requested (not executed in tests)"
    );
    let run = model.running_timer.clone().unwrap();
    assert_ne!(run.task_id, a.task_id);
    let store = open_store(&path);
    let count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM time_entries WHERE end_at IS NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "single active timer");
    let a_entries = TimeEntriesRepo::list_by_task(store.connection(), a.task_id).unwrap();
    assert!(a_entries[0].end.is_some(), "previous timer auto-stopped");
}

#[test]
fn manual_time_entry_crud_in_detail_with_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Log me"]);
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Log me", now);
    let tid = model.selected_task().unwrap().id;

    // Open Detail, then `T` for the time-entry list.
    send(&mut model, &db, code(KeyCode::Enter), now);
    assert!(model.detail.is_some());
    send(&mut model, &db, key('T'), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("expected time entries overlay");
    };
    assert!(state.loaded && state.entries.is_empty());

    // Add `30m review, "draft"`.
    send(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "30m review, \"draft\"", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("overlay re-opened after save");
    };
    assert_eq!(state.entries.len(), 1);
    let e = &state.entries[0];
    assert_eq!(e.source, TimeEntrySource::Manual);
    assert_eq!(e.note.as_deref(), Some("review, \"draft\""));
    assert_eq!(e.end.unwrap().as_second() - e.start.as_second(), 30 * 60);
    assert_eq!(model.tracked_secs_for(tid), 30 * 60);
    assert_eq!(
        model
            .planned_actual_label(model.task_by_id(tid).unwrap())
            .as_deref(),
        Some("30m/~45m"),
        "planned vs actual indicator"
    );

    // Edit to a 90-minute range on a fixed day.
    send(&mut model, &db, key('e'), now);
    let Overlay::InlinePrompt(p) = &model.overlay else {
        panic!("edit prompt");
    };
    assert!(p.input.contains("review"));
    for _ in 0..p.input.chars().count() {
        send(&mut model, &db, code(KeyCode::Backspace), now);
    }
    type_str(&mut model, &db, "2026-12-14 09:00-10:30 edited", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("overlay after edit");
    };
    assert_eq!(state.entries[0].note.as_deref(), Some("edited"));
    assert_eq!(model.tracked_secs_for(tid), 90 * 60);

    // Delete, then undo restores it.
    send(&mut model, &db, key('#'), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("overlay after delete");
    };
    assert!(state.entries.is_empty());
    send(&mut model, &db, key('u'), now);
    let Overlay::TimeEntries(state) = &model.overlay else {
        panic!("overlay after undo");
    };
    assert_eq!(state.entries.len(), 1);

    // Invalid input keeps the add prompt open with the typed text and the error inline
    // (B21), with the entry list still drawn behind it.
    send(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "banana", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    let Overlay::InlinePrompt(p) = &model.overlay else {
        panic!("invalid time entry closed the prompt");
    };
    assert_eq!(p.input, "banana");
    assert!(p.hint.starts_with("Error: ") && p.hint.contains("Could not parse"));
    assert!(render(&model, 200, 60).contains("Could not parse"));

    // Detail pane shows planned vs actual once time is tracked.
    while !matches!(model.overlay, Overlay::None) {
        send(&mut model, &db, code(KeyCode::Esc), now);
    }
    assert!(render(&model, 200, 60).contains("Tracked:   1h30m of ~45m (+45m over)"));
}

#[test]
fn weekly_report_and_csv_export() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Report, \"quoted\" task"]);
    {
        let mut store = open_store(&path);
        let tid = TasksRepo::list(store.connection(), &Default::default()).unwrap()[0].id;
        let now = Timestamp::now();
        let entry = muster_core::TimeEntry {
            id: muster_core::TimeEntryId::new(),
            task_id: tid,
            start: now.checked_sub(SignedDuration::from_mins(50)).unwrap(),
            end: Some(now.checked_sub(SignedDuration::from_mins(10)).unwrap()),
            source: TimeEntrySource::Manual,
            note: Some("a, b".to_owned()),
        };
        store
            .batch(AuditActor::User, now, |b| {
                TimeEntriesRepo::create(b, &entry)
            })
            .unwrap();
    }
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    model.time.export_dir = Some(dir.path().join("exports"));

    // Command palette: "Time: Weekly report".
    send(&mut model, &db, key(':'), now);
    type_str(&mut model, &db, "weekly report", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    let Overlay::TimeReport(state) = &model.overlay else {
        panic!("expected report overlay, got {:?}", model.overlay);
    };
    let report = state.report.as_ref().expect("report loaded");
    assert_eq!(report.total_secs, 40 * 60);
    assert_eq!(report.by_workspace[0].label, "Personal");
    let screen = render(&model, 120, 40);
    assert!(screen.contains("By workspace"), "{screen}");
    assert!(screen.contains("40m"));

    // `e` exports the week as CSV with proper quoting.
    send(&mut model, &db, key('e'), now);
    let exports: Vec<_> = std::fs::read_dir(dir.path().join("exports"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(exports.len(), 1);
    let csv = std::fs::read_to_string(&exports[0]).unwrap();
    assert!(csv.starts_with("entry_id,task_id,task_title"));
    assert!(csv.contains("\"Report, \"\"quoted\"\" task\""), "{csv}");
    assert!(csv.contains(",40.00,manual,\"a, b\"\r\n"), "{csv}");
    assert!(
        model
            .toasts
            .iter()
            .any(|t| t.message.contains("Exported 1 entries"))
    );

    // Previous week is empty.
    send(&mut model, &db, key('['), now);
    let Overlay::TimeReport(state) = &model.overlay else {
        panic!("report overlay");
    };
    assert_eq!(state.report.as_ref().unwrap().total_secs, 0);
    send(&mut model, &db, code(KeyCode::Esc), now);
    assert_eq!(model.screen, Screen::Home);
}

#[test]
fn tick_polls_reminders_and_emits_notify_effect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
            .unwrap()
            .unwrap()
            .id;
        let mut input = NewTask::new("Submit timesheet", ws);
        input.due_at = Some(
            Timestamp::now()
                .checked_add(SignedDuration::from_mins(5))
                .unwrap(),
        );
        input.due_has_time = true;
        store
            .batch(AuditActor::User, Timestamp::now(), |b| {
                TasksRepo::create(b, input)
            })
            .unwrap();
    }
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    let cmds = model.update(Message::Tick(now), now);
    let poll: Vec<_> = cmds
        .iter()
        .filter(|c| matches!(c, EffectCmd::Db(DbRequest::Time(_))))
        .cloned()
        .collect();
    assert_eq!(poll.len(), 1, "first tick polls reminders");
    let EffectCmd::Db(req) = &poll[0] else {
        unreachable!()
    };
    db.send(req.clone());
    let resp = db.recv_timeout(Duration::from_secs(3)).unwrap();
    let follow = model.update(Message::Db(resp), now);
    let notify = follow
        .iter()
        .find_map(|c| match c {
            EffectCmd::Notify(list) => Some(list.clone()),
            _ => None,
        })
        .expect("notify effect (not executed in tests)");
    assert_eq!(notify.len(), 1);
    assert!(notify[0].title.contains("Submit timesheet"));

    // Not polled again until the 30 s interval passes; disabled config never polls.
    let cmds = model.update(Message::Tick(now), now);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::Time(_))))
    );
    let mut cfg = MusterConfig::default();
    cfg.config.notifications.enabled = false;
    let (mut off, _db2, now2) = launch(cfg, &path);
    let cmds = off.update(Message::Tick(now2), now2);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::Time(_))))
    );
}

// ---------------------------------------------------------------------------
// Regressions. Shortcut effects are only asserted, never executed.
// ---------------------------------------------------------------------------

/// Like [`send`], but returns every effect, including follow-ups from DB responses.
fn send_all(model: &mut Model, db: &DbWorker, ev: KeyEvent, now: Instant) -> Vec<EffectCmd> {
    let cmds = model.update(Message::Key(ev), now);
    let mut all = Vec::new();
    collect(model, db, cmds, now, &mut all);
    all
}

fn collect(
    model: &mut Model,
    db: &DbWorker,
    cmds: Vec<EffectCmd>,
    now: Instant,
    all: &mut Vec<EffectCmd>,
) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = &cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(3)) {
                let follow = model.update(Message::Db(resp), now);
                all.push(cmd);
                collect(model, db, follow, now, all);
                continue;
            }
        }
        all.push(cmd);
    }
}

fn dnd_cfg() -> MusterConfig {
    let mut cfg = MusterConfig::default();
    cfg.config.focus.dnd_on_shortcut = Some("Focus On".to_owned());
    cfg.config.focus.dnd_off_shortcut = Some("Focus Off".to_owned());
    cfg
}

fn shortcut_count(cmds: &[EffectCmd], name: &str) -> usize {
    cmds.iter()
        .filter(|c| matches!(c, EffectCmd::RunMacShortcut(n) if n == name))
        .count()
}

fn running_count(path: &Path) -> i64 {
    open_store(path)
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM time_entries WHERE end_at IS NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn task_id_of(model: &Model, title: &str) -> muster_core::TaskId {
    model.tasks.iter().find(|t| t.title == title).unwrap().id
}

/// `q` then `s` on a running work session runs the DND "off" shortcut before quitting.
#[test]
fn quit_prompt_stop_runs_dnd_off_shortcut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Deep work"]);
    let (mut model, db, now) = launch(dnd_cfg(), &path);
    select_task(&mut model, &db, "Deep work", now);
    let cmds = send_all(&mut model, &db, key('f'), now);
    assert_eq!(shortcut_count(&cmds, "Focus On"), 1);

    send_all(&mut model, &db, key('q'), now);
    let cmds = send_all(&mut model, &db, key('s'), now);
    assert!(model.should_quit);
    assert_eq!(
        shortcut_count(&cmds, "Focus Off"),
        1,
        "DND off requested on quit-prompt stop: {cmds:?}"
    );
    let off = cmds
        .iter()
        .position(|c| matches!(c, EffectCmd::RunMacShortcut(n) if n == "Focus Off"))
        .unwrap();
    let quit = cmds
        .iter()
        .position(|c| matches!(c, EffectCmd::Quit))
        .unwrap();
    assert!(off < quit, "off shortcut is issued before Quit: {cmds:?}");
    assert_eq!(running_count(&path), 0);
    assert!(
        FocusRepo::active(open_store(&path).connection())
            .unwrap()
            .is_none()
    );
}

/// A relaunch that re-attaches to a work session still turns DND off when it stops.
#[test]
fn reattached_session_stop_runs_dnd_off_shortcut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Deep work"]);
    let (mut model, db, now) = launch(dnd_cfg(), &path);
    select_task(&mut model, &db, "Deep work", now);
    send_all(&mut model, &db, key('f'), now);
    send_all(&mut model, &db, key('Q'), now);
    drop(db);

    let (mut model, db, now) = launch(dnd_cfg(), &path);
    assert!(model.time.focus_mode);
    let cmds = send_all(&mut model, &db, key('s'), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");
}

/// `space` on another task ends the work session and turns DND off (exactly once).
#[test]
fn space_on_other_task_ending_focus_runs_dnd_off_shortcut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let (mut model, db, now) = launch(dnd_cfg(), &path);
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, key('f'), now);
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    select_task(&mut model, &db, "Task B", now);
    let cmds = send_all(&mut model, &db, key(' '), now);
    assert!(model.time.focus_session.is_none());
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");

    // Focus-view stop and complete still turn it off exactly once (no duplicates).
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, key('f'), now);
    let cmds = send_all(&mut model, &db, key('s'), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");
    send_all(&mut model, &db, key('f'), now);
    let cmds = send_all(&mut model, &db, code(KeyCode::Enter), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");
    // A break started from the complete view does not turn it off again.
    let cmds = send_all(&mut model, &db, code(KeyCode::Enter), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 0, "{cmds:?}");
}

/// `f` on task B while A's focus session runs auto-stops A and starts B.
#[test]
fn f_on_another_task_switches_the_focus_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, key('f'), now);
    let a = task_id_of(&model, "Task A");
    let b = task_id_of(&model, "Task B");
    assert_eq!(model.time.focus_session.as_ref().unwrap().task_id, a);

    send_all(&mut model, &db, code(KeyCode::Esc), now);
    select_task(&mut model, &db, "Task B", now);
    send_all(&mut model, &db, key('f'), now);
    assert!(model.time.focus_mode);
    assert_eq!(
        model.time.focus_session.as_ref().unwrap().task_id,
        b,
        "f on B starts B, not a re-attach to A"
    );
    assert_eq!(running_count(&path), 1);
    let store = open_store(&path);
    let run = TimeEntriesRepo::get_running(store.connection())
        .unwrap()
        .unwrap();
    assert_eq!((run.task_id, run.source), (b, TimeEntrySource::Focus));
    let a_entries = TimeEntriesRepo::list_by_task(store.connection(), a).unwrap();
    assert!(a_entries.iter().all(|e| e.end.is_some()), "A auto-stopped");

    // `f` on the session's own task re-attaches (no new session).
    let id = model.time.focus_session.as_ref().unwrap().id.clone();
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    send_all(&mut model, &db, key('f'), now);
    assert_eq!(model.time.focus_session.as_ref().unwrap().id, id);

    // Detail-pane `f` on A also switches.
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, code(KeyCode::Enter), now);
    assert!(model.detail.is_some(), "detail open");
    send_all(&mut model, &db, key('f'), now);
    assert_eq!(model.time.focus_session.as_ref().unwrap().task_id, a);
    assert_eq!(running_count(&path), 1);
}

/// Undoing a `space` that ended a focus session restores the session; no orphan
/// running focus entry without a session.
#[test]
fn undo_of_space_that_ended_focus_leaves_no_orphan_timer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, key('f'), now);
    let a = task_id_of(&model, "Task A");
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    select_task(&mut model, &db, "Task B", now);
    send_all(&mut model, &db, key(' '), now);
    assert!(model.time.focus_session.is_none());

    let cmds = send_all(&mut model, &db, key('u'), now);
    assert_eq!(
        shortcut_count(&cmds, "Focus On"),
        0,
        "DND toggle is off by default"
    );
    let store = open_store(&path);
    let run = TimeEntriesRepo::get_running(store.connection())
        .unwrap()
        .unwrap();
    assert_eq!((run.task_id, run.source), (a, TimeEntrySource::Focus));
    let active = FocusRepo::active(store.connection())
        .unwrap()
        .expect("session restored with its entry");
    assert_eq!(active.task_id, a);
    assert_eq!(
        model.time.focus_session.as_ref().map(|s| s.task_id),
        Some(a)
    );
}

/// A task whose `space` timer was auto-stopped returns to todo, so the next `space`
/// restarts its timer in one press.
#[test]
fn auto_stopped_space_task_restarts_with_one_press() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    let b = task_id_of(&model, "Task B");
    select_task(&mut model, &db, "Task B", now);
    send_all(&mut model, &db, key(' '), now);
    select_task(&mut model, &db, "Task A", now);
    send_all(&mut model, &db, key('f'), now);
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    assert_eq!(
        model.task_by_id(b).unwrap().status,
        muster_core::TaskStatus::Todo,
        "auto-stopped task leaves in_progress"
    );

    select_task(&mut model, &db, "Task B", now);
    send_all(&mut model, &db, key(' '), now);
    assert_eq!(
        model.task_by_id(b).unwrap().status,
        muster_core::TaskStatus::InProgress
    );
    assert_eq!(model.running_timer.as_ref().map(|r| r.task_id), Some(b));
    assert_eq!(running_count(&path), 1);
}

/// Follow-up: undo that restores a work session turns DND back on (once); a start from
/// this UI never requests "on" twice.
#[test]
fn undo_restoring_work_session_turns_dnd_back_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Task A", "Task B"]);
    let (mut model, db, now) = launch(dnd_cfg(), &path);
    select_task(&mut model, &db, "Task A", now);
    let cmds = send_all(&mut model, &db, key('f'), now);
    assert_eq!(shortcut_count(&cmds, "Focus On"), 1, "{cmds:?}");
    send_all(&mut model, &db, code(KeyCode::Esc), now);
    select_task(&mut model, &db, "Task B", now);
    let cmds = send_all(&mut model, &db, key(' '), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");
    let cmds = send_all(&mut model, &db, key('u'), now);
    assert!(model.time.focus_session.is_some());
    assert_eq!(shortcut_count(&cmds, "Focus On"), 1, "{cmds:?}");
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 0, "{cmds:?}");
}

/// `f` on another task during an active work session switches the session without
/// running the DND "on" shortcut a second time (and without an "off" in between).
#[test]
fn p32_switching_focus_runs_the_dnd_on_shortcut_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Alpha", "Gamma"]);
    let (mut model, db, now) = launch(dnd_cfg(), &path);
    select_task(&mut model, &db, "Alpha", now);
    let mut cmds = send_all(&mut model, &db, key('f'), now);
    cmds.extend(send_all(&mut model, &db, code(KeyCode::Esc), now));
    select_task(&mut model, &db, "Gamma", now);
    cmds.extend(send_all(&mut model, &db, key('f'), now));
    assert_eq!(
        model.time.focus_session.as_ref().unwrap().task_id,
        task_id_of(&model, "Gamma")
    );
    assert_eq!(shortcut_count(&cmds, "Focus On"), 1, "{cmds:?}");
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 0, "{cmds:?}");
    // Stopping the switched session still turns DND off exactly once.
    let cmds = send_all(&mut model, &db, key('s'), now);
    assert_eq!(shortcut_count(&cmds, "Focus Off"), 1, "{cmds:?}");
}

#[test]
fn b25_time_entry_prompt_keeps_list_visible() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed(&path, &["Tracked task"]);

    let (mut model, db, now) = launch(MusterConfig::default(), &path);
    select_task(&mut model, &db, "Tracked task", now);
    send(&mut model, &db, code(KeyCode::Enter), now);
    send(&mut model, &db, key('T'), now);

    // Log one entry first so the list has a visible row.
    send(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "30m initial-work", now);
    send(&mut model, &db, code(KeyCode::Enter), now);

    // Open the add prompt again: the existing entry row must remain visible alongside the prompt.
    send(&mut model, &db, key('a'), now);
    let screen = render(&model, 120, 40);
    assert!(
        screen.contains("initial-work"),
        "time-entry list should stay visible while prompt is open:\n{screen}"
    );
    assert!(
        screen.contains("Log Time"),
        "time-entry prompt should be visible:\n{screen}"
    );
}
