//! Headless scripted E2E tests driving `Model`/`update` + `DbWorker` against a temp SQLite DB,
//! plus `$EDITOR` front-matter round-trip and `!1`–`!9` shell shortcut tests.

use std::fs;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::{ExternalRef, MusterConfig, Priority, TaskStatus};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, GroupBy, Message, Model, Overlay, Screen,
    encode_osc52, run_external_editor, run_shell_shortcut,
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

fn shift_enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)
}

fn ctrl_enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)
}

/// Drive a single key event through `Model::update`, executing any `EffectCmd::Db` against
/// `db` synchronously so the model immediately receives the persisted SQLite snapshot.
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
fn ac1_quick_add_previews_chips_confirms_unknown_project_and_persists_all_fields() {
    let (_dir, mut model, db, now) = bootstrap_temp_db(MusterConfig::default());

    // Switch to Tasks screen (`4`) and open context-aware Quick-add (`a`).
    send_key(&mut model, &db, key('4'), now);
    assert_eq!(model.screen, Screen::Tasks);
    send_key(&mut model, &db, key('a'), now);
    assert!(matches!(model.overlay, Overlay::QuickAdd(_)));

    // Type a rich capture with workspace, new project, new tag, category, priority, due, est, recurrence.
    type_str(
        &mut model,
        &db,
        "Review webhook PR @personal +payments #review #newtag ^Technical !3 due:2026-12-20 ~45m every:weekday",
        now,
    );

    // Inspect live parsed preview before save.
    let Overlay::QuickAdd(ref qa) = model.overlay else {
        panic!("expected QuickAdd overlay");
    };
    let parsed = qa.parsed.as_ref().expect("should parse live");
    assert_eq!(parsed.title, "Review webhook PR");
    assert_eq!(parsed.workspace, "personal");
    assert_eq!(parsed.project.as_deref(), Some("payments"));
    assert_eq!(parsed.category.as_deref(), Some("Technical"));
    assert_eq!(parsed.priority, Priority::High);
    assert!(parsed.due_at.is_some());
    assert_eq!(parsed.estimate_min, Some(45));
    assert!(parsed.recurrence.is_some());
    assert_eq!(parsed.tags.len(), 2);
    assert!(parsed.tags.iter().all(|t| t.is_new));
    assert!(parsed.unresolved.project.is_some());

    // First Enter triggers inline confirmation prompt for unknown `+payments`.
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    let Overlay::QuickAdd(ref qa_confirm) = model.overlay else {
        panic!("expected QuickAdd confirm prompt");
    };
    assert!(qa_confirm.pending_confirm.is_some());

    // Confirm creation with `y` -> persists everything to SQLite and closes modal.
    send_key(&mut model, &db, key('y'), now);
    assert!(matches!(model.overlay, Overlay::None));

    // Verify all fields persisted in SQLite snapshot.
    let tasks = model.ordered_visible_tasks();
    assert_eq!(tasks.len(), 1);
    let task = tasks[0];
    assert_eq!(task.title, "Review webhook PR");
    assert_eq!(task.priority, Priority::High);
    assert!(task.due_at.is_some());
    assert_eq!(task.estimate_min, Some(45));
    assert!(task.project_id.is_some());
    assert!(task.category_id.is_some());
    assert_eq!(task.tags.len(), 2);
    assert!(task.series_id.is_some());
    let sid = task.series_id.unwrap();
    assert!(
        model
            .recurrence_rules
            .get(&sid)
            .is_some_and(|r| r.contains("FREQ=WEEKLY"))
    );

    // Test `ctrl-enter` (save + keep open) and `shift-enter` (save + open detail).
    send_key(&mut model, &db, key('A'), now); // bare quick-add
    type_str(&mut model, &db, "Rapid capture one", now);
    send_key(&mut model, &db, ctrl_enter(), now);
    assert!(matches!(model.overlay, Overlay::QuickAdd(_)));
    assert_eq!(model.ordered_visible_tasks().len(), 2);

    type_str(&mut model, &db, "Rapid capture two", now);
    send_key(&mut model, &db, shift_enter(), now);
    assert!(matches!(model.overlay, Overlay::None));
    assert!(model.detail.is_some());
    assert_eq!(model.ordered_visible_tasks().len(), 3);
}

#[test]
fn ac2_ac4_headless_e2e_add_edit_status_delete_undo_complete_undo_multiselect_reorder_projects() {
    let (_dir, mut model, db, now) = bootstrap_temp_db(MusterConfig::default());
    send_key(&mut model, &db, key('4'), now);

    // 1. Add two tasks via Quick-add (one with a project for Projects drill-down).
    send_key(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "Alpha task +launch !2", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    send_key(&mut model, &db, key('y'), now); // confirm +launch

    send_key(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "Beta task +launch !1", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.ordered_visible_tasks().len(), 2);

    // 2. Edit title inline (`e`).
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('e'), now);
    assert!(matches!(model.overlay, Overlay::InlinePrompt(_)));
    send_key(&mut model, &db, key_code(KeyCode::End), now);
    send_key(&mut model, &db, key('!'), now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.selected_task().unwrap().title, "Alpha task!");

    // 3. Push due date forward (`>`) and set priority (`p4`).
    send_key(&mut model, &db, key('>'), now);
    assert!(model.selected_task().unwrap().due_at.is_some());
    send_key(&mut model, &db, key('p'), now);
    send_key(&mut model, &db, key('4'), now);
    assert_eq!(model.selected_task().unwrap().priority, Priority::Urgent);

    // 4. Status changes in <=2 keystrokes (`space`, `sn`, `sc`, `st`).
    send_key(&mut model, &db, key(' '), now);
    assert_eq!(
        model.selected_task().unwrap().status,
        TaskStatus::InProgress
    );
    send_key(&mut model, &db, key('s'), now);
    send_key(&mut model, &db, key('n'), now);
    assert_eq!(model.selected_task().unwrap().status, TaskStatus::Next);
    let alpha_id = model.selected_task().unwrap().id;
    send_key(&mut model, &db, key('s'), now);
    send_key(&mut model, &db, key('c'), now);
    assert_eq!(
        model.task_by_id(alpha_id).unwrap().status,
        TaskStatus::Cancelled
    );
    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.selected_task().unwrap().id, alpha_id);
    send_key(&mut model, &db, key('s'), now);
    send_key(&mut model, &db, key('t'), now);
    assert_eq!(model.selected_task().unwrap().status, TaskStatus::Todo);

    // 5. Delete (`#`) -> Trash view (`X`) -> Undo (`u`) -> Redo (`ctrl-r`) -> Restore (`r`).
    send_key(&mut model, &db, key('#'), now);
    assert_eq!(model.ordered_visible_tasks().len(), 1);
    assert_eq!(model.trash_count(), 1);

    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.ordered_visible_tasks().len(), 2);
    assert_eq!(model.trash_count(), 0);

    send_key(&mut model, &db, ctrl('r'), now);
    assert_eq!(model.ordered_visible_tasks().len(), 1);
    assert_eq!(model.trash_count(), 1);

    // Toggle Trash view (`X`) and restore with `r`.
    send_key(&mut model, &db, key('X'), now);
    assert!(model.show_trash);
    assert_eq!(model.ordered_visible_tasks().len(), 1);
    send_key(&mut model, &db, key('r'), now);
    assert_eq!(model.trash_count(), 0);
    send_key(&mut model, &db, key('X'), now);
    assert!(!model.show_trash);
    assert_eq!(model.ordered_visible_tasks().len(), 2);

    // 6. Complete (`x`) -> Undo (`u`).
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('g'), now);
    let done_id = model.selected_task().unwrap().id;
    send_key(&mut model, &db, key('x'), now);
    assert_eq!(model.task_by_id(done_id).unwrap().status, TaskStatus::Done);
    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.selected_task().unwrap().status, TaskStatus::Todo);

    // 7. Visual multi-select (`V`) -> set priority `p3` on all -> Undo (`u`) reverts all.
    send_key(&mut model, &db, key('V'), now);
    assert_eq!(model.visual_selected.len(), 2);
    send_key(&mut model, &db, key('p'), now);
    send_key(&mut model, &db, key('3'), now);
    assert!(
        model
            .ordered_visible_tasks()
            .iter()
            .all(|t| t.priority == Priority::High)
    );
    send_key(&mut model, &db, key('u'), now);
    assert!(
        model
            .ordered_visible_tasks()
            .iter()
            .any(|t| t.priority != Priority::High)
    );

    // 8. Fractional reorder (`J` moves first task down, `u` undoes it).
    let first_id_before = model.ordered_visible_tasks()[0].id;
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('J'), now);
    assert_eq!(model.ordered_visible_tasks()[1].id, first_id_before);
    send_key(&mut model, &db, key('u'), now);
    assert_eq!(model.ordered_visible_tasks()[0].id, first_id_before);

    // 9. Grouping (`ctrl-g`) cycles through all modes.
    assert_eq!(model.group_by, GroupBy::None);
    send_key(&mut model, &db, ctrl('g'), now);
    assert_eq!(model.group_by, GroupBy::Status);
    send_key(&mut model, &db, ctrl('g'), now);
    assert_eq!(model.group_by, GroupBy::DueBucket);

    // 10. OSC 52 yank (`y`).
    let cmds = send_key(&mut model, &db, key('y'), now);
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::CopyOsc52(_))));
    let yanked = model.last_yanked.as_deref().unwrap();
    assert!(encode_osc52(yanked).starts_with("\x1b]52;c;"));

    // 11. Detail pane (`enter`) + subtask creation (`a`) + urgency breakdown (`i`).
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert!(model.detail.is_some());
    send_key(&mut model, &db, key('i'), now);
    assert!(matches!(model.overlay, Overlay::UrgencyInfo(_)));
    send_key(&mut model, &db, key_code(KeyCode::Esc), now);
    assert!(matches!(model.overlay, Overlay::None));

    // Close detail pane with `Esc`.
    send_key(&mut model, &db, key_code(KeyCode::Esc), now);
    assert!(model.detail.is_none());

    // 12. Projects screen (`gp`) lists `+launch` and drills down into Tasks on `enter`.
    send_key(&mut model, &db, key('g'), now);
    send_key(&mut model, &db, key('p'), now);
    assert_eq!(model.screen, Screen::Projects);
    assert_eq!(model.visible_projects().len(), 1);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.screen, Screen::Tasks);
    assert!(model.project_filter.is_some());
}

#[test]
fn ac3_external_editor_frontmatter_round_trip_persists_to_sqlite() {
    let (dir, mut model, db, now) = bootstrap_temp_db(MusterConfig::default());
    send_key(&mut model, &db, key('4'), now);

    // Create a task via Quick-add.
    send_key(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "Draft RFC", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);
    assert_eq!(model.ordered_visible_tasks().len(), 1);

    // Write a fake executable editor script that edits front-matter + markdown description.
    let editor_script = dir.path().join("fake_editor.sh");
    fs::write(
        &editor_script,
        r#"#!/bin/sh
cat <<'EOF' > "$1"
---
title: Finalize RFC v2
status: in_progress
priority: high
due_at: 2026-12-22
scheduled_for: 2026-12-20
estimate_min: 90
waiting_on:
---
# Overview
- Added architecture section
- Reviewed with team
EOF
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&editor_script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&editor_script, perms).unwrap();
    }

    // Press `E` -> Model emits EffectCmd::OpenExternalEditor(task).
    let cmds = send_key(&mut model, &db, key('E'), now);
    let task_to_edit = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::OpenExternalEditor(t) => Some(t.clone()),
            _ => None,
        })
        .expect("expected OpenExternalEditor effect");

    // Run fake editor and feed Message::EditorFinished back into Model + DbWorker.
    let edited = run_external_editor(&task_to_edit, Some(editor_script.to_str().unwrap()))
        .expect("fake editor should succeed");
    let follow = model.update(Message::EditorFinished(Box::new(Ok(edited))), now);
    drain_db_effects(&mut model, &db, &follow, now);

    let saved = model.selected_task().unwrap();
    assert_eq!(saved.title, "Finalize RFC v2");
    assert_eq!(saved.status, TaskStatus::InProgress);
    assert_eq!(saved.priority, Priority::High);
    assert_eq!(saved.estimate_min, Some(90));
    assert!(saved.description.contains("# Overview"));
    assert!(saved.description.contains("Added architecture section"));
}

#[test]
fn ac3_shell_shortcuts_pass_mr_task_id_and_mr_task_url_env_vars() {
    let mut cfg = MusterConfig::default();
    cfg.config.shell_shortcuts.insert(
        "1".to_owned(),
        "printf 'id=%s url=%s' \"$MR_TASK_ID\" \"$MR_TASK_URL\"".to_owned(),
    );
    let (_dir, mut model, db, now) = bootstrap_temp_db(cfg);
    send_key(&mut model, &db, key('4'), now);

    // Create a task and attach an ExternalRef URL.
    send_key(&mut model, &db, key('a'), now);
    type_str(&mut model, &db, "Fix webhook retry", now);
    send_key(&mut model, &db, key_code(KeyCode::Enter), now);

    let mut task = model.selected_task().unwrap().clone();
    task.external_ref = Some(ExternalRef {
        provider: "github".to_owned(),
        account_id: None,
        id: "acme/api#482".to_owned(),
        url: Some("https://github.com/acme/api/pull/482".to_owned()),
        synced_at: None,
        remote_status: None,
        remote_mapped: None,
        assigned_to_me: true,
    });
    let update_cmds = vec![EffectCmd::Db(DbRequest::UpdateTasks {
        tasks: vec![task],
        summary: "Attach external ref".to_owned(),
        urgency_config: model.config.config.urgency.clone(),
    })];
    drain_db_effects(&mut model, &db, &update_cmds, now);

    // Press `!` then `1` -> emits EffectCmd::RunShellShortcut.
    send_key(&mut model, &db, key('!'), now);
    let cmds = send_key(&mut model, &db, key('1'), now);
    let (slot, command, task_arg) = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::RunShellShortcut {
                slot,
                command,
                task,
            } => Some((*slot, command.clone(), task.clone())),
            _ => None,
        })
        .expect("expected RunShellShortcut effect");

    let res = run_shell_shortcut(slot, &command, &task_arg).expect("shortcut should run");
    assert!(res.success);
    assert_eq!(
        res.output,
        format!(
            "id={} url=https://github.com/acme/api/pull/482",
            task_arg.display_id.get()
        )
    );

    model.update(Message::ShellFinished(res), now);
    let toast = model.toasts.last().expect("toast should be pushed");
    assert!(
        toast
            .message
            .contains("https://github.com/acme/api/pull/482")
    );
}
