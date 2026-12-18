//! Wire-adapter contract tests (ticket 22 AC1): every adapter (`anthropic`, `openai_compat`,
//! `gemini`) against `wiremock` SSE + JSON fixtures — streaming deltas, structured JSON with
//! fence stripping, `FinishReason` normalization, auth headers, cancellation, idle timeouts and
//! the single jittered retry on `429` / `529` / `5xx` (never on `400` / `401` / `403`).
//! Zero live network: every request goes to a loopback mock.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muster_ai::json::parse_structured;
use muster_ai::preset::resolve_spec;
use muster_ai::route::{Effort, Feature, Route, Timeouts};
use muster_ai::{AiError, CancelToken, ChatRequest, CredentialSource, FinishReason, Transport};
use muster_core::SecretString;
use muster_core::config::AiConfig;
use muster_sync::retry::FixedJitter;
use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "test-key-fixture-0001";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Anthropic,
    Compat,
    Gemini,
}

const ALL: [Kind; 3] = [Kind::Anthropic, Kind::Compat, Kind::Gemini];

impl Kind {
    const fn id(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Compat => "openai",
            Self::Gemini => "gemini",
        }
    }
    const fn model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-opus-5-5",
            Self::Compat => "compat-test",
            Self::Gemini => "gemini-test",
        }
    }
    fn base(self, server: &MockServer) -> String {
        match self {
            Self::Compat => format!("{}/v1", server.uri()),
            _ => server.uri(),
        }
    }
    fn path(self, stream: bool) -> String {
        match (self, stream) {
            (Self::Anthropic, _) => "/v1/messages".into(),
            (Self::Compat, _) => "/v1/chat/completions".into(),
            (Self::Gemini, true) => "/v1beta/models/gemini-test:streamGenerateContent".into(),
            (Self::Gemini, false) => "/v1beta/models/gemini-test:generateContent".into(),
        }
    }
    fn auth(self) -> (&'static str, String) {
        match self {
            Self::Anthropic => ("x-api-key", KEY.to_owned()),
            Self::Compat => ("authorization", format!("Bearer {KEY}")),
            Self::Gemini => ("x-goog-api-key", KEY.to_owned()),
        }
    }
    const fn prefix(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Compat => "openai",
            Self::Gemini => "gemini",
        }
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn timeouts() -> Timeouts {
    Timeouts {
        connect: Duration::from_secs(2),
        idle: Duration::from_secs(2),
        retry_base: Duration::from_millis(20),
        retry_cap: Duration::from_secs(2),
    }
}

fn route_for(kind: Kind, base: String) -> Route {
    let mut spec = resolve_spec(&AiConfig::default(), kind.id()).unwrap();
    spec.base_url = base;
    Route {
        feature: Feature::Brief,
        spec,
        model: kind.model().to_owned(),
        effort: Effort::Medium,
        credential: CredentialSource::Env("TEST".into()),
        key: Some(SecretString::new(KEY)),
        timeouts: timeouts(),
    }
}

fn request(stream: bool, schema: bool) -> ChatRequest {
    ChatRequest {
        system: "You are a test.".into(),
        user: "Say good morning.".into(),
        max_tokens: 64,
        schema: schema.then(|| ("task".to_owned(), json!({"type": "object"}))),
        stream,
    }
}

fn transport() -> Transport {
    Transport::with(Duration::from_secs(2), Box::new(FixedJitter(0.5))).unwrap()
}

async fn mount(server: &MockServer, kind: Kind, stream: bool, resp: ResponseTemplate) {
    let (h, v) = kind.auth();
    let mut m = Mock::given(method("POST"))
        .and(path(kind.path(stream)))
        .and(header(h, v.as_str()));
    if matches!(kind, Kind::Gemini) && stream {
        m = m.and(query_param("alt", "sse"));
    }
    if matches!(kind, Kind::Anthropic) {
        m = m.and(header("anthropic-version", "2023-06-01"));
    }
    m.respond_with(resp).mount(server).await;
}

fn sse(name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(fixture(name), "text/event-stream")
}

fn json_body(name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(fixture(name), "application/json")
}

#[tokio::test]
async fn streaming_sse_deltas_usage_and_finish_reason() {
    for kind in ALL {
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            true,
            sse(&format!("{}_stream.sse", kind.prefix())),
        )
        .await;
        let deltas = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = deltas.clone();
        let mut on_delta = move |d: &str| sink.lock().unwrap().push(d.to_owned());
        let resp = transport()
            .chat(
                &route_for(kind, kind.base(&server)),
                &request(true, false),
                &mut on_delta,
                &CancelToken::new(),
            )
            .await
            .unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert_eq!(resp.text, "Good morning.", "{kind:?}");
        assert_eq!(
            *deltas.lock().unwrap(),
            vec!["Good ".to_owned(), "morning.".to_owned()],
            "{kind:?} streams progressively (thought parts skipped)"
        );
        let (finish, input, output, cache) = match kind {
            Kind::Anthropic => (FinishReason::Stop, 120, 9, 800),
            Kind::Compat => (FinishReason::MaxTokens, 100, 9, 200),
            Kind::Gemini => (FinishReason::Stop, 400, 13, 100),
        };
        assert_eq!(resp.finish, finish, "{kind:?}");
        assert_eq!(
            (
                resp.usage.input_tokens,
                resp.usage.output_tokens,
                resp.usage.cache_read_tokens
            ),
            (input, output, cache),
            "{kind:?}"
        );
        // The streamed request body is the adapter's own shape.
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        match kind {
            Kind::Anthropic => {
                assert_eq!(body["stream"], true);
                assert_eq!(body["output_config"]["effort"], "medium");
            }
            Kind::Compat => {
                assert_eq!(body["stream"], true);
                assert_eq!(body["reasoning_effort"], "medium");
            }
            Kind::Gemini => {
                assert_eq!(
                    body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                    "medium"
                );
            }
        }
    }
}

#[derive(Debug, serde::Deserialize, PartialEq)]
struct Draft {
    title: String,
    priority: u8,
}

#[tokio::test]
async fn structured_json_with_fence_stripping() {
    for kind in ALL {
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            false,
            json_body(&format!("{}_json_fenced.json", kind.prefix())),
        )
        .await;
        let resp = transport()
            .chat(
                &route_for(kind, kind.base(&server)),
                &request(false, true),
                &mut |_| {},
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert!(resp.text.contains("```"), "{kind:?}: fixture is fenced");
        let draft: Draft = parse_structured(&resp.text).unwrap();
        assert_eq!(
            draft,
            Draft {
                title: "Ship release".into(),
                priority: 3
            }
        );
        assert_eq!(resp.finish, FinishReason::Stop);
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        match kind {
            Kind::Anthropic => assert_eq!(body["output_config"]["format"]["type"], "json_schema"),
            Kind::Compat => assert_eq!(body["response_format"]["type"], "json_schema"),
            Kind::Gemini => {
                assert_eq!(
                    body["generationConfig"]["responseMimeType"],
                    "application/json"
                );
                assert!(body["generationConfig"]["responseSchema"].is_object());
            }
        }
    }
}

#[tokio::test]
async fn refusals_normalize_to_finish_reason_refusal() {
    for kind in ALL {
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            false,
            json_body(&format!("{}_refusal.json", kind.prefix())),
        )
        .await;
        let resp = transport()
            .chat(
                &route_for(kind, kind.base(&server)),
                &request(false, false),
                &mut |_| {},
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(resp.finish, FinishReason::Refusal, "{kind:?}");
    }
}

#[tokio::test]
async fn single_retry_on_429_529_and_5xx() {
    for kind in ALL {
        for status in [429_u16, 529, 500, 503] {
            let server = MockServer::start().await;
            let (h, v) = kind.auth();
            Mock::given(method("POST"))
                .and(path(kind.path(false)))
                .and(header(h, v.as_str()))
                .respond_with(ResponseTemplate::new(status).set_body_string("busy"))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&server)
                .await;
            mount(
                &server,
                kind,
                false,
                json_body(&format!("{}_json_fenced.json", kind.prefix())),
            )
            .await;
            let resp = transport()
                .chat(
                    &route_for(kind, kind.base(&server)),
                    &request(false, false),
                    &mut |_| {},
                    &CancelToken::new(),
                )
                .await
                .unwrap_or_else(|e| panic!("{kind:?} {status}: {e}"));
            assert_eq!(resp.finish, FinishReason::Stop);
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                2,
                "{kind:?} {status}: exactly one retry"
            );
        }
        // A second failure is final: still only one retry.
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            false,
            ResponseTemplate::new(503).set_body_string("down"),
        )
        .await;
        let err = transport()
            .chat(
                &route_for(kind, kind.base(&server)),
                &request(false, false),
                &mut |_| {},
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AiError::Http { status: 503, .. }), "{err:?}");
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn never_retries_400_401_403_and_never_leaks_the_key() {
    for kind in ALL {
        for status in [400_u16, 401, 403, 404, 422] {
            let server = MockServer::start().await;
            let echo = format!(r#"{{"error":{{"message":"bad key {KEY}"}}}}"#);
            mount(
                &server,
                kind,
                false,
                ResponseTemplate::new(status).set_body_raw(echo, "application/json"),
            )
            .await;
            let err = transport()
                .chat(
                    &route_for(kind, kind.base(&server)),
                    &request(false, false),
                    &mut |_| {},
                    &CancelToken::new(),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AiError::Http { status: s, .. } if s == status),
                "{err:?}"
            );
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                1,
                "{kind:?} {status}: no retry"
            );
            let shown = format!("{err} {err:?}");
            assert!(!shown.contains(KEY), "{shown}");
            assert!(shown.contains("[REDACTED]"), "{shown}");
            assert_eq!(err.is_auth(), matches!(status, 401 | 403));
        }
    }
}

#[tokio::test]
async fn retry_after_is_honoured_and_capped() {
    let kind = Kind::Compat;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount(&server, kind, false, json_body("openai_json_fenced.json")).await;
    let started = Instant::now();
    transport()
        .chat(
            &route_for(kind, kind.base(&server)),
            &request(false, false),
            &mut |_| {},
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(950));

    // retry-after beyond the cap fails at once without a retry.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "3600"))
        .mount(&server)
        .await;
    let started = Instant::now();
    let err = transport()
        .chat(
            &route_for(kind, kind.base(&server)),
            &request(false, false),
            &mut |_| {},
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::Http { status: 429, .. }));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cancellation_is_immediate_for_every_adapter() {
    for kind in ALL {
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            true,
            sse(&format!("{}_stream.sse", kind.prefix())).set_delay(Duration::from_secs(5)),
        )
        .await;
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c2.cancel();
        });
        let mut route = route_for(kind, kind.base(&server));
        route.timeouts.idle = Duration::from_secs(10);
        let started = Instant::now();
        let err = transport()
            .chat(&route, &request(true, false), &mut |_| {}, &cancel)
            .await
            .unwrap_err();
        assert_eq!(err, AiError::Cancelled, "{kind:?}");
        assert!(started.elapsed() < Duration::from_secs(1), "{kind:?}");
    }
    // Cancelling during the retry back-off also stops at once.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "2"))
        .mount(&server)
        .await;
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c2.cancel();
    });
    let started = Instant::now();
    let err = transport()
        .chat(
            &route_for(Kind::Compat, Kind::Compat.base(&server)),
            &request(false, false),
            &mut |_| {},
            &cancel,
        )
        .await
        .unwrap_err();
    assert_eq!(err, AiError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn response_idle_timeout() {
    for kind in ALL {
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            false,
            json_body(&format!("{}_json_fenced.json", kind.prefix()))
                .set_delay(Duration::from_secs(3)),
        )
        .await;
        let mut route = route_for(kind, kind.base(&server));
        route.timeouts.idle = Duration::from_millis(200);
        let err = transport()
            .chat(
                &route,
                &request(false, false),
                &mut |_| {},
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, AiError::Timeout("response"), "{kind:?}");
    }
}

/// A raw loopback server that sends the SSE headers and one event, then stalls: proves deltas
/// arrive progressively and that `esc` / the stream-idle timeout end a half-received stream.
async fn stalling_stream_server() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let _ = sock.read(&mut buf).await;
                let event =
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                    event.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            });
        }
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn mid_stream_cancel_and_stream_idle_timeout() {
    let base = stalling_stream_server().await;
    let got = Arc::new(Mutex::new(String::new()));
    let sink = got.clone();
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let mut on_delta = move |d: &str| {
        sink.lock().unwrap().push_str(d);
        // `esc` pressed after the first delta arrived.
        c2.cancel();
    };
    let mut route = route_for(Kind::Compat, base.clone());
    route.timeouts.idle = Duration::from_secs(5);
    let started = Instant::now();
    let err = transport()
        .chat(&route, &request(true, false), &mut on_delta, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err, AiError::Cancelled);
    assert_eq!(*got.lock().unwrap(), "partial");
    assert!(started.elapsed() < Duration::from_secs(2));

    let mut route = route_for(Kind::Compat, base);
    route.timeouts.idle = Duration::from_millis(300);
    let mut seen = String::new();
    let err = transport()
        .chat(
            &route,
            &request(true, false),
            &mut |d| seen.push_str(d),
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, AiError::Timeout("stream"));
    assert_eq!(seen, "partial");
}

#[tokio::test]
async fn auth_none_sends_no_authorization_header_and_verify_uses_model_list() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(json_body("openai_json_fenced.json"))
        .mount(&server)
        .await;
    let mut route = route_for(Kind::Compat, format!("{}/v1", server.uri()));
    route.spec = resolve_spec(&AiConfig::default(), "ollama").unwrap();
    route.spec.base_url = format!("{}/v1", server.uri());
    route.key = None;
    transport()
        .chat(
            &route,
            &request(false, false),
            &mut |_| {},
            &CancelToken::new(),
        )
        .await
        .unwrap();
    let reqs = server.received_requests().await.unwrap();
    assert!(reqs[0].headers.get("authorization").is_none());
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert!(
        body.get("reasoning_effort").is_none(),
        "ollama never gets reasoning_effort"
    );

    for kind in ALL {
        let server = MockServer::start().await;
        let verify_path = match kind {
            Kind::Anthropic => "/v1/models",
            Kind::Compat => "/v1/models",
            Kind::Gemini => "/v1beta/models",
        };
        let (h, v) = kind.auth();
        Mock::given(method("GET"))
            .and(path(verify_path))
            .and(header(h, v.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"data\":[]}"))
            .mount(&server)
            .await;
        let route = route_for(kind, kind.base(&server));
        transport()
            .verify(&route.spec, route.key.as_ref(), &CancelToken::new())
            .await
            .unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        let bad = SecretString::new("wrong");
        assert!(
            transport()
                .verify(&route.spec, Some(&bad), &CancelToken::new())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn mid_stream_error_events_fail_the_call_and_never_leak_the_key() {
    for kind in ALL {
        let body = match kind {
            Kind::Anthropic => format!(
                "event: content_block_delta\n\
                 data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"Good \"}}}}\n\n\
                 event: error\n\
                 data: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\",\"message\":\"overloaded for key {KEY}\"}}}}\n\n"
            ),
            Kind::Compat => format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"Good \"}},\"finish_reason\":null}}]}}\n\n\
                 data: {{\"error\":{{\"message\":\"overloaded for key {KEY}\"}}}}\n\n"
            ),
            Kind::Gemini => format!(
                "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"Good \"}}],\"role\":\"model\"}},\"index\":0}}]}}\n\n\
                 data: {{\"error\":{{\"code\":503,\"message\":\"overloaded for key {KEY}\"}}}}\n\n"
            ),
        };
        let server = MockServer::start().await;
        mount(
            &server,
            kind,
            true,
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"),
        )
        .await;
        let deltas = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = deltas.clone();
        let mut on_delta = move |d: &str| sink.lock().unwrap().push(d.to_owned());
        let err = transport()
            .chat(
                &route_for(kind, kind.base(&server)),
                &request(true, false),
                &mut on_delta,
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AiError::Provider(_)), "{kind:?}: {err:?}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(KEY), "{kind:?}: {shown}");
        assert!(shown.contains("[REDACTED]"), "{kind:?}: {shown}");
        assert!(shown.contains("overloaded"), "{kind:?}: {shown}");
        assert_eq!(
            *deltas.lock().unwrap(),
            vec!["Good ".to_owned()],
            "{kind:?}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "{kind:?}: a mid-stream error is not retried"
        );
    }
}
