//! AI summaries in the TUI: the Brief overlay (`b`), the Home `brief` / `digest` widgets and the
//! summary flow driven through `Model::update` with a fake env and in-memory secrets (the AI and DB
//! workers are not started: their answers are fed in as messages). `insta` snapshots of the
//! overlay (streaming, done, template) and the cached Home widgets at `80x24`, `120x40`,
//! `200x60` x `dusk` / `light` on the default `rail` preset. Also a regression: AI payloads
//! use the request's own event window, never the Calendar screen's loaded range.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_ai::MapEnv;
use muster_ai::features::summary::{SummaryData, SummaryKind, period};
use muster_ai::wire::{ChatResponse, FinishReason, Usage};
use muster_core::config::{AiProviderConfig, HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::{
    Context, DisplayId, Event, EventId, EventStatus, EventTransparency, MusterConfig, Task,
    TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{AiConsent, AiSummaryRow};
use muster_tui::ai_summary_ui::{OverlayBody, SummaryDbOp, SummaryDbResult};
use muster_tui::ai_ui::{AiData, AiDbOp, AiDbResult};
use muster_tui::ai_worker::AiEvent;
use muster_tui::{ColorCapability, DbRequest, DbResponse, EffectCmd, Message, Model, Screen, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-12-15T09:12:00Z.
const REF: i64 = 1_797_325_920;
const KEY_ENV: &str = "MUSTER_T23_TUI_KEY";

fn at(offset: i64) -> Timestamp {
    Timestamp::from_second(REF)
        .unwrap()
        .checked_add(SignedDuration::from_secs(offset))
        .unwrap()
}

fn event(ws: muster_core::WorkspaceId, title: &str, start: i64, mins: i64) -> Event {
    Event {
        id: EventId::new(),
        workspace_id: ws,
        calendar_id: "local".into(),
        provider_id: "x".into(),
        etag: None,
        title: title.into(),
        start: at(start),
        end: at(start + mins * 60),
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: at(0),
        visible: true,
    }
}

fn fixture(theme: &str) -> Model {
    let ts = at(0);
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
            auth: Some("api_key".into()),
            api_key_env: Some(KEY_ENV.into()),
            default_model: Some("fx-model".into()),
            ..AiProviderConfig::default()
        },
    );
    cfg.home.page = vec![HomePageConfig {
        name: "Home".into(),
        context: None,
        widget: vec![
            WidgetConfig::new("brief", 0, 0, 12, 5),
            WidgetConfig::new("digest", 0, 5, 12, 4),
        ],
    }];
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    model.reference_now = Some(ts);
    model.clock_label = "Tue 15 Dec 09:12".to_owned();
    model.calendar.tz = TimeZone::UTC;
    model.ai.env = Arc::new(MapEnv::with(&[(KEY_ENV, "fixture-key-tui-23")]));
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let mut t1 = Task::new(
        DisplayId::new(1).unwrap(),
        "Renew passport",
        personal.id,
        ts,
    )
    .unwrap();
    t1.status = TaskStatus::Todo;
    t1.urgency = 4.0;
    let mut t2 = Task::new(
        DisplayId::new(2).unwrap(),
        "Draft newsletter",
        personal.id,
        ts,
    )
    .unwrap();
    t2.status = TaskStatus::InProgress;
    let mut t3 = Task::new(
        DisplayId::new(3).unwrap(),
        "ACME-CONFIDENTIAL roadmap",
        acme.id,
        ts,
    )
    .unwrap();
    t3.status = TaskStatus::Todo;
    // The Calendar screen has a far-away range loaded.
    let calendar = muster_tui::calendar_state::CalendarData {
        events: vec![event(personal.id, "FAR-FUTURE offsite", 90 * 86_400, 60)],
        ..Default::default()
    };
    model.apply_snapshot(muster_tui::StoreSnapshot {
        workspaces: vec![personal, acme],
        tasks: vec![t1, t2, t3],
        calendar,
        data_version: 1,
        ..muster_tui::StoreSnapshot::default()
    });
    model.screen = Screen::Home;
    model.toasts.clear();
    model
}

fn personal(m: &Model) -> muster_core::WorkspaceId {
    m.workspaces
        .iter()
        .find(|w| w.slug == "personal")
        .unwrap()
        .id
}

fn acme(m: &Model) -> muster_core::WorkspaceId {
    m.workspaces.iter().find(|w| w.slug == "acme").unwrap().id
}

fn data(m: &Model, kind: SummaryKind, context: Context) -> SummaryData {
    let now = at(0);
    SummaryData {
        kind,
        period: period(kind, now, &TimeZone::UTC),
        now,
        tz: TimeZone::UTC,
        workspaces: m.workspaces.clone(),
        context,
        tasks: m.tasks.clone(),
        events: vec![
            event(personal(m), "Gym session", 3 * 3600, 60),
            event(acme(m), "ACME board call", 5 * 3600, 60),
        ],
        tracked: Vec::new(),
        feed_items: Vec::new(),
        interests: Vec::new(),
    }
}

fn grants(m: &Model) -> AiData {
    AiData {
        month_usage: Vec::new(),
        grants: vec![AiConsent {
            provider: "fixture".into(),
            workspace_ids: vec![personal(m)],
            granted_at: at(0),
        }],
    }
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

fn key(code: KeyCode) -> Message {
    Message::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn gathered(m: &mut Model, d: SummaryData, rows: Vec<AiSummaryRow>) -> Vec<EffectCmd> {
    let kind = d.kind;
    m.update(
        Message::Db(DbResponse::AiSummary(SummaryDbResult::Gathered {
            kind,
            data: Ok(Arc::new(d)),
            rows,
            regenerate: false,
        })),
        Instant::now(),
    )
}

fn loaded(m: &mut Model, data: AiData) -> Vec<EffectCmd> {
    m.update(
        Message::Db(DbResponse::Ai(AiDbResult {
            data: Ok(data),
            start: true,
            events: Vec::new(),
        })),
        Instant::now(),
    )
}

/// `b` → snapshot → consent already granted → streaming overlay. Returns the job id.
fn start_brief(m: &mut Model) -> (u64, Box<muster_ai::Prepared>) {
    let cmds = m.update(key(KeyCode::Char('b')), Instant::now());
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Gather {
                kind: SummaryKind::Brief,
                regenerate: false,
                ..
            }))
        )),
        "{cmds:?}"
    );
    let d = data(m, SummaryKind::Brief, Context::All);
    let cmds = gathered(m, d, Vec::new());
    let window = cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
            start: true,
            window,
        })) => Some(*window),
        _ => None,
    });
    let window = window.expect("load with the brief's window").unwrap();
    assert_eq!(window.from, "2026-12-15T00:00:00Z".parse().unwrap());
    assert_eq!(window.to, "2026-12-16T00:00:00Z".parse().unwrap());
    let g = grants(m);
    let cmds = loaded(m, g);
    let job = cmds
        .into_iter()
        .find_map(|c| match c {
            EffectCmd::Ai(job) => Some(job),
            _ => None,
        })
        .expect("sent");
    assert!(m.ai.dialog.is_none(), "handed to the summary overlay");
    (job.job, job.prepared)
}

fn resp(text: &str, finish: FinishReason) -> ChatResponse {
    ChatResponse {
        text: text.into(),
        finish,
        usage: Usage {
            input_tokens: 400,
            output_tokens: 60,
            cache_read_tokens: 0,
        },
    }
}

const BRIEF: &str = "Good morning. Gym at 12:00; one busy block at 14:00.\nStart with #1 Renew passport, then keep #2 Draft newsletter moving.\nNothing overdue.";

#[test]
fn brief_streams_into_the_overlay_caches_and_copies() {
    let mut m = fixture("dusk");
    let (job, prepared) = start_brief(&mut m);
    let body = prepared.body().to_string();
    assert!(body.contains("Gym session"));
    assert!(!body.contains("ACME"), "{body}");
    assert!(body.contains("Busy"));
    assert!(!body.contains("FAR-FUTURE"));
    m.update(
        Message::Ai(AiEvent::Delta {
            job,
            text: "Good morning. ".into(),
        }),
        Instant::now(),
    );
    let o = m.ai_summary.overlay.as_ref().unwrap();
    assert_eq!(o.body, OverlayBody::Streaming("Good morning. ".into()));
    assert!(o.footer.iter().any(|l| l.starts_with("@acme (AI off)")));
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp(BRIEF, FinishReason::Stop)),
            cancelled: false,
        }),
        Instant::now(),
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::Ai(AiDbOp::RecordUsage(_)))))
    );
    let put = cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Put(row))) => Some(row.clone()),
        _ => None,
    });
    let row = put.expect("cached");
    assert_eq!(row.kind, "brief");
    assert_eq!(row.period, "2026-12-15");
    assert_eq!(row.workspace_ids, vec![personal(&m)]);
    assert!(matches!(
        m.ai_summary.overlay.as_ref().unwrap().body,
        OverlayBody::Ai { cached: false, .. }
    ));
    let cmds = m.update(key(KeyCode::Char('y')), Instant::now());
    assert!(cmds.iter().any(
        |c| matches!(c, EffectCmd::CopyOsc52(t) if t.starts_with("Good morning.") && t.contains("@acme"))
    ));
    m.update(key(KeyCode::Esc), Instant::now());
    assert!(m.ai_summary.overlay.is_none());
}

#[test]
fn esc_cancels_the_stream_and_shows_the_template() {
    let mut m = fixture("dusk");
    let (job, _) = start_brief(&mut m);
    let cancel = m.ai_summary.running.as_ref().unwrap().cancel.clone();
    m.update(key(KeyCode::Esc), Instant::now());
    assert!(cancel.is_cancelled());
    let o = m.ai_summary.overlay.as_ref().unwrap();
    assert_eq!(o.label, "Template · cancelled");
    assert!(matches!(&o.body, OverlayBody::Template { text } if text.contains("Renew passport")));
    // The late Finished event is ignored and nothing is cached.
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp("late", FinishReason::Stop)),
            cancelled: true,
        }),
        Instant::now(),
    );
    assert!(cmds.is_empty());
}

/// `esc` (or `enter`) while the overlay still shows "Preparing…" drops the queued
/// request, so the late `AiDbOp::Load` result sends nothing.
#[test]
fn esc_while_preparing_drops_the_pending_request() {
    for close in [KeyCode::Esc, KeyCode::Enter] {
        let mut m = fixture("dusk");
        m.update(key(KeyCode::Char('b')), Instant::now());
        let d = data(&m, SummaryKind::Brief, Context::All);
        let cmds = gathered(&mut m, d, Vec::new());
        assert!(cmds.iter().any(|c| matches!(
            c,
            EffectCmd::Db(DbRequest::Ai(AiDbOp::Load { start: true, .. }))
        )));
        assert!(matches!(
            m.ai_summary.overlay.as_ref().unwrap().body,
            OverlayBody::Loading
        ));
        assert!(m.ai.pending.is_some());
        m.update(key(close), Instant::now());
        assert!(m.ai_summary.overlay.is_none());
        assert!(m.ai.pending.is_none(), "{close:?} drops the queued request");
        let g = grants(&m);
        let cmds = loaded(&mut m, g);
        assert!(
            !cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))),
            "nothing sent after {close:?}: {cmds:?}"
        );
        assert!(m.ai.dialog.is_none());
        assert!(m.ai_summary.running.is_none());
        assert!(m.ai_summary.overlay.is_none());
    }
}

/// A summary overlay replaced by another summary while the first one's usage / consent load
/// is pending: the first request is dropped unsent (the `ai_db_result` guard), even though
/// `ai.pending` still holds it.
#[test]
fn replaced_overlay_while_loading_drops_the_first_request() {
    let mut m = fixture("dusk");
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    gathered(&mut m, d, Vec::new());
    assert!(m.ai.pending.is_some());
    // A second summary replaces the overlay before the first Load answers.
    let cmds = m.summary_open(SummaryKind::Daily, false);
    assert!(!cmds.is_empty());
    assert_eq!(
        m.ai_summary.overlay.as_ref().unwrap().kind,
        SummaryKind::Daily
    );
    assert!(m.ai.pending.is_some(), "the first request is still queued");
    let g = grants(&m);
    let cmds = loaded(&mut m, g);
    assert!(
        !cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))),
        "the replaced brief must not be sent: {cmds:?}"
    );
    assert!(m.ai.dialog.is_none());
    assert!(m.ai_summary.running.is_none());
    assert!(matches!(
        m.ai_summary.overlay.as_ref().unwrap().body,
        OverlayBody::Loading
    ));
}

#[test]
fn refusal_timeout_unconfigured_all_excluded_and_consent_declined_fall_back() {
    // Refusal.
    let mut m = fixture("dusk");
    let (job, _) = start_brief(&mut m);
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp("I can't help", FinishReason::Refusal)),
            cancelled: false,
        }),
        Instant::now(),
    );
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Put(_)))))
    );
    assert_eq!(
        m.ai_summary.overlay.as_ref().unwrap().label,
        "Template · AI declined to answer"
    );
    // Timeout.
    let mut m = fixture("dusk");
    let (job, _) = start_brief(&mut m);
    m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Err("AI request timed out (stream idle)".into()),
            cancelled: false,
        }),
        Instant::now(),
    );
    assert_eq!(
        m.ai_summary.overlay.as_ref().unwrap().label,
        "Template · AI timed out"
    );
    // Unconfigured: no key.
    let mut m = fixture("dusk");
    m.ai.env = Arc::new(MapEnv::new());
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    gathered(&mut m, d, Vec::new());
    let g = grants(&m);
    let cmds = loaded(&mut m, g);
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
    assert!(
        m.ai_summary
            .overlay
            .as_ref()
            .unwrap()
            .label
            .starts_with("Template · AI not configured")
    );
    assert!(
        m.toasts.is_empty(),
        "no error banner when AI is unconfigured"
    );
    // All excluded (@acme).
    let mut m = fixture("dusk");
    let a = acme(&m);
    m.active_context = Context::Workspace(a);
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::Workspace(a));
    gathered(&mut m, d, Vec::new());
    let g = grants(&m);
    let cmds = loaded(&mut m, g);
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
    let o = m.ai_summary.overlay.as_ref().unwrap();
    assert_eq!(o.label, "Template · AI off for @acme");
    assert!(
        matches!(&o.body, OverlayBody::Template { text } if text.contains("ACME-CONFIDENTIAL"))
    );
    // Consent declined.
    let mut m = fixture("dusk");
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    gathered(&mut m, d, Vec::new());
    loaded(&mut m, AiData::default());
    assert!(m.ai.dialog.is_some(), "consent dialog");
    m.update(key(KeyCode::Char('n')), Instant::now());
    assert_eq!(
        m.ai_summary.overlay.as_ref().unwrap().label,
        "Template · consent declined, nothing sent"
    );
}

fn cached_row(m: &Model, kind: SummaryKind, body: &str) -> AiSummaryRow {
    AiSummaryRow {
        kind: kind.key().into(),
        period: period(kind, at(0), &TimeZone::UTC).key,
        workspace_ids: vec![personal(m)],
        body: body.into(),
        provider: "fixture".into(),
        model: "fx-model".into(),
        created_at: at(-1800),
    }
}

const DIGEST: &str = "Terminals\n  Rust TUI frameworks compared - a map of the ecosystem.\nAI\n  Small models on laptops - local inference is now practical.";

fn with_cache(m: &mut Model) {
    let mut cache = HashMap::new();
    cache.insert(
        SummaryKind::Brief,
        vec![cached_row(m, SummaryKind::Brief, BRIEF)],
    );
    cache.insert(
        SummaryKind::Digest,
        vec![cached_row(m, SummaryKind::Digest, DIGEST)],
    );
    m.update(
        Message::Db(DbResponse::AiSummary(SummaryDbResult::Cache(Ok(cache)))),
        Instant::now(),
    );
}

#[test]
fn cached_brief_renders_with_zero_requests_and_a_flip_invalidates_it() {
    let mut m = fixture("dusk");
    with_cache(&mut m);
    let home = render_buf(&m, 120, 40);
    assert!(home.contains("Start with #1 Renew passport"), "{home}");
    assert!(home.contains("Small models on laptops"));
    // `b` with a valid cached row: no AI load, no request.
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    let row = cached_row(&m, SummaryKind::Brief, BRIEF);
    let cmds = gathered(&mut m, d, vec![row]);
    assert!(cmds.is_empty(), "{cmds:?}");
    let o = m.ai_summary.overlay.as_ref().unwrap();
    assert!(matches!(o.body, OverlayBody::Ai { cached: true, .. }));
    assert!(o.label.contains("cached 08:42"), "{}", o.label);
    m.update(key(KeyCode::Esc), Instant::now());
    assert!(m.ai_summary.overlay.is_none());
    m.update(key(KeyCode::Esc), Instant::now()); // collapse the expanded brief widget
    m.home.expanded = false;

    // Flip personal to ai = false: the in-memory rows drop at once; the template returns.
    let mut snap_ws = m.workspaces.clone();
    snap_ws
        .iter_mut()
        .find(|w| w.slug == "personal")
        .unwrap()
        .ai_enabled = Some(false);
    m.apply_snapshot(muster_tui::StoreSnapshot {
        workspaces: snap_ws,
        tasks: m.tasks.clone(),
        data_version: 2,
        ..muster_tui::StoreSnapshot::default()
    });
    assert!(m.summary_cached(SummaryKind::Brief).is_none());
    let home = render_buf(&m, 120, 40);
    assert!(!home.contains("Start with #1 Renew passport"));
    assert!(home.contains("Template · r for an AI digest"), "{home}");
    // And the cache is re-read from SQLite on the next tick.
    let cmds = m.update(Message::Tick(Instant::now()), Instant::now());
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::LoadCache { .. }))
    )));
}

#[test]
fn home_r_on_a_focused_digest_regenerates() {
    let mut m = fixture("dusk");
    m.home.focused = 1;
    let cmds = m.update(key(KeyCode::Char('r')), Instant::now());
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Gather {
            kind: SummaryKind::Digest,
            regenerate: true,
            ..
        }))
    )));
}

#[test]
fn p99_ai_payload_uses_the_request_window_not_the_calendar_range() {
    let mut m = fixture("dusk");
    let cmds = m.ai_start_test();
    let window = cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
            start: true,
            window,
        })) => Some(*window),
        _ => None,
    });
    let w = window.unwrap().expect("today's window");
    assert_eq!(w.from, "2026-12-15T00:00:00Z".parse().unwrap());
    let today = event(personal(&m), "Today standup", 3600, 15);
    let g = grants(&m);
    m.update(
        Message::Db(DbResponse::Ai(AiDbResult {
            data: Ok(g),
            start: true,
            events: vec![today],
        })),
        Instant::now(),
    );
    let d = m.ai.dialog.as_ref().expect("dialog");
    let body = d.prepared.body().to_string();
    assert!(body.contains("Today standup"));
    assert!(
        !body.contains("FAR-FUTURE"),
        "Calendar screen events never reach the payload"
    );
}

fn overlay_states(theme: &str) -> Vec<(&'static str, Model)> {
    let mut out = Vec::new();
    let mut m = fixture(theme);
    let (job, _) = start_brief(&mut m);
    m.update(
        Message::Ai(AiEvent::Delta {
            job,
            text: "Good morning. Gym at 12:00; one busy".into(),
        }),
        Instant::now(),
    );
    out.push(("brief_streaming", m.clone()));
    m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp(BRIEF, FinishReason::Stop)),
            cancelled: false,
        }),
        Instant::now(),
    );
    out.push(("brief_done", m));
    let mut m = fixture(theme);
    let a = acme(&m);
    m.active_context = Context::Workspace(a);
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::Workspace(a));
    gathered(&mut m, d, Vec::new());
    let g = grants(&m);
    loaded(&mut m, g);
    out.push(("brief_template", m));
    let mut m = fixture(theme);
    with_cache(&mut m);
    out.push(("home_cached", m));
    out
}

#[test]
fn snapshots_overlay_and_home_widgets() {
    for theme in ["dusk", "light"] {
        for (name, m) in overlay_states(theme) {
            for (w, h) in [(80, 24), (120, 40), (200, 60)] {
                insta::assert_snapshot!(
                    format!("{name}_{w}x{h}_{theme}"),
                    muster_tui::snapshot::styled(render_buf(&m, w, h))
                );
            }
        }
    }
}

/// AC-C5: in ASCII icon mode every `AI`/`Template` header (consent dialog, streaming, done,
/// cached, template, Home widgets) uses the ASCII separator, and an accented workspace name in
/// the scope pill is shown as the user typed it.
#[test]
fn c5_ascii_mode_summary_headers_use_ascii_separators_and_keep_names() {
    const NAME: &str = "Caf\u{e9} Zo\u{eb}";
    let ascii_fixture = || {
        let mut m = fixture("dusk");
        m.config.config.ui.icons = IconSet::Ascii;
        m.glyphs = muster_tui::icons::Glyphs::new(IconSet::Ascii);
        m.workspaces
            .iter_mut()
            .find(|w| w.slug == "personal")
            .unwrap()
            .name = NAME.into();
        m
    };
    let check = |m: &Model, want: &str| {
        for (w, h) in [(80, 24), (120, 40)] {
            let out = render_buf(m, w, h);
            assert!(out.contains(want), "{w}x{h}: `{want}` missing\n{out}");
            // The modal can cover part of the name in the sidebar, so skip its letters.
            let bad: Vec<char> = out
                .chars()
                .filter(|c| !c.is_ascii() && !NAME.contains(*c))
                .collect();
            assert!(bad.is_empty(), "{w}x{h}: non-ASCII {bad:?}\n{out}");
        }
    };
    let pill = format!("AI | fixture | {NAME} | 1 workspace excluded");

    // Streaming, then done.
    let mut m = ascii_fixture();
    let (job, _) = start_brief(&mut m);
    check(&m, &pill);
    m.update(
        Message::Ai(AiEvent::Finished {
            job,
            result: Ok(resp(BRIEF, FinishReason::Stop)),
            cancelled: false,
        }),
        Instant::now(),
    );
    check(&m, "AI | fixture | fx-model");

    // Template fallback.
    let mut m = ascii_fixture();
    start_brief(&mut m);
    m.update(key(KeyCode::Esc), Instant::now());
    check(&m, "Template | cancelled");

    // Consent dialog title.
    let mut m = ascii_fixture();
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    gathered(&mut m, d, Vec::new());
    loaded(&mut m, AiData::default());
    assert!(m.ai.dialog.is_some(), "consent dialog");
    check(&m, &pill);

    // Cached rows: Home widgets, then the overlay.
    let mut m = ascii_fixture();
    with_cache(&mut m);
    check(&m, "AI | fixture | fx-model | 08:42");
    m.update(key(KeyCode::Char('b')), Instant::now());
    let d = data(&m, SummaryKind::Brief, Context::All);
    let row = cached_row(&m, SummaryKind::Brief, BRIEF);
    gathered(&mut m, d, vec![row]);
    check(&m, "AI | fixture | fx-model | cached 08:42");
}
