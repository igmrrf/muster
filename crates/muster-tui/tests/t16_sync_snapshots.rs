//! `insta` snapshots and journeys: Settings → Sync (list and inspect) and every status pill
//! state (syncing / errors / rate-limited / auth expired; hidden when healthy) at `80x24`,
//! `120x40`, `200x60` x Dark (`dusk`) / Light on the default `rail` preset, plus the `,` → Sync
//! key journey and the single-toast rule driven through `Model::update`.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_core::config::{IconSet, UiPreset};
use muster_core::{DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind};
use muster_store::{AuthState, OutboxOp, OutboxStatus, SyncAccount, SyncConflict, SyncHealth};
use muster_tui::home::settings::SettingsTab;
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-12-15T09:12:00Z.
const REF: i64 = 1_797_325_920;

fn at(offset: i64) -> Timestamp {
    Timestamp::from_second(REF)
        .unwrap()
        .checked_add(SignedDuration::from_secs(offset))
        .unwrap()
}

fn account(id: &str, auth: AuthState) -> SyncAccount {
    SyncAccount {
        provider: "fixture".into(),
        account_id: id.into(),
        label: None,
        enabled: true,
        push_status: true,
        push_worklogs: false,
        auth_state: auth,
        last_pull_at: Some(at(-120)),
        last_full_at: Some(at(-3600)),
        last_push_at: None,
        last_success_at: Some(at(-120)),
        rate_limited_until: None,
        last_error: None,
        updated_at: at(-60),
    }
}

fn op(
    id: &str,
    task: &Task,
    status: OutboxStatus,
    error: Option<&str>,
    retry_in: Option<i64>,
) -> OutboxOp {
    OutboxOp {
        id: id.into(),
        provider: "fixture".into(),
        account_id: Some("alpha".into()),
        entity_type: "task".into(),
        entity_id: task.id.to_string(),
        operation: "status".into(),
        payload_json: r#"{"from":"todo","remote_id":"r1","to":"done"}"#.into(),
        status,
        attempts: 2,
        retries: 1,
        next_retry_at: retry_in.map(at),
        last_error: error.map(str::to_owned),
        created_at: at(-300),
        updated_at: at(-30),
    }
}

#[derive(Clone, Copy)]
enum Pill {
    Healthy,
    Syncing,
    Errors,
    RateLimited,
    AuthExpired,
}

fn fixture(theme: &str, pill: Pill) -> Model {
    let ts = at(0);
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    model.reference_now = Some(ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Fix login redirect", ws.id, ts).unwrap();
    t1.status = TaskStatus::Done;
    let t2 = Task::new(
        DisplayId::new(2).unwrap(),
        "Review release notes",
        ws.id,
        ts,
    )
    .unwrap();
    let t3 = Task::new(DisplayId::new(3).unwrap(), "Plan sprint goals", ws.id, ts).unwrap();

    let mut alpha = account("alpha", AuthState::Ok);
    let mut beta = account("beta", AuthState::Ok);
    let mut health = SyncHealth::default();
    match pill {
        Pill::Healthy => {}
        Pill::Syncing => health.in_flight = 1,
        Pill::Errors => {
            health.failed = 2;
            health.ops = vec![
                op(
                    "01OPFAILED0000000000000001",
                    &t1,
                    OutboxStatus::Failed,
                    Some("HTTP 404: not found"),
                    None,
                ),
                op(
                    "01OPFAILED0000000000000002",
                    &t2,
                    OutboxStatus::Failed,
                    Some("HTTP 422: invalid transition"),
                    None,
                ),
            ];
        }
        Pill::RateLimited => {
            alpha.rate_limited_until = Some(at(240));
            alpha.last_error = Some("HTTP 429: slow down".into());
            health.pending = 1;
            health.ops = vec![op(
                "01OPPENDING000000000000001",
                &t1,
                OutboxStatus::Pending,
                Some("HTTP 429: slow down"),
                Some(240),
            )];
        }
        Pill::AuthExpired => {
            beta.auth_state = AuthState::Expired;
            beta.last_error = Some("HTTP 401: bad credentials".into());
            alpha.rate_limited_until = Some(at(240));
            health.pending = 2;
            health.failed = 1;
            health.ops = vec![
                op(
                    "01OPPENDING000000000000001",
                    &t1,
                    OutboxStatus::Pending,
                    Some("HTTP 500: boom (retry 1/5)"),
                    Some(25),
                ),
                op(
                    "01OPPENDING000000000000002",
                    &t2,
                    OutboxStatus::Pending,
                    None,
                    None,
                ),
                op(
                    "01OPFAILED0000000000000003",
                    &t3,
                    OutboxStatus::Failed,
                    Some("HTTP 401: bad credentials"),
                    None,
                ),
            ];
            health.conflicts = vec![SyncConflict {
                id: "01CONFLICT0000000000000001".into(),
                provider: "fixture".into(),
                account_id: Some("alpha".into()),
                outbox_id: None,
                entity_type: "task".into(),
                entity_id: t2.id.to_string(),
                summary: "task changed remotely while a local status was pending".into(),
                local_json: r#"{"to":"done"}"#.into(),
                remote_json: r#"{"error":"HTTP 412"}"#.into(),
                detected_at: at(-90),
            }];
        }
    }
    health.accounts = vec![alpha, beta];
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1, t2, t3],
        data_version: 1,
        sync: health,
        ..StoreSnapshot::default()
    });
    if matches!(pill, Pill::Syncing) {
        model.sync.running = true;
    }
    model.screen = Screen::Tasks;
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

fn panel(theme: &str, inspect: bool) -> Model {
    let mut m = fixture(theme, Pill::AuthExpired);
    m.screen = Screen::Settings;
    m.home.settings.tab = SettingsTab::Sync;
    if inspect {
        m.sync.row = 1;
        m.sync.inspect = true;
    }
    m
}

macro_rules! panel_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal, $inspect:literal) => {
        #[test]
        fn $name() {
            let m = panel($theme, $inspect);
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("Sync"));
            if $inspect {
                assert!(out.contains("Inspect"), "{out}");
            } else {
                assert!(out.contains("fixture/alpha"), "{out}");
                assert!(out.contains("Outbox: 2 pending"), "{out}");
            }
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

panel_snap!(sync_panel_80x24_dusk, "dusk", 80, 24, false);
panel_snap!(sync_panel_80x24_light, "light", 80, 24, false);
panel_snap!(sync_panel_120x40_dusk, "dusk", 120, 40, false);
panel_snap!(sync_panel_120x40_light, "light", 120, 40, false);
panel_snap!(sync_panel_200x60_dusk, "dusk", 200, 60, false);
panel_snap!(sync_panel_200x60_light, "light", 200, 60, false);
panel_snap!(sync_inspect_80x24_dusk, "dusk", 80, 24, true);
panel_snap!(sync_inspect_80x24_light, "light", 80, 24, true);
panel_snap!(sync_inspect_120x40_dusk, "dusk", 120, 40, true);
panel_snap!(sync_inspect_120x40_light, "light", 120, 40, true);
panel_snap!(sync_inspect_200x60_dusk, "dusk", 200, 60, true);
panel_snap!(sync_inspect_200x60_light, "light", 200, 60, true);

macro_rules! pill_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal, $pill:expr, $needle:literal) => {
        #[test]
        fn $name() {
            let m = fixture($theme, $pill);
            let out = render_buf(&m, $w, $h);
            assert!(out.contains($needle), "pill `{}` missing:\n{out}", $needle);
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

pill_snap!(
    pill_syncing_80x24_dusk,
    "dusk",
    80,
    24,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_syncing_80x24_light,
    "light",
    80,
    24,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_syncing_120x40_dusk,
    "dusk",
    120,
    40,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_syncing_120x40_light,
    "light",
    120,
    40,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_syncing_200x60_dusk,
    "dusk",
    200,
    60,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_syncing_200x60_light,
    "light",
    200,
    60,
    Pill::Syncing,
    "↻ Syncing"
);
pill_snap!(
    pill_errors_80x24_dusk,
    "dusk",
    80,
    24,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_errors_80x24_light,
    "light",
    80,
    24,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_errors_120x40_dusk,
    "dusk",
    120,
    40,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_errors_120x40_light,
    "light",
    120,
    40,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_errors_200x60_dusk,
    "dusk",
    200,
    60,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_errors_200x60_light,
    "light",
    200,
    60,
    Pill::Errors,
    "⚠ 2 sync errors"
);
pill_snap!(
    pill_rate_80x24_dusk,
    "dusk",
    80,
    24,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_rate_80x24_light,
    "light",
    80,
    24,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_rate_120x40_dusk,
    "dusk",
    120,
    40,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_rate_120x40_light,
    "light",
    120,
    40,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_rate_200x60_dusk,
    "dusk",
    200,
    60,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_rate_200x60_light,
    "light",
    200,
    60,
    Pill::RateLimited,
    "⏸ Rate-limited (4m)"
);
pill_snap!(
    pill_auth_80x24_dusk,
    "dusk",
    80,
    24,
    Pill::AuthExpired,
    "fixture auth expired"
);
pill_snap!(
    pill_auth_80x24_light,
    "light",
    80,
    24,
    Pill::AuthExpired,
    "fixture auth expired"
);
pill_snap!(
    pill_auth_120x40_dusk,
    "dusk",
    120,
    40,
    Pill::AuthExpired,
    "fixture auth expired"
);
pill_snap!(
    pill_auth_120x40_light,
    "light",
    120,
    40,
    Pill::AuthExpired,
    "fixture auth expired"
);
pill_snap!(
    pill_auth_200x60_dusk,
    "dusk",
    200,
    60,
    Pill::AuthExpired,
    "fixture auth expired"
);
pill_snap!(
    pill_auth_200x60_light,
    "light",
    200,
    60,
    Pill::AuthExpired,
    "fixture auth expired"
);

#[test]
fn healthy_status_bar_is_silent() {
    for (w, h) in [(80, 24), (120, 40), (200, 60)] {
        let out = render_buf(&fixture("dusk", Pill::Healthy), w, h);
        for needle in ["Syncing", "sync error", "Rate-limited", "auth expired"] {
            assert!(!out.contains(needle), "{needle} at {w}x{h}");
        }
    }
}

fn key(c: char) -> Message {
    Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

#[test]
fn comma_then_sync_tab_and_panel_keys() {
    let mut m = fixture("dusk", Pill::AuthExpired);
    let now = Instant::now();
    m.update(key(','), now);
    for _ in 0..3 {
        m.update(key('l'), now);
    }
    assert_eq!(m.home.settings.tab, SettingsTab::Sync);
    // Row 0 is the conflict: `r` explains instead of retrying.
    m.update(key('r'), now);
    assert!(m.toasts.iter().any(|t| t.message.contains("keep local")));
    let cmds = m.update(key('1'), now);
    assert!(format!("{cmds:?}").contains("Resolve"), "{cmds:?}");
    m.update(key('j'), now);
    let cmds = m.update(key('r'), now);
    assert!(
        format!("{cmds:?}").contains("Retry(\"01OPPENDING000000000000001\")"),
        "{cmds:?}"
    );
    let cmds = m.update(key('d'), now);
    assert!(format!("{cmds:?}").contains("Discard"), "{cmds:?}");
    let cmds = m.update(key('R'), now);
    assert!(format!("{cmds:?}").contains("RetryAll"), "{cmds:?}");
    m.update(
        Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        now,
    );
    assert!(m.sync.inspect);
    assert!(render_buf(&m, 120, 40).contains("Inspect"));
}

#[test]
fn global_r_requests_an_immediate_sync() {
    let mut m = fixture("dusk", Pill::Healthy);
    let cmds = m.update(key('R'), Instant::now());
    assert!(
        format!("{cmds:?}").contains("Sync { provider: None, full: false }"),
        "{cmds:?}"
    );
    assert!(m.sync.running);
    assert!(render_buf(&m, 120, 40).contains("↻ Syncing"));
}

#[test]
fn one_toast_per_healthy_to_error_transition_through_snapshots() {
    let mut m = fixture("dusk", Pill::Healthy);
    let errors = fixture("dusk", Pill::Errors).sync.health;
    let healthy = SyncHealth {
        accounts: errors.accounts.clone(),
        ..SyncHealth::default()
    };
    let snap = |h: &SyncHealth| StoreSnapshot {
        sync: h.clone(),
        data_version: 2,
        ..StoreSnapshot::default()
    };
    for h in [&errors, &errors, &errors] {
        m.apply_snapshot(snap(h));
    }
    let sync_toasts = |m: &Model| {
        m.toasts
            .iter()
            .filter(|t| t.message.starts_with("Sync"))
            .count()
    };
    assert_eq!(sync_toasts(&m), 1);
    m.apply_snapshot(snap(&healthy));
    m.apply_snapshot(snap(&errors));
    assert_eq!(sync_toasts(&m), 2);
}
