//! Ticket 24 V1: the interactive features (`parse`, `plan`, `breakdown`, `ask`) end to end
//! through the real `session::prepare` → wiremock (JSON / SSE) → decode path, with a custom
//! `openai_compat` provider (`auth = "none"`, loopback). Covers the happy paths, the plan
//! fallbacks (schema-invalid, refusal, timeout, unknown / rejected / excluded task, dropped
//! block, invariant violations) and request-body privacy (excluded titles absent, `Busy`
//! masking, rejected tasks never sent, parse refused with zero requests on `ai = false`).

use std::collections::HashSet;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_ai::budget::Trigger;
use muster_ai::features::{self, ask, breakdown, parse, plan};
use muster_ai::privacy::Limits;
use muster_ai::route::{Feature, Overrides};
use muster_ai::session::{self, PrepareError, PrepareInput, Prepared, Prompt};
use muster_ai::{AiError, CancelToken, ChatResponse, MapEnv, Transport};
use muster_core::config::{AiConfig, AiProviderConfig};
use muster_core::{
    Context, DisplayId, Event, EventId, EventStatus, EventTransparency, PlanInput, PlanSpan,
    PlanWorkspace, PlannerConfig, Proposal, Task, TaskId, TaskStatus, WorkHours, Workspace,
    WorkspaceKind,
};
use muster_sync::secrets::MemoryStore;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn now() -> Timestamp {
    ts("2026-12-18T08:00:00Z")
}

fn day() -> Date {
    "2026-12-18".parse().unwrap()
}

struct World {
    workspaces: Vec<Workspace>,
    tasks: Vec<Task>,
    events: Vec<Event>,
    rejected: TaskId,
}

fn event(ws: &Workspace, title: &str, start: &str, end: &str) -> Event {
    Event {
        id: EventId::new(),
        workspace_id: ws.id,
        calendar_id: "cal".into(),
        provider_id: format!("p-{title}"),
        etag: None,
        title: title.into(),
        start: ts(start),
        end: ts(end),
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: now(),
        visible: true,
    }
}

fn world() -> World {
    let mut personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now()).unwrap();
    personal.work_hours = Some(WorkHours::default_work());
    let mut acme = Workspace::new("AcmeCorp", "acme", WorkspaceKind::Company, None, now()).unwrap();
    acme.work_hours = Some(WorkHours::default_work());
    let mk = |n: u64, ws: &Workspace, title: &str, est: u32| {
        let mut t = Task::new(DisplayId::new(n).unwrap(), title, ws.id, now()).unwrap();
        t.status = TaskStatus::Todo;
        t.estimate_min = Some(est);
        t.scheduled_for = Some(day());
        t.description = format!("{title} notes");
        t
    };
    let tasks = vec![
        mk(1, &personal, "Write report", 60),
        mk(2, &personal, "Call plumber", 30),
        mk(3, &personal, "REJECTED-TASK", 30),
        mk(4, &acme, "ACME-SECRET-TITLE", 60),
    ];
    let rejected = tasks[2].id;
    let events = vec![
        event(
            &personal,
            "Dentist",
            "2026-12-18T12:00:00Z",
            "2026-12-18T12:30:00Z",
        ),
        event(
            &acme,
            "ACME-BOARD",
            "2026-12-18T13:00:00Z",
            "2026-12-18T14:00:00Z",
        ),
    ];
    World {
        workspaces: vec![personal, acme],
        tasks,
        events,
        rejected,
    }
}

fn cfg(base: &str) -> AiConfig {
    let mut cfg = AiConfig {
        provider: "fixture".into(),
        ..AiConfig::default()
    };
    cfg.providers.insert(
        "fixture".into(),
        AiProviderConfig {
            kind: Some("openai_compat".into()),
            base_url: Some(format!("{base}/v1")),
            auth: Some("none".into()),
            default_model: Some("fx-model".into()),
            ..Default::default()
        },
    );
    cfg
}

fn prep(
    cfg: &AiConfig,
    w: &World,
    feature: Feature,
    prompt: Prompt,
    tasks: &[Task],
    events: &[Event],
    context: &Context,
) -> Result<Prepared, PrepareError> {
    let env = MapEnv::new();
    let secrets = MemoryStore::new();
    session::prepare(
        &PrepareInput {
            cfg,
            feature,
            overrides: &Overrides::default(),
            env: &env,
            secrets: &secrets,
            workspaces: &w.workspaces,
            context,
            context_label: "All",
            tasks,
            events,
            grants: &[],
            month_usage: &[],
            trigger: Trigger::OnDemand,
            allow_once: false,
            limits: Limits::default(),
        },
        prompt,
    )
}

fn completion(content: &str, finish: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-fx",
        "object": "chat.completion",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                     "finish_reason": finish}],
        "usage": {"prompt_tokens": 50, "completion_tokens": 20}
    }))
}

async fn send(
    server: &MockServer,
    prepared: &Prepared,
    reply: ResponseTemplate,
) -> (Result<ChatResponse, AiError>, Value) {
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(reply)
        .mount(server)
        .await;
    let transport = Transport::new().unwrap();
    let res = session::run(&transport, prepared, &mut |_| {}, &CancelToken::new()).await;
    let reqs: Vec<Request> = server.received_requests().await.unwrap();
    let body = reqs
        .last()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .unwrap_or(Value::Null);
    (res, body)
}

fn body_text(body: &Value) -> String {
    serde_json::to_string(body).unwrap()
}

// ---------------------------------------------------------------- parse

#[tokio::test]
async fn parse_happy_path_fills_quick_add_text_and_sends_only_eligible_catalog() {
    let server = MockServer::start().await;
    let w = world();
    let cfg = cfg(&server.uri());
    let mut p = prep(
        &cfg,
        &w,
        Feature::Parse,
        parse::prompt(),
        &[],
        &[],
        &Context::All,
    )
    .unwrap();
    let cat = parse::Catalog {
        workspaces: p
            .scope
            .included
            .iter()
            .map(|e| e.name.to_lowercase())
            .collect(),
        projects: vec![],
        tags: vec!["errands".into()],
    };
    let zoned = now().to_zoned_datetime(TimeZone::UTC);
    features::set_question(
        &mut p,
        &parse::question(
            "renew passport friday 5pm about an hour #errands",
            &zoned,
            &cat,
        ),
    );
    let reply = json!({"title": "Renew passport", "workspace": "personal", "project": "",
        "tags": ["errands"], "priority": 2, "due": "2026-12-18T17:00", "scheduled": "",
        "estimate_min": 60, "energy": "", "description": ""});
    let (res, body) = send(&server, &p, completion(&reply.to_string(), "stop")).await;
    let task = parse::decode(&res.unwrap()).unwrap();
    assert_eq!(
        parse::to_quick_add(&task),
        "Renew passport @personal #errands !2 due:2026-12-18 17:00 ~1h"
    );
    let text = body_text(&body);
    // Generic compat endpoints use `json_object`; the schema cue is in the system prompt.
    assert_eq!(body["response_format"]["type"], "json_object");
    assert!(text.contains("JSON shape:") && text.contains("estimate_min"));
    assert!(text.contains("renew passport friday 5pm"));
    assert!(
        !text.contains("AcmeCorp") && !text.contains("ACME"),
        "{text}"
    );
}

#[tokio::test]
async fn parse_is_refused_without_a_request_when_the_context_is_ai_off() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(completion("{}", "stop"))
        .expect(0)
        .mount(&server)
        .await;
    let w = world();
    let cfg = cfg(&server.uri());
    let acme = Context::Workspace(w.workspaces[1].id);
    let err = prep(&cfg, &w, Feature::Parse, parse::prompt(), &[], &[], &acme).unwrap_err();
    assert!(matches!(err, PrepareError::NothingEligible { .. }), "{err}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn parse_refusal_and_bad_schema_are_errors() {
    let server = MockServer::start().await;
    let w = world();
    let cfg = cfg(&server.uri());
    let p = prep(
        &cfg,
        &w,
        Feature::Parse,
        parse::prompt(),
        &[],
        &[],
        &Context::All,
    )
    .unwrap();
    let (res, _) = send(
        &server,
        &p,
        completion("{\"title\":\"x\"}", "content_filter"),
    )
    .await;
    assert!(parse::decode(&res.unwrap()).is_err());
    let (res, _) = send(
        &server,
        &p,
        completion("{\"title\":\"x\",\"priority\":9}", "stop"),
    )
    .await;
    assert!(parse::decode(&res.unwrap()).is_err());
}

// ---------------------------------------------------------------- plan

struct PlanFixture {
    w: World,
    workspaces: Vec<PlanWorkspace>,
    config: PlannerConfig,
    rejected: HashSet<TaskId>,
}

impl PlanFixture {
    fn new() -> Self {
        let w = world();
        let rejected = [w.rejected].into_iter().collect();
        Self {
            workspaces: PlanWorkspace::resolve_all(&w.workspaces),
            w,
            config: PlannerConfig::default(),
            rejected,
        }
    }

    fn input(&self) -> PlanInput<'_> {
        PlanInput {
            now: now(),
            tz: TimeZone::UTC,
            workspaces: &self.workspaces,
            tasks: &self.w.tasks,
            events: &self.w.events,
            context: None,
            rejected: self.rejected.clone(),
            config: &self.config,
        }
    }
}

fn hm(t: Timestamp) -> String {
    t.to_zoned_datetime(TimeZone::UTC)
        .datetime()
        .strftime("%Y-%m-%dT%H:%M")
        .to_string()
}

fn block_json(id: u64, start: &str, end: &str) -> Value {
    json!({"id": id, "start": start, "end": end})
}

#[tokio::test]
async fn plan_reroll_validates_or_falls_back_without_touching_the_proposal() {
    let server = MockServer::start().await;
    let f = PlanFixture::new();
    let input = f.input();
    let span = PlanSpan::day(day());
    let det: Proposal = muster_core::plan(&input, span);
    let det_before = det.clone();
    assert!(
        det.blocks.iter().any(|b| b.display_id.get() == 4),
        "acme placed: {det:?}"
    );
    assert!(
        det.blocks.iter().all(|b| b.display_id.get() != 3),
        "rejected stays out"
    );
    let tasks: Vec<Task> = plan::proposal_tasks(&det, &f.w.tasks);
    assert_eq!(
        tasks.len(),
        3,
        "#1, #2 and the acme task; never the rejected #3"
    );
    let cfg = cfg(&server.uri());
    let mut p = prep(
        &cfg,
        &f.w,
        Feature::Plan,
        plan::prompt(),
        &tasks,
        &f.w.events,
        &Context::All,
    )
    .unwrap();
    let q = {
        let ctx = plan::PlanContext {
            input: &input,
            span,
            proposal: &det,
            scope: &p.scope,
        };
        assert_eq!(ctx.payload_tasks().len(), 2);
        plan::question(&ctx)
    };
    features::set_question(&mut p, &q);
    assert_eq!(p.request.max_tokens, 2000);
    assert_eq!(
        p.route.timeouts.idle,
        Duration::from_secs(90),
        "plan = high effort, 90 s"
    );

    let acme_block = det.blocks.iter().find(|b| b.display_id.get() == 4).unwrap();
    // A valid re-roll: write the report late in the afternoon, the call right after.
    let valid = json!({"blocks": [
        block_json(1, "2026-12-18T15:00", "2026-12-18T16:00"),
        block_json(2, "2026-12-18T16:00", "2026-12-18T16:30"),
    ], "rationale": "Deep work after the board meeting."});
    let (res, body) = send(&server, &p, completion(&valid.to_string(), "stop")).await;
    let ctx = plan::PlanContext {
        input: &input,
        span,
        proposal: &det,
        scope: &p.scope,
    };
    let revised = plan::decode(&ctx, &res.unwrap()).expect("valid plan accepted");
    assert_eq!(revised.rationale, "Deep work after the board meeting.");
    let ids: Vec<(u64, String)> = revised
        .proposal
        .blocks
        .iter()
        .map(|b| (b.display_id.get(), hm(b.interval.start)))
        .collect();
    assert!(ids.contains(&(1, "2026-12-18T15:00".into())));
    assert!(
        ids.contains(&(4, hm(acme_block.interval.start))),
        "acme block stays pinned"
    );

    // Request-body privacy: excluded task / event titles never sent; their blocks are Busy.
    let text = body_text(&body);
    for secret in [
        "ACME-SECRET-TITLE",
        "ACME-BOARD",
        "AcmeCorp",
        "REJECTED-TASK",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    assert!(text.contains("Write report") && text.contains("Call plumber"));
    // (serde_json sorts object keys: end, start, title)
    let busy = format!(
        "{{\\\"end\\\":\\\"{}\\\",\\\"start\\\":\\\"{}\\\",\\\"title\\\":\\\"Busy\\\"}}",
        hm(acme_block.interval.end),
        hm(acme_block.interval.start)
    );
    assert!(text.contains(&busy), "pinned acme block as Busy: {text}");
    assert!(
        text.contains("\\\"busy\\\":[{\\\"title\\\":\\\"Busy\\\""),
        "excluded event as Busy in the context: {text}"
    );

    // Every failure keeps the deterministic proposal (decode never mutates it).
    let cases: Vec<(&str, ResponseTemplate)> = vec![
        ("schema", completion("{\"blocks\":\"soon\"}", "stop")),
        ("refusal", completion(&valid.to_string(), "content_filter")),
        (
            "rejected",
            completion(
                &json!({"blocks": [block_json(1, "2026-12-18T15:00", "2026-12-18T16:00"),
                    block_json(2, "2026-12-18T16:00", "2026-12-18T16:30"),
                    block_json(3, "2026-12-18T16:30", "2026-12-18T17:00")], "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
        (
            "excluded",
            completion(
                &json!({"blocks": [block_json(1, "2026-12-18T15:00", "2026-12-18T16:00"),
                    block_json(2, "2026-12-18T16:00", "2026-12-18T16:30"),
                    block_json(4, "2026-12-18T16:30", "2026-12-18T17:30")], "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
        (
            "dropped",
            completion(
                &json!({"blocks": [block_json(2, "2026-12-18T16:00", "2026-12-18T16:30")],
                    "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
        (
            "overlap",
            completion(
                &json!({"blocks": [block_json(1, "2026-12-18T15:00", "2026-12-18T16:00"),
                    block_json(2, "2026-12-18T15:30", "2026-12-18T16:00")], "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
        (
            "after-hours",
            completion(
                &json!({"blocks": [block_json(1, "2026-12-18T20:00", "2026-12-18T21:00"),
                    block_json(2, "2026-12-18T16:00", "2026-12-18T16:30")], "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
        (
            "busy-overlap",
            completion(
                &json!({"blocks": [block_json(1, "2026-12-18T13:00", "2026-12-18T14:00"),
                    block_json(2, "2026-12-18T16:00", "2026-12-18T16:30")], "rationale": ""})
                .to_string(),
                "stop",
            ),
        ),
    ];
    for (name, reply) in cases {
        let (res, _) = send(&server, &p, reply).await;
        let err = plan::decode(&ctx, &res.unwrap()).expect_err(name);
        match (name, &err) {
            ("schema" | "refusal", plan::PlanRejection::Reply(_))
            | ("rejected", plan::PlanRejection::UnknownTask(3))
            | ("excluded", plan::PlanRejection::UnknownTask(4))
            | ("dropped", plan::PlanRejection::Dropped(1))
            | ("overlap" | "after-hours" | "busy-overlap", plan::PlanRejection::Invalid(..)) => {}
            _ => panic!("{name}: unexpected {err:?}"),
        }
        assert!(!err.to_string().is_empty());
        assert_eq!(det, det_before, "{name}: proposal untouched");
    }

    // Timeout: no reply within the idle timeout is an error (the caller falls back).
    let mut slow = p.clone();
    slow.route.timeouts.idle = Duration::from_millis(200);
    slow.route.timeouts.retry_base = Duration::from_millis(10);
    let (res, _) = send(
        &server,
        &slow,
        completion(&valid.to_string(), "stop").set_delay(Duration::from_secs(2)),
    )
    .await;
    assert!(matches!(res, Err(AiError::Timeout(_))), "{res:?}");
}

// ---------------------------------------------------------------- breakdown

#[tokio::test]
async fn breakdown_sends_one_task_and_decodes_subtasks() {
    let server = MockServer::start().await;
    let w = world();
    let cfg = cfg(&server.uri());
    let task = w.tasks[0].clone();
    let mut p = prep(
        &cfg,
        &w,
        Feature::Breakdown,
        breakdown::prompt(),
        std::slice::from_ref(&task),
        &[],
        &Context::All,
    )
    .unwrap();
    features::set_question(&mut p, &breakdown::question(1));
    let reply = json!({"subtasks": [{"title": "Outline", "estimate_min": 15},
        {"title": "Draft", "estimate_min": 30}, {"title": "Proofread", "estimate_min": 0}]});
    let (res, body) = send(&server, &p, completion(&reply.to_string(), "stop")).await;
    let subs = breakdown::decode(&res.unwrap()).unwrap();
    assert_eq!(subs.len(), 3);
    assert_eq!(subs[2].estimate_min, None);
    let text = body_text(&body);
    assert!(text.contains("Write report notes") && text.contains("task #1"));
    assert!(!text.contains("Call plumber"), "only the one task is sent");
}

// ---------------------------------------------------------------- ask

#[tokio::test]
async fn ask_streams_an_answer_with_task_refs_over_ai_true_data_only() {
    let server = MockServer::start().await;
    let w = world();
    let cfg = cfg(&server.uri());
    let mut p = prep(
        &cfg,
        &w,
        Feature::Ask,
        ask::prompt(),
        &w.tasks,
        &w.events,
        &Context::All,
    )
    .unwrap();
    assert!(p.request.stream, "ask streams");
    features::set_question(&mut p, &ask::question("what is planned today?", &[]));
    let sse = [
        r#"{"choices":[{"index":0,"delta":{"content":"Write the report (#1), "}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"then call the plumber #2."}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":5}}"#,
    ]
    .iter()
    .map(|d| format!("data: {d}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n";
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(sse, "text/event-stream"),
        )
        .mount(&server)
        .await;
    let transport = Transport::new().unwrap();
    let mut deltas = Vec::new();
    let resp = session::run(
        &transport,
        &p,
        &mut |d| deltas.push(d.to_owned()),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(deltas.len(), 2, "progressive deltas");
    assert_eq!(ask::task_refs(&resp.text), vec![1, 2]);
    let reqs = server.received_requests().await.unwrap();
    let text = String::from_utf8_lossy(&reqs[0].body).to_string();
    assert!(text.contains("\"stream\":true"));
    for secret in ["ACME-SECRET-TITLE", "ACME-BOARD", "AcmeCorp"] {
        assert!(!text.contains(secret), "{secret} leaked");
    }
    assert!(text.contains("Busy") && text.contains("what is planned today?"));
}

// ---------------------------------------------------------------- ai_provider pin

/// `world()` plus `side` (`ai = true`, pinned to `ollama`) with a task and an event; the
/// active provider is `fixture`, so nothing of `side` may reach the request body.
fn pinned_world() -> World {
    let mut w = world();
    let mut side = Workspace::new("SideCo", "side", WorkspaceKind::Personal, None, now()).unwrap();
    side.work_hours = Some(WorkHours::default_work());
    side.ai_provider = Some("ollama".into());
    let mut t = Task::new(
        DisplayId::new(5).unwrap(),
        "SIDEPIN-SECRET-TITLE",
        side.id,
        now(),
    )
    .unwrap();
    t.status = TaskStatus::Todo;
    t.estimate_min = Some(30);
    t.scheduled_for = Some(day());
    t.description = "SIDEPIN-NOTES".into();
    w.tasks.push(t);
    w.events.push(event(
        &side,
        "SIDEPIN-EVENT",
        "2026-12-18T10:00:00Z",
        "2026-12-18T10:30:00Z",
    ));
    w.workspaces.push(side);
    w
}

const SIDE_SECRETS: [&str; 4] = [
    "SIDEPIN-SECRET-TITLE",
    "SIDEPIN-NOTES",
    "SIDEPIN-EVENT",
    "SideCo",
];

#[tokio::test]
async fn pinned_workspace_never_reaches_parse_plan_breakdown_or_ask() {
    let server = MockServer::start().await;
    let cfg = cfg(&server.uri());
    let w = pinned_world();
    let personal = w.workspaces[0].id;
    let side = w.workspaces[2].id;

    // Scope: `side` is excluded as pinned to ollama, under All and under a single context.
    let p = prep(
        &cfg,
        &w,
        Feature::Parse,
        parse::prompt(),
        &[],
        &[],
        &Context::All,
    )
    .unwrap();
    assert!(!p.scope.included_ids().contains(&side));
    assert!(
        p.scope.excluded.iter().any(|(e, why)| e.id == side
            && *why == muster_ai::privacy::Exclusion::PinnedTo("ollama".into()))
    );
    let p = prep(
        &cfg,
        &w,
        Feature::Parse,
        parse::prompt(),
        &[],
        &[],
        &Context::Workspace(personal),
    )
    .unwrap();
    assert!(
        !p.scope.included_ids().contains(&side),
        "outside the context: neither included nor sendable"
    );

    // Plan: the pinned task and event appear only as Busy intervals.
    let workspaces = PlanWorkspace::resolve_all(&w.workspaces);
    let config = PlannerConfig::default();
    let input = PlanInput {
        now: now(),
        tz: TimeZone::UTC,
        workspaces: &workspaces,
        tasks: &w.tasks,
        events: &w.events,
        context: None,
        rejected: [w.rejected].into_iter().collect(),
        config: &config,
    };
    let span = PlanSpan::day(day());
    let det = muster_core::plan(&input, span);
    let side_block = det
        .blocks
        .iter()
        .find(|b| b.display_id.get() == 5)
        .expect("the pinned task is placed deterministically");
    let tasks = plan::proposal_tasks(&det, &w.tasks);
    let mut p = prep(
        &cfg,
        &w,
        Feature::Plan,
        plan::prompt(),
        &tasks,
        &w.events,
        &Context::All,
    )
    .unwrap();
    let q = plan::question(&plan::PlanContext {
        input: &input,
        span,
        proposal: &det,
        scope: &p.scope,
    });
    features::set_question(&mut p, &q);
    let (_, body) = send(&server, &p, completion("{}", "stop")).await;
    let text = body_text(&body);
    for secret in SIDE_SECRETS {
        assert!(!text.contains(secret), "plan: {secret} leaked: {text}");
    }
    let busy = format!(
        "{{\\\"end\\\":\\\"{}\\\",\\\"start\\\":\\\"{}\\\",\\\"title\\\":\\\"Busy\\\"}}",
        hm(side_block.interval.end),
        hm(side_block.interval.start)
    );
    assert!(text.contains(&busy), "pinned block as Busy: {text}");
    assert!(
        text.contains("2026-12-18T10:00") && text.contains("Busy"),
        "pinned event as Busy: {text}"
    );

    // Breakdown: the pinned task is outside the eligible scope (callers decline before send).
    let side_task = w.tasks.iter().find(|t| t.workspace_id == side).unwrap();
    let p = prep(
        &cfg,
        &w,
        Feature::Breakdown,
        breakdown::prompt(),
        std::slice::from_ref(side_task),
        &[],
        &Context::All,
    )
    .unwrap();
    assert!(!p.scope.included_ids().contains(&side));
    assert!(p.payload.tasks.is_empty(), "pinned task not in the payload");

    // Ask: retrieval over everything still sends nothing of the pinned workspace.
    let mut p = prep(
        &cfg,
        &w,
        Feature::Ask,
        ask::prompt(),
        &w.tasks,
        &w.events,
        &Context::All,
    )
    .unwrap();
    features::set_question(&mut p, &ask::question("what is planned today?", &[]));
    let (_, body) = send(&server, &p, completion("ok", "stop")).await;
    let text = body_text(&body);
    for secret in SIDE_SECRETS {
        assert!(!text.contains(secret), "ask: {secret} leaked: {text}");
    }
    assert!(text.contains("Write report"), "eligible data still sent");
}
