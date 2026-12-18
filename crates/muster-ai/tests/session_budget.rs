//! Budget, consent and usage logging through the real store (ticket 22 AC4, AC2): weighted
//! cloud budget with `cache_read_tokens × 0.1`, 80 % warning, 100 % soft stop with "Allow
//! once", local `ollama` logged in `ai_usage` but excluded from the cap, consent triggers from
//! stored grants, and a full prepare → send (wiremock) → usage row round trip.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_ai::budget::{BudgetLevel, Gate, Trigger};
use muster_ai::consent::ConsentReason;
use muster_ai::privacy::Limits;
use muster_ai::session::{PrepareError, PrepareInput, month_totals, prepare, run, test_prompt};
use muster_ai::{CancelToken, Feature, MapEnv, Overrides, Transport};
use muster_core::config::{AiConfig, AiProviderConfig};
use muster_core::{Context, DisplayId, Task, Workspace, WorkspaceKind};
use muster_store::{AiRepo, NewAiUsage, Store};
use muster_sync::secrets::MemoryStore;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn now() -> Timestamp {
    "2026-12-18T10:00:00Z".parse().unwrap()
}

fn usage(provider: &str, input: u64, output: u64, cache: u64, counted: bool) -> NewAiUsage {
    NewAiUsage {
        provider: provider.into(),
        model: "m".into(),
        feature: "brief".into(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache,
        counts_toward_budget: counted,
        cost_usd: None,
    }
}

struct Fixture {
    store: Store,
    workspaces: Vec<Workspace>,
    tasks: Vec<Task>,
}

fn fixture() -> Fixture {
    let store = Store::open_in_memory().unwrap();
    let ws = Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now()).unwrap();
    let t = Task::new(DisplayId::new(1).unwrap(), "Water plants", ws.id, now()).unwrap();
    Fixture {
        store,
        tasks: vec![t],
        workspaces: vec![ws],
    }
}

fn cfg(ollama_base: Option<String>) -> AiConfig {
    let mut cfg = AiConfig::default();
    cfg.providers.insert(
        "ollama".into(),
        AiProviderConfig {
            default_model: Some("local-model".into()),
            base_url: ollama_base,
            ..Default::default()
        },
    );
    cfg
}

fn prep(
    f: &Fixture,
    cfg: &AiConfig,
    provider: Option<&str>,
    trigger: Trigger,
    allow_once: bool,
) -> Result<muster_ai::Prepared, PrepareError> {
    let conn = f.store.connection();
    let totals = month_totals(conn, now(), &TimeZone::UTC).unwrap();
    let grants = AiRepo::consents(conn).unwrap();
    let env = MapEnv::with(&[("ANTHROPIC_API_KEY", "sk-ant-test-0000")]);
    let secrets = MemoryStore::new();
    let overrides = Overrides {
        provider: provider.map(str::to_owned),
        model: None,
    };
    prepare(
        &PrepareInput {
            cfg,
            feature: Feature::Brief,
            overrides: &overrides,
            env: &env,
            secrets: &secrets,
            workspaces: &f.workspaces,
            context: &Context::All,
            context_label: "All",
            tasks: &f.tasks,
            events: &[],
            grants: &grants,
            month_usage: &totals,
            trigger,
            allow_once,
            limits: Limits::default(),
        },
        test_prompt(),
    )
}

#[test]
fn budget_warns_at_80_soft_stops_at_100_and_ignores_ollama() {
    let f = fixture();
    let cfg = cfg(None);
    let conn = f.store.connection();
    // Last month's usage does not count.
    AiRepo::record_usage(
        conn,
        &usage("anthropic", 9_000_000, 0, 0, true),
        "2026-11-30T22:00:00Z".parse().unwrap(),
    )
    .unwrap();
    // 3.0M in + 0.5M out + 5M cache reads x 0.1 = 4.0M weighted = 80 %.
    AiRepo::record_usage(
        conn,
        &usage("anthropic", 3_000_000, 500_000, 5_000_000, true),
        now(),
    )
    .unwrap();
    // Huge local usage is logged but never counted.
    AiRepo::record_usage(
        conn,
        &usage("ollama", 50_000_000, 50_000_000, 0, false),
        now(),
    )
    .unwrap();
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.budget.used, 4_000_000);
    assert_eq!(p.budget.level, BudgetLevel::Warn(80));
    assert_eq!(p.gate, Gate::Proceed { warn: true });
    assert!(p.budget.banner().unwrap().contains("80%"));

    AiRepo::record_usage(conn, &usage("anthropic", 1_000_000, 0, 0, true), now()).unwrap();
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.budget.level, BudgetLevel::Exceeded(100));
    assert_eq!(p.gate, Gate::NeedsAllowOnce);
    let p = prep(&f, &cfg, None, Trigger::OnDemand, true).unwrap();
    assert_eq!(p.gate, Gate::Proceed { warn: true }, "Allow once");
    assert_eq!(
        prep(&f, &cfg, None, Trigger::Background, true).unwrap_err(),
        PrepareError::BudgetPaused
    );
    // Local ollama is never gated by the cloud cap.
    let p = prep(&f, &cfg, Some("ollama"), Trigger::Background, false).unwrap();
    assert_eq!(p.gate, Gate::Proceed { warn: false });
    // Raising the budget lifts the soft stop.
    let mut raised = cfg.clone();
    raised.monthly_token_budget = 10_000_000;
    let p = prep(&f, &raised, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.gate, Gate::Proceed { warn: false });
}

#[test]
fn consent_triggers_follow_stored_grants() {
    let mut f = fixture();
    let cfg = cfg(None);
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.consent, Some(ConsentReason::FirstUse));
    AiRepo::grant_consent(
        f.store.connection(),
        "anthropic",
        &p.scope.included.iter().map(|e| e.id).collect::<Vec<_>>(),
        now(),
    )
    .unwrap();
    assert_eq!(
        prep(&f, &cfg, None, Trigger::OnDemand, false)
            .unwrap()
            .consent,
        None
    );
    // A company workspace flipped ai = false -> true re-prompts.
    let mut acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now()).unwrap();
    f.workspaces.push(acme.clone());
    assert_eq!(
        prep(&f, &cfg, None, Trigger::OnDemand, false)
            .unwrap()
            .consent,
        None
    );
    acme.ai_enabled = Some(true);
    f.workspaces[1] = acme;
    assert_eq!(
        prep(&f, &cfg, None, Trigger::OnDemand, false)
            .unwrap()
            .consent,
        Some(ConsentReason::WorkspacesEnabled(vec!["Acme".into()]))
    );
}

#[tokio::test]
async fn full_round_trip_logs_usage_with_cache_reads_and_local_flag() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"3 tasks.\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":20}}}\n\n\
             data: [DONE]\n\n",
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let f = fixture();
    let cfg = cfg(Some(format!("{}/v1", server.uri())));
    let p = prep(&f, &cfg, Some("ollama"), Trigger::OnDemand, false).unwrap();
    let transport = Transport::new().unwrap();
    let mut text = String::new();
    let resp = run(
        &transport,
        &p,
        &mut |d| text.push_str(d),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(text, "3 tasks.");
    let row = p.usage_row(&cfg, &resp);
    assert_eq!(
        (row.input_tokens, row.output_tokens, row.cache_read_tokens),
        (30, 4, 20)
    );
    assert!(!row.counts_toward_budget);
    assert_eq!(row.feature, "brief");
    let conn = f.store.connection();
    AiRepo::record_usage(conn, &row, now()).unwrap();
    let totals = month_totals(conn, now(), &TimeZone::UTC).unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].provider, "ollama");
    assert_eq!(totals[0].cache_read_tokens, 20);
    // Logged for visibility, not counted.
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.budget.used, 0);
}

#[tokio::test]
async fn priced_default_model_logs_cost_and_unknown_model_logs_null() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_str!("fixtures/anthropic_stream.sse"),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let f = fixture();
    let mut cfg = cfg(None);
    cfg.providers.insert(
        "anthropic".into(),
        AiProviderConfig {
            base_url: Some(server.uri()),
            ..Default::default()
        },
    );
    // auto -> anthropic (the only key) -> its shipped default model.
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    assert_eq!(p.route.model, "claude-opus-5-5");
    let resp = run(
        &Transport::new().unwrap(),
        &p,
        &mut |_| {},
        &CancelToken::new(),
    )
    .await
    .unwrap();
    let row = p.usage_row(&cfg, &resp);
    assert_eq!(
        (row.input_tokens, row.output_tokens, row.cache_read_tokens),
        (120, 9, 800)
    );
    // 120 × $4 + 9 × $20 + 800 × $0.20 per million tokens.
    let cost = row.cost_usd.expect("claude-opus-5-5 is priced");
    assert!((cost - 0.000_82).abs() < 1e-12, "{cost}");
    let conn = f.store.connection();
    AiRepo::record_usage(conn, &row, now()).unwrap();
    // An unpriced model stores NULL, not 0.0.
    cfg.model = Some("claude-custom-finetune".into());
    let p = prep(&f, &cfg, None, Trigger::OnDemand, false).unwrap();
    let unknown = p.usage_row(&cfg, &resp);
    assert_eq!(unknown.cost_usd, None);
    AiRepo::record_usage(conn, &unknown, now()).unwrap();
    let stored: Vec<(String, Option<f64>)> = conn
        .prepare("SELECT model, cost_usd FROM ai_usage ORDER BY model;")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        stored,
        vec![
            ("claude-custom-finetune".to_owned(), None),
            ("claude-opus-5-5".to_owned(), Some(cost)),
        ]
    );
}
