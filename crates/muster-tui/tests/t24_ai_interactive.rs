//! Interactive AI in the TUI, driven through `Model::update` with the real DB worker on a temp
//! SQLite file (the AI worker is never started: replies are injected as `AiEvent`s, so nothing
//! touches the network).
//!
//! - `ctrl-a` in Quick-add fills the preview chips, saves only on `enter`, never runs on plain
//!   `enter`, and is refused with zero requests when the context / `@workspace` has `ai = false`.
//! - Proposal `r`: a valid AI plan replaces the ghosts; an invalid one keeps the deterministic
//!   proposal with an error toast and leaves the database byte-for-byte unchanged.
//! - `B`: the checklist creates only the ticked subtasks in one transaction that one `u` undoes.
//! - Palette `?`: Ask Muster streams into its modal, `tab` / `enter` jump to `#id`, and the Q&A
//!   is never written to SQLite.
//! - `insta` snapshots: Quick-add AI chips, Breakdown, Ask (streaming + done) and the `AI off`
//!   privacy indicator at 80x24 / 120x40 / 200x60 x dusk / light on the `rail` preset.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use muster_ai::wire::{ChatResponse, FinishReason, Usage};
use muster_core::config::{AiProviderConfig, IconSet, UiPreset};
use muster_core::timeblock::local_ts;
use muster_core::{
    AuditActor, Context, DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{
    AiRepo, DEFAULT_WORKSPACE_SLUG, NewLocalEvent, NewTask, Store, TasksRepo, TimeBlocksRepo,
    WorkspacesRepo,
};
use muster_tui::ai_interactive_ui::{
    AskModal, AskTurn, BreakdownItem, BreakdownModal, InteractiveDbOp, Purpose, QuickAddNote,
    TurnState,
};
use muster_tui::ai_ui::{AiData, AiStage};
use muster_tui::ai_worker::AiEvent;
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, Message, Model, Overlay,
    PaletteState, QuickAddState, Screen, StoreSnapshot, view,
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

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn press(m: &mut Model, k: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(k), Instant::now())
}

fn type_text(m: &mut Model, text: &str) {
    for c in text.chars() {
        press(m, key(c));
    }
}

fn config(theme: &str) -> MusterConfig {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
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
    cfg
}

fn base_model(theme: &str) -> Model {
    let mut m = Model::new(
        config(theme),
        None,
        ColorCapability::TrueColor,
        Instant::now(),
    );
    m.reference_now = Some(at(MON, 8, 30));
    m.calendar.tz = tz();
    m.clock_label = "Mon 14 Dec 08:30".to_owned();
    m.sync_status = "local".to_owned();
    m.last_rollover_date = Some(m.today_date());
    m
}

fn resp(text: &str, finish: FinishReason) -> ChatResponse {
    ChatResponse {
        text: text.into(),
        finish,
        usage: Usage {
            input_tokens: 120,
            output_tokens: 30,
            cache_read_tokens: 0,
        },
    }
}

fn job(m: &Model) -> u64 {
    m.ai.dialog.as_ref().expect("AI dialog open").job
}

fn finish(m: &mut Model, text: &str, f: FinishReason) -> Vec<EffectCmd> {
    let job = job(m);
    m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp(text, f)),
            cancelled: false,
        }),
        Instant::now(),
    )
}

fn last_toast(m: &Model) -> String {
    m.toasts
        .last()
        .map(|t| t.message.clone())
        .unwrap_or_default()
}

fn db_requests(cmds: &[EffectCmd]) -> Vec<&DbRequest> {
    cmds.iter()
        .filter_map(|c| match c {
            EffectCmd::Db(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn has_ai_job(cmds: &[EffectCmd]) -> bool {
    cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_)))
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
        let dir =
            std::env::temp_dir().join(format!("muster-t24-{tag}-{}-{nanos}", std::process::id()));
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

/// Seed: Personal (default, `ai = true`) with Alpha / Beta / Gamma, Acme (company,
/// `ai = false`) with a secret task; consent already granted for `fixture` on Personal.
fn seed(path: &PathBuf) {
    let mut store = Store::open(path).unwrap();
    let personal = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, at(MON, 7, 0)).unwrap();
    store
        .batch(AuditActor::User, at(MON, 7, 0), |b| {
            WorkspacesRepo::create(b, &acme)?;
            for (title, est, ws) in [
                ("Alpha", 45, personal.id),
                ("Beta", 30, personal.id),
                ("Gamma ship docs", 60, personal.id),
                ("ACME-SECRET-TITLE", 30, acme.id),
            ] {
                let mut input = NewTask::new(title, ws);
                input.status = TaskStatus::Next;
                input.estimate_min = Some(est);
                input.description = format!("{title} notes");
                TasksRepo::create(b, input)?;
            }
            // Events: one in Monday's span, one months away, one in an ai = false
            // workspace (Busy).
            for (title, ws, start) in [
                ("IN-SPAN-EVENT", personal.id, at(MON, 12, 0)),
                ("FAR-AWAY-EVENT", personal.id, at(date(2027, 3, 1), 12, 0)),
                ("ACME-EVENT", acme.id, at(MON, 16, 0)),
            ] {
                TimeBlocksRepo::create_local_event(
                    b,
                    &NewLocalEvent {
                        workspace_id: ws,
                        title: title.into(),
                        block: muster_core::Interval::new(
                            start,
                            start
                                .checked_add(jiff::SignedDuration::from_mins(30))
                                .unwrap(),
                        )
                        .unwrap(),
                        meet_url: None,
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
    AiRepo::grant_consent(store.connection(), "fixture", &[personal.id], at(MON, 7, 0)).unwrap();
}

fn drain(m: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) -> Vec<EffectCmd> {
    let mut rest = Vec::new();
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req);
            if let Some(resp) = db.recv_timeout(Duration::from_secs(5)) {
                if let DbResponse::Error(e) = &resp {
                    panic!("db error: {e}");
                }
                let follow = m.update(Message::Db(resp), Instant::now());
                rest.extend(drain(m, db, follow));
            }
        } else {
            rest.push(cmd);
        }
    }
    rest
}

fn open_world(tag: &str) -> (TempDb, DbWorker, Model) {
    let tmp = TempDb::new(tag);
    seed(&tmp.0);
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    let mut m = base_model("dusk");
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    m.toasts.clear();
    (tmp, db, m)
}

/// Every row of every user table, as text (a byte-level "DB diff").
fn dump(path: &PathBuf, tables: &[&str]) -> String {
    let store = Store::open_unmigrated(path).unwrap();
    let conn = store.connection();
    let mut out = String::new();
    for t in tables {
        let cols: Vec<String> = {
            let stmt = conn.prepare(&format!("SELECT * FROM {t} LIMIT 0")).unwrap();
            stmt.column_names()
                .map(|c| format!("quote(\"{c}\")"))
                .collect()
        };
        let sql = format!(
            "SELECT {} FROM {t} ORDER BY rowid",
            cols.join(" || '|' || ")
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        for row in rows {
            out.push_str(t);
            out.push(':');
            out.push_str(&row.unwrap());
            out.push('\n');
        }
    }
    out
}

fn all_tables(path: &PathBuf) -> Vec<String> {
    let store = Store::open_unmigrated(path).unwrap();
    let mut stmt = store
        .connection()
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '%fts%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// ---------------------------------------------------------------------------
// Ctrl-a Parse with AI
// ---------------------------------------------------------------------------

/// An interactive call never replaces a pending AI request (summary or
/// `ai_open`), whichever started first, and sends nothing meanwhile.
#[test]
fn interactive_call_yields_to_a_pending_shared_ai_request() {
    let (_tmp, db, mut m) = open_world("yield");
    press(&mut m, key('a'));
    type_text(&mut m, "renew passport friday 5pm 1 hour errands");
    let parse_cmds = press(&mut m, ctrl('a'));
    assert!(matches!(
        db_requests(&parse_cmds).as_slice(),
        [DbRequest::AiInteractive(InteractiveDbOp::Load { .. })]
    ));
    // A shared request (as `b` / a summary would) starts while the parse data loads.
    let prompt = muster_ai::session::Prompt {
        system: "s".into(),
        question: "q".into(),
        schema: None,
        max_tokens: 16,
    };
    let shared = m.ai_open(muster_ai::route::Feature::Brief, prompt, "Brief");
    assert!(matches!(
        db_requests(&shared).as_slice(),
        [DbRequest::Ai(_)]
    ));
    // The parse load lands first: declined, nothing sent, the shared request stays pending.
    let cmds = drain(&mut m, &db, parse_cmds);
    assert!(!has_ai_job(&cmds), "{cmds:?}");
    assert!(m.ai.dialog.is_none());
    assert!(m.ai.pending.is_some());
    assert!(m.interactive.pending.is_none());
    // While it is pending, a new ctrl-a issues no load at all.
    let again = press(&mut m, ctrl('a'));
    assert!(db_requests(&again).is_empty(), "{again:?}");
}

#[test]
fn ctrl_a_fills_chips_and_saves_only_on_enter_plain_enter_never_calls_ai() {
    let (tmp, db, mut m) = open_world("parse");
    // Plain enter: deterministic save, never an AI request.
    press(&mut m, key('a'));
    type_text(&mut m, "Plain task");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(!has_ai_job(&cmds));
    assert!(
        db_requests(&cmds)
            .iter()
            .all(|r| !matches!(r, DbRequest::AiInteractive(_) | DbRequest::Ai(_)))
    );
    drain(&mut m, &db, cmds);

    press(&mut m, key('a'));
    type_text(&mut m, "renew passport friday 5pm 1 hour errands");
    let cmds = press(&mut m, ctrl('a'));
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::AiInteractive(InteractiveDbOp::Load {
            window: None,
            fts: None,
            ..
        })]
    ));
    let cmds = drain(&mut m, &db, cmds);
    // Consent already granted: straight to sending.
    assert!(has_ai_job(&cmds), "{cmds:?}");
    let body = m.ai.dialog.as_ref().unwrap().prepared.body().to_string();
    assert!(body.contains("renew passport friday 5pm"));
    assert!(
        !body.contains("ACME") && !body.contains("\\\"acme\\\""),
        "{body}"
    );
    let tasks_before = m.tasks.len();
    let cmds = finish(
        &mut m,
        r#"{"title":"Renew passport","workspace":"personal","project":"","tags":["errands"],
            "priority":2,"due":"2026-12-18T17:00","scheduled":"","estimate_min":60,
            "energy":"","description":""}"#,
        FinishReason::Stop,
    );
    // Only the usage row is written; nothing else until enter.
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::Ai(muster_tui::ai_ui::AiDbOp::RecordUsage(_))]
    ));
    drain(&mut m, &db, cmds);
    assert!(m.ai.dialog.is_none());
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!("quick-add stays open");
    };
    assert_eq!(
        qa.input,
        "Renew passport @personal #errands !2 due:2026-12-18 17:00 ~1h"
    );
    let parsed = qa.parsed.as_ref().unwrap();
    assert_eq!(parsed.title, "Renew passport");
    assert_eq!(parsed.estimate_min, Some(60));
    assert!(matches!(
        m.interactive.quick_add_note,
        Some(QuickAddNote::Parsed { .. })
    ));
    assert_eq!(m.tasks.len(), tasks_before, "nothing saved before enter");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::CreateFromQuickAdd(_)]
    ));
    drain(&mut m, &db, cmds);
    assert!(m.tasks.iter().any(|t| t.title == "Renew passport"));
    db.send(DbRequest::Shutdown);
    drop(tmp);
}

#[test]
fn ctrl_a_is_refused_with_no_request_for_ai_off_workspace_or_context() {
    let (_tmp, db, mut m) = open_world("parse-off");
    press(&mut m, key('a'));
    type_text(&mut m, "Budget review @acme");
    let cmds = press(&mut m, ctrl('a'));
    assert!(cmds.is_empty(), "no load, no request: {cmds:?}");
    assert!(m.ai.dialog.is_none());
    assert!(
        last_toast(&m).contains("AI off for @acme"),
        "{}",
        last_toast(&m)
    );
    assert!(matches!(
        m.interactive.quick_add_note,
        Some(QuickAddNote::Notice { .. })
    ));
    press(&mut m, code(KeyCode::Esc));

    // Active context @acme: refused even without an explicit @workspace.
    let acme = m.workspaces.iter().find(|w| w.slug == "acme").unwrap().id;
    m.active_context = Context::Workspace(acme);
    press(&mut m, key('a'));
    type_text(&mut m, "something");
    let cmds = press(&mut m, ctrl('a'));
    assert!(cmds.is_empty());
    db.send(DbRequest::Shutdown);
}

/// `open_world` plus extra `ai = true` workspaces (`slug`, `ai_provider` pin).
fn open_world_with(tag: &str, extra: &[(&str, Option<&str>)]) -> (TempDb, DbWorker, Model) {
    let tmp = TempDb::new(tag);
    seed(&tmp.0);
    {
        let mut store = Store::open(&tmp.0).unwrap();
        store
            .batch(AuditActor::User, at(MON, 7, 0), |b| {
                for (slug, pin) in extra {
                    let mut ws = Workspace::new(
                        slug.to_uppercase(),
                        *slug,
                        WorkspaceKind::Personal,
                        None,
                        at(MON, 7, 0),
                    )
                    .unwrap();
                    ws.ai_provider = pin.map(str::to_owned);
                    WorkspacesRepo::create(b, &ws)?;
                }
                Ok(())
            })
            .unwrap();
    }
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    let mut m = base_model("dusk");
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    m.toasts.clear();
    (tmp, db, m)
}

fn personal_context(m: &mut Model) {
    let personal = m
        .workspaces
        .iter()
        .find(|w| w.slug == DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .id;
    m.active_context = Context::Workspace(personal);
}

/// Under a single-workspace context, text aimed at a workspace pinned to another
/// provider (outside both the included and the excluded list) is never sent.
#[test]
fn ctrl_a_declines_a_workspace_pinned_to_another_provider_under_a_single_context() {
    let (_tmp, db, mut m) = open_world_with("parse-pin", &[("side", Some("ollama"))]);
    personal_context(&mut m);
    press(&mut m, key('a'));
    type_text(&mut m, "SIDEPIN-LEAK-PROBE roadmap @side");
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!("quick-add open")
    };
    assert_eq!(
        m.quick_add_ai_block(qa).as_deref(),
        Some("@side pinned to ollama"),
        "privacy indicator on the Quick-add border"
    );
    let cmds = press(&mut m, ctrl('a'));
    let cmds = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&cmds), "nothing sent: {cmds:?}");
    assert!(m.ai.dialog.is_none());
    assert!(
        last_toast(&m).contains("@side pinned to ollama"),
        "{}",
        last_toast(&m)
    );
    assert!(matches!(
        &m.interactive.quick_add_note,
        Some(QuickAddNote::Notice { text, .. }) if text.contains("nothing sent")
    ));
    // Same under context All.
    press(&mut m, code(KeyCode::Esc));
    m.active_context = Context::All;
    press(&mut m, key('a'));
    type_text(&mut m, "SIDEPIN-LEAK-PROBE roadmap @side");
    let cmds = press(&mut m, ctrl('a'));
    let cmds = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&cmds) && m.ai.dialog.is_none());
    db.send(DbRequest::Shutdown);
}

/// Fail closed at prepare time: an `ai = true`, unpinned workspace outside the active
/// context is not in the call's scope, so the capture is declined after the load, unsent.
#[test]
fn ctrl_a_declines_a_target_outside_the_active_context_after_prepare() {
    let (_tmp, db, mut m) = open_world_with("parse-ctx", &[("home2", None)]);
    personal_context(&mut m);
    press(&mut m, key('a'));
    type_text(&mut m, "OUTSIDE-CTX-PROBE @home2");
    let cmds = press(&mut m, ctrl('a'));
    assert!(
        matches!(
            db_requests(&cmds).as_slice(),
            [DbRequest::AiInteractive(InteractiveDbOp::Load { .. })]
        ),
        "the quick check passes (ai = true, no pin): {cmds:?}"
    );
    let cmds = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&cmds), "nothing sent: {cmds:?}");
    assert!(m.ai.dialog.is_none());
    assert!(
        last_toast(&m).contains("@home2 is outside the active context; nothing sent"),
        "{}",
        last_toast(&m)
    );
    // An unknown workspace (it would be created on save) is declined too.
    press(&mut m, code(KeyCode::Esc));
    press(&mut m, key('a'));
    type_text(&mut m, "NEW-WS-PROBE @brandnew");
    let cmds = press(&mut m, ctrl('a'));
    let cmds = drain(&mut m, &db, cmds);
    assert!(!has_ai_job(&cmds) && m.ai.dialog.is_none());
    assert!(
        last_toast(&m).contains("@brandnew is not an existing workspace"),
        "{}",
        last_toast(&m)
    );
    db.send(DbRequest::Shutdown);
}

/// A reply naming a workspace that was not offered (here `ai = false` acme) falls back to
/// the checked target; an unknown project is dropped.
#[test]
fn ctrl_a_reply_outside_the_catalog_falls_back_to_the_target() {
    let (_tmp, db, mut m) = open_world("parse-catalog");
    press(&mut m, key('a'));
    type_text(&mut m, "budget review");
    let cmds = press(&mut m, ctrl('a'));
    let cmds = drain(&mut m, &db, cmds);
    assert!(has_ai_job(&cmds), "{cmds:?}");
    let cmds = finish(
        &mut m,
        r#"{"title":"Budget review","workspace":"acme","project":"Secret Plan","tags":[],
            "priority":0,"due":"","scheduled":"","estimate_min":0,"energy":"","description":""}"#,
        FinishReason::Stop,
    );
    drain(&mut m, &db, cmds);
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!("quick-add stays open")
    };
    assert_eq!(qa.input, "Budget review @personal");
    assert_eq!(qa.parsed.as_ref().unwrap().workspace, "personal");
    db.send(DbRequest::Shutdown);
}

/// Without a routable Parse provider the `AI off` indicator stays hidden (AI is silent),
/// while `ctrl-a` still refuses an `ai = false` target without a request.
#[test]
fn ai_off_indicator_needs_a_routable_parse_provider() {
    let mut m = snap_model("dusk");
    qa_with(&mut m, "Budget review @acme");
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!()
    };
    assert_eq!(
        m.quick_add_ai_block(qa).as_deref(),
        Some("AI off for @acme")
    );

    let mut cfg = config("dusk");
    cfg.config.ai.provider = "auto".into();
    cfg.config.ai.providers.clear();
    let mut m = snap_model("dusk");
    m.config = cfg.clone();
    qa_with(&mut m, "Budget review @acme");
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!()
    };
    assert_eq!(m.quick_add_ai_block(qa), None, "no provider: no indicator");
    let cmds = press(&mut m, ctrl('a'));
    assert!(cmds.is_empty(), "still refused locally: {cmds:?}");
    assert!(last_toast(&m).contains("AI off for @acme"));

    let mut m = snap_model("dusk");
    m.config.config.ai.enabled = false;
    qa_with(&mut m, "Budget review @acme");
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!()
    };
    assert_eq!(m.quick_add_ai_block(qa), None, "ai.enabled = false");
}

#[test]
fn ctrl_a_model_failure_keeps_the_text() {
    let (_tmp, db, mut m) = open_world("parse-fail");
    press(&mut m, key('a'));
    type_text(&mut m, "call mum sunday");
    let cmds = press(&mut m, ctrl('a'));
    drain(&mut m, &db, cmds);
    let cmds = finish(&mut m, r#"{"title":"x"}"#, FinishReason::Refusal);
    drain(&mut m, &db, cmds);
    let Overlay::QuickAdd(qa) = &m.overlay else {
        panic!()
    };
    assert_eq!(qa.input, "call mum sunday");
    assert!(
        last_toast(&m).contains("text is unchanged"),
        "{}",
        last_toast(&m)
    );
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Proposal `r`
// ---------------------------------------------------------------------------

fn enter_proposal(m: &mut Model) {
    m.screen = Screen::Today;
    press(m, key('P'));
    assert!(m.proposal_active());
}

fn hm(m: &Model, t: Timestamp) -> String {
    t.to_zoned_datetime(m.calendar.tz.clone())
        .datetime()
        .strftime("%Y-%m-%dT%H:%M")
        .to_string()
}

#[test]
fn reroll_invalid_plan_keeps_deterministic_proposal_and_db_is_unchanged() {
    let (tmp, db, mut m) = open_world("plan");
    let tables: Vec<String> = all_tables(&tmp.0);
    let tables: Vec<&str> = tables
        .iter()
        .map(String::as_str)
        .filter(|t| *t != "ai_usage")
        .collect();
    let before = dump(&tmp.0, &tables);
    enter_proposal(&mut m);
    let det = m.planner.proposal.as_ref().unwrap().proposal.clone();
    // Personal: Mon 18:30-21:30 (2h cap); Acme (ai = false) is placed in its own hours.
    let alpha = det
        .blocks
        .iter()
        .find(|b| b.title == "Alpha")
        .unwrap()
        .clone();
    assert!(det.blocks.iter().any(|b| b.title == "ACME-SECRET-TITLE"));

    for (name, reply, finish_reason) in [
        (
            "schema",
            r#"{"blocks":"later"}"#.to_owned(),
            FinishReason::Stop,
        ),
        (
            "refusal",
            r#"{"blocks":[],"rationale":""}"#.to_owned(),
            FinishReason::Refusal,
        ),
        (
            "outside work hours",
            format!(
                r#"{{"blocks":[{{"id":{},"start":"2026-12-14T12:00","end":"2026-12-14T12:45"}},{{"id":{},"start":"2026-12-14T19:15","end":"2026-12-14T19:45"}}],"rationale":"x"}}"#,
                alpha.display_id.get(),
                det.blocks
                    .iter()
                    .find(|b| b.title == "Beta")
                    .unwrap()
                    .display_id
                    .get()
            ),
            FinishReason::Stop,
        ),
    ] {
        let cmds = press(&mut m, key('r'));
        let cmds = drain(&mut m, &db, cmds);
        assert!(has_ai_job(&cmds), "{name}: sent");
        let body = m.ai.dialog.as_ref().unwrap().prepared.body().to_string();
        assert!(
            !body.contains("ACME-SECRET-TITLE"),
            "{name}: excluded title leaked"
        );
        assert!(body.contains("Busy"), "{name}: acme block masked as Busy");
        // The plan payload carries the span's events, not whatever the UI loaded.
        assert!(
            m.calendar
                .data
                .events
                .iter()
                .any(|e| e.title == "FAR-AWAY-EVENT"),
            "the UI snapshot has every event"
        );
        assert!(body.contains("IN-SPAN-EVENT"), "{name}: span event sent");
        assert!(
            !body.contains("FAR-AWAY-EVENT"),
            "{name}: out-of-period event not sent"
        );
        assert!(
            !body.contains("ACME-EVENT"),
            "{name}: ai = false event only as Busy"
        );
        let cmds = finish(&mut m, &reply, finish_reason);
        let reqs = db_requests(&cmds);
        assert!(
            reqs.iter()
                .all(|r| matches!(r, DbRequest::Ai(muster_tui::ai_ui::AiDbOp::RecordUsage(_)))),
            "{name}: only the usage row: {reqs:?}"
        );
        drain(&mut m, &db, cmds);
        assert!(m.ai.dialog.is_none());
        assert!(
            last_toast(&m).contains("keeping the deterministic proposal"),
            "{name}: {}",
            last_toast(&m)
        );
        assert_eq!(
            m.planner.proposal.as_ref().unwrap().proposal,
            det,
            "{name}: proposal unchanged"
        );
    }
    // Timeout / network failure: same fallback.
    let cmds = press(&mut m, key('r'));
    drain(&mut m, &db, cmds);
    let j = job(&m);
    m.update(
        Message::Ai(AiEvent::Finished {
            job: j,
            result: Err("AI request timed out (stream idle)".into()),
            cancelled: false,
        }),
        Instant::now(),
    );
    assert!(last_toast(&m).contains("keeping the deterministic proposal"));
    assert_eq!(m.planner.proposal.as_ref().unwrap().proposal, det);
    // esc discards: the DB (except ai_usage) is byte-for-byte unchanged.
    press(&mut m, code(KeyCode::Esc));
    assert_eq!(dump(&tmp.0, &tables), before, "zero task mutations");
    db.send(DbRequest::Shutdown);
}

#[test]
fn reroll_valid_plan_replaces_ghosts_and_enter_applies_it() {
    let (tmp, db, mut m) = open_world("plan-ok");
    enter_proposal(&mut m);
    let det = m.planner.proposal.as_ref().unwrap().proposal.clone();
    let id = |t: &str| {
        det.blocks
            .iter()
            .find(|b| b.title == t)
            .unwrap()
            .display_id
            .get()
    };
    let cmds = press(&mut m, key('r'));
    drain(&mut m, &db, cmds);
    let reply = format!(
        r#"{{"blocks":[{{"id":{},"start":"2026-12-14T18:30","end":"2026-12-14T19:00"}},{{"id":{},"start":"2026-12-14T19:00","end":"2026-12-14T19:45"}}],"rationale":"Quick call first."}}"#,
        id("Beta"),
        id("Alpha")
    );
    let cmds = finish(&mut m, &reply, FinishReason::Stop);
    drain(&mut m, &db, cmds);
    assert!(
        last_toast(&m).contains("AI re-roll validated"),
        "{}",
        last_toast(&m)
    );
    let st = m.planner.proposal.as_ref().unwrap();
    let beta = st
        .proposal
        .blocks
        .iter()
        .find(|b| b.title == "Beta")
        .unwrap();
    assert_eq!(hm(&m, beta.interval.start), "2026-12-14T18:30");
    // Excluded workspace's block is pinned (unchanged).
    let acme_det = det
        .blocks
        .iter()
        .find(|b| b.title == "ACME-SECRET-TITLE")
        .unwrap();
    assert!(st.proposal.blocks.contains(acme_det));
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    let store = Store::open_unmigrated(&tmp.0).unwrap();
    let start: String = store
        .connection()
        .query_row("SELECT start_at FROM tasks WHERE title = 'Beta'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(start.starts_with("2026-12-14T23:30"), "18:30 NY: {start}");
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// B breakdown
// ---------------------------------------------------------------------------

fn select_task(m: &mut Model, title: &str) {
    m.screen = Screen::Tasks;
    let idx = m
        .visible_tasks()
        .iter()
        .position(|t| t.title == title)
        .unwrap_or_else(|| panic!("{title} visible"));
    m.selected_index = idx;
}

#[test]
fn breakdown_creates_only_accepted_subtasks_in_one_undoable_tx() {
    let (tmp, db, mut m) = open_world("breakdown");
    select_task(&mut m, "Gamma ship docs");
    let cmds = press(&mut m, key('B'));
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::AiInteractive(InteractiveDbOp::Load { .. })]
    ));
    drain(&mut m, &db, cmds);
    let body = m.ai.dialog.as_ref().unwrap().prepared.body().to_string();
    assert!(body.contains("Gamma ship docs notes") && !body.contains("Alpha"));
    let cmds = finish(
        &mut m,
        r#"{"subtasks":[{"title":"Outline docs","estimate_min":15},{"title":"Write docs","estimate_min":30},{"title":"Publish docs","estimate_min":0}]}"#,
        FinishReason::Stop,
    );
    drain(&mut m, &db, cmds);
    assert_eq!(m.interactive.breakdown.as_ref().unwrap().items.len(), 3);
    // Accept 2 of 3 (first and third).
    press(&mut m, key(' '));
    press(&mut m, key('j'));
    press(&mut m, key('j'));
    press(&mut m, key(' '));
    let undo_before = m.undo_stack.len();
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::AiInteractive(InteractiveDbOp::CreateSubtasks { subtasks, .. })] if subtasks.len() == 2
    ));
    drain(&mut m, &db, cmds);
    assert!(m.interactive.breakdown.is_none());
    assert_eq!(m.undo_stack.len(), undo_before + 1, "one undo entry");
    let count = |path: &PathBuf| -> i64 {
        Store::open_unmigrated(path)
            .unwrap()
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE parent_id IS NOT NULL AND deleted_at IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(count(&tmp.0), 2);
    let titles: Vec<String> = m
        .tasks
        .iter()
        .filter(|t| t.parent_id.is_some())
        .map(|t| t.title.clone())
        .collect();
    assert_eq!(titles.len(), 2);
    assert!(
        titles.contains(&"Outline docs".to_owned()) && titles.contains(&"Publish docs".to_owned())
    );
    // One `u` removes both.
    m.screen = Screen::Tasks;
    let cmds = press(&mut m, key('u'));
    drain(&mut m, &db, cmds);
    assert_eq!(count(&tmp.0), 0);
    db.send(DbRequest::Shutdown);
}

#[test]
fn breakdown_declines_ai_off_task_without_request_and_esc_creates_nothing() {
    let (_tmp, db, mut m) = open_world("breakdown-off");
    m.screen = Screen::Tasks;
    let secret = m
        .tasks
        .iter()
        .find(|t| t.title == "ACME-SECRET-TITLE")
        .unwrap()
        .id;
    let cmds = m.ai_breakdown_task(secret, Instant::now());
    assert!(cmds.is_empty());
    assert!(last_toast(&m).contains("AI off for @acme"));
    // esc in the checklist discards.
    m.interactive.breakdown = Some(BreakdownModal {
        task_id: secret,
        display_id: 4,
        title: "x".into(),
        items: vec![BreakdownItem {
            subtask: muster_ai::features::breakdown::Subtask {
                title: "a".into(),
                estimate_min: None,
            },
            accepted: true,
        }],
        selected: 0,
        pill: String::new(),
    });
    let cmds = press(&mut m, code(KeyCode::Esc));
    assert!(cmds.is_empty() && m.interactive.breakdown.is_none());
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Ask Muster
// ---------------------------------------------------------------------------

#[test]
fn ask_streams_jumps_to_task_refs_and_never_persists_history() {
    let (tmp, db, mut m) = open_world("ask");
    let alpha = m.tasks.iter().find(|t| t.title == "Alpha").unwrap().clone();
    press(
        &mut m,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    );
    assert!(matches!(m.overlay, Overlay::CommandPalette(_)));
    type_text(&mut m, "?which ZEBRA-QUESTION alpha");
    let cmds = press(&mut m, code(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::None));
    assert!(m.interactive.ask.is_some());
    assert!(matches!(
        db_requests(&cmds).as_slice(),
        [DbRequest::AiInteractive(InteractiveDbOp::Load {
            fts: Some(_),
            window: Some(_),
            ..
        })]
    ));
    let cmds = drain(&mut m, &db, cmds);
    assert!(has_ai_job(&cmds));
    let d = m.ai.dialog.as_ref().unwrap();
    assert!(d.prepared.request.stream);
    let body = d.prepared.body().to_string();
    assert!(body.contains("Alpha notes"), "FTS / context retrieval");
    assert!(!body.contains("ACME-SECRET-TITLE"), "ai = false excluded");
    assert!(m.ask_owns_ai_dialog(), "dialog hidden; the modal streams");
    let j = job(&m);
    let n = alpha.display_id.get();
    for chunk in ["Start with ", &format!("#{n} Alpha")] {
        m.update(
            Message::Ai(AiEvent::Delta {
                job: j,
                text: chunk.to_owned(),
            }),
            Instant::now(),
        );
    }
    assert_eq!(
        m.ask_streaming_text(),
        Some(format!("Start with #{n} Alpha").as_str())
    );
    let screen = render(&m, 120, 40);
    assert!(
        screen.contains(&format!("Start with #{n} Alpha")),
        "{screen}"
    );
    assert!(
        !screen.contains("fx-model ·"),
        "AI dialog hidden while streaming"
    );
    let cmds = finish(
        &mut m,
        &format!("Start with #{n} Alpha, then #999."),
        FinishReason::Stop,
    );
    drain(&mut m, &db, cmds);
    let modal = m.interactive.ask.as_ref().unwrap();
    assert_eq!(modal.turns[0].state, TurnState::Done);
    assert_eq!(
        modal.refs(&m.tasks),
        vec![n],
        "unknown #999 is not a reference"
    );
    // Nothing of the Q&A is in SQLite (no table, no row).
    let tables = all_tables(&tmp.0);
    let refs: Vec<&str> = tables.iter().map(String::as_str).collect();
    let all = dump(&tmp.0, &refs);
    assert!(!all.contains("ZEBRA-QUESTION"), "question never persisted");
    assert!(!all.contains("Start with"), "answer never persisted");
    assert!(tables.iter().all(|t| !t.starts_with("ask")), "{tables:?}");
    // tab selects #n, enter (empty input) jumps to it.
    press(&mut m, code(KeyCode::Tab));
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    assert!(m.interactive.ask.is_none(), "history dropped on close");
    assert_eq!(m.screen, Screen::Tasks);
    assert_eq!(m.detail.as_ref().map(|d| d.task_id), Some(alpha.id));
    db.send(DbRequest::Shutdown);
}

#[test]
fn ask_esc_closes_and_forgets_and_ai_off_context_declines() {
    let (_tmp, db, mut m) = open_world("ask-off");
    let acme = m.workspaces.iter().find(|w| w.slug == "acme").unwrap().id;
    m.active_context = Context::Workspace(acme);
    let cmds = m.ask_open("anything due?", Instant::now());
    drain(&mut m, &db, cmds);
    assert!(m.ai.dialog.is_none(), "nothing prepared, nothing sent");
    let t = &m.interactive.ask.as_ref().unwrap().turns[0];
    assert!(
        matches!(&t.state, TurnState::Failed(msg) if msg.contains("AI off")),
        "{t:?}"
    );
    press(&mut m, code(KeyCode::Esc));
    assert!(m.interactive.ask.is_none());
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Ask FTS hits only from eligible workspaces; hidden calendars (Ask drops, plan keeps)
// ---------------------------------------------------------------------------

/// `seed()` plus `side` (pinned to `ollama`) and question-matching items: an `ai = false`
/// (Acme) and a pinned (side) event and task outside Ask's ±14-day window, an eligible
/// Personal event outside the window (control), and two hidden-calendar Personal events (one
/// FTS hit months away, one in Monday's span).
fn open_ask_fts_world(tag: &str) -> (TempDb, DbWorker, Model) {
    let tmp = TempDb::new(tag);
    seed(&tmp.0);
    {
        let mut store = Store::open(&tmp.0).unwrap();
        let ws = |slug: &str| {
            WorkspacesRepo::get_by_slug(store.connection(), slug)
                .unwrap()
                .unwrap()
                .id
        };
        let personal = ws(DEFAULT_WORKSPACE_SLUG);
        let acme = ws("acme");
        store
            .batch(AuditActor::User, at(MON, 7, 0), |b| {
                let mut side = Workspace::new(
                    "SideCo",
                    "side",
                    WorkspaceKind::Personal,
                    None,
                    at(MON, 7, 0),
                )
                .unwrap();
                side.ai_provider = Some("ollama".into());
                let side = WorkspacesRepo::create(b, &side)?;
                for (title, ws) in [
                    ("Alpha acme ACMEFTSTASK", acme),
                    ("Alpha side SIDEFTSTASK", side.id),
                ] {
                    let mut input = NewTask::new(title, ws);
                    input.status = TaskStatus::Next;
                    input.description = format!("{title} notes");
                    TasksRepo::create(b, input)?;
                }
                for (title, ws, start) in [
                    (
                        "Alpha kickoff ACMEFAREVT",
                        acme,
                        at(date(2027, 3, 2), 10, 0),
                    ),
                    (
                        "Alpha sync SIDEFAREVT",
                        side.id,
                        at(date(2027, 3, 3), 10, 0),
                    ),
                    (
                        "Alpha review FARFTSEVT",
                        personal,
                        at(date(2027, 3, 1), 9, 0),
                    ),
                    (
                        "Alpha hidden HIDDENFTSEVT",
                        personal,
                        at(date(2027, 3, 4), 10, 0),
                    ),
                    ("HIDDEN-WIN-EVT", personal, at(MON, 14, 0)),
                ] {
                    TimeBlocksRepo::create_local_event(
                        b,
                        &NewLocalEvent {
                            workspace_id: ws,
                            title: title.into(),
                            block: muster_core::Interval::new(
                                start,
                                start
                                    .checked_add(jiff::SignedDuration::from_mins(60))
                                    .unwrap(),
                            )
                            .unwrap(),
                            meet_url: None,
                        },
                    )?;
                }
                Ok(())
            })
            .unwrap();
        // Hidden calendar (§8.2): the events stay busy for the planner but are not displayed.
        store
            .connection()
            .execute(
                "UPDATE events SET visible = 0 WHERE title IN ('Alpha hidden HIDDENFTSEVT', 'HIDDEN-WIN-EVT')",
                [],
            )
            .unwrap();
    }
    let db = DbWorker::spawn_path(tmp.0.clone()).unwrap();
    let mut m = base_model("dusk");
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    m.toasts.clear();
    (tmp, db, m)
}

/// Point the `fixture` provider at `server` (`/v1/chat/completions`).
fn use_server(m: &mut Model, server: &wiremock::MockServer) {
    m.config
        .config
        .ai
        .providers
        .get_mut("fixture")
        .unwrap()
        .base_url = Some(format!("{}/v1", server.uri()));
}

/// Send the queued AI job to the wiremock server and return the received request body.
async fn send_job(server: &wiremock::MockServer, cmds: &[EffectCmd], stream: bool) -> String {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let job = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Ai(j) => Some(j),
            _ => None,
        })
        .expect("an AI job was queued");
    server.reset().await;
    let reply = if stream {
        ResponseTemplate::new(200).set_body_raw(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            "text/event-stream",
        )
    } else {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "{}"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        }))
    };
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(reply)
        .mount(server)
        .await;
    let transport = muster_ai::Transport::new().unwrap();
    let _ = muster_ai::session::run(
        &transport,
        &job.prepared,
        &mut |_| {},
        &muster_ai::CancelToken::new(),
    )
    .await;
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "exactly one request");
    String::from_utf8_lossy(&reqs[0].body).into_owned()
}

/// An `ai = false` or pinned event / task that matches the question never reaches the
/// request body, not even as a Busy slot; an eligible out-of-window FTS hit still does. The
/// user decision on hidden calendars: Ask drops their events (window and FTS hits).
#[tokio::test]
async fn ask_fts_hits_come_only_from_eligible_workspaces_and_visible_calendars() {
    let server = wiremock::MockServer::start().await;
    let (_tmp, db, mut m) = open_ask_fts_world("ask-fts");
    use_server(&mut m, &server);
    let cmds = m.ask_open("what about alpha", Instant::now());
    let cmds = drain(&mut m, &db, cmds);
    assert!(has_ai_job(&cmds), "{cmds:?}");
    let body = send_job(&server, &cmds, true).await;
    for secret in [
        "ACMEFAREVT",
        "SIDEFAREVT",
        "ACMEFTSTASK",
        "SIDEFTSTASK",
        "HIDDENFTSEVT",
        "HIDDEN-WIN-EVT",
        "ACME-SECRET-TITLE",
        "SideCo",
    ] {
        assert!(!body.contains(secret), "{secret} leaked: {body}");
    }
    for (what, start) in [
        ("acme FTS event", at(date(2027, 3, 2), 10, 0)),
        ("side FTS event", at(date(2027, 3, 3), 10, 0)),
        ("hidden FTS event", at(date(2027, 3, 4), 10, 0)),
        ("hidden window event", at(MON, 14, 0)),
    ] {
        assert!(
            !body.contains(&start.to_string()),
            "{what}: no slot at {start}: {body}"
        );
    }
    // Control: the eligible out-of-window FTS hit is sent; the in-window ai = false event
    // stays masked as Busy (the window, not the question, put it there).
    assert!(body.contains("FARFTSEVT"), "eligible FTS hit sent: {body}");
    assert!(
        body.contains(&at(MON, 16, 0).to_string()) && body.contains("Busy"),
        "window Busy kept: {body}"
    );
    assert!(!body.contains("ACME-EVENT"));
    db.send(DbRequest::Shutdown);
}

/// User decision: plan re-roll keeps hidden-calendar events (the planner counts them as busy).
#[tokio::test]
async fn plan_reroll_keeps_hidden_calendar_events() {
    let server = wiremock::MockServer::start().await;
    let (_tmp, db, mut m) = open_ask_fts_world("plan-hidden");
    use_server(&mut m, &server);
    enter_proposal(&mut m);
    let cmds = press(&mut m, key('r'));
    let cmds = drain(&mut m, &db, cmds);
    assert!(has_ai_job(&cmds), "{cmds:?}");
    let body = send_job(&server, &cmds, false).await;
    assert!(
        body.contains("HIDDEN-WIN-EVT"),
        "hidden in-span event sent: {body}"
    );
    assert!(!body.contains("HIDDENFTSEVT"), "out-of-span event not sent");
    assert!(!body.contains("ACMEFAREVT") && !body.contains("SIDEFAREVT"));
    db.send(DbRequest::Shutdown);
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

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

/// Pure (no DB) fixture: Personal + Acme with a few tasks.
fn snap_model(theme: &str) -> Model {
    let mut m = base_model(theme);
    let now = at(MON, 7, 0);
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
    let mk = |n: u64, title: &str, ws: &Workspace| {
        let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, now).unwrap();
        t.status = TaskStatus::Next;
        t.position = n as f64 * 1000.0;
        t
    };
    let tasks = vec![
        mk(1, "Renew passport", &personal),
        mk(2, "Plan weekend hike", &personal),
        mk(3, "Write Q1 roadmap", &personal),
    ];
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal, acme],
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.screen = Screen::Tasks;
    m.toasts.clear();
    m
}

fn qa_with(m: &mut Model, text: &str) {
    let mut qa = QuickAddState::new(true, m.active_context, &m.workspaces);
    qa.input = text.to_owned();
    qa.cursor = qa.input.len();
    qa.reparse(
        &m.workspaces,
        &m.projects,
        &m.categories,
        &m.tags,
        &m.tasks,
        m.now_timestamp(),
    );
    m.overlay = Overlay::QuickAdd(Box::new(qa));
}

fn quick_add_parsed(theme: &str) -> Model {
    let mut m = snap_model(theme);
    let text = "Renew passport @personal #errands !2 due:2026-12-18 17:00 ~1h";
    qa_with(&mut m, text);
    m.interactive.quick_add_note = Some(QuickAddNote::Parsed {
        input: text.into(),
        pill: "AI · fixture · Personal · 1 workspace excluded".into(),
    });
    m
}

fn quick_add_ai_off(theme: &str) -> Model {
    let mut m = snap_model(theme);
    let text = "Budget review @acme";
    qa_with(&mut m, text);
    m.interactive.quick_add_note = Some(QuickAddNote::Notice {
        input: text.into(),
        text: "ctrl-a: AI off for @acme; nothing sent (Settings > Workspaces)".into(),
    });
    m
}

fn breakdown_modal(theme: &str) -> Model {
    let mut m = snap_model(theme);
    let t = m.tasks[2].clone();
    let sub = |title: &str, est: Option<u32>, accepted: bool| BreakdownItem {
        subtask: muster_ai::features::breakdown::Subtask {
            title: title.into(),
            estimate_min: est,
        },
        accepted,
    };
    m.interactive.breakdown = Some(BreakdownModal {
        task_id: t.id,
        display_id: t.display_id.get(),
        title: t.title.clone(),
        items: vec![
            sub("Collect last quarter's metrics", Some(30), true),
            sub("Draft three themes with owners", Some(45), false),
            sub("Review the draft with the team", Some(30), true),
            sub("Publish the roadmap page", None, false),
        ],
        selected: 1,
        pill: "AI · fixture · Personal · 1 workspace excluded".into(),
    });
    m
}

fn ask_done(theme: &str) -> Model {
    let mut m = snap_model(theme);
    m.interactive.ask = Some(AskModal {
        input: String::new(),
        turns: vec![AskTurn {
            question: "what should I do first today?".into(),
            answer: "Start with #1 Renew passport (the office closes at 5pm),\nthen block an hour for #3 Write Q1 roadmap.".into(),
            state: TurnState::Done,
        }],
        selected_ref: Some(0),
        pill: Some("AI · fixture · Personal · 1 workspace excluded".into()),
    });
    m
}

/// Streaming: a running Ask call in the shared dialog (hidden) feeds the modal.
fn ask_streaming(theme: &str) -> Model {
    let mut m = snap_model(theme);
    m.ai.data = AiData {
        month_usage: Vec::new(),
        grants: vec![muster_store::AiConsent {
            provider: "fixture".into(),
            workspace_ids: m.workspaces.iter().map(|w| w.id).collect(),
            granted_at: at(MON, 7, 0),
        }],
    };
    let cmds = m.ask_open("what is next?", Instant::now());
    let seq = match db_requests(&cmds).as_slice() {
        [DbRequest::AiInteractive(InteractiveDbOp::Load { seq, .. })] => *seq,
        other => panic!("{other:?}"),
    };
    let data = AiData {
        month_usage: Vec::new(),
        grants: m.ai.data.grants.clone(),
    };
    m.update(
        Message::Db(DbResponse::AiInteractive(
            muster_tui::ai_interactive_ui::InteractiveLoaded {
                seq,
                data: Ok(muster_tui::ai_interactive_ui::LoadedData {
                    ai: data,
                    events: Vec::new(),
                    event_hits: Vec::new(),
                    tasks: Vec::new(),
                }),
            },
        )),
        Instant::now(),
    );
    assert!(matches!(
        m.ai.dialog.as_ref().map(|d| &d.stage),
        Some(AiStage::Running { .. })
    ));
    assert!(matches!(
        m.interactive.pending,
        Some((_, Purpose::Ask { turn: 0 }))
    ));
    let j = job(&m);
    m.update(
        Message::Ai(AiEvent::Delta {
            job: j,
            text: "Next up: #2 Plan weekend hike".into(),
        }),
        Instant::now(),
    );
    m.toasts.clear();
    m
}

macro_rules! snaps {
    ($($name:ident => $build:expr, $w:expr, $h:expr;)+) => {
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
    t24_quick_add_ai_parsed_80x24_dusk => quick_add_parsed("dusk"), 80, 24;
    t24_quick_add_ai_parsed_80x24_light => quick_add_parsed("light"), 80, 24;
    t24_quick_add_ai_parsed_120x40_dusk => quick_add_parsed("dusk"), 120, 40;
    t24_quick_add_ai_parsed_120x40_light => quick_add_parsed("light"), 120, 40;
    t24_quick_add_ai_parsed_200x60_dusk => quick_add_parsed("dusk"), 200, 60;
    t24_quick_add_ai_parsed_200x60_light => quick_add_parsed("light"), 200, 60;

    t24_quick_add_ai_off_80x24_dusk => quick_add_ai_off("dusk"), 80, 24;
    t24_quick_add_ai_off_80x24_light => quick_add_ai_off("light"), 80, 24;
    t24_quick_add_ai_off_120x40_dusk => quick_add_ai_off("dusk"), 120, 40;
    t24_quick_add_ai_off_120x40_light => quick_add_ai_off("light"), 120, 40;
    t24_quick_add_ai_off_200x60_dusk => quick_add_ai_off("dusk"), 200, 60;
    t24_quick_add_ai_off_200x60_light => quick_add_ai_off("light"), 200, 60;

    t24_breakdown_80x24_dusk => breakdown_modal("dusk"), 80, 24;
    t24_breakdown_80x24_light => breakdown_modal("light"), 80, 24;
    t24_breakdown_120x40_dusk => breakdown_modal("dusk"), 120, 40;
    t24_breakdown_120x40_light => breakdown_modal("light"), 120, 40;
    t24_breakdown_200x60_dusk => breakdown_modal("dusk"), 200, 60;
    t24_breakdown_200x60_light => breakdown_modal("light"), 200, 60;

    t24_ask_streaming_80x24_dusk => ask_streaming("dusk"), 80, 24;
    t24_ask_streaming_80x24_light => ask_streaming("light"), 80, 24;
    t24_ask_streaming_120x40_dusk => ask_streaming("dusk"), 120, 40;
    t24_ask_streaming_120x40_light => ask_streaming("light"), 120, 40;
    t24_ask_streaming_200x60_dusk => ask_streaming("dusk"), 200, 60;
    t24_ask_streaming_200x60_light => ask_streaming("light"), 200, 60;

    t24_ask_done_80x24_dusk => ask_done("dusk"), 80, 24;
    t24_ask_done_80x24_light => ask_done("light"), 80, 24;
    t24_ask_done_120x40_dusk => ask_done("dusk"), 120, 40;
    t24_ask_done_120x40_light => ask_done("light"), 120, 40;
    t24_ask_done_200x60_dusk => ask_done("dusk"), 200, 60;
    t24_ask_done_200x60_light => ask_done("light"), 200, 60;
}

#[test]
fn palette_question_mark_shows_the_ask_row() {
    let mut m = snap_model("dusk");
    m.overlay = Overlay::CommandPalette(PaletteState {
        query: "?what is due".into(),
        ..PaletteState::default()
    });
    let s = render(&m, 120, 40);
    assert!(s.contains("Ask Muster: what is due"), "{s}");
}

/// `x` on a validated AI re-roll removes the block but keeps the AI layout (no
/// deterministic re-plan over it).
#[test]
fn p42_x_after_ai_reroll_keeps_the_ai_layout() {
    let (_tmp, db, mut m) = open_world("plan-x");
    enter_proposal(&mut m);
    let det = m.planner.proposal.as_ref().unwrap().proposal.clone();
    let id = |t: &str| {
        det.blocks
            .iter()
            .find(|b| b.title == t)
            .unwrap()
            .display_id
            .get()
    };
    let cmds = press(&mut m, key('r'));
    drain(&mut m, &db, cmds);
    let reply = format!(
        r#"{{"blocks":[{{"id":{},"start":"2026-12-14T18:30","end":"2026-12-14T19:00"}},{{"id":{},"start":"2026-12-14T19:00","end":"2026-12-14T19:45"}}],"rationale":"Quick call first."}}"#,
        id("Beta"),
        id("Alpha")
    );
    let cmds = finish(&mut m, &reply, FinishReason::Stop);
    drain(&mut m, &db, cmds);
    let st = m.planner.proposal.as_mut().unwrap();
    assert!(st.ai_rerolled);
    st.selected = st
        .proposal
        .blocks
        .iter()
        .position(|b| b.title == "Beta")
        .unwrap();
    press(&mut m, key('x'));
    let st = m.planner.proposal.as_ref().unwrap();
    assert!(st.proposal.blocks.iter().all(|b| b.title != "Beta"));
    let alpha = st
        .proposal
        .blocks
        .iter()
        .find(|b| b.title == "Alpha")
        .unwrap();
    assert_eq!(
        hm(&m, alpha.interval.start),
        "2026-12-14T19:00",
        "AI slot kept"
    );
}

/// AC-C5: in ASCII icon mode the scope pill in the Quick-add note, the breakdown modal and the
/// Ask modal uses the ASCII separator.
#[test]
fn c5_ascii_mode_scope_pills_use_ascii_separators() {
    let ascii_world = |tag: &str| {
        let (tmp, db, mut m) = open_world(tag);
        m.config.config.ui.icons = IconSet::Ascii;
        m.glyphs = muster_tui::icons::Glyphs::new(IconSet::Ascii);
        (tmp, db, m)
    };
    let check = |m: &Model, want: &str| {
        for (w, h) in [(80, 24), (120, 40)] {
            let out = render(m, w, h);
            assert!(out.contains(want), "{w}x{h}: `{want}` missing\n{out}");
            let bad: Vec<char> = out.chars().filter(|c| !c.is_ascii()).collect();
            assert!(bad.is_empty(), "{w}x{h}: non-ASCII {bad:?}\n{out}");
        }
    };

    let (_tmp, db, mut m) = ascii_world("ascii-parse");
    press(&mut m, key('a'));
    type_text(&mut m, "renew passport friday 5pm");
    let cmds = press(&mut m, ctrl('a'));
    drain(&mut m, &db, cmds);
    let cmds = finish(
        &mut m,
        r#"{"title":"Renew passport","workspace":"personal","project":"","tags":[],
            "priority":2,"due":"2026-12-18T17:00","scheduled":"","estimate_min":60,
            "energy":"","description":""}"#,
        FinishReason::Stop,
    );
    drain(&mut m, &db, cmds);
    check(&m, "(AI | fixture |"); // the rest wraps at 80 columns

    let (_tmp, db, mut m) = ascii_world("ascii-breakdown");
    select_task(&mut m, "Gamma ship docs");
    let cmds = press(&mut m, key('B'));
    drain(&mut m, &db, cmds);
    let cmds = finish(
        &mut m,
        r#"{"subtasks":[{"title":"Outline docs","estimate_min":15}]}"#,
        FinishReason::Stop,
    );
    drain(&mut m, &db, cmds);
    check(&m, "| AI | fixture | Personal");

    let (_tmp, db, mut m) = ascii_world("ascii-ask");
    press(&mut m, ctrl('k'));
    type_text(&mut m, "?which alpha");
    let cmds = press(&mut m, code(KeyCode::Enter));
    drain(&mut m, &db, cmds);
    check(&m, "Ask Muster | AI | fixture | Personal");
}
