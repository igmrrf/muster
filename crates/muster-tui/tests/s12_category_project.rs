//! Category and project editing with confirm-to-create: `c` and the detail Category row create
//! an unknown category after a y / n step; the detail Project row takes a bare project name in
//! the task's workspace, creates an unknown one after confirming, and clears on blank; the
//! Workspace row keeps the move prompt. Headless `Model` + real `DbWorker` on a temp SQLite
//! file, plus `insta` snapshots of the confirm prompt (80x24, 120x40 x dusk / light).

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    Category, CategoryId, DEFAULT_STEP, DisplayId, MusterConfig, Project, ProjectId, Task,
    TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{CategoriesRepo, ProjectsRepo, Store, TaskFilter, TasksRepo, WorkspacesRepo};
use muster_tui::detail::DetailField;
use muster_tui::tasks_state::InlinePromptKind;
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, StoreSnapshot, view,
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
    let cmds = model.update(Message::Key(ev), Instant::now());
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

/// Capture via bare quick-add (`A`), confirming any unknown-entity prompt.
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

fn task(path: &std::path::Path, title: &str) -> Task {
    let store = Store::open(path).unwrap();
    TasksRepo::list(store.connection(), &TaskFilter::default())
        .unwrap()
        .into_iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("no task {title}"))
}

fn categories(path: &std::path::Path) -> Vec<Category> {
    let store = Store::open(path).unwrap();
    CategoriesRepo::list(store.connection()).unwrap()
}

fn category_name(path: &std::path::Path, id: Option<CategoryId>) -> Option<String> {
    let id = id?;
    categories(path)
        .into_iter()
        .find(|c| c.id == id)
        .map(|c| c.name)
}

fn projects(path: &std::path::Path) -> Vec<Project> {
    let store = Store::open(path).unwrap();
    ProjectsRepo::list_all(store.connection(), true).unwrap()
}

fn sql_i64(path: &std::path::Path, sql: &str) -> i64 {
    let store = Store::open(path).unwrap();
    store
        .connection()
        .query_row(sql, [], |r| r.get::<_, i64>(0))
        .unwrap()
}

fn prompt_kind(model: &Model) -> Option<InlinePromptKind> {
    match &model.overlay {
        Overlay::InlinePrompt(p) => Some(p.kind.clone()),
        _ => None,
    }
}

/// Replace the open prompt's input with `text` and press Enter.
fn submit_prompt(model: &mut Model, db: &DbWorker, text: &str) -> Vec<EffectCmd> {
    let Overlay::InlinePrompt(prompt) = &mut model.overlay else {
        panic!("expected an inline prompt, got {:?}", model.overlay);
    };
    prompt.input.clear();
    type_str(model, db, text);
    send(model, db, code(KeyCode::Enter))
}

/// Select the Inbox row titled `title`.
fn select(model: &mut Model, db: &DbWorker, title: &str) {
    if model.detail.is_some() {
        model.detail = None;
        model.focus = muster_tui::FocusPane::Primary;
    }
    send(model, db, key('3'));
    for _ in 0..32 {
        if model.selected_task().is_some_and(|t| t.title == title) {
            return;
        }
        send(model, db, key('j'));
    }
    panic!("task {title} not found in the Inbox");
}

/// Open the detail pane on `title` and activate `field`.
fn open_detail_field(model: &mut Model, db: &DbWorker, title: &str, field: DetailField) {
    select(model, db, title);
    send(model, db, code(KeyCode::Enter));
    let idx = DetailField::ALL.iter().position(|f| *f == field).unwrap();
    model.detail.as_mut().expect("detail open").field_idx = idx;
    send(model, db, code(KeyCode::Enter));
}

fn toast_contains(model: &Model, needle: &str) -> bool {
    model.toasts.iter().any(|t| t.message.contains(needle))
}

fn render(model: &Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::render(f, model)).unwrap();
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

// ---------------------------------------------------------------------------
// `c` (A-AC1)
// ---------------------------------------------------------------------------

#[test]
fn c_unknown_category_confirms_then_creates_assigns_and_undoes() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Buy stamps");
    let before = categories(&path).len();
    select(&mut model, &db, "Buy stamps");

    send(&mut model, &db, key('c'));
    let cmds = submit_prompt(&mut model, &db, "Post Office");
    assert!(
        !cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))),
        "nothing written before confirming: {cmds:?}"
    );
    assert!(
        matches!(
            prompt_kind(&model),
            Some(InlinePromptKind::ConfirmCreateCategory { ref name, .. }) if name == "Post Office"
        ),
        "{:?}",
        model.overlay
    );
    assert!(render(&model, 120, 40).contains("Create category 'Post Office'?"));
    assert_eq!(categories(&path).len(), before, "not created yet");

    send(&mut model, &db, key('y'));
    assert!(matches!(model.overlay, Overlay::None));
    let t = task(&path, "Buy stamps");
    assert_eq!(
        category_name(&path, t.category_id).as_deref(),
        Some("Post Office")
    );
    assert_eq!(categories(&path).len(), before + 1);
    assert!(toast_contains(&model, "Created category ^Post Office"));
    assert_eq!(
        sql_i64(
            &path,
            "SELECT count(*) FROM audit_log WHERE entity_type = 'category' AND field = '__create__'"
        ),
        1,
        "create is audited"
    );

    // One undo removes the category and the assignment together.
    send(&mut model, &db, key('u'));
    assert_eq!(categories(&path).len(), before);
    assert_eq!(task(&path, "Buy stamps").category_id, None);
}

#[test]
fn c_cancel_with_n_or_esc_creates_nothing_and_keeps_the_task() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Water plants ^Health");
    let before = categories(&path).len();
    let original = task(&path, "Water plants").category_id;
    assert!(original.is_some());
    select(&mut model, &db, "Water plants");

    for cancel in [key('n'), code(KeyCode::Esc)] {
        send(&mut model, &db, key('c'));
        submit_prompt(&mut model, &db, "Garden");
        assert!(matches!(
            prompt_kind(&model),
            Some(InlinePromptKind::ConfirmCreateCategory { .. })
        ));
        // Unrelated keys are ignored while confirming.
        send(&mut model, &db, key('x'));
        assert!(prompt_kind(&model).is_some());
        let cmds = send(&mut model, &db, cancel);
        assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
        assert!(matches!(model.overlay, Overlay::None));
        assert!(toast_contains(&model, "nothing created"));
        assert_eq!(categories(&path).len(), before);
        assert_eq!(task(&path, "Water plants").category_id, original);
    }
}

#[test]
fn c_known_name_in_any_case_assigns_without_prompt_and_blank_clears() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Read paper");
    let before = categories(&path).len();
    select(&mut model, &db, "Read paper");

    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "rEsEaRcH");
    assert!(matches!(model.overlay, Overlay::None), "no confirm step");
    assert_eq!(
        category_name(&path, task(&path, "Read paper").category_id).as_deref(),
        Some("Research")
    );
    assert_eq!(categories(&path).len(), before, "no duplicate");

    // `^name` (the quick-add sigil) works too.
    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "^admin");
    assert_eq!(
        category_name(&path, task(&path, "Read paper").category_id).as_deref(),
        Some("Admin")
    );

    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "");
    assert_eq!(task(&path, "Read paper").category_id, None, "blank clears");
}

#[test]
fn c_suggestion_uses_the_existing_category() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Sync notes");
    let before = categories(&path).len();
    select(&mut model, &db, "Sync notes");
    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "Meetngs");
    assert!(matches!(
        prompt_kind(&model),
        Some(InlinePromptKind::ConfirmCreateCategory { suggestion: Some(ref s), .. }) if s == "Meetings"
    ));
    assert!(render(&model, 120, 40).contains("[s] use ^Meetings"));
    send(&mut model, &db, key('s'));
    assert_eq!(
        category_name(&path, task(&path, "Sync notes").category_id).as_deref(),
        Some("Meetings")
    );
    assert_eq!(categories(&path).len(), before);
}

#[test]
fn c_multi_select_creates_once_and_assigns_every_target() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Pack bags");
    capture(&mut model, &db, "Book train");
    select(&mut model, &db, "Pack bags");
    let a = task(&path, "Pack bags").id;
    let b = task(&path, "Book train").id;
    model.visual_mode = true;
    model.visual_selected.insert(a);
    model.visual_selected.insert(b);

    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "Travel");
    send(&mut model, &db, code(KeyCode::Enter));
    let travel: Vec<Category> = categories(&path)
        .into_iter()
        .filter(|c| c.name == "Travel")
        .collect();
    assert_eq!(travel.len(), 1);
    assert_eq!(task(&path, "Pack bags").category_id, Some(travel[0].id));
    assert_eq!(task(&path, "Book train").category_id, Some(travel[0].id));

    // Known name for both: no prompt, no duplicate.
    model.visual_mode = true;
    model.visual_selected.insert(a);
    model.visual_selected.insert(b);
    send(&mut model, &db, key('c'));
    submit_prompt(&mut model, &db, "travel");
    assert!(matches!(model.overlay, Overlay::None));
    assert_eq!(
        categories(&path)
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case("travel"))
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------
// Detail Category row (A-AC2)
// ---------------------------------------------------------------------------

#[test]
fn detail_category_row_creates_after_confirm_and_clears_on_blank() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Fix bike");
    open_detail_field(&mut model, &db, "Fix bike", DetailField::Category);
    assert_eq!(prompt_kind(&model), Some(InlinePromptKind::SetCategory));
    submit_prompt(&mut model, &db, "Repairs");
    assert!(matches!(
        prompt_kind(&model),
        Some(InlinePromptKind::ConfirmCreateCategory { .. })
    ));
    send(&mut model, &db, key('n'));
    assert!(!categories(&path).iter().any(|c| c.name == "Repairs"));
    assert_eq!(task(&path, "Fix bike").category_id, None);

    open_detail_field(&mut model, &db, "Fix bike", DetailField::Category);
    submit_prompt(&mut model, &db, "Repairs");
    send(&mut model, &db, key('y'));
    assert_eq!(
        category_name(&path, task(&path, "Fix bike").category_id).as_deref(),
        Some("Repairs")
    );
    // The detail pane shows it.
    assert!(render(&model, 120, 40).contains("Category:  ^Repairs"));

    open_detail_field(&mut model, &db, "Fix bike", DetailField::Category);
    submit_prompt(&mut model, &db, "TECHNICAL");
    assert_eq!(
        category_name(&path, task(&path, "Fix bike").category_id).as_deref(),
        Some("Technical")
    );
    open_detail_field(&mut model, &db, "Fix bike", DetailField::Category);
    submit_prompt(&mut model, &db, "");
    assert_eq!(task(&path, "Fix bike").category_id, None);
}

// ---------------------------------------------------------------------------
// Detail Project / Workspace rows (A-AC3, A-AC4)
// ---------------------------------------------------------------------------

#[test]
fn project_line_shows_dash_only_without_a_project() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "No project here");
    capture(&mut model, &db, "Has one +garden");
    select(&mut model, &db, "No project here");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(render(&model, 120, 40).contains("Project:   -"));
    assert_eq!(task(&path, "No project here").project_id, None);
    send(&mut model, &db, code(KeyCode::Esc));
    select(&mut model, &db, "Has one");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(render(&model, 120, 40).contains("Project:   +garden"));
}

#[test]
fn detail_project_row_bare_name_create_confirm_and_blank_clear() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Seed project +Kitchen");
    capture(&mut model, &db, "Paint shelf");
    let personal = task(&path, "Paint shelf").workspace_id;

    // Prefill is empty without a project; the hint explains the row.
    open_detail_field(&mut model, &db, "Paint shelf", DetailField::Project);
    let Overlay::InlinePrompt(p) = &model.overlay else {
        panic!("{:?}", model.overlay)
    };
    assert_eq!(p.kind, InlinePromptKind::SetProject);
    assert_eq!(p.input, "");
    assert!(p.hint.contains("blank to clear"));

    // Bare existing name (any case) assigns it in the task's workspace, no prompt.
    submit_prompt(&mut model, &db, "kitchen");
    assert!(matches!(model.overlay, Overlay::None));
    let kitchen = projects(&path)
        .into_iter()
        .find(|p| p.name == "Kitchen")
        .unwrap();
    assert_eq!(task(&path, "Paint shelf").project_id, Some(kitchen.id));

    // Prefilled with the current project next time.
    open_detail_field(&mut model, &db, "Paint shelf", DetailField::Project);
    let Overlay::InlinePrompt(p) = &model.overlay else {
        panic!("{:?}", model.overlay)
    };
    assert_eq!(p.input, "Kitchen");

    // Unknown name: confirm, `n` creates nothing.
    submit_prompt(&mut model, &db, "Home Office");
    assert!(matches!(
        prompt_kind(&model),
        Some(InlinePromptKind::ConfirmCreateProject { ref name, workspace_id, .. })
            if name == "Home Office" && workspace_id == personal
    ));
    assert!(render(&model, 120, 40).contains("Create project 'Home Office' in @personal?"));
    send(&mut model, &db, key('n'));
    assert!(!projects(&path).iter().any(|p| p.name == "Home Office"));
    assert_eq!(task(&path, "Paint shelf").project_id, Some(kitchen.id));

    // `y` creates it in the task's workspace with a quick-add style slug, and assigns it.
    open_detail_field(&mut model, &db, "Paint shelf", DetailField::Project);
    submit_prompt(&mut model, &db, "Home Office");
    send(&mut model, &db, key('y'));
    let office = projects(&path)
        .into_iter()
        .find(|p| p.name == "Home Office")
        .expect("created");
    assert_eq!(office.workspace_id, personal);
    assert_eq!(office.slug, "home-office");
    assert_eq!(task(&path, "Paint shelf").project_id, Some(office.id));
    assert!(render(&model, 120, 40).contains("Project:   +Home Office"));

    // Slug works as a name too; blank clears and keeps the workspace.
    open_detail_field(&mut model, &db, "Paint shelf", DetailField::Project);
    submit_prompt(&mut model, &db, "kitchen");
    assert_eq!(task(&path, "Paint shelf").project_id, Some(kitchen.id));
    open_detail_field(&mut model, &db, "Paint shelf", DetailField::Project);
    submit_prompt(&mut model, &db, "");
    let t = task(&path, "Paint shelf");
    assert_eq!(t.project_id, None);
    assert_eq!(t.workspace_id, personal);

    // Undo restores the previous project.
    send(&mut model, &db, code(KeyCode::Esc));
    send(&mut model, &db, key('u'));
    assert_eq!(task(&path, "Paint shelf").project_id, Some(kitchen.id));
}

#[test]
fn detail_project_row_at_workspace_plus_project_moves_and_creates_there() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Acme seed @acme +billing");
    capture(&mut model, &db, "Draft invoice");
    let acme = {
        let store = Store::open(&path).unwrap();
        WorkspacesRepo::get_by_slug(store.connection(), "acme")
            .unwrap()
            .unwrap()
            .id
    };

    // Existing project in another workspace via `@ws +proj`.
    open_detail_field(&mut model, &db, "Draft invoice", DetailField::Project);
    submit_prompt(&mut model, &db, "@acme +billing");
    let t = task(&path, "Draft invoice");
    assert_eq!(t.workspace_id, acme);
    let billing = projects(&path)
        .into_iter()
        .find(|p| p.slug == "billing")
        .unwrap();
    assert_eq!(t.project_id, Some(billing.id));

    // Unknown project after `@ws`: created in that workspace after confirming.
    open_detail_field(&mut model, &db, "Draft invoice", DetailField::Project);
    submit_prompt(&mut model, &db, "@acme +payroll");
    send(&mut model, &db, key('y'));
    let payroll = projects(&path)
        .into_iter()
        .find(|p| p.slug == "payroll")
        .unwrap();
    assert_eq!(payroll.workspace_id, acme);
    assert_eq!(task(&path, "Draft invoice").project_id, Some(payroll.id));

    // Unknown workspace: refused, nothing created, nothing changed.
    let ws_before = sql_i64(&path, "SELECT count(*) FROM workspaces");
    open_detail_field(&mut model, &db, "Draft invoice", DetailField::Project);
    let cmds = submit_prompt(&mut model, &db, "@nowhere +x");
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
    assert!(toast_contains(&model, "Unknown workspace: @nowhere"));
    assert_eq!(sql_i64(&path, "SELECT count(*) FROM workspaces"), ws_before);
    assert_eq!(task(&path, "Draft invoice").project_id, Some(payroll.id));
}

#[test]
fn workspace_row_keeps_the_move_prompt_and_never_creates() {
    let (_dir, path, mut model, db) = boot();
    capture(&mut model, &db, "Acme seed @acme");
    capture(&mut model, &db, "Call client");
    let acme = task(&path, "Acme seed").workspace_id;

    open_detail_field(&mut model, &db, "Call client", DetailField::Workspace);
    assert_eq!(
        prompt_kind(&model),
        Some(InlinePromptKind::MoveWorkspaceProject)
    );
    // A bare token on the Workspace row is a workspace.
    submit_prompt(&mut model, &db, "acme");
    assert_eq!(task(&path, "Call client").workspace_id, acme);

    let ws_before = sql_i64(&path, "SELECT count(*) FROM workspaces");
    let proj_before = projects(&path).len();
    open_detail_field(&mut model, &db, "Call client", DetailField::Workspace);
    submit_prompt(&mut model, &db, "brandnew");
    assert!(toast_contains(&model, "Unknown workspace: @brandnew"));
    assert!(matches!(model.overlay, Overlay::None), "no create prompt");
    assert_eq!(sql_i64(&path, "SELECT count(*) FROM workspaces"), ws_before);

    // Unknown `+project` on the Workspace row is still refused (no create there).
    open_detail_field(&mut model, &db, "Call client", DetailField::Workspace);
    submit_prompt(&mut model, &db, "@acme +ghost");
    assert!(toast_contains(&model, "Unknown project: +ghost"));
    assert!(matches!(model.overlay, Overlay::None));
    assert_eq!(projects(&path).len(), proj_before);
    assert_eq!(task(&path, "Call client").workspace_id, acme);
}

// ---------------------------------------------------------------------------
// Snapshots of the confirm prompt (A-AC6)
// ---------------------------------------------------------------------------

fn fixture(theme: &str, w: u16, h: u16) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    // 2026-12-15T09:12:00Z
    let ts = Timestamp::from_second(1_797_325_920).unwrap();
    model.reference_now = Some(ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let kitchen = Project {
        id: ProjectId::new(),
        workspace_id: personal.id,
        name: "Kitchen".to_owned(),
        slug: "kitchen".to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: ts,
        updated_at: ts,
    };
    let cats: Vec<Category> = ["Meetings", "Admin"]
        .iter()
        .enumerate()
        .map(|(i, n)| Category {
            id: CategoryId::new(),
            name: (*n).to_owned(),
            color: None,
            icon: None,
            position: (i + 1) as f64 * DEFAULT_STEP,
        })
        .collect();
    let personal_id = personal.id;
    let mk = |n: u64, title: &str| {
        let mut t = Task::new(DisplayId::new(n).unwrap(), title, personal_id, ts).unwrap();
        t.status = TaskStatus::Inbox;
        t.position = n as f64 * DEFAULT_STEP;
        t
    };
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal],
        projects: vec![kitchen],
        categories: cats,
        tasks: vec![mk(1, "Sync notes"), mk(2, "Paint shelf")],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.update(Message::Resize(w, h), Instant::now());
    model.update(Message::Key(key('3')), Instant::now());
    model.toasts.clear();
    model
}

fn type_model(model: &mut Model, text: &str) {
    for c in text.chars() {
        model.update(Message::Key(key(c)), Instant::now());
    }
}

/// `c` on "Sync notes", typed "Meetngs": the confirm step with a suggestion.
fn category_confirm(theme: &str, w: u16, h: u16) -> Model {
    let mut m = fixture(theme, w, h);
    m.update(Message::Key(key('c')), Instant::now());
    type_model(&mut m, "Meetngs");
    m.update(Message::Key(code(KeyCode::Enter)), Instant::now());
    assert!(matches!(
        m.overlay,
        Overlay::InlinePrompt(ref p) if p.kind.is_confirm_create()
    ));
    m
}

/// Detail Project row on "Paint shelf", typed "Home Office": the confirm step, no suggestion.
fn project_confirm(theme: &str, w: u16, h: u16) -> Model {
    let mut m = fixture(theme, w, h);
    m.update(Message::Key(key('j')), Instant::now());
    m.update(Message::Key(code(KeyCode::Enter)), Instant::now());
    let idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Project)
        .unwrap();
    m.detail.as_mut().unwrap().field_idx = idx;
    m.update(Message::Key(code(KeyCode::Enter)), Instant::now());
    type_model(&mut m, "Home Office");
    m.update(Message::Key(code(KeyCode::Enter)), Instant::now());
    assert!(matches!(
        m.overlay,
        Overlay::InlinePrompt(ref p) if p.kind.is_confirm_create()
    ));
    m
}

macro_rules! snapshots {
    ($($name:ident => $builder:ident, $theme:literal, $w:literal, $h:literal;)*) => {
        $(
            #[test]
            fn $name() {
                let m = $builder($theme, $w, $h);
                insta::assert_snapshot!(muster_tui::snapshot::styled(render(&m, $w, $h)));
            }
        )*
    };
}

snapshots! {
    category_confirm_80x24_dusk => category_confirm, "dusk", 80, 24;
    category_confirm_80x24_light => category_confirm, "light", 80, 24;
    category_confirm_120x40_dusk => category_confirm, "dusk", 120, 40;
    category_confirm_120x40_light => category_confirm, "light", 120, 40;
    project_confirm_80x24_dusk => project_confirm, "dusk", 80, 24;
    project_confirm_80x24_light => project_confirm, "light", 80, 24;
    project_confirm_120x40_dusk => project_confirm, "dusk", 120, 40;
    project_confirm_120x40_light => project_confirm, "light", 120, 40;
}
