//! Ticket 06 `insta` snapshots (`80x24`, `120x40`, `200x60` x Dark/Light on `rail`)
//! for Tasks, Projects, Detail, and Quick-add modal, plus 100% ASCII verification (AC4).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    Category, CategoryId, DEFAULT_STEP, DisplayId, ExternalRef, MusterConfig, Priority, Project,
    ProjectId, Tag, TagId, Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_tui::{
    ColorCapability, DetailState, FocusPane, GroupBy, Message, Model, Overlay, Screen,
    StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

/// Deterministic fixture with workspaces, projects, categories, tags, tasks, subtasks, and deps.
fn rich_fixture(preset: UiPreset, theme: &str, icons: IconSet) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;

    let now_inst = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now_inst);
    // Fixed timestamp: 2026-12-15T09:12:00Z
    let ref_ts = Timestamp::from_second(1_797_325_920).unwrap();
    model.reference_now = Some(ref_ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();

    let personal = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        ref_ts,
    )
    .unwrap();
    let mut acme =
        Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ref_ts).unwrap();
    acme.color = Some("#38bdf8".to_owned());

    let proj_api = Project {
        id: ProjectId::new(),
        workspace_id: acme.id,
        name: "Payments API".to_owned(),
        slug: "payments-api".to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: ref_ts,
        updated_at: ref_ts,
    };
    let proj_home = Project {
        id: ProjectId::new(),
        workspace_id: personal.id,
        name: "Home Admin".to_owned(),
        slug: "home-admin".to_owned(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP * 2.0,
        created_at: ref_ts,
        updated_at: ref_ts,
    };

    let cat_tech = Category {
        id: CategoryId::new(),
        name: "Technical".to_owned(),
        color: None,
        icon: None,
        position: DEFAULT_STEP,
    };
    let tag_backend = Tag {
        id: TagId::new(),
        name: "backend".to_owned(),
        color: None,
    };
    let tag_review = Tag {
        id: TagId::new(),
        name: "review".to_owned(),
        color: None,
    };

    let mut t1 = Task::new(
        DisplayId::new(1).unwrap(),
        "Ship webhook retry backoff",
        acme.id,
        ref_ts,
    )
    .unwrap();
    t1.status = TaskStatus::InProgress;
    t1.priority = Priority::High;
    t1.project_id = Some(proj_api.id);
    t1.category_id = Some(cat_tech.id);
    t1.tags = vec![tag_backend.id, tag_review.id];
    t1.due_at = Some(Timestamp::from_second(ref_ts.as_second() + 7_200).unwrap());
    t1.estimate_min = Some(45);
    t1.description = "# Goal\n- Exponential backoff\n- Dead-letter queue".to_owned();
    t1.external_ref = Some(ExternalRef {
        provider: "github".to_owned(),
        account_id: None,
        id: "acme/api#482".to_owned(),
        url: Some("https://github.com/acme/api/pull/482".to_owned()),
        synced_at: None,
        remote_status: None,
        remote_mapped: None,
        assigned_to_me: true,
    });
    t1.urgency = 15.4;
    t1.position = 1024.0;

    let mut t2 = Task::new(
        DisplayId::new(2).unwrap(),
        "Deploy database migration",
        acme.id,
        ref_ts,
    )
    .unwrap();
    t2.status = TaskStatus::Todo;
    t2.priority = Priority::Urgent;
    t2.project_id = Some(proj_api.id);
    t2.depends_on = vec![t1.id]; // derived blocked
    t2.due_at = Some(Timestamp::from_second(ref_ts.as_second() - 86_400).unwrap());
    t2.urgency = 12.1;
    t2.position = 2048.0;

    let mut t3 = Task::new(
        DisplayId::new(3).unwrap(),
        "Renew domain certificates",
        personal.id,
        ref_ts,
    )
    .unwrap();
    t3.status = TaskStatus::Done;
    t3.priority = Priority::Medium;
    t3.project_id = Some(proj_home.id);
    t3.position = 3072.0;

    let mut sub = Task::new(
        DisplayId::new(4).unwrap(),
        "Add unit tests for jitter",
        acme.id,
        ref_ts,
    )
    .unwrap();
    sub.status = TaskStatus::Todo;
    sub.parent_id = Some(t1.id);
    sub.project_id = Some(proj_api.id);
    sub.position = 4096.0;

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal, acme],
        projects: vec![proj_api, proj_home],
        categories: vec![cat_tech],
        tags: vec![tag_backend, tag_review],
        tasks: vec![t1, t2, t3, sub],
        running_timer: None,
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

// ---------------------------------------------------------------------------
// Tasks screen snapshots (80x24, 120x40, 200x60 x Dark/Light on rail)
// ---------------------------------------------------------------------------

#[test]
fn snapshot_tasks_80x24_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_tasks_80x24_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_tasks_120x40_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_tasks_120x40_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_tasks_200x60_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

#[test]
fn snapshot_tasks_200x60_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

// ---------------------------------------------------------------------------
// Projects screen snapshots (80x24, 120x40, 200x60 x Dark/Light on rail)
// ---------------------------------------------------------------------------

#[test]
fn snapshot_projects_80x24_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_projects_80x24_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_projects_120x40_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_projects_120x40_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_projects_200x60_dusk() {
    let mut m = rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

#[test]
fn snapshot_projects_200x60_light() {
    let mut m = rich_fixture(UiPreset::Rail, "light", IconSet::Unicode);
    m.screen = Screen::Projects;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

// ---------------------------------------------------------------------------
// Detail pane snapshots (80x24, 120x40, 200x60 x Dark/Light on rail)
// ---------------------------------------------------------------------------

fn with_detail_open(mut m: Model) -> Model {
    m.screen = Screen::Tasks;
    let first = m.ordered_visible_tasks()[0].clone();
    m.detail = Some(DetailState::for_task(&first));
    m.focus = FocusPane::Secondary;
    m
}

#[test]
fn snapshot_detail_80x24_dusk() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_detail_80x24_light() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_detail_120x40_dusk() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_detail_120x40_light() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_detail_200x60_dusk() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

#[test]
fn snapshot_detail_200x60_light() {
    let m = with_detail_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

// ---------------------------------------------------------------------------
// Quick-add modal snapshots (80x24, 120x40, 200x60 x Dark/Light on rail)
// ---------------------------------------------------------------------------

fn with_quick_add_open(mut m: Model) -> Model {
    let now = Instant::now();
    m.screen = Screen::Tasks;
    m.update(Message::Key(key('a')), now);
    for ch in "Audit webhook retries @acme +Payments #review #newtag !3 due:2026-12-20 ~45m".chars()
    {
        m.update(Message::Key(key(ch)), now);
    }
    m
}

#[test]
fn snapshot_quick_add_80x24_dusk() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_quick_add_80x24_light() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 80, 24)));
}

#[test]
fn snapshot_quick_add_120x40_dusk() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_quick_add_120x40_light() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 120, 40)));
}

#[test]
fn snapshot_quick_add_200x60_dusk() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "dusk", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

#[test]
fn snapshot_quick_add_200x60_light() {
    let m = with_quick_add_open(rich_fixture(UiPreset::Rail, "light", IconSet::Unicode));
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, 200, 60)));
}

// ---------------------------------------------------------------------------
// 100% ASCII verification across all new screens & modals
// ---------------------------------------------------------------------------

#[test]
fn ascii_mode_zero_non_ascii_across_tasks_projects_detail_and_modals() {
    let now = Instant::now();
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        // Tasks (grouped + ungrouped)
        let mut m = rich_fixture(preset, "dusk", IconSet::Ascii);
        m.screen = Screen::Tasks;
        assert!(render_buf(&m, 120, 40).is_ascii());
        m.group_by = GroupBy::Status;
        assert!(render_buf(&m, 120, 40).is_ascii());
        assert!(render_buf(&m, 200, 60).is_ascii());

        // Projects
        m.screen = Screen::Projects;
        assert!(render_buf(&m, 120, 40).is_ascii());

        // Detail overlay & wide side-by-side
        let m_det = with_detail_open(rich_fixture(preset, "dusk", IconSet::Ascii));
        assert!(render_buf(&m_det, 120, 40).is_ascii());
        assert!(render_buf(&m_det, 200, 60).is_ascii());

        // Quick-add modal
        let m_qa = with_quick_add_open(rich_fixture(preset, "dusk", IconSet::Ascii));
        assert!(render_buf(&m_qa, 120, 40).is_ascii());

        // Urgency breakdown modal
        let mut m_urg = rich_fixture(preset, "dusk", IconSet::Ascii);
        m_urg.screen = Screen::Tasks;
        let tid = m_urg.ordered_visible_tasks()[0].id;
        m_urg.overlay = Overlay::UrgencyInfo(tid);
        assert!(render_buf(&m_urg, 120, 40).is_ascii());

        // Inline prompt modal
        let mut m_edit = rich_fixture(preset, "dusk", IconSet::Ascii);
        m_edit.screen = Screen::Tasks;
        m_edit.update(Message::Key(key('e')), now);
        assert!(render_buf(&m_edit, 120, 40).is_ascii());
    }
}
