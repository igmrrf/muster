//! Ticket 07 `insta` snapshots for Board, Tree, Inbox, Triage, and Inbox-zero
//! (`80x24`, `120x40`, `200x60` x Dark `dusk` / Light on `rail`), plus pure `Model` state tests
//! for layout switching, Board `H`/`L`, Tree folds, Triage actions, the live `/` filter, palette
//! search, and best-effort mouse handling (AC3–AC5).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DEFAULT_STEP, DisplayId, MusterConfig, Priority, Project, ProjectId, Task, TaskStatus,
    Workspace, WorkspaceKind,
};
use muster_store::{SearchHit, SearchKind};
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, EffectCmd, Message, Model, Overlay, Screen,
    StoreSnapshot, TaskLayout, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn press(m: &mut Model, ev: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(ev), Instant::now())
}

fn type_str(m: &mut Model, text: &str) {
    for c in text.chars() {
        press(m, key(c));
    }
}

fn mk_task(n: u64, title: &str, ws: &Workspace, ts: Timestamp, status: TaskStatus) -> Task {
    let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, ts).unwrap();
    t.status = status;
    t.position = n as f64 * DEFAULT_STEP;
    t
}

/// Deterministic fixture covering every Board column, a 3-level subtask chain, and inbox items.
fn fixture(theme: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    // WIP limit 2 on in_progress so the 3 in-progress tasks render an amber `WIP!` header.
    cfg.config
        .board
        .wip_limits
        .insert("in_progress".to_owned(), 2);

    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    // 2026-12-15T09:12:00Z
    let ts = Timestamp::from_second(1_797_325_920).unwrap();
    model.reference_now = Some(ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();

    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let proj = |ws: &Workspace, name: &str, slug: &str, pos: f64| Project {
        id: ProjectId::new(),
        workspace_id: ws.id,
        name: name.to_owned(),
        slug: slug.to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: pos,
        created_at: ts,
        updated_at: ts,
    };
    let api = proj(&acme, "Payments API", "payments-api", 1.0);
    let home = proj(&personal, "Home Admin", "home-admin", 2.0);
    let hours = |h: i64| Timestamp::from_second(ts.as_second() + h * 3600).unwrap();

    let mut t1 = mk_task(
        1,
        "Ship webhook retry backoff",
        &acme,
        ts,
        TaskStatus::InProgress,
    );
    t1.priority = Priority::High;
    t1.project_id = Some(api.id);
    t1.due_at = Some(hours(2));
    t1.estimate_min = Some(45);
    let mut t2 = mk_task(2, "Deploy database migration", &acme, ts, TaskStatus::Todo);
    t2.priority = Priority::Urgent;
    t2.project_id = Some(api.id);
    t2.depends_on = vec![t1.id];
    t2.due_at = Some(hours(-24));
    let mut t3 = mk_task(
        3,
        "Renew domain certificates",
        &personal,
        ts,
        TaskStatus::Done,
    );
    t3.project_id = Some(home.id);
    let mut t4 = mk_task(4, "Add unit tests for jitter", &acme, ts, TaskStatus::Todo);
    t4.parent_id = Some(t1.id);
    t4.project_id = Some(api.id);
    let mut t5 = mk_task(5, "Write jitter property test", &acme, ts, TaskStatus::Todo);
    t5.parent_id = Some(t4.id);
    t5.project_id = Some(api.id);
    let t6 = mk_task(6, "Review PR 482", &acme, ts, TaskStatus::InProgress);
    let t7 = mk_task(
        7,
        "Pair on onboarding flow",
        &acme,
        ts,
        TaskStatus::InProgress,
    );
    let mut t8 = mk_task(8, "Draft Q1 roadmap", &personal, ts, TaskStatus::Next);
    t8.priority = Priority::Medium;
    let mut t9 = mk_task(
        9,
        "Call the bank about card",
        &personal,
        ts,
        TaskStatus::Inbox,
    );
    t9.description = "Ask about the replacement card.\nConfirm the new PIN by mail.".to_owned();
    t9.estimate_min = Some(15);
    t9.created_at = hours(-72);
    let t10 = mk_task(
        10,
        "Idea: weekly review template",
        &personal,
        ts,
        TaskStatus::Inbox,
    );
    let mut t11 = mk_task(
        11,
        "Waiting on vendor quote",
        &personal,
        ts,
        TaskStatus::Waiting,
    );
    t11.project_id = Some(home.id);

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal, acme],
        projects: vec![api, home],
        tasks: vec![t1, t2, t3, t4, t5, t6, t7, t8, t9, t10, t11],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model
}

fn render_buf(model: &Model, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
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

fn board(theme: &str, w: u16, h: u16) -> Model {
    let mut m = fixture(theme);
    m.update(Message::Resize(w, h), Instant::now());
    press(&mut m, key('4'));
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::Board);
    m.views.board.col = 3; // IN PROGRESS
    m.views.board.row = 0;
    m.toasts.clear();
    m
}

fn tree(theme: &str, w: u16, h: u16) -> Model {
    let mut m = fixture(theme);
    m.update(Message::Resize(w, h), Instant::now());
    press(&mut m, key('4'));
    press(&mut m, key('w'));
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::Tree);
    m.selected_index = 2;
    m.toasts.clear();
    m
}

fn inbox(theme: &str, w: u16, h: u16) -> Model {
    let mut m = fixture(theme);
    m.update(Message::Resize(w, h), Instant::now());
    press(&mut m, key('3'));
    m
}

fn triage(theme: &str, w: u16, h: u16) -> Model {
    let mut m = inbox(theme, w, h);
    press(&mut m, key('T'));
    assert!(m.triage_active());
    m.toasts.clear();
    m
}

fn inbox_zero(theme: &str, w: u16, h: u16) -> Model {
    let mut m = triage(theme, w, h);
    // Empty the inbox in-memory (DB-backed processing is covered in t07_e2e).
    for t in &mut m.tasks {
        if t.status == TaskStatus::Inbox {
            t.status = TaskStatus::Todo;
        }
    }
    if let Some(state) = &mut m.views.triage {
        state.processed = 2;
    }
    m
}

macro_rules! snapshots {
    ($($name:ident => $builder:ident, $theme:literal, $w:literal, $h:literal;)*) => {
        $(
            #[test]
            fn $name() {
                let m = $builder($theme, $w, $h);
                insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, $w, $h)));
            }
        )*
    };
}

snapshots! {
    snapshot_board_80x24_dusk => board, "dusk", 80, 24;
    snapshot_board_80x24_light => board, "light", 80, 24;
    snapshot_board_120x40_dusk => board, "dusk", 120, 40;
    snapshot_board_120x40_light => board, "light", 120, 40;
    snapshot_board_200x60_dusk => board, "dusk", 200, 60;
    snapshot_board_200x60_light => board, "light", 200, 60;
    snapshot_tree_80x24_dusk => tree, "dusk", 80, 24;
    snapshot_tree_80x24_light => tree, "light", 80, 24;
    snapshot_tree_120x40_dusk => tree, "dusk", 120, 40;
    snapshot_tree_120x40_light => tree, "light", 120, 40;
    snapshot_tree_200x60_dusk => tree, "dusk", 200, 60;
    snapshot_tree_200x60_light => tree, "light", 200, 60;
    snapshot_inbox_80x24_dusk => inbox, "dusk", 80, 24;
    snapshot_inbox_80x24_light => inbox, "light", 80, 24;
    snapshot_inbox_120x40_dusk => inbox, "dusk", 120, 40;
    snapshot_inbox_120x40_light => inbox, "light", 120, 40;
    snapshot_inbox_200x60_dusk => inbox, "dusk", 200, 60;
    snapshot_inbox_200x60_light => inbox, "light", 200, 60;
    snapshot_triage_80x24_dusk => triage, "dusk", 80, 24;
    snapshot_triage_80x24_light => triage, "light", 80, 24;
    snapshot_triage_120x40_dusk => triage, "dusk", 120, 40;
    snapshot_triage_120x40_light => triage, "light", 120, 40;
    snapshot_triage_200x60_dusk => triage, "dusk", 200, 60;
    snapshot_triage_200x60_light => triage, "light", 200, 60;
    snapshot_inbox_zero_80x24_dusk => inbox_zero, "dusk", 80, 24;
    snapshot_inbox_zero_120x40_light => inbox_zero, "light", 120, 40;
}

// ---------------------------------------------------------------------------
// Visual invariants beyond text
// ---------------------------------------------------------------------------

#[test]
fn board_wip_exceeded_header_is_amber_and_marked() {
    let m = board("dusk", 200, 60);
    let backend = TestBackend::new(200, 60);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| view::render(f, &m)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let text = render_buf(&m, 200, 60);
    let fg_at = |needle: &str| {
        let (row, line) = text
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(needle))
            .unwrap_or_else(|| panic!("`{needle}` not rendered:\n{text}"));
        let col = line[..line.find(needle).unwrap()].chars().count() as u16;
        buf[(col, row as u16)].fg
    };
    let amber = m.theme.warn_style().fg.unwrap();
    assert_eq!(fg_at("IN PROGRESS"), amber, "amber (warn) header");
    assert_eq!(fg_at("3/2 WIP!"), amber, "text marker, not colour-only");
    assert_ne!(fg_at("TODO"), amber, "columns within limit are not amber");
}

#[test]
fn ascii_icons_render_zero_non_ascii_in_new_views() {
    for builder in [board, tree, inbox, triage, inbox_zero] {
        let mut m = builder("dusk", 120, 40);
        m.glyphs = muster_tui::Glyphs::new(IconSet::Ascii);
        let out = render_buf(&m, 120, 40);
        // Chrome borders in rail are drawn by shared code; restrict to the screen body rows.
        let body: String = out.lines().skip(2).take(30).collect::<Vec<_>>().join("\n");
        let offenders: Vec<char> = body
            .chars()
            .filter(|c| !c.is_ascii() && !matches!(c, '─' | '│' | '╭' | '╮' | '╰' | '╯'))
            .collect();
        assert!(
            offenders.is_empty(),
            "non-ASCII glyphs: {offenders:?}\n{body}"
        );
    }
}

// ---------------------------------------------------------------------------
// AC3: layouts, Board moves, Tree folds
// ---------------------------------------------------------------------------

#[test]
fn layout_cycles_list_board_tree_and_keeps_selection() {
    let mut m = fixture("dusk");
    press(&mut m, key('4'));
    press(&mut m, key('j')); // #2
    let sel = m.selected_task().unwrap().id;
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::Board);
    assert_eq!(
        m.selected_task().unwrap().id,
        sel,
        "board keeps cursor task"
    );
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::Tree);
    assert_eq!(m.selected_task().unwrap().id, sel, "tree keeps cursor task");
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::List);
    assert_eq!(m.selected_task().unwrap().id, sel);
    // `w` outside Tasks is a no-op with a hint.
    press(&mut m, key('3'));
    press(&mut m, key('w'));
    assert_eq!(m.views.layout, TaskLayout::List);
}

#[test]
fn board_navigation_and_h_l_emit_persisted_status_moves() {
    let mut m = board("dusk", 120, 40);
    let cols: Vec<(TaskStatus, usize)> = m
        .board_columns()
        .iter()
        .map(|(s, l)| (*s, l.len()))
        .collect();
    assert_eq!(
        cols,
        vec![
            (TaskStatus::Inbox, 2),
            (TaskStatus::Todo, 3),
            (TaskStatus::Next, 1),
            (TaskStatus::InProgress, 3),
            (TaskStatus::Waiting, 1),
            (TaskStatus::Done, 1),
        ]
    );
    // j / k within column, h / l across columns.
    press(&mut m, key('j'));
    assert_eq!(m.selected_task().unwrap().title, "Review PR 482");
    press(&mut m, key('h'));
    assert_eq!(m.views.board.col, 2);
    press(&mut m, key('l'));
    press(&mut m, code(KeyCode::Right));
    assert_eq!(m.views.board.col, 4);
    press(&mut m, key('h'));
    press(&mut m, key('k'));
    let id = m.selected_task().unwrap().id;

    // L: in_progress -> waiting (one undoable TransitionStatus batch).
    let cmds = press(&mut m, key('L'));
    let req = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Db(DbRequest::TransitionStatus {
                task_ids, target, ..
            }) => Some((task_ids.clone(), *target)),
            _ => None,
        })
        .expect("TransitionStatus emitted");
    assert_eq!(req, (vec![id], TaskStatus::Waiting));
    assert_eq!(m.views.board.col, 4, "cursor follows the moved card");
    assert_eq!(m.views.pending_select, Some(id));

    // H from Todo -> Inbox is refused (triaged tasks never return to Inbox).
    m.views.board.col = 1;
    m.views.board.row = 0;
    let cmds = press(&mut m, key('H'));
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
    assert!(m.toasts.iter().any(|t| t.message.contains("Inbox")));

    // H / L in List layout only hints.
    press(&mut m, key('w'));
    press(&mut m, key('w'));
    let cmds = press(&mut m, key('L'));
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
}

#[test]
fn tree_shows_three_levels_by_default_and_folds_with_za_zo_zc() {
    let mut m = tree("dusk", 120, 40);
    let labels = |m: &Model| -> Vec<String> {
        m.tree_rows()
            .iter()
            .map(|r| match &r.kind {
                muster_tui::TreeRowKind::Project { label, .. } => format!("P:{label}"),
                muster_tui::TreeRowKind::Task(t) => format!("{}:{}", r.depth, t.display_id.get()),
            })
            .collect()
    };
    let initial = labels(&m);
    assert_eq!(initial[0], "P:Payments API");
    assert!(initial.contains(&"1:1".to_owned()));
    assert!(initial.contains(&"2:4".to_owned()), "subtask level shown");
    assert!(
        !initial.contains(&"3:5".to_owned()),
        "4th level folded by default"
    );

    // Cursor to #4 (sub-task with a child) and `zo` opens it.
    let idx = initial.iter().position(|l| l == "2:4").unwrap();
    m.selected_index = idx;
    press(&mut m, key('z'));
    press(&mut m, key('o'));
    assert!(labels(&m).contains(&"3:5".to_owned()));
    // `zc` on the leaf #5 closes its parent fold and moves the cursor to #4.
    m.selected_index = idx + 1;
    press(&mut m, key('z'));
    press(&mut m, key('c'));
    assert!(!labels(&m).contains(&"3:5".to_owned()));
    assert_eq!(m.selected_index, idx);
    // `za` toggles the project fold.
    m.selected_index = 0;
    press(&mut m, key('z'));
    press(&mut m, key('a'));
    let collapsed = labels(&m);
    assert_eq!(collapsed[0], "P:Payments API");
    assert!(!collapsed.contains(&"1:1".to_owned()));
    press(&mut m, key('z'));
    press(&mut m, key('a'));
    assert!(labels(&m).contains(&"1:1".to_owned()));
    // Project rows have no selected task; task rows do.
    assert!(m.selected_task().is_none());
    m.selected_index = 1;
    assert!(m.selected_task().is_some());
    // Folds in List layout only hint.
    press(&mut m, key('w'));
    let cmds = press(&mut m, key('z'));
    assert!(cmds.is_empty());
    press(&mut m, key('a'));
    assert!(m.toasts.iter().any(|t| t.message.contains("Tree layout")));
}

// ---------------------------------------------------------------------------
// AC4: Inbox + Triage
// ---------------------------------------------------------------------------

#[test]
fn triage_actions_target_current_card_and_exit_with_esc() {
    let mut m = inbox("dusk", 120, 40);
    assert_eq!(m.ordered_visible_tasks().len(), 2);
    // `T` only works on the Inbox screen.
    press(&mut m, key('T'));
    assert!(m.triage_active());
    let first = m.triage_current().unwrap().id;

    // `→` skips (wraps), `t` moves the current card to todo.
    press(&mut m, code(KeyCode::Right));
    let second = m.triage_current().unwrap().id;
    assert_ne!(first, second);
    let cmds = press(&mut m, key('t'));
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::TransitionStatus { task_ids, target: TaskStatus::Todo, .. })
            if task_ids == &vec![second]
    )));
    for (k, status) in [('n', TaskStatus::Next), ('s', TaskStatus::Someday)] {
        let cmds = press(&mut m, key(k));
        assert!(cmds.iter().any(|c| matches!(
            c,
            EffectCmd::Db(DbRequest::TransitionStatus { target, .. }) if *target == status
        )));
    }
    // `d` / `m` open inline prompts targeting the current card; `#` soft-deletes it.
    press(&mut m, key('d'));
    assert!(
        matches!(&m.overlay, Overlay::InlinePrompt(p) if p.target_ids == vec![m.triage_current().unwrap().id])
    );
    press(&mut m, code(KeyCode::Esc));
    assert!(m.triage_active(), "closing the prompt stays in triage");
    press(&mut m, key('m'));
    assert!(matches!(m.overlay, Overlay::InlinePrompt(_)));
    press(&mut m, code(KeyCode::Esc));
    let cmds = press(&mut m, key('#'));
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::SoftDeleteTasks { .. })))
    );
    // `u` maps to undo inside triage.
    let cmds = press(&mut m, key('u'));
    let _ = cmds; // stack is empty in this DB-less test; e2e covers the round trip.
    // `esc` leaves triage.
    press(&mut m, code(KeyCode::Esc));
    assert!(!m.triage_active());
    // Leaving the screen also exits triage.
    press(&mut m, key('T'));
    press(&mut m, key('4'));
    assert!(!m.triage_active());
    press(&mut m, key('T'));
    assert!(!m.triage_active(), "T on Tasks does not start triage");
}

// ---------------------------------------------------------------------------
// AC1/AC2 in the TUI: live `/` filter, inline errors, palette search & views
// ---------------------------------------------------------------------------

#[test]
fn live_filter_updates_per_keystroke_and_malformed_query_shows_inline_error() {
    let mut m = fixture("dusk");
    press(&mut m, key('4'));
    let all = m.ordered_visible_tasks().len();
    press(&mut m, key('/'));
    type_str(&mut m, "status:in_progress");
    assert!(
        matches!(m.overlay, Overlay::InlinePrompt(_)),
        "prompt stays open"
    );
    assert_eq!(m.ordered_visible_tasks().len(), 3, "filter applied live");
    type_str(&mut m, " -@personal (");
    assert!(m.views.filter_error.is_some());
    let Overlay::InlinePrompt(p) = &m.overlay else {
        panic!("prompt closed")
    };
    assert!(p.hint.starts_with("Error: "), "hint: {}", p.hint);
    // R1-5: the list falls back to the filter from before `/` (empty here),
    // not the half-typed `status:in_progress -@personal` prefix.
    assert_ne!(all, 3);
    assert_eq!(
        m.ordered_visible_tasks().len(),
        all,
        "invalid query shows the pre-prompt filter"
    );
    // Enter on a malformed query keeps the prompt open; the app keeps running.
    press(&mut m, code(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::InlinePrompt(_)));
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("Error:"), "inline error rendered");
    assert!(
        out.contains("[query error: previous filter]"),
        "title says which results are shown"
    );
    // Fix it and submit.
    press(&mut m, code(KeyCode::Backspace));
    press(&mut m, code(KeyCode::Backspace));
    press(&mut m, code(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(m.text_filter, "status:in_progress -@personal");
    assert_eq!(m.ordered_visible_tasks().len(), 3);
    // `/` then esc restores the previous filter; `esc` on the list clears it.
    press(&mut m, key('/'));
    type_str(&mut m, " zzz");
    assert_eq!(m.ordered_visible_tasks().len(), 0);
    // Breaking the query mid-edit shows the committed filter, not `zzz`.
    type_str(&mut m, " (");
    assert!(m.views.filter_error.is_some());
    assert_eq!(m.ordered_visible_tasks().len(), 3);
    press(&mut m, code(KeyCode::Esc));
    assert_eq!(m.text_filter, "status:in_progress -@personal");
    assert_eq!(m.ordered_visible_tasks().len(), 3);
    press(&mut m, code(KeyCode::Esc));
    assert!(m.text_filter.is_empty());
    assert_eq!(m.ordered_visible_tasks().len(), all);
}

#[test]
fn palette_global_search_requests_fts_and_opens_task_hits() {
    let mut m = fixture("dusk");
    press(
        &mut m,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    );
    type_str(&mut m, "/web");
    let Overlay::CommandPalette(state) = &m.overlay else {
        panic!("palette")
    };
    assert!(state.in_search_mode());
    let seq = m.views.search_seq;
    let target = m.tasks.iter().find(|t| t.display_id.get() == 1).unwrap().id;
    // Stale responses are ignored; the current one populates the list.
    m.update(
        Message::Db(DbResponse::SearchResults {
            seq: seq - 1,
            hits: vec![],
        }),
        Instant::now(),
    );
    m.update(
        Message::Db(DbResponse::SearchResults {
            seq,
            hits: vec![
                SearchHit {
                    kind: SearchKind::Task,
                    id: target.to_string(),
                    title: "#1 Ship webhook retry backoff".to_owned(),
                    detail: String::new(),
                    url: None,
                },
                SearchHit {
                    kind: SearchKind::FeedItem,
                    id: "x".to_owned(),
                    title: "Webhooks at scale".to_owned(),
                    detail: "retry strategies".to_owned(),
                    url: Some("https://example.invalid/a".to_owned()),
                },
            ],
        }),
        Instant::now(),
    );
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("Search (FTS5"));
    assert!(out.contains("#1 Ship webhook retry backoff"));
    assert!(out.contains("Webhooks at scale"));
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Tasks);
    assert_eq!(m.selected_task().unwrap().id, target);
    assert!(m.detail.is_some());
}

#[test]
fn malformed_and_hostile_queries_never_panic_the_ui() {
    let mut m = fixture("dusk");
    press(&mut m, key('4'));
    for q in [
        "(((",
        ")",
        "\"",
        "status:",
        "due:>nonsense",
        "-",
        "or",
        "@",
        "text:\"!!!\"",
        "'; DROP TABLE tasks; --",
        "#a or (#b and",
        "est:<99999999999999m",
    ] {
        m.set_filter_text(q);
        let _ = render_buf(&m, 80, 24);
        let _ = m.ordered_visible_tasks();
    }
    m.set_filter_text("");
}

// ---------------------------------------------------------------------------
// Mouse: best-effort click / drag on the Board, no panics anywhere
// ---------------------------------------------------------------------------

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn mouse_click_selects_and_drag_moves_card_between_columns() {
    let mut m = board("dusk", 200, 60);
    let _ = render_buf(&m, 200, 60); // populates hit map
    let (card, target_col_rect) = {
        let hits = m.views.board_hits.borrow();
        let card = hits
            .cards
            .iter()
            .find(|(_, c, r)| *c == 2 && *r == 0)
            .map(|(rect, _, _)| *rect)
            .expect("NEXT card");
        let col = hits
            .columns
            .iter()
            .find(|(_, c)| *c == 3)
            .map(|(rect, _)| *rect)
            .unwrap();
        (card, col)
    };
    m.update(
        Message::Mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            card.x + 2,
            card.y,
        )),
        Instant::now(),
    );
    assert_eq!(m.views.board.col, 2);
    assert_eq!(m.selected_task().unwrap().title, "Draft Q1 roadmap");
    let cmds = m.update(
        Message::Mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            target_col_rect.x + 1,
            target_col_rect.y + 5,
        )),
        Instant::now(),
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::TransitionStatus {
            target: TaskStatus::InProgress,
            ..
        })
    )));
}

#[test]
fn random_mouse_events_do_not_panic_on_any_screen_or_layout() {
    let kinds = [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::ScrollDown,
        MouseEventKind::ScrollUp,
        MouseEventKind::Moved,
    ];
    for screen_key in ['1', '2', '3', '4', '5'] {
        for layout_presses in 0..3 {
            let mut m = fixture("dusk");
            press(&mut m, key(screen_key));
            for _ in 0..layout_presses {
                press(&mut m, key('w'));
            }
            let _ = render_buf(&m, 80, 24);
            for (i, kind) in kinds.iter().enumerate() {
                for (x, y) in [
                    (0, 0),
                    (79, 23),
                    (40, 12),
                    (u16::MAX, u16::MAX),
                    (10 + i as u16, 5),
                ] {
                    m.update(Message::Mouse(mouse(*kind, x, y)), Instant::now());
                }
            }
            let _ = render_buf(&m, 80, 24);
        }
    }
}

#[test]
fn inbox_outside_triage_only_exposes_t_from_the_triage_table() {
    let mut m = inbox("dusk", 120, 40);
    // With the rail focused, triage-only keys (`#`, `n`) must not act on the inbox list.
    m.focus = muster_tui::FocusPane::Rail;
    for k in ['#', 'n', 't', 's'] {
        let cmds = press(&mut m, key(k));
        assert!(
            !cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))),
            "`{k}` leaked a mutation outside triage"
        );
    }
    press(&mut m, key('T'));
    assert!(m.triage_active(), "T still enters triage from any pane");
}
