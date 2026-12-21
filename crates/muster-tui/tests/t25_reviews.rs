//! The Review screen (`7` / `gr`) with the Shutdown and Weekly review wizards, driven through
//! `Model::update` with the real DB worker on a temp SQLite file. The AI worker is never
//! started: summary jobs are sent to a wiremock server by the test and the streamed deltas are
//! fed back as `AiEvent`s.
//!
//! - `gr` picker, `grs` / `grw`, `7`, palette entries; `R` keeps sync / refresh.
//! - Every wizard mutation (done, tomorrow, defer, someday, delete with confirmation, keep,
//!   time add, follow up / reopen / archive) and its `u` / `ctrl-r` round trip.
//! - Summary steps go through `Model::summary_open`: SSE streaming, `esc` cancel (nothing
//!   cached), cache hit with zero requests, template with zero requests when AI is
//!   unconfigured or the context is `ai = false`, and excluded workspaces absent from the body.
//! - `insta` snapshots of the picker and every step at 80x24 / 120x40 / 200x60 x dusk / light
//!   on the `rail` preset.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::config::{AiProviderConfig, IconSet, UiPreset};
use muster_core::{
    AuditActor, Context, DEFAULT_STEP, Interval, MusterConfig, Project, ProjectId, TaskId,
    TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, Workspace, WorkspaceKind,
};
use muster_store::{
    AiRepo, AiSummariesRepo, DEFAULT_WORKSPACE_SLUG, NewLocalEvent, NewTask, ProjectsRepo, Store,
    TasksRepo, TimeBlocksRepo, TimeEntriesRepo, WorkspacesRepo,
};
use muster_tui::ai_summary_ui::OverlayBody;
use muster_tui::ai_worker::AiEvent;
use muster_tui::review::db::{ReviewDbOp, load};
use muster_tui::review::{CapturedSummary, ReviewKind, Wizard};
use muster_tui::{
    Action, ColorCapability, DbRequest, DbResponse, DbWorker, DispatchContext, DispatchOutcome,
    EffectCmd, KeyScope, Message, Model, Overlay, Screen, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const TODAY: Date = date(2026, 12, 17);
const TOMORROW: Date = date(2026, 12, 18);

fn tz() -> TimeZone {
    TimeZone::UTC
}

fn at(d: Date, h: i8, m: i8) -> Timestamp {
    tz().to_ambiguous_timestamp(d.at(h, m, 0, 0))
        .compatible()
        .unwrap()
}

/// Thursday 2026-12-17 12:00 UTC (the same local date in UTC-12..UTC+11, so the mutation
/// helpers that use the system zone agree with the review data in tests).
fn now_ts() -> Timestamp {
    at(TODAY, 12, 0)
}

fn days_before(n: i64) -> Timestamp {
    now_ts()
        .checked_sub(SignedDuration::from_hours(24 * n))
        .unwrap()
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn press(m: &mut Model, k: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(k), Instant::now())
}

fn config(theme: &str, ai: bool) -> MusterConfig {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    if ai {
        cfg.config.ai.provider = "fixture".into();
        cfg.config.ai.providers.insert(
            "fixture".into(),
            AiProviderConfig {
                kind: Some("openai_compat".into()),
                base_url: Some("http://127.0.0.1:9/v1".into()),
                auth: Some("none".into()),
                default_model: Some("fx-model".into()),
                ..Default::default()
            },
        );
    }
    cfg
}

fn base_model(theme: &str, ai: bool) -> Model {
    let mut m = Model::new(
        config(theme, ai),
        None,
        ColorCapability::TrueColor,
        Instant::now(),
    );
    m.reference_now = Some(now_ts());
    m.calendar.tz = tz();
    m.clock_label = "Thu 17 Dec 12:00".to_owned();
    m.sync_status = "local".to_owned();
    m.last_rollover_date = Some(m.today_date());
    m
}

// ---------------------------------------------------------------------------
// Temp SQLite + real DB worker
// ---------------------------------------------------------------------------

struct TempDb(PathBuf);

impl TempDb {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        // A counter keeps parallel tests with the same tag apart.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "muster-t25-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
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

fn project(ws: muster_core::WorkspaceId, name: &str) -> Project {
    Project {
        id: ProjectId::new(),
        workspace_id: ws,
        name: name.to_owned(),
        slug: name.to_lowercase(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: days_before(60),
        updated_at: days_before(60),
    }
}

fn add(store: &mut Store, when: Timestamp, input: NewTask) -> TaskId {
    store
        .batch(AuditActor::User, when, |b| TasksRepo::create(b, input))
        .unwrap()
        .0
        .id
}

fn task(title: &str, ws: muster_core::WorkspaceId, status: TaskStatus) -> NewTask {
    let mut t = NewTask::new(title, ws);
    t.status = status;
    t
}

/// Personal (`ai = true` default, consent granted for `fixture`) and Acme (company,
/// `ai = false`) with today / overdue / rolled / waiting / someday / inbox / project tasks,
/// two time entries today, and events today and tomorrow.
fn seed(path: &PathBuf) {
    let mut s = Store::open(path).unwrap();
    let p = WorkspacesRepo::get_by_slug(s.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let acme_ws = Workspace::new(
        "Acme",
        "acme",
        WorkspaceKind::Company,
        None,
        days_before(60),
    )
    .unwrap();
    let acme = acme_ws.id;
    let garden = project(p, "Garden");
    let taxes = project(p, "Taxes");
    s.batch(AuditActor::User, days_before(60), |b| {
        WorkspacesRepo::create(b, &acme_ws)?;
        ProjectsRepo::create(b, &garden)?;
        ProjectsRepo::create(b, &taxes)?;
        Ok(())
    })
    .unwrap();

    let old = days_before(5);
    let mut t = task("Write report", p, TaskStatus::Todo);
    t.scheduled_for = Some(TODAY);
    let report = add(&mut s, old, t);
    let mut t = task("Pay invoice", p, TaskStatus::Next);
    t.due_at = Some(at(TODAY, 17, 0));
    t.due_has_time = true;
    t.urgency = 5.0;
    add(&mut s, old, t);
    let mut t = task("Call plumber", p, TaskStatus::Todo);
    t.due_at = Some(at(date(2026, 12, 16), 14, 0));
    t.due_has_time = true;
    t.urgency = 7.0;
    add(&mut s, old, t);
    let mut t = task("Clean garage", p, TaskStatus::Todo);
    t.scheduled_for = Some(TODAY);
    t.rollover_count = 4;
    add(&mut s, old, t);
    let mut t = task("Learn piano", p, TaskStatus::Todo);
    t.scheduled_for = Some(TODAY);
    t.rollover_count = 3;
    add(&mut s, old, t);
    let mut t = task("ACME-SECRET roadmap", acme, TaskStatus::Todo);
    t.scheduled_for = Some(TODAY);
    add(&mut s, old, t);
    let mut t = task("Reply to landlord", p, TaskStatus::Waiting);
    t.waiting_on = Some("landlord".into());
    add(&mut s, days_before(9), t);
    add(
        &mut s,
        days_before(40),
        task("Old someday idea", p, TaskStatus::Someday),
    );
    add(&mut s, old, task("Buy stamps", p, TaskStatus::Inbox));
    add(&mut s, old, task("Book dentist", p, TaskStatus::Inbox));
    let mut t = task("Prep slides", p, TaskStatus::Todo);
    t.due_at = Some(at(TOMORROW, 10, 0));
    t.due_has_time = true;
    add(&mut s, old, t);
    let mut t = task("Prune roses", p, TaskStatus::Next);
    t.project_id = Some(garden.id);
    add(&mut s, old, t);
    let mut t = task("Collect receipts", p, TaskStatus::Todo);
    t.project_id = Some(taxes.id);
    add(&mut s, old, t);
    let shipped = add(&mut s, old, task("Ship newsletter", p, TaskStatus::Todo));
    s.batch(AuditActor::User, at(TODAY, 11, 0), |b| {
        TasksRepo::transition_status(b, shipped, TaskStatus::Done)
    })
    .unwrap();
    let watered = add(&mut s, old, task("Water plants", p, TaskStatus::Todo));
    s.batch(AuditActor::User, at(date(2026, 12, 16), 18, 0), |b| {
        TasksRepo::transition_status(b, watered, TaskStatus::Done)
    })
    .unwrap();

    for (tid, start, mins, source) in [
        (report, at(TODAY, 9, 0), 45, TimeEntrySource::Focus),
        (shipped, at(TODAY, 10, 0), 30, TimeEntrySource::Manual),
    ] {
        let e = TimeEntry {
            id: TimeEntryId::new(),
            task_id: tid,
            start,
            end: Some(start.checked_add(SignedDuration::from_mins(mins)).unwrap()),
            source,
            note: None,
        };
        s.batch(AuditActor::User, now_ts(), |b| {
            TimeEntriesRepo::create(b, &e)
        })
        .unwrap();
    }
    s.batch(AuditActor::User, old, |b| {
        for (title, ws, start) in [
            ("Team standup", p, at(TOMORROW, 9, 30)),
            ("ACME board call", acme, at(TOMORROW, 14, 0)),
            ("Dentist", p, at(TODAY, 16, 0)),
        ] {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: title.into(),
                    block: Interval::new(
                        start,
                        start.checked_add(SignedDuration::from_mins(30)).unwrap(),
                    )
                    .unwrap(),
                    meet_url: None,
                },
            )?;
        }
        Ok(())
    })
    .unwrap();
    AiRepo::grant_consent(s.connection(), "fixture", &[p], days_before(5)).unwrap();
}

/// Send DB requests to the worker and feed answers back (skipping the 2 s data-version poll,
/// which only answers when something changed).
fn drain(m: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) -> Vec<EffectCmd> {
    let mut rest = Vec::new();
    for cmd in cmds {
        match cmd {
            EffectCmd::Db(DbRequest::CheckDataVersion(_)) => {}
            EffectCmd::Db(req) => {
                db.send(req);
                if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                    if let DbResponse::Error(e) = &resp {
                        panic!("db error: {e}");
                    }
                    let follow = m.update(Message::Db(resp), Instant::now());
                    rest.extend(drain(m, db, follow));
                }
            }
            other => rest.push(other),
        }
    }
    rest
}

/// Press a key and run every resulting DB round trip, then a tick (wizard reload).
fn step(m: &mut Model, db: &DbWorker, k: KeyEvent) -> Vec<EffectCmd> {
    let cmds = press(m, k);
    let mut rest = drain(m, db, cmds);
    rest.extend(settle(m, db));
    rest
}

fn settle(m: &mut Model, db: &DbWorker) -> Vec<EffectCmd> {
    let cmds = m.update(Message::Tick(Instant::now()), Instant::now());
    drain(m, db, cmds)
}

fn open_world(tag: &str, ai: bool) -> (TempDb, DbWorker, Model) {
    let tmp = TempDb::new(tag);
    seed(&tmp.0);
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    let mut m = base_model("dusk", ai);
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    settle(&mut m, &db);
    m.toasts.clear();
    (tmp, db, m)
}

fn read(path: &PathBuf, title: &str) -> muster_core::Task {
    let store = Store::open_unmigrated(path).unwrap();
    let conn = store.connection();
    let id: String = conn
        .query_row("SELECT id FROM tasks WHERE title = ?1", [title], |r| {
            r.get(0)
        })
        .unwrap();
    TasksRepo::get(conn, TaskId::parse(&id).unwrap())
        .unwrap()
        .unwrap()
}

fn wizard(m: &Model) -> &Wizard {
    m.review.wizard.as_ref().expect("wizard open")
}

fn shutdown_titles(m: &Model) -> Vec<String> {
    let w = wizard(m);
    let d = w.shutdown().expect("shutdown data");
    match w.step {
        0 => d.incomplete.iter().map(|t| t.title.clone()).collect(),
        1 => w.stale_rows().iter().map(|t| t.title.clone()).collect(),
        _ => Vec::new(),
    }
}

fn select(m: &mut Model, title: &str) {
    let idx = shutdown_titles(m)
        .iter()
        .position(|t| t == title)
        .unwrap_or_else(|| panic!("{title} not on step"));
    m.review.wizard.as_mut().unwrap().selected = idx;
}

fn has_ai_job(cmds: &[EffectCmd]) -> bool {
    cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_)))
}

fn copied(cmds: &[EffectCmd]) -> Option<String> {
    cmds.iter().find_map(|c| match c {
        EffectCmd::CopyOsc52(t) => Some(t.clone()),
        _ => None,
    })
}

fn render(m: &Model, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::render(f, m)).unwrap();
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

// ---------------------------------------------------------------------------
// Entry points: gr picker, grs, grw, 7, palette
// ---------------------------------------------------------------------------

#[test]
fn gr_picker_grs_grw_seven_and_palette_entries() {
    let mut m = base_model("dusk", false);
    press(&mut m, key('g'));
    press(&mut m, key('r'));
    assert_eq!(m.screen, Screen::Review);
    assert!(m.review.wizard.is_none(), "gr shows the picker");
    assert!(render(&m, 120, 40).contains("Pick a review"));

    // grs: the picker's `s` starts the Shutdown review and loads its data.
    let cmds = press(&mut m, key('s'));
    assert_eq!(wizard(&m).kind, ReviewKind::Shutdown);
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::Review(ReviewDbOp {
            kind: ReviewKind::Shutdown,
            ..
        }))
    )));

    // gr inside a wizard goes back to the picker; grw opens the Weekly review.
    press(&mut m, key('g'));
    press(&mut m, key('r'));
    assert!(m.review.wizard.is_none());
    press(&mut m, key('w'));
    assert_eq!(wizard(&m).kind, ReviewKind::Weekly);

    // `7` from elsewhere returns to the open wizard; esc closes it to the picker.
    press(&mut m, key('1'));
    assert_eq!(m.screen, Screen::Home);
    press(&mut m, key('7'));
    assert_eq!(m.screen, Screen::Review);
    assert_eq!(wizard(&m).kind, ReviewKind::Weekly);
    press(&mut m, code(KeyCode::Esc));
    assert!(m.review.wizard.is_none());
    // Picker j / enter.
    press(&mut m, key('j'));
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(wizard(&m).kind, ReviewKind::Weekly);

    // Palette entries.
    press(&mut m, key('1'));
    press(&mut m, ctrl('k'));
    let Overlay::CommandPalette(state) = &m.overlay else {
        panic!("palette open")
    };
    let labels: Vec<&str> = state.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"Shutdown review") && labels.contains(&"Weekly review"));
    for c in "Shutdown review".chars() {
        press(&mut m, key(c));
    }
    let Overlay::CommandPalette(state) = &m.overlay else {
        panic!("palette open")
    };
    assert_eq!(
        state.current_item().map(|i| i.label.as_str()),
        Some("Shutdown review")
    );
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Review);
    assert_eq!(wizard(&m).kind, ReviewKind::Shutdown);

    // Global keys keep working inside the wizard: `u` reaches undo, `R` stays sync/refresh.
    press(&mut m, key('u'));
    assert_eq!(
        m.toasts.last().map(|t| t.message.as_str()),
        Some("Nothing to undo")
    );
    let ctx = DispatchContext::default();
    assert_eq!(
        m.keymap.dispatch(ctx, None, key('R')),
        DispatchOutcome::Action(Action::RefreshNow, KeyScope::Global)
    );
    let g = m.keymap.which_key_entries(ctx, 'g');
    assert!(
        g.iter()
            .any(|e| e.action == Action::GoReview && e.description.contains("s shutdown"))
    );
}

// ---------------------------------------------------------------------------
// Shutdown wizard actions + undo / redo
// ---------------------------------------------------------------------------

#[test]
fn shutdown_step1_done_tomorrow_defer_someday_round_trip_with_undo_and_redo() {
    let (tmp, db, mut m) = open_world("s1", false);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    let titles: HashSet<String> = shutdown_titles(&m).into_iter().collect();
    let expected: HashSet<String> = [
        "Write report",
        "Pay invoice",
        "Call plumber",
        "ACME-SECRET roadmap",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        titles, expected,
        "stale rolled tasks are step 2, not step 1"
    );

    // x: done; u reverts, ctrl-r redoes, u reverts again.
    select(&mut m, "Write report");
    step(&mut m, &db, key('x'));
    assert_eq!(read(&tmp.0, "Write report").status, TaskStatus::Done);
    assert!(!shutdown_titles(&m).contains(&"Write report".to_owned()));
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "Write report").status, TaskStatus::Todo);
    assert!(shutdown_titles(&m).contains(&"Write report".to_owned()));
    step(&mut m, &db, ctrl('r'));
    assert_eq!(read(&tmp.0, "Write report").status, TaskStatus::Done);
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "Write report").status, TaskStatus::Todo);

    // >: scheduled tomorrow; a due date today moves to tomorrow (same time).
    let before = read(&tmp.0, "Pay invoice");
    select(&mut m, "Pay invoice");
    step(&mut m, &db, key('>'));
    let after = read(&tmp.0, "Pay invoice");
    let tomorrow = m.today_date().tomorrow().unwrap();
    assert_eq!(after.scheduled_for, Some(tomorrow));
    let local_due = muster_tui::tasks_state::ts_to_local_zoned(before.due_at.unwrap());
    if local_due.date() <= m.today_date() {
        assert_eq!(
            muster_tui::tasks_state::ts_to_local_zoned(after.due_at.unwrap()).date(),
            tomorrow
        );
        assert!(!shutdown_titles(&m).contains(&"Pay invoice".to_owned()));
    }
    step(&mut m, &db, key('u'));
    let undone = read(&tmp.0, "Pay invoice");
    assert_eq!(
        (undone.scheduled_for, undone.due_at),
        (before.scheduled_for, before.due_at)
    );

    // zt / zw / zm: defer (hidden until 09:00 that day); u reverts each.
    for (c, days) in [('t', 1), ('w', 7), ('m', 30)] {
        select(&mut m, "Call plumber");
        press(&mut m, key('z'));
        assert_eq!(wizard(&m).pending, Some('z'));
        step(&mut m, &db, key(c));
        let t = read(&tmp.0, "Call plumber");
        let until = muster_tui::tasks_state::ts_to_local_zoned(t.defer_until.expect("deferred"));
        assert_eq!(
            until.date(),
            muster_tui::tasks_state::shift_days(m.today_date(), days).unwrap()
        );
        assert!(!shutdown_titles(&m).contains(&"Call plumber".to_owned()));
        step(&mut m, &db, key('u'));
        assert_eq!(read(&tmp.0, "Call plumber").defer_until, None);
    }
    // zd: the custom snooze prompt for exactly this task.
    select(&mut m, "Call plumber");
    press(&mut m, key('z'));
    press(&mut m, key('d'));
    let Overlay::InlinePrompt(p) = &m.overlay else {
        panic!("custom defer prompt")
    };
    assert_eq!(p.target_ids, vec![read(&tmp.0, "Call plumber").id]);
    for c in "+3d".chars() {
        press(&mut m, key(c));
    }
    step(&mut m, &db, code(KeyCode::Enter));
    assert!(read(&tmp.0, "Call plumber").defer_until.is_some());
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "Call plumber").defer_until, None);

    // ss: someday; u reverts. `s` then another key cancels with no request.
    select(&mut m, "ACME-SECRET roadmap");
    press(&mut m, key('s'));
    let cmds = press(&mut m, key('q'));
    assert!(cmds.is_empty() && wizard(&m).pending.is_none());
    press(&mut m, key('s'));
    step(&mut m, &db, key('s'));
    assert_eq!(
        read(&tmp.0, "ACME-SECRET roadmap").status,
        TaskStatus::Someday
    );
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "ACME-SECRET roadmap").status, TaskStatus::Todo);
    assert_eq!(shutdown_titles(&m).len(), 4);
    db.send(DbRequest::Shutdown);
}

#[test]
fn shutdown_stale_step_defer_someday_delete_confirm_and_keep() {
    let (tmp, db, mut m) = open_world("s2", false);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n'));
    assert_eq!(wizard(&m).step, 1);
    assert_eq!(shutdown_titles(&m), ["Clean garage", "Learn piano"]);
    assert!(
        render(&m, 120, 40)
            .contains("Still relevant? [d] Defer  [s] Someday  [#] Delete  [→] Keep")
    );

    // d: defer a week.
    select(&mut m, "Clean garage");
    step(&mut m, &db, key('d'));
    assert!(read(&tmp.0, "Clean garage").defer_until.is_some());
    assert_eq!(shutdown_titles(&m), ["Learn piano"]);
    step(&mut m, &db, key('u'));
    assert_eq!(shutdown_titles(&m), ["Clean garage", "Learn piano"]);

    // s: someday.
    select(&mut m, "Learn piano");
    step(&mut m, &db, key('s'));
    assert_eq!(read(&tmp.0, "Learn piano").status, TaskStatus::Someday);
    assert_eq!(shutdown_titles(&m), ["Clean garage"], "someday parks it");
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "Learn piano").status, TaskStatus::Todo);

    // #: asks first; any key but y cancels with no request.
    select(&mut m, "Clean garage");
    let cmds = press(&mut m, key('#'));
    assert!(cmds.is_empty());
    assert!(wizard(&m).confirm_delete.is_some());
    assert!(render(&m, 120, 40).contains("y confirms"));
    let cmds = press(&mut m, key('n'));
    assert!(cmds.is_empty());
    assert_eq!(wizard(&m).step, 1, "the cancelling key is not also `next`");
    assert!(read(&tmp.0, "Clean garage").deleted_at.is_none());
    // # then y: soft delete (Trash); u restores.
    press(&mut m, key('#'));
    step(&mut m, &db, key('y'));
    assert!(read(&tmp.0, "Clean garage").deleted_at.is_some());
    assert_eq!(shutdown_titles(&m), ["Learn piano"]);
    step(&mut m, &db, key('u'));
    assert!(read(&tmp.0, "Clean garage").deleted_at.is_none());

    // →: keep for this review only; rollover_count unchanged, no DB write.
    select(&mut m, "Clean garage");
    let cmds = press(&mut m, code(KeyCode::Right));
    assert!(cmds.is_empty());
    assert_eq!(shutdown_titles(&m), ["Learn piano"]);
    assert_eq!(read(&tmp.0, "Clean garage").rollover_count, 4);
    db.send(DbRequest::Shutdown);
}

#[test]
fn shutdown_time_summary_template_and_tomorrow_planner() {
    let (tmp, db, mut m) = open_world("s3", false);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    let d = wizard(&m).shutdown().unwrap().clone();
    assert_eq!(d.tracked_secs, 75 * 60);
    assert_eq!(d.focus_secs, 45 * 60);
    let screen = render(&m, 120, 40);
    assert!(
        screen.contains("Tracked today 1h15m") && screen.contains("focus 45m"),
        "{screen}"
    );

    // a on an untracked row: log 30m; u removes it.
    let untracked = d
        .untracked
        .iter()
        .position(|t| t.title == "Call plumber")
        .unwrap();
    m.review.wizard.as_mut().unwrap().selected = d.entries.len() + untracked;
    press(&mut m, key('a'));
    let Overlay::InlinePrompt(p) = &m.overlay else {
        panic!("log time prompt")
    };
    assert_eq!(p.target_ids, vec![read(&tmp.0, "Call plumber").id]);
    for c in "30m follow-up".chars() {
        press(&mut m, key(c));
    }
    step(&mut m, &db, code(KeyCode::Enter));
    press(&mut m, code(KeyCode::Esc));
    settle(&mut m, &db);
    assert_eq!(wizard(&m).shutdown().unwrap().tracked_secs, 105 * 60);
    step(&mut m, &db, key('u'));
    assert_eq!(wizard(&m).shutdown().unwrap().tracked_secs, 75 * 60);
    // e on an entry row opens that task's time entries (adjust / delete there).
    m.review.wizard.as_mut().unwrap().selected = 0;
    let cmds = press(&mut m, key('e'));
    drain(&mut m, &db, cmds);
    assert!(
        matches!(&m.overlay, Overlay::TimeEntries(s) if s.task_id == d.entries[0].entry.task_id && s.loaded)
    );
    press(&mut m, code(KeyCode::Esc));

    // n: step 4 (daily summary); enter opens the template summary, zero requests.
    press(&mut m, key('n'));
    assert!(m.ai_summary.overlay.is_none());
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&rest));
    let overlay = m.ai_summary.overlay.as_ref().expect("summary overlay");
    assert!(matches!(overlay.body, OverlayBody::Template { .. }));
    assert!(overlay.label.contains("Template"), "{}", overlay.label);
    press(&mut m, code(KeyCode::Esc));
    let captured = wizard(&m)
        .summary
        .clone()
        .expect("summary kept on the step");
    assert!(captured.label.contains("AI not configured"));
    // Regression: step 4 summarises the day being shut down (today), not yesterday.
    // Today's completion is listed, yesterday's is not, and the tracked time is the same
    // total step 3 shows (1h15m). With the `standup` kind this would read "Done yesterday:
    // Water plants" and "Time tracked: 0m".
    assert!(
        captured.text.starts_with("Daily summary - 2026-12-17"),
        "{}",
        captured.text
    );
    assert!(captured.text.contains("Done today:"), "{}", captured.text);
    assert!(
        captured.text.contains("Ship newsletter"),
        "{}",
        captured.text
    );
    assert!(!captured.text.contains("Water plants"), "{}", captured.text);
    assert_eq!(d.tracked_secs, 75 * 60, "step 3 total");
    assert!(
        captured.text.contains(&format!(
            "Time tracked: {}",
            muster_ai::features::template::format_secs(d.tracked_secs)
        )),
        "step 3 and step 4 agree on today's time: {}",
        captured.text
    );
    assert!(render(&m, 120, 40).contains(&captured.text.lines().next().unwrap().to_owned()));
    let cmds = press(&mut m, key('y'));
    assert_eq!(copied(&cmds), Some(captured.text.clone()));
    // enter reopens (template again, still zero requests).
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(!has_ai_job(&drain(&mut m, &db, cmds)));
    press(&mut m, code(KeyCode::Esc));

    // n: tomorrow preview (events + due tasks), P opens the Planner on tomorrow.
    press(&mut m, key('n'));
    let d = wizard(&m).shutdown().unwrap();
    assert_eq!(
        d.tomorrow_events
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        ["Team standup", "ACME board call"]
    );
    assert_eq!(
        d.tomorrow_tasks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["Prep slides"]
    );
    press(&mut m, key('P'));
    assert_eq!(m.screen, Screen::Today);
    assert_eq!(m.calendar.today_date, Some(TOMORROW));
    assert!(m.proposal_active(), "planner proposal for tomorrow");
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, key('7'));
    assert_eq!(wizard(&m).step, 4);
    press(&mut m, key('n'));
    assert!(m.review.wizard.is_none(), "n on the last step finishes");
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message == "Shutdown review complete")
    );
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Weekly wizard
// ---------------------------------------------------------------------------

#[test]
fn weekly_inbox_waiting_someday_projects_stats_and_undo() {
    let (tmp, db, mut m) = open_world("w", false);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('w'));
    drain(&mut m, &db, cmds);
    let d = wizard(&m).weekly().unwrap().clone();
    assert_eq!(d.inbox_count, 2);
    assert!(render(&m, 120, 40).contains("2 untriaged item(s) in the Inbox"));
    // T: Triage on the Inbox screen; 7 comes back to the same step.
    press(&mut m, key('T'));
    assert_eq!(m.screen, Screen::Inbox);
    assert!(m.triage_active());
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, key('7'));
    assert_eq!(wizard(&m).step, 0);

    // Step 2: waiting (with age) and stale someday.
    press(&mut m, key('n'));
    assert_eq!(
        d.waiting
            .iter()
            .map(|a| (a.task.title.as_str(), a.days))
            .collect::<Vec<_>>(),
        [("Reply to landlord", 9)]
    );
    assert_eq!(d.stale_someday.len(), 1);
    let screen = render(&m, 120, 40);
    assert!(
        screen.contains("on landlord") && screen.contains("9d"),
        "{screen}"
    );
    // f / o / c / x on the waiting row, each undone.
    for (c, check) in [
        ('f', "follow"),
        ('o', "next"),
        ('c', "cancelled"),
        ('x', "done"),
    ] {
        m.review.wizard.as_mut().unwrap().selected = 0;
        step(&mut m, &db, key(c));
        let t = read(&tmp.0, "Reply to landlord");
        match check {
            "follow" => {
                assert_eq!(t.scheduled_for, Some(m.today_date()));
                assert_eq!(t.status, TaskStatus::Waiting);
            }
            "next" => assert_eq!(t.status, TaskStatus::Next),
            "cancelled" => assert_eq!(t.status, TaskStatus::Cancelled),
            _ => assert_eq!(t.status, TaskStatus::Done),
        }
        step(&mut m, &db, key('u'));
        let t = read(&tmp.0, "Reply to landlord");
        assert_eq!((t.status, t.scheduled_for), (TaskStatus::Waiting, None));
    }
    // o on the someday row reopens it.
    m.review.wizard.as_mut().unwrap().selected = 1;
    step(&mut m, &db, key('o'));
    assert_eq!(read(&tmp.0, "Old someday idea").status, TaskStatus::Next);
    step(&mut m, &db, key('u'));
    assert_eq!(read(&tmp.0, "Old someday idea").status, TaskStatus::Someday);

    // Step 3: project health flags Taxes (no next action), not Garden.
    press(&mut m, key('n'));
    let screen = render(&m, 120, 40);
    let taxes = screen.lines().find(|l| l.contains("Taxes")).unwrap();
    let garden = screen.lines().find(|l| l.contains("Garden")).unwrap();
    assert!(taxes.contains("no next action"), "{taxes}");
    assert!(!garden.contains("no next action"), "{garden}");
    let taxes_row = wizard(&m)
        .weekly()
        .unwrap()
        .projects
        .iter()
        .position(|p| p.project.name == "Taxes")
        .unwrap();
    m.review.wizard.as_mut().unwrap().selected = taxes_row;
    press(&mut m, code(KeyCode::Enter));
    assert_eq!(m.screen, Screen::Tasks);
    assert!(m.project_filter.is_some());
    press(&mut m, key('7'));

    // Step 4: stats (completed this week, streak, time by workspace).
    press(&mut m, key('n'));
    let s = &wizard(&m).weekly().unwrap().stats;
    assert_eq!(s.completed, 2);
    assert_eq!(s.streak_days, 2);
    assert_eq!(s.total_secs, 75 * 60);
    assert_eq!(s.by_workspace[0].label, "Personal");
    let screen = render(&m, 120, 40);
    assert!(screen.contains("streak 2 day(s)") && screen.contains("By category"));

    // Step 5: weekly summary template (AI unconfigured), zero requests, y copies.
    press(&mut m, key('n'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(!has_ai_job(&drain(&mut m, &db, cmds)));
    press(&mut m, code(KeyCode::Esc));
    let captured = wizard(&m).summary.clone().expect("weekly summary kept");
    let cmds = press(&mut m, key('y'));
    assert_eq!(copied(&cmds), Some(captured.text));
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Summary steps through `summary_open` + wiremock SSE
// ---------------------------------------------------------------------------

fn use_server(m: &mut Model, server: &wiremock::MockServer) {
    m.config
        .config
        .ai
        .providers
        .get_mut("fixture")
        .unwrap()
        .base_url = Some(format!("{}/v1", server.uri()));
}

const SSE: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Yesterday: shipped \"},\"finish_reason\":null}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"the newsletter.\\nToday: report.\"},\"finish_reason\":null}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":12}}\n\n\
data: [DONE]\n\n";

async fn mount_sse(server: &wiremock::MockServer) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE, "text/event-stream"))
        .mount(server)
        .await;
}

fn take_job(cmds: &[EffectCmd]) -> muster_tui::ai_worker::AiJob {
    cmds.iter()
        .find_map(|c| match c {
            EffectCmd::Ai(j) => Some(j.clone()),
            _ => None,
        })
        .expect("an AI job was queued")
}

/// Run `job` against the server, collecting the streamed deltas.
async fn run_job(
    job: &muster_tui::ai_worker::AiJob,
) -> (Result<muster_ai::wire::ChatResponse, String>, Vec<String>) {
    let transport = muster_ai::Transport::new().unwrap();
    let mut deltas: Vec<String> = Vec::new();
    let res = {
        let mut on = |d: &str| deltas.push(d.to_owned());
        muster_ai::session::run(&transport, &job.prepared, &mut on, &job.cancel).await
    };
    (res.map_err(|e| e.to_string()), deltas)
}

#[tokio::test]
async fn shutdown_summary_streams_copies_and_a_cache_hit_sends_nothing() {
    let server = wiremock::MockServer::start().await;
    mount_sse(&server).await;
    let (tmp, db, mut m) = open_world("ai-standup", true);
    use_server(&mut m, &server);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    let job = take_job(&rest);
    let (result, deltas) = run_job(&job).await;
    assert!(deltas.len() >= 2, "streamed in pieces: {deltas:?}");
    // Feed the stream: the overlay shows partial text, then the final reply.
    m.update(
        Message::Ai(AiEvent::Delta {
            job: job.job,
            text: deltas[0].clone(),
        }),
        Instant::now(),
    );
    match &m.ai_summary.overlay.as_ref().unwrap().body {
        OverlayBody::Streaming(t) => assert_eq!(t, "Yesterday: shipped "),
        other => panic!("streaming expected: {other:?}"),
    }
    for d in &deltas[1..] {
        m.update(
            Message::Ai(AiEvent::Delta {
                job: job.job,
                text: d.clone(),
            }),
            Instant::now(),
        );
    }
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job: job.job,
            result,
            cancelled: false,
        }),
        Instant::now(),
    );
    drain(&mut m, &db, cmds);
    assert!(matches!(
        m.ai_summary.overlay.as_ref().unwrap().body,
        OverlayBody::Ai { cached: false, .. }
    ));
    press(&mut m, code(KeyCode::Esc));
    let captured = wizard(&m).summary.clone().expect("AI summary kept");
    assert!(captured.text.contains("Yesterday: shipped the newsletter."));
    assert!(captured.label.starts_with("AI"), "{}", captured.label);
    let cmds = press(&mut m, key('y'));
    assert!(copied(&cmds).unwrap().contains("Today: report."));

    // Privacy: the ai = false workspace's task and event titles never reach the body.
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let body = String::from_utf8_lossy(&reqs[0].body).into_owned();
    for secret in ["ACME-SECRET", "ACME board call", "Acme"] {
        assert!(!body.contains(secret), "{secret} leaked: {body}");
    }
    assert!(
        body.contains("Ship newsletter"),
        "personal data sent: {body}"
    );
    // The request describes today (the `daily` kind): today's completion and today's
    // 75 tracked minutes, not yesterday's completion.
    assert!(
        body.contains(r#"\"kind\":\"daily\""#),
        "daily summary sent: {body}"
    );
    assert!(
        !body.contains("Water plants"),
        "yesterday's work sent: {body}"
    );
    assert!(
        body.contains(r#"\"minutes\":75"#),
        "today's time sent: {body}"
    );

    // Reopen: the cached reply renders with zero new requests.
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&rest));
    assert!(matches!(
        m.ai_summary.overlay.as_ref().unwrap().body,
        OverlayBody::Ai { cached: true, .. }
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let store = Store::open_unmigrated(&tmp.0).unwrap();
    assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 1);
    db.send(DbRequest::Shutdown);
}

/// Stream the job queued by `cmds` to completion into the summary overlay, then close it.
async fn finish_summary(m: &mut Model, db: &DbWorker, cmds: &[EffectCmd]) {
    let job = take_job(cmds);
    let (result, deltas) = run_job(&job).await;
    for d in deltas {
        m.update(
            Message::Ai(AiEvent::Delta {
                job: job.job,
                text: d,
            }),
            Instant::now(),
        );
    }
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job: job.job,
            result,
            cancelled: false,
        }),
        Instant::now(),
    );
    drain(m, db, cmds);
    press(m, code(KeyCode::Esc));
}

/// A change made in the same review after the summary step ran makes the captured daily
/// summary stale; going back to the summary step regenerates it (a new request), and
/// without a change the cached text is served (no request).
#[tokio::test]
async fn p112_review_summary_regenerates_after_a_change_in_the_same_review() {
    let server = wiremock::MockServer::start().await;
    mount_sse(&server).await;
    let (tmp, db, mut m) = open_world("p112", true);
    use_server(&mut m, &server);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    finish_summary(&mut m, &db, &rest).await;
    assert!(wizard(&m).summary.is_some());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);

    // Back and forth with no change: the captured summary stays, nothing is sent.
    press(&mut m, key('N'));
    let cmds = press(&mut m, key('n'));
    assert!(!has_ai_job(&drain(&mut m, &db, cmds)));
    assert!(!wizard(&m).summary_stale);

    // Back to step 1, complete a task, then return to the summary step.
    for _ in 0..3 {
        press(&mut m, key('N'));
    }
    assert_eq!(wizard(&m).step, 0);
    select(&mut m, "Write report");
    step(&mut m, &db, key('x'));
    assert_eq!(read(&tmp.0, "Write report").status, TaskStatus::Done);
    assert!(wizard(&m).summary_stale);
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    assert!(
        has_ai_job(&rest),
        "the stale summary is regenerated: {rest:?}"
    );
    assert!(
        wizard(&m).summary.is_none(),
        "the stale text is not kept for `y`"
    );
    finish_summary(&mut m, &db, &rest).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert!(!wizard(&m).summary_stale);
    db.send(DbRequest::Shutdown);
}

#[tokio::test]
async fn weekly_summary_esc_cancels_mid_stream_and_caches_nothing() {
    let server = wiremock::MockServer::start().await;
    mount_sse(&server).await;
    let (tmp, db, mut m) = open_world("ai-weekly", true);
    use_server(&mut m, &server);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('w'));
    drain(&mut m, &db, cmds);
    for _ in 0..4 {
        press(&mut m, key('n'));
    }
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    let job = take_job(&rest);
    let (_, deltas) = run_job(&job).await;
    let body =
        String::from_utf8_lossy(&server.received_requests().await.unwrap()[0].body).into_owned();
    assert!(
        body.contains(r#"\"kind\":\"weekly\""#),
        "weekly summary sent: {body}"
    );
    assert!(!body.contains("ACME-SECRET") && !body.contains("ACME board call"));
    m.update(
        Message::Ai(AiEvent::Delta {
            job: job.job,
            text: deltas[0].clone(),
        }),
        Instant::now(),
    );
    press(&mut m, code(KeyCode::Esc));
    assert!(job.cancel.is_cancelled(), "esc cancels the request");
    let overlay = m.ai_summary.overlay.as_ref().unwrap();
    assert!(matches!(overlay.body, OverlayBody::Template { .. }));
    assert!(overlay.label.contains("cancelled"), "{}", overlay.label);
    press(&mut m, code(KeyCode::Esc));
    assert!(
        wizard(&m)
            .summary
            .as_ref()
            .unwrap()
            .label
            .contains("cancelled")
    );
    let store = Store::open_unmigrated(&tmp.0).unwrap();
    assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 0);
    db.send(DbRequest::Shutdown);
}

#[test]
fn ai_off_context_summary_is_the_template_with_zero_requests() {
    let (_tmp, db, mut m) = open_world("ai-off", true);
    let acme = m.workspaces.iter().find(|w| w.slug == "acme").unwrap().id;
    m.active_context = Context::Workspace(acme);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    assert_eq!(
        shutdown_titles(&m),
        ["ACME-SECRET roadmap"],
        "review data follows the context"
    );
    // Switching the context reloads the wizard on the next tick.
    m.active_context = Context::All;
    settle(&mut m, &db);
    assert_eq!(shutdown_titles(&m).len(), 4);
    m.active_context = Context::Workspace(acme);
    settle(&mut m, &db);
    for _ in 0..3 {
        press(&mut m, key('n'));
    }
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&rest));
    assert!(m.ai.dialog.is_none());
    let overlay = m.ai_summary.overlay.as_ref().unwrap();
    assert!(matches!(overlay.body, OverlayBody::Template { .. }));
    assert!(overlay.label.contains("AI off"), "{}", overlay.label);
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];
const THEMES: [&str; 2] = ["dusk", "light"];

/// A model on the seeded database (UTC, fixed clock) plus the store for wizard data.
fn snap_world(theme: &str) -> (TempDb, Model) {
    let tmp = TempDb::new(&format!("snap-{theme}"));
    seed(&tmp.0);
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    let mut m = base_model(theme, false);
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    db.send(DbRequest::Shutdown);
    m.screen = Screen::Review;
    m.toasts.clear();
    (tmp, m)
}

fn with_wizard(m: &mut Model, path: &PathBuf, kind: ReviewKind, step: usize) {
    let store = Store::open_unmigrated(path).unwrap();
    let data = load(
        &store,
        &ReviewDbOp {
            seq: 1,
            kind,
            context: Context::All,
            now: now_ts(),
            tz: tz(),
        },
    )
    .unwrap();
    drop(store);
    m.review.wizard = Some(Wizard {
        kind,
        step,
        selected: 0,
        data: Some(data),
        loading: false,
        stale: false,
        seq: 1,
        context: Some(Context::All),
        kept: HashSet::new(),
        pending: None,
        confirm_delete: None,
        summary: None,
        summary_stale: false,
    });
    if step == kind.summary_step().0 {
        // The real no-AI path: `summary_open` gathers on the DB worker and shows the
        // template; `esc` closes the overlay and the step keeps its text.
        let db = DbWorker::spawn_path(path.clone()).unwrap();
        let cmds = m.summary_open(kind.summary_step().1, false);
        let rest = drain(m, &db, cmds);
        assert!(!has_ai_job(&rest), "no AI configured: zero requests");
        press(m, code(KeyCode::Esc));
        db.send(DbRequest::Shutdown);
        let w = m.review.wizard.as_ref().unwrap();
        assert_eq!(w.step, step, "esc closed the overlay only");
        let s = w.summary.as_ref().expect("template captured on the step");
        assert!(s.label.contains("AI not configured"), "{}", s.label);
        m.toasts.clear();
    }
}

fn snapshot_all(state: &str, build: impl Fn(&mut Model, &PathBuf)) {
    for theme in THEMES {
        let (tmp, mut m) = snap_world(theme);
        build(&mut m, &tmp.0);
        for (w, h) in SIZES {
            insta::assert_snapshot!(
                format!("t25_{state}_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}

#[test]
fn snapshots_picker() {
    snapshot_all("picker", |_, _| {});
}

#[test]
fn snapshots_shutdown_steps() {
    for step in 0..5 {
        snapshot_all(&format!("shutdown_step{}", step + 1), |m, p| {
            with_wizard(m, p, ReviewKind::Shutdown, step);
        });
    }
    snapshot_all("shutdown_stale_confirm_delete", |m, p| {
        with_wizard(m, p, ReviewKind::Shutdown, 1);
        let id = m.review.wizard.as_ref().unwrap().stale_rows()[0].id;
        m.review.wizard.as_mut().unwrap().confirm_delete = Some(id);
    });
}

#[test]
fn snapshots_weekly_steps() {
    for step in 0..5 {
        snapshot_all(&format!("weekly_step{}", step + 1), |m, p| {
            with_wizard(m, p, ReviewKind::Weekly, step);
        });
    }
}

// ---------------------------------------------------------------------------
// Polish regressions
// ---------------------------------------------------------------------------

/// Open Shutdown on the summary step (no AI: the template is captured on the step).
fn shutdown_summary_step(m: &mut Model, db: &DbWorker) {
    m.screen = Screen::Review;
    let cmds = press(m, key('s'));
    drain(m, db, cmds);
    for _ in 0..3 {
        let cmds = press(m, key('n'));
        drain(m, db, cmds);
    }
    let cmds = press(m, code(KeyCode::Enter));
    drain(m, db, cmds);
    press(m, code(KeyCode::Esc)); // close the overlay; the step keeps the text
    assert_eq!(wizard(m).step, 3);
    assert!(wizard(m).summary.is_some());
}

/// At 80x24 an overflowing summary step says so, and the long "AI not configured"
/// label takes one row.
#[test]
fn p113_summary_step_shows_an_overflow_marker_at_80x24() {
    let (_tmp, db, mut m) = open_world("p113", false);
    shutdown_summary_step(&mut m, &db);
    let out = render(&m, 80, 24);
    assert!(
        out.contains("… (enter for the full summary)"),
        "overflow marker missing\n{out}"
    );
    let label = out
        .lines()
        .find(|l| l.contains("Template · AI not configured"))
        .expect("label row");
    assert!(
        label.trim_end().ends_with("Template · AI not configured"),
        "label shortened to one row: {label:?}"
    );
    assert!(
        !out.contains("OPENAI_API_KEY"),
        "label wrapped over rows\n{out}"
    );
    // Wide enough: no marker.
    let tall = render(&m, 200, 60);
    assert!(!tall.contains("enter for the full summary"), "{tall}");
    db.send(DbRequest::Shutdown);
}

/// The label keeps its `(why …)` detail when it fits on two rows (120x40) and drops it
/// when it needs more (80x24, covered above).
#[test]
fn r1_4_summary_label_keeps_the_why_detail_on_two_rows() {
    let (_tmp, db, mut m) = open_world("r14", false);
    shutdown_summary_step(&mut m, &db);
    let out = render(&m, 120, 40);
    assert!(out.contains("muster auth ai"), "detail dropped\n{out}");
    assert!(out.contains("OPENAI_API_KEY"), "detail cut\n{out}");
    db.send(DbRequest::Shutdown);
}

/// A captured summary whose line starts with more spaces than the row is wide renders
/// (it used to loop forever in `wrap_text`) at every size, and its words stay visible.
#[test]
fn r1_1_summary_line_with_a_huge_indent_renders_without_hanging() {
    let (_tmp, db, mut m) = open_world("r11", false);
    shutdown_summary_step(&mut m, &db);
    m.review.wizard.as_mut().expect("wizard").summary = Some(CapturedSummary {
        label: "AI summary".to_owned(),
        text: format!(
            "Top line\n{}deeply indented words here\n{}x\n{}",
            " ".repeat(300),
            " ".repeat(74),
            "y".repeat(400)
        ),
    });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outs: Vec<String> = [(80u16, 24u16), (120, 40), (200, 60), (20, 10)]
            .into_iter()
            .map(|(w, h)| render(&m, w, h))
            .collect();
        let _ = tx.send(outs);
    });
    let outs = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("summary step render hung (wrap_text did not terminate)");
    for out in &outs[..3] {
        assert!(out.contains("deeply indented words here"), "{out}");
    }
    db.send(DbRequest::Shutdown);
}

/// `gg` / `G` inside a wizard move the wizard cursor, not the global list cursor.
#[test]
fn p116_gg_and_capital_g_move_the_wizard_cursor() {
    let (_tmp, db, mut m) = open_world("p116g", false);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    let rows = wizard(&m).row_count();
    assert!(rows >= 3, "{rows}");
    m.selected_index = 2;
    press(&mut m, key('G'));
    assert_eq!(wizard(&m).cursor(), rows - 1, "G: last wizard row");
    press(&mut m, key('g'));
    press(&mut m, key('g'));
    assert_eq!(wizard(&m).cursor(), 0, "gg: first wizard row");
    assert_eq!(m.selected_index, 2, "global list cursor untouched");
    db.send(DbRequest::Shutdown);
}

/// The review's summary covers the review's day in `calendar.tz`, not the system zone.
#[test]
fn p116_summary_gather_uses_the_calendar_zone() {
    let (_tmp, db, mut m) = open_world("p116tz", false);
    let system_day = now_ts().to_zoned_datetime(TimeZone::system()).date();
    let zone = ["Pacific/Kiritimati", "Etc/GMT+12"]
        .into_iter()
        .map(|n| TimeZone::get(n).unwrap())
        .find(|z| now_ts().to_zoned_datetime(z.clone()).date() != system_day)
        .unwrap();
    let review_day = now_ts().to_zoned_datetime(zone.clone()).date();
    m.calendar.tz = zone;
    shutdown_summary_step(&mut m, &db);
    let text = &wizard(&m).summary.as_ref().unwrap().text;
    assert!(
        text.contains(&format!("Daily summary - {review_day}")),
        "summary day {review_day} expected: {text}"
    );
    db.send(DbRequest::Shutdown);
}

/// `y` gap, not reproduced: the summary overlay is modal, so the step cannot be left
/// mid-stream; `esc` cancels and the step captures the cancelled template, which `y` copies.
#[tokio::test]
async fn p116_summary_step_cannot_be_left_mid_stream_and_y_copies_the_capture() {
    let server = wiremock::MockServer::start().await;
    mount_sse(&server).await;
    let (_tmp, db, mut m) = open_world("p116y", true);
    use_server(&mut m, &server);
    m.screen = Screen::Review;
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    press(&mut m, key('n'));
    let cmds = press(&mut m, code(KeyCode::Enter));
    let rest = drain(&mut m, &db, cmds);
    let job = take_job(&rest);
    let (_, deltas) = run_job(&job).await;
    m.update(
        Message::Ai(AiEvent::Delta {
            job: job.job,
            text: deltas[0].clone(),
        }),
        Instant::now(),
    );
    // `N` / `n` while streaming stay on the step (the overlay owns the keys).
    press(&mut m, key('N'));
    press(&mut m, key('n'));
    assert_eq!(wizard(&m).step, 3);
    assert!(wizard(&m).summary.is_none(), "nothing finished yet");
    press(&mut m, code(KeyCode::Esc)); // cancel
    press(&mut m, code(KeyCode::Esc)); // close
    let captured = wizard(&m).summary.clone().expect("template captured");
    let cmds = press(&mut m, key('y'));
    assert_eq!(copied(&cmds), Some(captured.text));
    db.send(DbRequest::Shutdown);
}

#[test]
fn b30_summary_step_does_not_auto_pop_overlay_and_n_advances() {
    let (_tmp, db, mut m) = open_world("b30-review", false);
    m.screen = Screen::Review;

    // Shutdown: step 3 -> step 4 (index 3, Daily summary) does not auto-open the overlay,
    // and pressing `n` again advances to step 5 (index 4, Tomorrow preview).
    let cmds = press(&mut m, key('s'));
    drain(&mut m, &db, cmds);
    press(&mut m, key('n')); // step 2
    press(&mut m, key('n')); // step 3
    let cmds = press(&mut m, key('n')); // step 4 (Daily summary)
    drain(&mut m, &db, cmds);
    assert_eq!(wizard(&m).step, 3);
    assert!(
        m.ai_summary.overlay.is_none(),
        "entering Shutdown step 4 must not auto-open the summary overlay"
    );
    let cmds = press(&mut m, key('n')); // step 5 (Tomorrow)
    drain(&mut m, &db, cmds);
    assert_eq!(
        wizard(&m).step,
        4,
        "`n` on Shutdown step 4 must advance to step 5"
    );

    // Pressing Enter on Shutdown step 4 opens the summary overlay on demand.
    press(&mut m, key('N'));
    assert_eq!(wizard(&m).step, 3);
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    assert!(m.ai_summary.overlay.is_some());
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, code(KeyCode::Esc)); // exit Shutdown wizard

    // Weekly: step 4 -> step 5 (index 4, Weekly summary) does not auto-open the overlay,
    // and pressing `n` again finishes the wizard.
    let cmds = press(&mut m, key('w'));
    drain(&mut m, &db, cmds);
    for _ in 0..3 {
        press(&mut m, key('n'));
    }
    let cmds = press(&mut m, key('n')); // step 5 (Weekly summary)
    drain(&mut m, &db, cmds);
    assert_eq!(wizard(&m).step, 4);
    assert!(
        m.ai_summary.overlay.is_none(),
        "entering Weekly step 5 must not auto-open the summary overlay"
    );
    press(&mut m, key('n')); // finish
    assert!(
        m.review.wizard.is_none(),
        "`n` on Weekly step 5 must finish the wizard"
    );

    db.send(DbRequest::Shutdown);
}
