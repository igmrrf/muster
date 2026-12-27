//! Planner Proposal mode (`P` / `j` `k` / `x` / `w` / `enter` / `esc` / `r`), `S`, atomic
//! accept + undo through the real DB worker against a temp SQLite file (verified with direct
//! SQL queries), and `insta` snapshots for Day, Week and the Unplaced drawer.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_core::config::{IconSet, UiPreset};
use muster_core::timeblock::local_ts;
use muster_core::{
    AuditActor, DisplayId, Energy, Event, EventId, EventStatus, EventTransparency, MusterConfig,
    Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{DEFAULT_WORKSPACE_SLUG, NewTask, Store, TasksRepo, WorkspacesRepo};
use muster_tui::calendar_state::{CalendarData, CalendarView};
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, FocusPane, Message, Model,
    ProposalSpanMode, Screen, StoreSnapshot, ToastLevel, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const MON: Date = date(2026, 12, 14);

fn tz() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    local_ts(d, Time::constant(h, m, 0, 0), &tz()).unwrap()
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn press(model: &mut Model, k: KeyEvent) -> Vec<EffectCmd> {
    model.update(Message::Key(k), Instant::now())
}

fn event(ws: &Workspace, title: &str, s: Timestamp, e: Timestamp) -> Event {
    let id = EventId::new();
    Event {
        id,
        workspace_id: ws.id,
        calendar_id: "local".to_owned(),
        provider_id: id.to_string(),
        etag: None,
        title: title.to_owned(),
        start: s,
        end: e,
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: s,
        visible: true,
    }
}

fn base_model(theme: &str, icons: IconSet, now: Timestamp) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(now);
    model.calendar.tz = tz();
    model.clock_label = "Mon 14 Dec 08:30".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());
    model
}

fn mk(n: u64, title: &str, ws: &Workspace, status: TaskStatus, urgency: f64) -> Task {
    let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, at(MON, 7, 0)).unwrap();
    t.status = status;
    t.urgency = urgency;
    t.position = n as f64 * 1000.0;
    t
}

/// Worked example 1 (Mon 14 Dec) plus one oversized task for the Unplaced drawer.
fn day_fixture(theme: &str, icons: IconSet) -> Model {
    let mut m = base_model(theme, icons, at(MON, 8, 30));
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, at(MON, 7, 0)).unwrap();
    let mut t1 = mk(1, "Fix webhook retry", &acme, TaskStatus::Todo, 20.0);
    t1.due_at = Some(at(MON, 14, 0));
    t1.due_has_time = true;
    t1.estimate_min = Some(45);
    t1.energy = Some(Energy::High);
    let mut t2 = mk(2, "Write Q1 roadmap draft", &acme, TaskStatus::Next, 15.0);
    t2.estimate_min = Some(90);
    t2.energy = Some(Energy::Medium);
    let mut t3 = mk(3, "Triage Sentry alerts", &acme, TaskStatus::Todo, 12.0);
    t3.scheduled_for = Some(MON);
    t3.energy = Some(Energy::Low);
    let mut t4 = mk(4, "Review PR #482", &acme, TaskStatus::Next, 10.0);
    t4.estimate_min = Some(25);
    t4.energy = Some(Energy::High);
    let mut t5 = mk(5, "Rewrite ledger", &acme, TaskStatus::Next, 9.0);
    t5.estimate_min = Some(240);
    let events = vec![
        event(&acme, "Standup", at(MON, 9, 0), at(MON, 9, 30)),
        event(&acme, "1:1 with lead", at(MON, 11, 0), at(MON, 11, 30)),
        event(&acme, "Architecture sync", at(MON, 14, 0), at(MON, 15, 0)),
    ];
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![acme],
        tasks: vec![t1, t2, t3, t4, t5],
        calendar: CalendarData {
            events,
            time_entries: Vec::new(),
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.screen = Screen::Today;
    m
}

/// Worked example 2 (meeting-heavy overflow) for the Unplaced drawer snapshot.
fn overflow_fixture(theme: &str) -> Model {
    let day = date(2026, 12, 15);
    let mut m = base_model(theme, IconSet::Unicode, at(day, 8, 30));
    m.clock_label = "Tue 15 Dec 08:30".to_owned();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, at(day, 7, 0)).unwrap();
    let mut t1 = mk(
        1,
        "Refactor payout state machine",
        &acme,
        TaskStatus::Todo,
        20.0,
    );
    t1.due_at = Some(at(day, 23, 0));
    t1.estimate_min = Some(120);
    t1.energy = Some(Energy::High);
    let mut t2 = mk(2, "Approve Q4 invoice", &acme, TaskStatus::Todo, 19.0);
    t2.due_at = Some(at(day, 23, 0));
    t2.estimate_min = Some(15);
    t2.energy = Some(Energy::Low);
    let mut t3 = mk(3, "Patch KYB timeout bug", &acme, TaskStatus::Next, 15.0);
    t3.estimate_min = Some(60);
    t3.energy = Some(Energy::High);
    let mut t4 = mk(4, "Update API changelog", &acme, TaskStatus::Next, 10.0);
    t4.estimate_min = Some(30);
    t4.energy = Some(Energy::Low);
    let events = vec![
        event(&acme, "Sprint planning", at(day, 9, 0), at(day, 10, 30)),
        event(&acme, "Customer workshop", at(day, 12, 0), at(day, 13, 30)),
        event(&acme, "Incident postmortem", at(day, 14, 0), at(day, 16, 0)),
        event(&acme, "Hiring debrief", at(day, 16, 40), at(day, 18, 0)),
    ];
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![acme],
        tasks: vec![t1, t2, t3, t4],
        calendar: CalendarData {
            events,
            time_entries: Vec::new(),
            ..CalendarData::default()
        },
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.screen = Screen::Today;
    m
}

fn render(model: &Model, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| view::render(f, model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < h {
            out.push('\n');
        }
    }
    out
}

fn has_db(cmds: &[EffectCmd]) -> bool {
    cmds.iter().any(|c| matches!(c, EffectCmd::Db(_)))
}

fn last_toast(m: &Model) -> String {
    m.toasts
        .last()
        .map(|t| t.message.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Proposal mode state machine (pure model)
// ---------------------------------------------------------------------------

#[test]
fn p_on_today_enters_proposal_with_ghosts_and_reasoned_unplaced() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    let cmds = press(&mut m, key('P'));
    assert!(!has_db(&cmds), "P never writes");
    let st = m.planner.proposal.as_ref().expect("proposal mode");
    assert_eq!(st.mode, ProposalSpanMode::Day);
    let titles: Vec<&str> = st
        .proposal
        .blocks
        .iter()
        .map(|b| b.title.as_str())
        .collect();
    assert_eq!(
        titles,
        vec![
            "Fix webhook retry",
            "Review PR #482",
            "Write Q1 roadmap draft",
            "Triage Sentry alerts"
        ]
    );
    assert_eq!(st.proposal.unplaced.len(), 1);
    assert_eq!(
        st.proposal.unplaced[0].reason.to_string(),
        "needs 4h; max slot 2h50m"
    );
    let out = render(&m, 120, 40);
    assert!(out.contains("PROPOSAL"), "{out}");
    assert!(out.contains("Unplaced (1)"), "{out}");
    assert!(
        out.contains("09:40-10:25 Fix webhook retry 45m high"),
        "{out}"
    );
    assert!(out.contains("~30m?"), "{out}");
}

#[test]
fn j_k_x_reject_selected_ghost_without_writing() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    press(&mut m, key('P'));
    press(&mut m, key('j'));
    assert_eq!(m.planner.proposal.as_ref().unwrap().selected, 1);
    let cmds = press(&mut m, key('x'));
    assert!(!has_db(&cmds));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.proposal.blocks.len(), 3);
    assert!(
        st.proposal
            .blocks
            .iter()
            .all(|b| b.title != "Review PR #482")
    );
    assert_eq!(st.rejected.len(), 1);
    assert!(last_toast(&m).contains("Rejected #4"));
    press(&mut m, key('k'));
    assert_eq!(m.planner.proposal.as_ref().unwrap().selected, 0);
}

#[test]
fn w_toggles_day_and_week_keeping_rejections() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    press(&mut m, key('P'));
    press(&mut m, key('x')); // reject "Fix webhook retry"
    press(&mut m, key('w'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.mode, ProposalSpanMode::Week);
    assert_eq!((st.span.start, st.span.days), (MON, 7));
    assert!(
        st.proposal
            .blocks
            .iter()
            .all(|b| b.title != "Fix webhook retry")
    );
    assert!(render(&m, 120, 40).contains("Proposal · Week"));
    press(&mut m, key('w'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.mode, ProposalSpanMode::Day);
    assert!(
        st.proposal
            .blocks
            .iter()
            .all(|b| b.title != "Fix webhook retry")
    );
}

#[test]
fn esc_discards_and_writes_nothing() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    press(&mut m, key('P'));
    let cmds = press(&mut m, code(KeyCode::Esc));
    assert!(!has_db(&cmds));
    assert!(m.planner.proposal.is_none());
    assert!(last_toast(&m).contains("nothing written"));
    assert!(m.tasks.iter().all(|t| t.start_at.is_none()));
}

#[test]
fn enter_emits_one_atomic_apply_request_and_r_requests_an_ai_reroll() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    press(&mut m, key('P'));
    // `r` only loads data for the AI re-roll: it never writes.
    let cmds = press(&mut m, key('r'));
    assert!(matches!(
        cmds.as_slice(),
        [EffectCmd::Db(DbRequest::AiInteractive(
            muster_tui::ai_interactive_ui::InteractiveDbOp::Load { .. }
        ))]
    ));
    assert!(m.proposal_active());
    m.interactive.loading = None;
    let cmds = press(&mut m, code(KeyCode::Enter));
    let reqs: Vec<_> = cmds
        .iter()
        .filter_map(|c| match c {
            EffectCmd::Db(DbRequest::ApplyProposal {
                blocks, summary, ..
            }) => Some((blocks.len(), summary.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        reqs,
        vec![(
            4,
            format!("Planned 4 blocks (3h10m){}", muster_tui::UNDO_HINT)
        )]
    );
    assert!(!m.proposal_active());
}

#[test]
fn empty_pool_shows_nothing_to_plan_and_past_day_is_refused() {
    let mut m = base_model("dusk", IconSet::Unicode, at(MON, 8, 30));
    m.screen = Screen::Today;
    press(&mut m, key('P'));
    assert!(!m.proposal_active());
    assert_eq!(last_toast(&m), "Nothing to plan");
    assert_eq!(m.toasts.last().unwrap().level, ToastLevel::Info);

    let mut m = day_fixture("dusk", IconSet::Unicode);
    press(&mut m, key('['));
    press(&mut m, key('P'));
    assert!(!m.proposal_active());
    assert!(last_toast(&m).contains("past day"));
}

#[test]
fn p_on_calendar_plans_the_current_period() {
    let mut m = day_fixture("dusk", IconSet::Unicode);
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    press(&mut m, key('P'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.mode, ProposalSpanMode::Week);
    assert_eq!(st.span.days, 7);
    press(&mut m, code(KeyCode::Esc));
    m.calendar.view = CalendarView::ThreeDay;
    press(&mut m, key('P'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.mode, ProposalSpanMode::ThreeDay);
    assert_eq!(st.span.days, 3);
    assert!(render(&m, 80, 24).contains("PROPOSAL"));
}

#[test]
fn ascii_icons_render_only_ascii_in_proposal_mode() {
    let mut m = day_fixture("dusk", IconSet::Ascii);
    press(&mut m, key('P'));
    for (w, h) in [(80, 24), (120, 40), (200, 60)] {
        let out = render(&m, w, h);
        assert!(out.is_ascii(), "{w}x{h}\n{out}");
    }
    press(&mut m, key('w'));
    assert!(render(&m, 120, 40).is_ascii());
}

// ---------------------------------------------------------------------------
// Accept + undo and `S` through the real DB worker (temp SQLite file)
// ---------------------------------------------------------------------------

struct TempDb(PathBuf);

impl TempDb {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("muster-t21-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.join("muster.db"))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn blocked_rows(path: &PathBuf) -> Vec<(String, String, String)> {
    let store = Store::open_unmigrated(path).unwrap();
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT title, start_at, end_at FROM tasks WHERE start_at IS NOT NULL ORDER BY start_at;",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn drain(model: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req);
            if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                if let DbResponse::Error(e) = &resp {
                    panic!("db error: {e}");
                }
                let follow = model.update(Message::Db(resp), Instant::now());
                drain(model, db, follow);
            }
        }
    }
}

#[test]
fn accept_writes_atomically_undo_removes_all_and_s_bypasses_cap() {
    let tmp = TempDb::new("accept");
    {
        let mut store = Store::open(&tmp.0).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
            .unwrap()
            .unwrap()
            .id;
        store
            .batch(AuditActor::User, at(MON, 7, 0), |b| {
                for (title, est) in [("Alpha", 45), ("Beta", 30), ("Gamma", 60)] {
                    let mut input = NewTask::new(title, ws);
                    input.status = TaskStatus::Next;
                    input.estimate_min = Some(est);
                    TasksRepo::create(b, input)?;
                }
                Ok(())
            })
            .unwrap();
    }
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    // Personal workspace: Mon 18:30-21:30, 2h focus cap.
    let mut m = base_model("dusk", IconSet::Unicode, at(MON, 8, 30));
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    m.screen = Screen::Today;

    press(&mut m, key('P'));
    let st = m.planner.proposal.as_ref().unwrap();
    let titles: Vec<&str> = st
        .proposal
        .blocks
        .iter()
        .map(|b| b.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Alpha", "Beta"]);
    assert_eq!(
        st.proposal.unplaced[0].reason.to_string(),
        "cap reached: @personal 2h limit"
    );

    // esc writes nothing (verified in SQLite).
    let cmds = press(&mut m, code(KeyCode::Esc));
    drain(&mut m, &db, cmds);
    assert!(blocked_rows(&tmp.0).is_empty());

    // P -> enter writes both blocks in one batch.
    press(&mut m, key('P'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    let rows = blocked_rows(&tmp.0);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "Alpha");
    assert!(
        rows[0].1.starts_with("2026-12-14T23:30"),
        "18:30 NY = 23:30Z: {rows:?}"
    );
    assert_eq!(m.undo_stack.len(), 1);

    // S on Gamma: next free slot after the accepted blocks, even though the cap is reached.
    m.focus = FocusPane::Primary;
    let idx = m
        .today_flat_tasks()
        .iter()
        .position(|t| t.title == "Gamma")
        .unwrap();
    m.selected_index = idx;
    let cmds = press(&mut m, key('S'));
    drain(&mut m, &db, cmds);
    let rows = blocked_rows(&tmp.0);
    assert_eq!(rows.len(), 3);
    let gamma = rows.iter().find(|r| r.0 == "Gamma").unwrap();
    assert!(
        gamma.1.starts_with("2026-12-15T00:45"),
        "19:45 NY: {gamma:?}"
    );
    assert!(gamma.2.starts_with("2026-12-15T01:45"), "{gamma:?}");

    // u removes Gamma's block, u again removes the whole proposal.
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert_eq!(blocked_rows(&tmp.0).len(), 2);
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert!(blocked_rows(&tmp.0).is_empty());
    assert!(m.tasks.iter().all(|t| t.start_at.is_none()));
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Snapshots (Day, Week, Unplaced drawer) x 80x24 / 120x40 / 200x60 x dusk / light
// ---------------------------------------------------------------------------

fn proposal_day(theme: &str) -> Model {
    let mut m = day_fixture(theme, IconSet::Unicode);
    press(&mut m, key('P'));
    m.toasts.clear();
    m
}

fn proposal_week(theme: &str) -> Model {
    let mut m = day_fixture(theme, IconSet::Unicode);
    press(&mut m, key('P'));
    press(&mut m, key('w'));
    m.toasts.clear();
    m
}

fn proposal_unplaced(theme: &str) -> Model {
    let mut m = overflow_fixture(theme);
    press(&mut m, key('P'));
    m.toasts.clear();
    m
}

macro_rules! snaps {
    ($($name:ident => $build:expr, $w:literal, $h:literal;)+) => {
        $(
            #[test]
            fn $name() {
                let m = $build;
                insta::assert_snapshot!(muster_tui::snapshot::styled(render(&m, $w, $h)));
            }
        )+
    };
}

snaps! {
    t21_proposal_day_80x24_dusk => proposal_day("dusk"), 80, 24;
    t21_proposal_day_80x24_light => proposal_day("light"), 80, 24;
    t21_proposal_day_120x40_dusk => proposal_day("dusk"), 120, 40;
    t21_proposal_day_120x40_light => proposal_day("light"), 120, 40;
    t21_proposal_day_200x60_dusk => proposal_day("dusk"), 200, 60;
    t21_proposal_day_200x60_light => proposal_day("light"), 200, 60;

    t21_proposal_week_80x24_dusk => proposal_week("dusk"), 80, 24;
    t21_proposal_week_80x24_light => proposal_week("light"), 80, 24;
    t21_proposal_week_120x40_dusk => proposal_week("dusk"), 120, 40;
    t21_proposal_week_120x40_light => proposal_week("light"), 120, 40;
    t21_proposal_week_200x60_dusk => proposal_week("dusk"), 200, 60;
    t21_proposal_week_200x60_light => proposal_week("light"), 200, 60;

    t21_proposal_unplaced_80x24_dusk => proposal_unplaced("dusk"), 80, 24;
    t21_proposal_unplaced_80x24_light => proposal_unplaced("light"), 80, 24;
    t21_proposal_unplaced_120x40_dusk => proposal_unplaced("dusk"), 120, 40;
    t21_proposal_unplaced_120x40_light => proposal_unplaced("light"), 120, 40;
    t21_proposal_unplaced_200x60_dusk => proposal_unplaced("dusk"), 200, 60;
    t21_proposal_unplaced_200x60_light => proposal_unplaced("light"), 200, 60;
}

// ---------------------------------------------------------------------------
// Polish regressions
// ---------------------------------------------------------------------------

/// Personal workspace (Mon 18:30-21:30, 2h cap): Alpha 45m, Beta 30m, Gamma 60m.
fn cap_fixture() -> Model {
    let mut m = base_model("dusk", IconSet::Unicode, at(MON, 8, 30));
    let personal = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        at(MON, 7, 0),
    )
    .unwrap();
    let mut a = mk(1, "Alpha", &personal, TaskStatus::Next, 30.0);
    a.estimate_min = Some(45);
    let mut b = mk(2, "Beta", &personal, TaskStatus::Next, 20.0);
    b.estimate_min = Some(30);
    let mut g = mk(3, "Gamma", &personal, TaskStatus::Next, 10.0);
    g.estimate_min = Some(60);
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal],
        tasks: vec![a, b, g],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.screen = Screen::Today;
    m
}

/// `x` re-plans the freed time, so a task blocked by the cap can take it.
#[test]
fn p42_x_replans_the_freed_time() {
    let mut m = cap_fixture();
    press(&mut m, key('P'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert_eq!(st.proposal.unplaced.len(), 1, "Gamma: cap reached");
    assert_eq!(st.proposal.blocks[0].title, "Alpha");
    let cmds = press(&mut m, key('x'));
    assert!(!has_db(&cmds));
    let st = m.planner.proposal.as_ref().unwrap();
    let titles: Vec<&str> = st
        .proposal
        .blocks
        .iter()
        .map(|b| b.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Beta", "Gamma"], "freed cap re-planned");
    assert!(
        st.proposal.unplaced.is_empty(),
        "{:?}",
        st.proposal.unplaced
    );
    assert!(st.rejected.len() == 1);
    assert!(st.selected < st.proposal.blocks.len());
}

/// `S` on a task whose open prerequisite has no block warns (the block is still written).
#[test]
fn p43_s_warns_when_an_open_prerequisite_is_unscheduled() {
    let mut m = cap_fixture();
    let alpha = m.tasks.iter().find(|t| t.title == "Alpha").unwrap().id;
    let beta = m.tasks.iter_mut().find(|t| t.title == "Beta").unwrap();
    beta.depends_on = vec![alpha];
    m.focus = FocusPane::Primary;
    let idx = m
        .today_flat_tasks()
        .iter()
        .position(|t| t.title == "Beta")
        .unwrap();
    m.selected_index = idx;
    let cmds = press(&mut m, key('S'));
    assert!(has_db(&cmds), "the block is still written");
    // The warning rides on the result toast (the mutation summary), so it is not replaced.
    let summary = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Db(DbRequest::SetTimeBlock { summary, .. }) => Some(summary.clone()),
            _ => None,
        })
        .expect("SetTimeBlock");
    assert!(
        summary.ends_with(&format!(" - needs #1 first{}", muster_tui::UNDO_HINT)),
        "{summary}"
    );
    // The whole result toast, `u undo` included, fits an 80-column terminal.
    m.push_toast(ToastLevel::Success, summary, Instant::now());
    let out = render(&m, 80, 24);
    assert!(
        out.contains("needs #1 first - u undo"),
        "toast cut at 80 cols\n{out}"
    );
}

/// A toast never covers the Proposal mode bar (its key hints stay readable).
#[test]
fn p46_toast_sits_above_the_proposal_bar() {
    for (w, h) in [(120u16, 40u16), (80, 24), (200, 60)] {
        let mut m = day_fixture("dusk", IconSet::Unicode);
        press(&mut m, key('P'));
        press(&mut m, key('x'));
        assert!(!m.toasts.is_empty());
        let bar_of = |out: &str| {
            out.lines()
                .find(|l| l.contains(" PROPOSAL "))
                .map(str::to_owned)
                .unwrap_or_else(|| panic!("{w}x{h}: no bar\n{out}"))
        };
        let with_toast = render(&m, w, h);
        let mut quiet = m.clone();
        quiet.toasts.clear();
        let without = render(&quiet, w, h);
        assert_eq!(
            bar_of(&with_toast),
            bar_of(&without),
            "{w}x{h}: toast covers the bar\n{with_toast}"
        );
        assert!(
            with_toast.contains("Rejected #1"),
            "{w}x{h}: toast shown\n{with_toast}"
        );
    }
}

/// Snapshots: Proposal mode after `x` with its toast lifted above the mode bar.
fn proposal_after_reject(theme: &str) -> Model {
    let mut m = day_fixture(theme, IconSet::Unicode);
    press(&mut m, key('P'));
    press(&mut m, key('x'));
    m
}

snaps! {
    p46_proposal_toast_80x24_dusk => proposal_after_reject("dusk"), 80, 24;
    p46_proposal_toast_80x24_light => proposal_after_reject("light"), 80, 24;
    p46_proposal_toast_120x40_dusk => proposal_after_reject("dusk"), 120, 40;
    p46_proposal_toast_120x40_light => proposal_after_reject("light"), 120, 40;
    p46_proposal_toast_200x60_dusk => proposal_after_reject("dusk"), 200, 60;
    p46_proposal_toast_200x60_light => proposal_after_reject("light"), 200, 60;
}

#[test]
fn b18_proposal_footer_keeps_jk_and_r_with_toast() {
    for (w, h) in [(120u16, 40u16), (80, 24), (200, 60)] {
        let m = proposal_after_reject("dusk");
        let out = render(&m, w, h);
        assert!(
            out.lines().any(|l| l.contains(" PROPOSAL ")),
            "{w}x{h}: no bar\n{out}"
        );
        // The Proposal keys are in the one bottom hint line, which the toast never covers.
        let hints = out
            .lines()
            .rev()
            .find(|l| l.contains("help"))
            .unwrap_or_else(|| panic!("{w}x{h}: no hint line\n{out}"));
        assert!(hints.contains("j/k"), "{w}x{h}: missing j/k: {hints}");
        assert!(hints.contains("enter accept"), "{w}x{h}: {hints}");
        if w >= 120 {
            assert!(hints.contains("r AI"), "{w}x{h}: missing r: {hints}");
        }
    }
}
