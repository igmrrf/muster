//! `insta` snapshots: Focus mode at `80x24`, `120x40`, `200x60` x Dark (`dusk`) /
//! Light on the default `rail` preset, plus paused / overtime / complete states, the
//! timer-aware quit prompt, and the weekly time report overlay.

use std::collections::HashMap;
use std::time::Instant;

use jiff::Timestamp;
use jiff::civil::date;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DisplayId, MusterConfig, Priority, Task, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource,
    Workspace, WorkspaceKind,
};
use muster_store::{FocusKind, FocusSession, TimeBucket, TimeReport};
use muster_tui::focus::TimeReportState;
use muster_tui::{ColorCapability, Model, Overlay, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-12-15T09:12:00Z.
const REF: i64 = 1_797_325_920;

fn ts(offset_secs: i64) -> Timestamp {
    Timestamp::from_second(REF + offset_secs).unwrap()
}

fn fixture(theme: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(ts(0));
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();

    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts(0)).unwrap();
    let mut t1 = Task::new(
        DisplayId::new(12).unwrap(),
        "Write the focus spec",
        ws.id,
        ts(0),
    )
    .unwrap();
    t1.status = TaskStatus::InProgress;
    t1.priority = Priority::High;
    t1.estimate_min = Some(45);
    let mut t2 = Task::new(
        DisplayId::new(13).unwrap(),
        "Review webhook PR",
        ws.id,
        ts(0),
    )
    .unwrap();
    t2.status = TaskStatus::Todo;

    let mut tracked = HashMap::new();
    tracked.insert(t1.id, 20 * 60);
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1.clone(), t2],
        running_timer: Some(TimeEntry {
            id: TimeEntryId::new(),
            task_id: t1.id,
            start: ts(-630),
            end: None,
            source: TimeEntrySource::Focus,
            note: None,
        }),
        focus_session: Some(FocusSession {
            id: "01JFOCUSSESSION000000000000".to_owned(),
            task_id: t1.id,
            kind: FocusKind::Work,
            planned_secs: 25 * 60,
            cycle_index: 1,
            started_at: ts(-630),
            segment_start: Some(ts(-630)),
            accumulated_secs: 0,
            ended_at: None,
            completed: false,
        }),
        tracked_secs: tracked,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.screen = Screen::Tasks;
    model.time.focus_mode = true;
    model.toasts.clear();
    model
}

fn render_buf(model: &Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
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

macro_rules! focus_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let m = fixture($theme);
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("Write the focus spec"));
            assert!(out.contains("RUNNING"));
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

focus_snap!(focus_running_80x24_dusk, "dusk", 80, 24);
focus_snap!(focus_running_80x24_light, "light", 80, 24);
focus_snap!(focus_running_120x40_dusk, "dusk", 120, 40);
focus_snap!(focus_running_120x40_light, "light", 120, 40);
focus_snap!(focus_running_200x60_dusk, "dusk", 200, 60);
focus_snap!(focus_running_200x60_light, "light", 200, 60);

#[test]
fn focus_paused_120x40_dusk() {
    let mut m = fixture("dusk");
    if let Some(s) = &mut m.time.focus_session {
        s.segment_start = None;
        s.accumulated_secs = 600;
    }
    m.running_timer = None;
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("PAUSED"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn focus_overtime_80x24_dusk() {
    let mut m = fixture("dusk");
    if let Some(s) = &mut m.time.focus_session {
        s.segment_start = Some(ts(-26 * 60 - 15));
    }
    let out = render_buf(&m, 80, 24);
    assert!(out.contains("TIME UP"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn focus_complete_120x40_light() {
    let mut m = fixture("light");
    let mut last = m.time.focus_session.take().unwrap();
    last.segment_start = None;
    last.accumulated_secs = 25 * 60;
    last.ended_at = Some(ts(0));
    last.completed = true;
    m.time.focus_last = Some(last);
    m.running_timer = None;
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("Session complete - logged 25m"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

macro_rules! quit_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme);
            m.overlay = Overlay::QuitPrompt;
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("[y] Quit (keep timer running)"));
            assert!(out.contains("[s] Stop timer & quit"));
            assert!(out.contains("[Esc] Cancel"));
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

quit_snap!(quit_prompt_timer_80x24_dusk, "dusk", 80, 24);
quit_snap!(quit_prompt_timer_80x24_light, "light", 80, 24);
quit_snap!(quit_prompt_timer_120x40_dusk, "dusk", 120, 40);
quit_snap!(quit_prompt_timer_120x40_light, "light", 120, 40);
quit_snap!(quit_prompt_timer_200x60_dusk, "dusk", 200, 60);
quit_snap!(quit_prompt_timer_200x60_light, "light", 200, 60);

/// Quit prompt over the normal Tasks screen (timer running, focus view closed).
#[test]
fn quit_prompt_timer_tasks_screen_120x40_dusk() {
    let mut m = fixture("dusk");
    m.time.focus_mode = false;
    m.overlay = Overlay::QuitPrompt;
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("A focus session is running"));
    assert!(
        out.contains("30m/~45m"),
        "planned vs actual on the task row"
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

fn report_fixture(theme: &str) -> Model {
    let mut m = fixture(theme);
    m.time.focus_mode = false;
    let b = |label: &str, mins: i64| TimeBucket {
        label: label.to_owned(),
        secs: mins * 60,
    };
    m.overlay = Overlay::TimeReport(Box::new(TimeReportState {
        week_start: date(2026, 12, 14),
        report: Some(TimeReport {
            from: ts(0),
            to: ts(7 * 86_400),
            total_secs: 610 * 60,
            by_workspace: vec![b("Acme Corp", 450), b("Personal", 160)],
            by_project: vec![
                b("Acme Corp / Payments API", 300),
                b("Acme Corp / (no project)", 150),
                b("Personal / Home Admin", 160),
            ],
            by_category: vec![b("Technical", 380), b("Meetings", 150), b("Admin", 80)],
            entries: Vec::new(),
        }),
    }));
    m
}

#[test]
fn time_report_120x40_dusk() {
    let out = render_buf(&report_fixture("dusk"), 120, 40);
    assert!(out.contains("Total 10h10m"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn time_report_80x24_light() {
    let out = render_buf(&report_fixture("light"), 80, 24);
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn b18_focus_footer_break_and_next() {
    let mut m = fixture("dusk");
    let work_out = render_buf(&m, 120, 40);
    assert!(work_out.contains("b break"), "work footer:\n{work_out}");
    assert!(work_out.contains("n next"), "work footer:\n{work_out}");

    for kind in [FocusKind::ShortBreak, FocusKind::LongBreak] {
        m.time.focus_session.as_mut().unwrap().kind = kind;
        let brk_out = render_buf(&m, 120, 40);
        assert!(
            !brk_out.contains("b break"),
            "{kind:?}: b break should be hidden:\n{brk_out}"
        );
        assert!(
            brk_out.contains("n focus"),
            "{kind:?}: n focus should be listed:\n{brk_out}"
        );
    }
}
