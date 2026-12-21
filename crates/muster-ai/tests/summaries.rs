//! The streaming summary features end to end against wiremock.
//!
//! - Every kind (brief, daily, standup, weekly, digest) streams progressively over SSE.
//! - Request bodies are period-scoped (only the period's events are sent, whatever else
//!   is in the store) and private: `ai = false` and other-provider-pinned workspaces never
//!   reach the body; their `blocks_planner` events are anonymous `"Busy"` intervals.
//! - Template fallbacks: unconfigured, all excluded, refusal, truncation, timeout, cancel,
//!   budget soft stop. Templates are never cached.
//! - Cache: rows keyed by scope, validated on read, purged by an `ai` / `ai_provider` flip.
//! - The mixed-`@all` local-only footer never enters the request.
//! - Background generation sends nothing without a prior consent grant.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_ai::budget::{Gate, Trigger};
use muster_ai::features::gather::gather;
use muster_ai::features::run::{Background, SummaryEnv, prepare_summary, record, run_background};
use muster_ai::features::summary::{
    DigestItem, Fallback, SummaryData, SummaryKind, cache_lookup, excluded_footer,
};
use muster_ai::features::template;
use muster_ai::session::{PrepareError, run};
use muster_ai::{AiError, CancelToken, FinishReason, MapEnv, Overrides, Prepared, Transport};
use muster_core::config::{AiConfig, AiProviderConfig};
use muster_core::timeblock::Interval;
use muster_core::{AuditActor, Context, TaskStatus, Workspace, WorkspaceId, WorkspaceKind};
use muster_store::{
    AiRepo, AiSummariesRepo, NewAiUsage, NewLocalEvent, NewTask, Store, TasksRepo, TimeBlocksRepo,
    WorkspacesRepo,
};
use muster_sync::secrets::MemoryStore;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fixture-key-t23-0001";
const KEY_ENV: &str = "MUSTER_T23_FIXTURE_KEY";

/// Strings that must never reach a request body.
const SECRETS: [&str; 8] = [
    "Acme merger memo",
    "acme-only note",
    "Acme board call",
    "Side project pitch",
    "side-only note",
    "Side standup",
    "Far future offsite",
    "Yesterday retro",
];

fn now() -> Timestamp {
    "2026-12-18T10:00:00Z".parse().unwrap()
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

struct World {
    store: Store,
    personal: Workspace,
    acme: Workspace,
    side: Workspace,
}

fn task(
    store: &mut Store,
    ws: WorkspaceId,
    title: &str,
    note: &str,
    status: TaskStatus,
    when: Timestamp,
) {
    let due = (status != TaskStatus::Done).then(|| at("2026-12-17T09:00:00Z"));
    store
        .batch(AuditActor::User, when, |b| {
            TasksRepo::create(
                b,
                NewTask {
                    description: note.into(),
                    status,
                    due_at: due,
                    due_has_time: true,
                    urgency: 5.0,
                    ..NewTask::new(title, ws)
                },
            )
        })
        .unwrap();
}

fn event(store: &mut Store, ws: WorkspaceId, title: &str, start: &str, end: &str) {
    store
        .batch(AuditActor::User, now(), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: title.into(),
                    block: Interval::new(at(start), at(end)).unwrap(),
                    meet_url: None,
                },
            )
        })
        .unwrap();
}

fn world() -> World {
    let mut store = Store::open_in_memory().unwrap();
    let mk = |store: &mut Store, name: &str, slug: &str, kind: WorkspaceKind, pin: Option<&str>| {
        let mut w = Workspace::new(name, slug, kind, None, now()).unwrap();
        w.ai_provider = pin.map(str::to_owned);
        if pin.is_some() {
            w.ai_enabled = Some(true);
        }
        store
            .batch(AuditActor::User, now(), |b| WorkspacesRepo::create(b, &w))
            .unwrap()
            .0
    };
    // The store seeds the default `personal` workspace.
    let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    let acme = mk(&mut store, "Acme", "acme", WorkspaceKind::Company, None);
    let side = mk(
        &mut store,
        "Side",
        "side",
        WorkspaceKind::Product,
        Some("ollama"),
    );
    let yesterday = at("2026-12-17T16:00:00Z");
    task(
        &mut store,
        personal.id,
        "Water plants",
        "",
        TaskStatus::Todo,
        now(),
    );
    task(
        &mut store,
        personal.id,
        "Draft newsletter",
        "first pass",
        TaskStatus::InProgress,
        now(),
    );
    task(
        &mut store,
        personal.id,
        "Book dentist",
        "",
        TaskStatus::Done,
        yesterday,
    );
    task(
        &mut store,
        acme.id,
        "Acme merger memo",
        "acme-only note",
        TaskStatus::Todo,
        now(),
    );
    task(
        &mut store,
        acme.id,
        "Acme invoices",
        "",
        TaskStatus::Done,
        yesterday,
    );
    task(
        &mut store,
        side.id,
        "Side project pitch",
        "side-only note",
        TaskStatus::Todo,
        now(),
    );
    event(
        &mut store,
        personal.id,
        "Gym session",
        "2026-12-18T12:00:00Z",
        "2026-12-18T13:00:00Z",
    );
    event(
        &mut store,
        acme.id,
        "Acme board call",
        "2026-12-18T14:00:00Z",
        "2026-12-18T15:00:00Z",
    );
    event(
        &mut store,
        side.id,
        "Side standup",
        "2026-12-18T16:00:00Z",
        "2026-12-18T16:15:00Z",
    );
    // Outside every period except the week: must never be sent for day kinds.
    event(
        &mut store,
        personal.id,
        "Far future offsite",
        "2027-03-01T09:00:00Z",
        "2027-03-01T17:00:00Z",
    );
    event(
        &mut store,
        personal.id,
        "Yesterday retro",
        "2026-12-17T09:00:00Z",
        "2026-12-17T10:00:00Z",
    );
    World {
        store,
        personal,
        acme,
        side,
    }
}

fn digest_items() -> Vec<DigestItem> {
    vec![
        DigestItem {
            id: "i1".into(),
            title: "Rust TUI frameworks compared".into(),
            source: "HN".into(),
            snippet: Some("A look at ratatui and friends".into()),
            interests: vec!["tui".into()],
            published: None,
        },
        DigestItem {
            id: "i2".into(),
            title: "Small models on laptops".into(),
            source: "Lobsters".into(),
            snippet: None,
            interests: vec!["ai".into()],
            published: None,
        },
        DigestItem {
            id: "i3".into(),
            title: "A history of terminals".into(),
            source: "HN".into(),
            snippet: None,
            interests: vec![],
            published: None,
        },
    ]
}

fn data(w: &World, kind: SummaryKind, context: Context) -> SummaryData {
    gather(
        w.store.connection(),
        kind,
        now(),
        &TimeZone::UTC,
        context,
        digest_items(),
        vec!["ai".into(), "tui".into()],
    )
    .unwrap()
}

fn cfg(server: &MockServer) -> AiConfig {
    let mut cfg = AiConfig {
        provider: "fixture".into(),
        ..AiConfig::default()
    };
    cfg.providers.insert(
        "fixture".into(),
        AiProviderConfig {
            kind: Some("openai_compat".into()),
            base_url: Some(format!("{}/v1", server.uri())),
            auth: Some("api_key".into()),
            api_key_env: Some(KEY_ENV.into()),
            default_model: Some("fx-model".into()),
            count_toward_budget: Some(true),
            ..AiProviderConfig::default()
        },
    );
    cfg
}

fn prep(w: &World, cfg: &AiConfig, d: &SummaryData) -> Result<Prepared, PrepareError> {
    prep_with(
        w,
        cfg,
        d,
        &MapEnv::with(&[(KEY_ENV, KEY)]),
        Trigger::OnDemand,
    )
}

fn prep_with(
    w: &World,
    cfg: &AiConfig,
    d: &SummaryData,
    env: &MapEnv,
    trigger: Trigger,
) -> Result<Prepared, PrepareError> {
    let conn = w.store.connection();
    let grants = AiRepo::consents(conn).unwrap();
    let usage = muster_ai::session::month_totals(conn, now(), &TimeZone::UTC).unwrap();
    let secrets = MemoryStore::new();
    prepare_summary(
        &SummaryEnv {
            cfg,
            env,
            secrets: &secrets,
            overrides: &Overrides::default(),
            grants: &grants,
            month_usage: &usage,
            trigger,
            allow_once: false,
        },
        d,
    )
}

fn sse(deltas: &[&str], finish: &str) -> ResponseTemplate {
    let mut body = String::new();
    for d in deltas {
        body.push_str(&format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{}}},\"finish_reason\":null}}]}}\n\n",
            serde_json::to_string(d).unwrap()
        ));
    }
    body.push_str(&format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"{finish}\"}}]}}\n\n"
    ));
    body.push_str("data: {\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30}}\n\ndata: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

async fn mount(server: &MockServer, resp: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(resp)
        .mount(server)
        .await;
}

async fn bodies(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect()
}

async fn stream(p: &Prepared) -> (Result<muster_ai::ChatResponse, AiError>, Vec<String>) {
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&deltas);
    let transport = Transport::new().unwrap();
    let res = run(
        &transport,
        p,
        &mut move |d: &str| sink.lock().unwrap().push(d.to_owned()),
        &CancelToken::new(),
    )
    .await;
    let d = deltas.lock().unwrap().clone();
    (res, d)
}

#[tokio::test]
async fn every_kind_streams_progressively_with_a_private_period_scoped_body() {
    for kind in SummaryKind::ALL {
        let w = world();
        let server = MockServer::start().await;
        mount(
            &server,
            sse(&["Morning ", "plan: ", "#1 Water plants."], "stop"),
        )
        .await;
        let cfg = cfg(&server);
        let d = data(&w, kind, Context::All);
        let p = prep(&w, &cfg, &d).unwrap();
        assert!(p.request.stream, "{kind:?} streams");
        assert_eq!(p.route.feature, kind.feature());
        let (res, deltas) = stream(&p).await;
        let resp = res.unwrap();
        assert_eq!(
            deltas,
            vec!["Morning ", "plan: ", "#1 Water plants."],
            "{kind:?}"
        );
        assert_eq!(resp.text, "Morning plan: #1 Water plants.");
        assert_eq!(resp.finish, FinishReason::Stop);

        let sent = bodies(&server).await;
        assert_eq!(sent.len(), 1, "{kind:?}");
        let body = &sent[0];
        for s in SECRETS {
            if kind == SummaryKind::Weekly && s == "Yesterday retro" {
                // Inside this week's window: the weekly summary may use it.
                assert!(body.contains(s), "{kind:?}: {body}");
                continue;
            }
            assert!(!body.contains(s), "{kind:?} leaked {s:?}: {body}");
        }
        // The preview shows exactly what was sent.
        assert!(p.preview().contains("\\\"kind\\\":\\\""));
        assert!(body.contains(&format!("\\\"kind\\\":\\\"{}\\\"", kind.key())));
        match kind {
            SummaryKind::Digest => {
                assert!(body.contains("Rust TUI frameworks compared"));
                assert!(body.contains("\\\"interests\\\""));
                assert!(!body.contains("Water plants"), "digest sends no tasks");
                assert!(!body.contains("Gym session"), "digest sends no events");
                assert!(!body.contains("Busy"));
                // Feeds are not workspace data; no workspace names are sent.
                assert!(body.contains("\\\"workspaces\\\":[]"), "{body}");
            }
            _ => {
                assert!(!body.contains("Rust TUI frameworks compared"));
                // Personal today event is sent, excluded events are anonymous Busy intervals.
                assert!(body.contains("Gym session"), "{kind:?}: {body}");
                assert_eq!(
                    body.matches("\\\"title\\\":\\\"Busy\\\"").count(),
                    2,
                    "{kind:?}: acme + pinned side events masked"
                );
                assert!(body.contains("2026-12-18T14:00:00Z"));
                assert!(body.contains("\\\"sections\\\""));
            }
        }
        if kind == SummaryKind::Weekly {
            assert!(body.contains("\\\"period\\\""));
        }
        let _ = (&w.personal, &w.acme, &w.side);
    }
}

#[tokio::test]
async fn sections_reference_only_sent_tasks() {
    let w = world();
    let server = MockServer::start().await;
    let cfg = cfg(&server);
    let d = data(&w, SummaryKind::Standup, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    let user = &p.request.user;
    // "Acme invoices" was done yesterday but acme is excluded: not in any section either.
    assert!(!user.contains("Acme invoices"));
    assert!(user.contains("Book dentist"));
    let json_start = user.find('{').unwrap();
    let json_end = user.rfind('}').unwrap();
    let v: serde_json::Value = serde_json::from_str(&user[json_start..=json_end]).unwrap();
    let ids: Vec<String> = v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect();
    for (_, list) in v["sections"].as_object().unwrap() {
        for id in list.as_array().unwrap() {
            assert!(ids.contains(&id.as_str().unwrap().to_owned()), "{v}");
        }
    }
    assert_eq!(v["sections"]["yesterday"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn template_fallbacks_for_unconfigured_all_excluded_refusal_timeout_and_cancel() {
    let w = world();
    let server = MockServer::start().await;
    let cfg = cfg(&server);

    // Unconfigured: no key in the environment.
    let d = data(&w, SummaryKind::Brief, Context::All);
    let err = prep_with(&w, &cfg, &d, &MapEnv::new(), Trigger::OnDemand).unwrap_err();
    let fb = Fallback::from_prepare(&err, &d.context_label());
    assert_eq!(fb.label(), "Template · AI not configured");
    assert!(fb.detail().unwrap().contains(KEY_ENV));

    // All excluded: the @acme context has no eligible workspace.
    let d = data(&w, SummaryKind::Brief, Context::Workspace(w.acme.id));
    let err = prep(&w, &cfg, &d).unwrap_err();
    let fb = Fallback::from_prepare(&err, &d.context_label());
    assert_eq!(fb.label(), "Template · AI off for @acme");
    let t = template::render(&d);
    assert!(t.text.contains("Acme merger memo"), "templates are local");
    assert!(
        !t.text.contains("Water plants"),
        "template follows the context"
    );

    // Refusal and truncation.
    for (finish, want) in [
        ("content_filter", Fallback::Refusal),
        ("length", Fallback::Truncated),
    ] {
        let server = MockServer::start().await;
        mount(&server, sse(&["I can't"], finish)).await;
        let cfg = self::cfg(&server);
        let d = data(&w, SummaryKind::Daily, Context::All);
        let p = prep(&w, &cfg, &d).unwrap();
        let resp = stream(&p).await.0.unwrap();
        assert_eq!(Fallback::from_finish(resp.finish), Some(want));
        // Refusals are logged but never cached.
        let row = record(w.store.connection(), &cfg, &d, &p, &resp, now()).unwrap();
        assert!(row.is_none());
    }
    assert_eq!(AiSummariesRepo::count(w.store.connection()).unwrap(), 0);

    // Timeout (idle timeout shortened for the test).
    let server = MockServer::start().await;
    mount(
        &server,
        sse(&["late"], "stop").set_delay(Duration::from_secs(3)),
    )
    .await;
    let cfg = self::cfg(&server);
    let d = data(&w, SummaryKind::Weekly, Context::All);
    let mut p = prep(&w, &cfg, &d).unwrap();
    p.route.timeouts.idle = Duration::from_millis(300);
    let err = stream(&p).await.0.unwrap_err();
    assert_eq!(Fallback::from_error(&err), Fallback::Timeout);
    assert_eq!(Fallback::Timeout.label(), "Template · AI timed out");

    // Cancel (esc) before the reply arrives.
    let server = MockServer::start().await;
    mount(
        &server,
        sse(&["late"], "stop").set_delay(Duration::from_secs(3)),
    )
    .await;
    let cfg = self::cfg(&server);
    let p = prep(&w, &cfg, &d).unwrap();
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c2.cancel();
    });
    let started = std::time::Instant::now();
    let err = run(&Transport::new().unwrap(), &p, &mut |_| {}, &cancel)
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(Fallback::from_error(&err), Fallback::Cancelled);
}

#[tokio::test]
async fn budget_soft_stop_falls_back_on_demand_and_pauses_background() {
    let w = world();
    let server = MockServer::start().await;
    let cfg = cfg(&server);
    AiRepo::record_usage(
        w.store.connection(),
        &NewAiUsage {
            provider: "fixture".into(),
            model: "fx-model".into(),
            feature: "brief".into(),
            input_tokens: 5_000_000,
            output_tokens: 0,
            cache_read_tokens: 0,
            counts_toward_budget: true,
            cost_usd: None,
        },
        now(),
    )
    .unwrap();
    let d = data(&w, SummaryKind::Brief, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    assert_eq!(p.gate, Gate::NeedsAllowOnce, "callers render the template");
    let env = MapEnv::with(&[(KEY_ENV, KEY)]);
    let err = prep_with(&w, &cfg, &d, &env, Trigger::Background).unwrap_err();
    assert_eq!(Fallback::from_prepare(&err, "@all"), Fallback::BudgetStop);
    assert_eq!(
        Fallback::BudgetStop.label(),
        "Template · monthly AI budget reached"
    );
    assert!(bodies(&server).await.is_empty());
}

#[tokio::test]
async fn cache_is_scope_keyed_validated_on_read_and_purged_by_a_flip() {
    let mut w = world();
    let server = MockServer::start().await;
    mount(&server, sse(&["Your brief."], "stop")).await;
    let cfg = cfg(&server);
    let d = data(&w, SummaryKind::Brief, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    let resp = stream(&p).await.0.unwrap();
    let row = record(w.store.connection(), &cfg, &d, &p, &resp, now())
        .unwrap()
        .unwrap();
    assert_eq!(row.workspace_ids, vec![w.personal.id]);
    assert_eq!(row.period, "2026-12-18");

    // Hit: zero further requests.
    let rows = AiSummariesRepo::list(w.store.connection(), "brief", "2026-12-18").unwrap();
    let workspaces = WorkspacesRepo::list(w.store.connection()).unwrap();
    let hit = cache_lookup(&rows, &cfg, &workspaces, &Context::All, "All").unwrap();
    assert_eq!(hit.row.body, "Your brief.");
    assert_eq!(hit.scope.excluded.len(), 2);
    assert_eq!(bodies(&server).await.len(), 1);

    // A personal-only context has the same scope, so it hits too.
    assert!(
        cache_lookup(
            &rows,
            &cfg,
            &workspaces,
            &Context::Workspace(w.personal.id),
            "Personal"
        )
        .is_some()
    );

    // Validation on read: a stale row is not shown when the scope changed (acme turned on).
    let mut changed = workspaces.clone();
    changed
        .iter_mut()
        .find(|x| x.id == w.acme.id)
        .unwrap()
        .ai_enabled = Some(true);
    assert!(cache_lookup(&rows, &cfg, &changed, &Context::All, "All").is_none());

    // Immediate invalidation: flipping personal to ai = false deletes the row.
    let mut off = w.personal.clone();
    off.ai_enabled = Some(false);
    w.store
        .batch(AuditActor::User, now(), |b| WorkspacesRepo::update(b, &off))
        .unwrap();
    assert_eq!(AiSummariesRepo::count(w.store.connection()).unwrap(), 0);

    // An ai_provider pin change purges too.
    let mut on = off.clone();
    on.ai_enabled = Some(true);
    w.store
        .batch(AuditActor::User, now(), |b| WorkspacesRepo::update(b, &on))
        .unwrap();
    let d = data(&w, SummaryKind::Brief, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    record(w.store.connection(), &cfg, &d, &p, &resp, now()).unwrap();
    assert_eq!(AiSummariesRepo::count(w.store.connection()).unwrap(), 1);
    let mut pinned = on.clone();
    pinned.ai_provider = Some("ollama".into());
    w.store
        .batch(AuditActor::User, now(), |b| {
            WorkspacesRepo::update(b, &pinned)
        })
        .unwrap();
    assert_eq!(AiSummariesRepo::count(w.store.connection()).unwrap(), 0);
}

#[tokio::test]
async fn mixed_all_footer_is_local_only() {
    let w = world();
    let server = MockServer::start().await;
    mount(&server, sse(&["ok"], "stop")).await;
    let cfg = cfg(&server);
    let d = data(&w, SummaryKind::Brief, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    let footer = excluded_footer(&p.scope, &d);
    assert_eq!(footer[0], "Local only (not sent to AI):");
    let acme = footer.iter().find(|l| l.starts_with("@acme")).unwrap();
    assert!(acme.contains("AI off"), "{acme}");
    assert!(acme.contains("events: 1"), "{acme}");
    let side = footer.iter().find(|l| l.starts_with("@side")).unwrap();
    assert!(side.contains("pinned to ollama"), "{side}");
    stream(&p).await.0.unwrap();
    let body = &bodies(&server).await[0];
    assert!(!body.contains("@acme") && !body.contains("Local only"));
    assert!(!body.to_lowercase().contains("acme"), "{body}");

    // Digest has no footer (feeds are not workspace data).
    let d = data(&w, SummaryKind::Digest, Context::All);
    let p = prep(&w, &cfg, &d).unwrap();
    assert!(excluded_footer(&p.scope, &d).is_empty());
}

#[test]
fn templates_render_every_kind_from_local_data() {
    let w = world();
    let d = data(&w, SummaryKind::Brief, Context::All);
    let t = template::render(&d);
    assert!(t.heading.starts_with("Daily Brief - Friday 18 December"));
    assert!(t.text.contains("12:00 Gym session"));
    assert!(!t.text.contains("Far future offsite"));
    assert!(
        t.text.contains("Done yesterday:\n  - #3 Book dentist"),
        "{}",
        t.text
    );

    let d = data(&w, SummaryKind::Standup, Context::All);
    let t = template::render(&d);
    let titles: Vec<&str> = t.sections.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(titles, ["Yesterday", "Today", "Blockers"]);
    assert!(t.text.starts_with("Standup - 2026-12-18"));

    let d = data(&w, SummaryKind::Weekly, Context::All);
    let t = template::render(&d);
    assert_eq!(t.sections.len(), 4);
    assert!(t.text.contains("By workspace:"));
    assert!(!t.text.contains("Far future offsite"));

    let d = data(&w, SummaryKind::Digest, Context::All);
    let t = template::render(&d);
    assert_eq!(t.sections[0].0, "tui");
    assert_eq!(t.sections[1].0, "ai");
    assert!(t.text.contains("A history of terminals (HN)"));
    assert_eq!(AiSummariesRepo::count(w.store.connection()).unwrap(), 0);
}

#[test]
fn background_generation_needs_a_prior_consent_grant() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    rt.block_on(mount(&server, sse(&["Daily ", "brief."], "stop")));
    let cfg = cfg(&server);
    let w = world();
    let env = MapEnv::with(&[(KEY_ENV, KEY)]);
    let secrets = MemoryStore::new();
    let d = data(&w, SummaryKind::Brief, Context::All);
    let out = run_background(w.store.connection(), &cfg, &env, &secrets, &d, now()).unwrap();
    assert!(
        matches!(&out, Background::Skipped(why) if why.contains("consent")),
        "{out:?}"
    );
    assert!(rt.block_on(bodies(&server)).is_empty(), "nothing sent");

    AiRepo::grant_consent(w.store.connection(), "fixture", &[w.personal.id], now()).unwrap();
    let out = run_background(w.store.connection(), &cfg, &env, &secrets, &d, now()).unwrap();
    let Background::Cached(row) = out else {
        panic!("{out:?}")
    };
    assert_eq!(row.body, "Daily brief.");
    assert_eq!(rt.block_on(bodies(&server)).len(), 1);
    let totals = AiRepo::totals_since(w.store.connection(), now()).unwrap();
    assert_eq!(totals[0].requests, 1);
}

#[test]
fn daily_summary_separates_overdue_tasks_from_due_today() {
    let mut w = world();
    // world() creates open tasks due 2026-12-17 (overdue at now() = 2026-12-18T10:00:00Z).
    // Add a task due later today (2026-12-18T17:00:00Z).
    w.store
        .batch(AuditActor::User, now(), |b| {
            TasksRepo::create(
                b,
                NewTask {
                    status: TaskStatus::Next,
                    due_at: Some(at("2026-12-18T17:00:00Z")),
                    due_has_time: true,
                    ..NewTask::new("Due later today", w.personal.id)
                },
            )
            .map(|_| ())
        })
        .unwrap();
    let d = data(&w, SummaryKind::Daily, Context::All);
    let t = template::render(&d);
    let overdue = t
        .sections
        .iter()
        .find(|(title, _)| title == "Overdue")
        .expect("Overdue section missing in Daily summary");
    let due_today = t
        .sections
        .iter()
        .find(|(title, _)| title == "Due / scheduled today")
        .expect("Due / scheduled today section missing");
    assert!(
        overdue.1.iter().any(|s| s.contains("Water plants")),
        "overdue should include Water plants: {:?}",
        overdue.1
    );
    assert!(
        !due_today.1.iter().any(|s| s.contains("Water plants")),
        "due_today must not include overdue task Water plants: {:?}",
        due_today.1
    );
    assert!(
        due_today.1.iter().any(|s| s.contains("Due later today")),
        "due_today should include Due later today: {:?}",
        due_today.1
    );
}
