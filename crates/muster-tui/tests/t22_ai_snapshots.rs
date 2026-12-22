//! `insta` snapshots and journeys: Settings → AI, the consent dialog, the `ctrl-p` payload
//! preview, the budget soft stop and the running dialog with its scope pill, at `80x24`,
//! `120x40`, `200x60` x Dark (`dusk`) / Light on the default `rail` preset; plus the consent →
//! preview → send → usage journey driven through `Model::update` (fake env, in-memory secrets,
//! no network: the worker is never started here).

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_ai::wire::{ChatResponse, FinishReason, Usage};
use muster_ai::{CredentialSource, MapEnv};
use muster_core::config::{IconSet, UiPreset};
use muster_core::{DisplayId, MusterConfig, Task, Workspace, WorkspaceKind};
use muster_store::{AiConsent, AiRepo, AiUsageTotals, Store};
use muster_tui::ai_ui::{AiData, AiDbOp, AiDbResult, AiStage, handle_ai_op};
use muster_tui::ai_worker::AiEvent;
use muster_tui::home::settings::SettingsTab;
use muster_tui::{ColorCapability, DbRequest, DbResponse, EffectCmd, Message, Model, Screen, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-12-15T09:12:00Z.
const REF: i64 = 1_797_325_920;
const KEY: &str = "sk-ant-fixture-tui-0000000000";

fn at(offset: i64) -> Timestamp {
    Timestamp::from_second(REF)
        .unwrap()
        .checked_add(SignedDuration::from_secs(offset))
        .unwrap()
}

fn totals(provider: &str, input: u64, output: u64, cache: u64, counted: bool) -> AiUsageTotals {
    AiUsageTotals {
        provider: provider.into(),
        model: if counted {
            "claude-opus-5-5"
        } else {
            "local-model"
        }
        .into(),
        requests: 3,
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache,
        counts_toward_budget: counted,
    }
}

fn fixture(theme: &str) -> Model {
    let ts = at(0);
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    cfg.config.ai.providers.insert(
        "ollama".into(),
        muster_core::config::AiProviderConfig {
            default_model: Some("local-model".into()),
            ..Default::default()
        },
    );
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    model.reference_now = Some(ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.ai.env = Arc::new(MapEnv::with(&[("ANTHROPIC_API_KEY", KEY)]));
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let t1 = Task::new(
        DisplayId::new(1).unwrap(),
        "Renew passport",
        personal.id,
        ts,
    )
    .unwrap();
    let mut t2 = Task::new(
        DisplayId::new(2).unwrap(),
        "Plan weekend hike",
        personal.id,
        ts,
    )
    .unwrap();
    t2.description = "Map at /Users/someone/maps/hike.gpx".into();
    let t3 = Task::new(
        DisplayId::new(3).unwrap(),
        "ACME-CONFIDENTIAL roadmap",
        acme.id,
        ts,
    )
    .unwrap();
    model.apply_snapshot(muster_tui::StoreSnapshot {
        workspaces: vec![personal, acme],
        tasks: vec![t1, t2, t3],
        data_version: 1,
        ..muster_tui::StoreSnapshot::default()
    });
    model.screen = Screen::Settings;
    model.home.settings.tab = SettingsTab::Ai;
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

fn key(code: KeyCode) -> Message {
    Message::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl_p() -> Message {
    Message::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))
}

/// Feed the DB worker's answer to `Load { start: true }`.
fn loaded(model: &mut Model, data: AiData) -> Vec<EffectCmd> {
    model.update(
        Message::Db(DbResponse::Ai(AiDbResult {
            data: Ok(data),
            start: true,
            events: Vec::new(),
        })),
        Instant::now(),
    )
}

fn start(model: &mut Model, data: AiData) -> Vec<EffectCmd> {
    let cmds = model.ai_start_test();
    assert!(matches!(
        cmds.as_slice(),
        [EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
            start: true,
            ..
        }))]
    ));
    loaded(model, data)
}

fn warn_usage() -> AiData {
    AiData {
        month_usage: vec![
            totals("anthropic", 3_600_000, 500_000, 0, true),
            totals("ollama", 200_000, 40_000, 0, false),
        ],
        grants: Vec::new(),
    }
}

fn granted(model: &Model) -> Vec<AiConsent> {
    vec![AiConsent {
        provider: "anthropic".into(),
        workspace_ids: model.workspaces.iter().map(|w| w.id).collect(),
        granted_at: at(-60),
    }]
}

#[derive(Clone, Copy)]
enum State {
    Settings,
    Consent,
    Preview,
    Budget,
    Running,
}

fn state(theme: &str, s: State) -> Model {
    let mut m = fixture(theme);
    match s {
        State::Settings => {
            m.ai.data = warn_usage();
            m.ai_refresh_panel();
        }
        State::Consent | State::Preview => {
            start(&mut m, warn_usage());
            if matches!(s, State::Preview) {
                m.update(ctrl_p(), Instant::now());
            }
        }
        State::Budget => {
            let mut data = warn_usage();
            data.month_usage[0].input_tokens = 5_100_000;
            data.grants = granted(&m);
            start(&mut m, data);
        }
        State::Running => {
            let mut data = warn_usage();
            data.grants = granted(&m);
            start(&mut m, data);
            let job = m.ai.dialog.as_ref().unwrap().job;
            m.update(
                Message::Ai(AiEvent::Delta {
                    job,
                    text: "The context has 2 tasks, 0 events and 0 busy intervals.".into(),
                }),
                Instant::now(),
            );
        }
    }
    m.toasts.clear();
    m
}

macro_rules! snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal, $state:expr, $needles:expr) => {
        #[test]
        fn $name() {
            let m = state($theme, $state);
            let out = render_buf(&m, $w, $h);
            for needle in $needles {
                assert!(out.contains(needle), "`{needle}` missing:\n{out}");
            }
            assert!(!out.contains(KEY), "key rendered:\n{out}");
            assert!(
                !out.contains("ACME-CONFIDENTIAL"),
                "excluded title rendered:\n{out}"
            );
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

const SETTINGS: [&str; 4] = [
    "AI budget 82% used",
    "anthropic",
    "env (ANTHROPIC_API_KEY)",
    "Routing",
];
const CONSENT: [&str; 4] = [
    "AI · Anthropic · Personal · 1 workspace excluded",
    "First AI request",
    "Acme Corp (AI off)",
    "ctrl-p",
];
const PREVIEW: [&str; 4] = [
    "Exact request",
    "x-api-key: [REDACTED]",
    "POST https://api.anthropic.com/v1/messages",
    "\"model\": \"claude-opus-5-5\"",
];
const BUDGET: [&str; 3] = [
    "Monthly AI budget reached",
    "Allow once",
    "Raise budget in Settings",
];
const RUNNING: [&str; 2] = [
    "AI · Anthropic · Personal · 1 workspace excluded",
    "The context has 2 tasks",
];

snap!(
    ai_settings_80x24_dusk,
    "dusk",
    80,
    24,
    State::Settings,
    ["AI budget 82% used", "anthropic"]
);
snap!(
    ai_settings_80x24_light,
    "light",
    80,
    24,
    State::Settings,
    ["AI budget 82% used", "anthropic"]
);
snap!(
    ai_settings_120x40_dusk,
    "dusk",
    120,
    40,
    State::Settings,
    SETTINGS
);
snap!(
    ai_settings_120x40_light,
    "light",
    120,
    40,
    State::Settings,
    SETTINGS
);
snap!(
    ai_settings_200x60_dusk,
    "dusk",
    200,
    60,
    State::Settings,
    SETTINGS
);
snap!(
    ai_settings_200x60_light,
    "light",
    200,
    60,
    State::Settings,
    SETTINGS
);
snap!(
    ai_consent_80x24_dusk,
    "dusk",
    80,
    24,
    State::Consent,
    ["First AI request", "ctrl-p"]
);
snap!(
    ai_consent_80x24_light,
    "light",
    80,
    24,
    State::Consent,
    ["First AI request", "ctrl-p"]
);
snap!(
    ai_consent_120x40_dusk,
    "dusk",
    120,
    40,
    State::Consent,
    CONSENT
);
snap!(
    ai_consent_120x40_light,
    "light",
    120,
    40,
    State::Consent,
    CONSENT
);
snap!(
    ai_consent_200x60_dusk,
    "dusk",
    200,
    60,
    State::Consent,
    CONSENT
);
snap!(
    ai_consent_200x60_light,
    "light",
    200,
    60,
    State::Consent,
    CONSENT
);
snap!(
    ai_preview_80x24_dusk,
    "dusk",
    80,
    24,
    State::Preview,
    ["Exact request", "x-api-key: [REDACTED]"]
);
snap!(
    ai_preview_80x24_light,
    "light",
    80,
    24,
    State::Preview,
    ["Exact request", "x-api-key: [REDACTED]"]
);
snap!(
    ai_preview_120x40_dusk,
    "dusk",
    120,
    40,
    State::Preview,
    PREVIEW
);
snap!(
    ai_preview_120x40_light,
    "light",
    120,
    40,
    State::Preview,
    PREVIEW
);
snap!(
    ai_preview_200x60_dusk,
    "dusk",
    200,
    60,
    State::Preview,
    PREVIEW
);
snap!(
    ai_preview_200x60_light,
    "light",
    200,
    60,
    State::Preview,
    PREVIEW
);
snap!(ai_budget_80x24_dusk, "dusk", 80, 24, State::Budget, BUDGET);
snap!(
    ai_budget_80x24_light,
    "light",
    80,
    24,
    State::Budget,
    BUDGET
);
snap!(
    ai_budget_120x40_dusk,
    "dusk",
    120,
    40,
    State::Budget,
    BUDGET
);
snap!(
    ai_budget_120x40_light,
    "light",
    120,
    40,
    State::Budget,
    BUDGET
);
snap!(
    ai_budget_200x60_dusk,
    "dusk",
    200,
    60,
    State::Budget,
    BUDGET
);
snap!(
    ai_budget_200x60_light,
    "light",
    200,
    60,
    State::Budget,
    BUDGET
);
snap!(
    ai_running_80x24_dusk,
    "dusk",
    80,
    24,
    State::Running,
    ["The context has 2 tasks"]
);
snap!(
    ai_running_80x24_light,
    "light",
    80,
    24,
    State::Running,
    ["The context has 2 tasks"]
);
snap!(
    ai_running_120x40_dusk,
    "dusk",
    120,
    40,
    State::Running,
    RUNNING
);
snap!(
    ai_running_120x40_light,
    "light",
    120,
    40,
    State::Running,
    RUNNING
);
snap!(
    ai_running_200x60_dusk,
    "dusk",
    200,
    60,
    State::Running,
    RUNNING
);
snap!(
    ai_running_200x60_light,
    "light",
    200,
    60,
    State::Running,
    RUNNING
);

#[test]
fn consent_preview_send_and_usage_journey() {
    let mut m = fixture("dusk");
    let cmds = start(&mut m, AiData::default());
    assert!(cmds.is_empty(), "nothing is sent before consent");
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Consent(_)
    ));

    // ctrl-p shows the exact payload, then esc returns to the consent prompt.
    m.update(ctrl_p(), Instant::now());
    let d = m.ai.dialog.as_ref().unwrap();
    assert!(matches!(d.stage, AiStage::Preview { back: Some(_), .. }));
    let preview = d.prepared.preview();
    assert!(preview.contains("POST https://api.anthropic.com/v1/messages"));
    assert!(preview.contains("x-api-key: [REDACTED]"));
    assert!(!preview.contains(KEY));
    assert!(!preview.contains("ACME-CONFIDENTIAL"));
    assert!(!preview.contains("/Users/someone"));
    assert!(preview.contains("[path]"));
    m.update(key(KeyCode::Esc), Instant::now());
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Consent(_)
    ));

    // y: consent persisted, request queued for the worker.
    let cmds = m.update(key(KeyCode::Char('y')), Instant::now());
    let grant = cmds.iter().find_map(|c| match c {
        EffectCmd::Db(DbRequest::Ai(AiDbOp::GrantConsent {
            provider,
            workspace_ids,
        })) => Some((provider.clone(), workspace_ids.len())),
        _ => None,
    });
    assert_eq!(grant, Some(("anthropic".to_owned(), 1)));
    let job = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Ai(job) => Some(job.clone()),
            _ => None,
        })
        .expect("request sent after consent");
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Running { .. }
    ));

    // Streamed deltas, then completion records usage.
    m.update(
        Message::Ai(AiEvent::Delta {
            job: job.job,
            text: "Hello".into(),
        }),
        Instant::now(),
    );
    let cmds = m.update(
        Message::Ai(AiEvent::Finished {
            job: job.job,
            result: Ok(ChatResponse {
                text: "Hello".into(),
                finish: FinishReason::Stop,
                usage: Usage {
                    input_tokens: 100,
                    output_tokens: 5,
                    cache_read_tokens: 40,
                },
            }),
            cancelled: false,
        }),
        Instant::now(),
    );
    let row = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Db(DbRequest::Ai(AiDbOp::RecordUsage(row))) => Some(row.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (
            row.provider.as_str(),
            row.feature.as_str(),
            row.input_tokens,
            row.cache_read_tokens
        ),
        ("anthropic", "test", 100, 40)
    );
    assert!(row.counts_toward_budget);
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Done { .. }
    ));
    m.update(key(KeyCode::Enter), Instant::now());
    assert!(m.ai.dialog.is_none());

    // The optimistic grant means the next request skips consent.
    let grants = m.ai.data.grants.clone();
    let cmds = start(
        &mut m,
        AiData {
            grants,
            ..AiData::default()
        },
    );
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
}

#[test]
fn budget_soft_stop_allow_once_and_raise_in_settings() {
    let mut m = fixture("dusk");
    let mut data = warn_usage();
    data.month_usage[0].input_tokens = 5_100_000;
    data.grants = granted(&m);
    let cmds = start(&mut m, data.clone());
    assert!(cmds.is_empty());
    assert_eq!(m.ai.dialog.as_ref().unwrap().stage, AiStage::BudgetStop);
    let cmds = m.update(key(KeyCode::Char('o')), Instant::now());
    assert!(
        cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))),
        "Allow once sends"
    );

    // "Raise budget in Settings" jumps to Settings → AI without sending.
    let mut m = fixture("dusk");
    m.screen = Screen::Tasks;
    data.grants = granted(&m);
    start(&mut m, data);
    assert_eq!(m.ai.dialog.as_ref().unwrap().stage, AiStage::BudgetStop);
    let cmds = m.update(key(KeyCode::Char('s')), Instant::now());
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
    assert!(m.ai.dialog.is_none());
    assert_eq!(m.screen, Screen::Settings);
    assert_eq!(m.home.settings.tab, SettingsTab::Ai);
    let before = m.config.config.ai.monthly_token_budget;
    m.update(key(KeyCode::Char('+')), Instant::now());
    assert_eq!(m.config.config.ai.monthly_token_budget, before + 1_000_000);
}

#[test]
fn esc_cancels_a_running_request_and_always_preview_gates_sending() {
    let mut m = fixture("dusk");
    let data = AiData {
        grants: granted(&m),
        ..AiData::default()
    };
    let cmds = start(&mut m, data.clone());
    let job = cmds
        .iter()
        .find_map(|c| match c {
            EffectCmd::Ai(job) => Some(job.clone()),
            _ => None,
        })
        .unwrap();
    m.update(key(KeyCode::Esc), Instant::now());
    assert!(
        job.cancel.is_cancelled(),
        "esc fires the shared cancel token"
    );
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Failed(ref msg) if msg.contains("Cancelled")
    ));
    m.update(key(KeyCode::Esc), Instant::now());

    m.config.config.ai.always_preview = true;
    let cmds = start(&mut m, data);
    assert!(cmds.is_empty());
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Preview { back: None, .. }
    ));
    let cmds = m.update(key(KeyCode::Enter), Instant::now());
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
}

#[test]
fn no_provider_or_no_eligible_workspace_declines_with_a_toast() {
    let mut m = fixture("dusk");
    m.ai.env = Arc::new(MapEnv::new());
    let cmds = start(&mut m, AiData::default());
    assert!(cmds.is_empty() && m.ai.dialog.is_none());
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("muster auth ai"))
    );

    let mut m = fixture("dusk");
    for ws in &mut m.workspaces {
        ws.ai_enabled = Some(false);
    }
    start(&mut m, AiData::default());
    assert!(m.ai.dialog.is_none());
    assert!(
        m.toasts
            .iter()
            .any(|t| t.message.contains("AI off for All"))
    );
}

#[test]
fn settings_tab_loads_on_visit_and_db_ops_persist() {
    let mut m = fixture("dusk");
    let cmds = m.update(Message::Tick(Instant::now()), Instant::now());
    assert!(cmds.iter().any(|c| matches!(
        c,
        EffectCmd::Db(DbRequest::Ai(AiDbOp::Load { start: false, .. }))
    )));
    let row =
        m.ai.panel
            .providers
            .iter()
            .find(|p| p.id == "anthropic")
            .unwrap();
    assert_eq!(
        row.credential,
        Ok(CredentialSource::Env("ANTHROPIC_API_KEY".into()))
    );
    // Only once per visit.
    let cmds = m.update(Message::Tick(Instant::now()), Instant::now());
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::Ai(_))))
    );

    let mut store = Store::open_in_memory().unwrap();
    let ws = m.workspaces[0].id;
    handle_ai_op(
        &mut store,
        AiDbOp::GrantConsent {
            provider: "anthropic".into(),
            workspace_ids: vec![ws],
        },
    );
    let DbResponse::Ai(res) = handle_ai_op(
        &mut store,
        AiDbOp::RecordUsage(muster_store::NewAiUsage {
            provider: "ollama".into(),
            model: "local-model".into(),
            feature: "test".into(),
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 0,
            counts_toward_budget: false,
            cost_usd: Some(0.0),
        }),
    ) else {
        panic!("ai response");
    };
    let data = res.data.unwrap();
    assert_eq!(data.grants[0].workspace_ids, vec![ws]);
    assert_eq!(data.month_usage[0].provider, "ollama");
    assert_eq!(AiRepo::consents(store.connection()).unwrap().len(), 1);
}

/// The optimistic in-session grant merges the consented ids into the provider's
/// earlier grant (as the store does) instead of replacing it with the narrower list.
#[test]
fn p90_optimistic_grant_merges_with_the_earlier_grant() {
    let mut m = fixture("dusk");
    let earlier = muster_core::WorkspaceId::new();
    let cmds = start(
        &mut m,
        AiData {
            grants: vec![AiConsent {
                provider: "anthropic".into(),
                workspace_ids: vec![earlier],
                granted_at: at(-60),
            }],
            ..AiData::default()
        },
    );
    assert!(cmds.is_empty(), "a newly eligible workspace asks first");
    m.update(key(KeyCode::Char('y')), Instant::now());
    let grant =
        m.ai.data
            .grants
            .iter()
            .find(|g| g.provider == "anthropic")
            .unwrap();
    assert!(grant.workspace_ids.contains(&earlier), "{grant:?}");
    assert!(grant.workspace_ids.len() >= 2, "{grant:?}");
}

/// Scrolling the preview stops at its last line; it never scrolls into blank rows, and
/// `k` moves up at once after holding `j` (no hidden overshoot to work off).
#[test]
fn p92_preview_scroll_is_clamped_to_the_last_line() {
    let mut m = state("dusk", State::Preview);
    let first = render_buf(&m, 120, 40);
    for _ in 0..500 {
        m.update(key(KeyCode::Char('j')), Instant::now());
        render_buf(&m, 120, 40);
    }
    let bottom = render_buf(&m, 120, 40);
    let scroll = |m: &Model| match &m.ai.dialog.as_ref().unwrap().stage {
        AiStage::Preview { scroll, .. } => *scroll,
        _ => panic!("preview expected"),
    };
    let max = scroll(&m);
    assert!(max > 0 && max < 500, "clamped scroll {max}");
    // The body still shows text on its first row (not blank space past the end).
    let body_row = bottom
        .lines()
        .find(|l| {
            l.contains('│')
                && !l
                    .trim_matches(|c: char| c == '│' || c.is_whitespace())
                    .is_empty()
        })
        .unwrap_or_default();
    assert!(!body_row.is_empty(), "{bottom}");
    assert_ne!(first, bottom, "scrolled");
    m.update(key(KeyCode::PageDown), Instant::now());
    m.update(key(KeyCode::Char(' ')), Instant::now());
    assert_eq!(scroll(&m), max, "page down stays clamped");
    m.update(key(KeyCode::Char('k')), Instant::now());
    assert_eq!(scroll(&m), max - 1, "k moves up at once");
}

/// The Settings > AI body starts one column in from the border, like the Sync tab.
#[test]
fn p98_ai_tab_body_has_a_one_column_inset() {
    let m = state("dusk", State::Settings);
    for (w, h) in [(80, 24), (120, 40), (200, 60)] {
        let screen = render_buf(&m, w, h);
        let row = screen
            .lines()
            .find(|l| l.contains("Provider "))
            .unwrap_or_else(|| panic!("{w}x{h}:\n{screen}"));
        let before: String = row
            .split("Provider ")
            .next()
            .unwrap()
            .chars()
            .rev()
            .take(2)
            .collect();
        assert_eq!(before, " │", "{w}x{h}: {row}");
    }
}

/// A hand edit to `config.toml` `[workspaces.*]` privacy keys made while the TUI is open is
/// applied before an interactive AI request is sent: a request prepared before the edit is not
/// sent, the file is applied, and a request prepared under an older workspace list is refused
/// even when nothing is left to apply.
#[test]
fn hand_edited_workspace_privacy_blocks_a_stale_send() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, "[workspaces.personal]\nkind = \"personal\"\n").unwrap();
    let mut m = fixture("dusk");
    m.home.paths.config_file = Some(config_path.clone());
    m.config.config.ai.always_preview = true;
    let data = AiData {
        grants: granted(&m),
        ..AiData::default()
    };
    let cmds = start(&mut m, data.clone());
    assert!(cmds.is_empty());
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Preview { .. }
    ));

    // Personal turned off by hand while the preview is open.
    std::fs::write(
        &config_path,
        "[workspaces.personal]\nkind = \"personal\"\nai = false\n",
    )
    .unwrap();
    let cmds = m.update(key(KeyCode::Enter), Instant::now());
    assert!(
        !cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))),
        "not sent"
    );
    let tables = match cmds.as_slice() {
        [
            EffectCmd::Db(DbRequest::Workspace(
                muster_tui::home::workspace_db::WorkspaceOp::ApplyConfig(tables),
            )),
        ] => tables.clone(),
        other => panic!("expected ApplyConfig, got {other:?}"),
    };
    assert_eq!(tables["personal"].ai, Some(false));
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Failed(ref msg) if msg.starts_with("Not sent")
    ));
    m.update(key(KeyCode::Esc), Instant::now());

    // The DB worker applied it; the next request no longer includes Personal's data.
    let mut ws = m.workspaces.clone();
    ws.iter_mut()
        .find(|w| w.slug == "personal")
        .unwrap()
        .ai_enabled = Some(false);
    m.update(
        Message::Db(DbResponse::WorkspaceConfigApplied {
            snapshot: muster_tui::StoreSnapshot {
                workspaces: ws,
                tasks: m.tasks.clone(),
                data_version: 2,
                ..muster_tui::StoreSnapshot::default()
            },
            updated: vec!["personal".into()],
            warnings: Vec::new(),
        }),
        Instant::now(),
    );
    let cmds = m.ai_start_test();
    let cmds: Vec<EffectCmd> = cmds.into_iter().chain(loaded(&mut m, data)).collect();
    assert!(
        !cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))),
        "Personal is off now and Acme is off by kind: nothing eligible to send"
    );
}

/// A request prepared under one workspace list is not sent once the list changed (another
/// process changed a workspace's privacy settings while the preview was open).
#[test]
fn workspace_list_change_while_previewing_refuses_the_send() {
    let mut m = fixture("dusk");
    m.config.config.ai.always_preview = true;
    let data = AiData {
        grants: granted(&m),
        ..AiData::default()
    };
    assert!(start(&mut m, data).is_empty());
    let mut ws = m.workspaces.clone();
    ws.iter_mut()
        .find(|w| w.slug == "personal")
        .unwrap()
        .ai_enabled = Some(false);
    m.apply_snapshot(muster_tui::StoreSnapshot {
        workspaces: ws,
        tasks: m.tasks.clone(),
        data_version: 2,
        ..muster_tui::StoreSnapshot::default()
    });
    let cmds = m.update(key(KeyCode::Enter), Instant::now());
    assert!(!cmds.iter().any(|c| matches!(c, EffectCmd::Ai(_))));
    assert!(matches!(
        m.ai.dialog.as_ref().unwrap().stage,
        AiStage::Failed(ref msg) if msg.starts_with("Not sent")
    ));
}

/// AC-C5: the Settings AI month estimate of a model without a price is an ASCII dash in ASCII
/// icon mode (and stays `\u{2014}` in unicode mode).
#[test]
fn c5_unknown_price_dash_follows_the_icon_set() {
    for (icons, dash) in [(IconSet::Ascii, "-"), (IconSet::Unicode, "\u{2014}")] {
        let mut m = fixture("dusk");
        m.config.config.ui.icons = icons;
        m.glyphs = muster_tui::icons::Glyphs::new(icons);
        let mut data = warn_usage();
        data.month_usage[0].model = "model-without-a-price".into();
        m.ai.data = data;
        m.ai_refresh_panel();
        let out = render_buf(&m, 120, 40);
        let row = out
            .lines()
            .find(|l| l.contains("anthropic") && l.contains("3.6M"))
            .unwrap_or_else(|| panic!("anthropic row\n{out}"));
        assert!(row.contains(&format!(" {dash} ")), "{row}");
        if icons == IconSet::Ascii {
            let bad: Vec<char> = out.chars().filter(|c| !c.is_ascii()).collect();
            assert!(bad.is_empty(), "non-ASCII {bad:?}\n{out}");
        }
    }
}
