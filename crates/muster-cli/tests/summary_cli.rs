//! `muster summary --daily|--weekly|--standup --ai|--no-ai --provider --model
//! --preview --copy --json` end to end as a real process: cleared environment (one fake key in
//! a custom env var), sandboxed XDG dirs, the dev file secret store, and a loopback SSE server
//! standing in for a custom OpenAI-compatible provider. Never the Keychain or a real endpoint.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use muster_core::{AuditActor, Workspace, WorkspaceKind};
use muster_store::{AiRepo, AiSummariesRepo, NewTask, Store, TasksRepo, WorkspacesRepo};
use serde_json::Value;
use tempfile::TempDir;

const KEY: &str = "fixture-summary-KEY-2323";

/// Loopback provider: `POST /v1/chat/completions` streams `reply` with `finish`.
struct Server {
    port: u16,
    bodies: Arc<Mutex<Vec<String>>>,
    finish: Arc<Mutex<String>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let finish = Arc::new(Mutex::new("stop".to_owned()));
        let (b, f) = (Arc::clone(&bodies), Arc::clone(&finish));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut len = 0usize;
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                        break;
                    }
                    if let Some(v) = l.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                b.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&body).into_owned());
                let fin = f.lock().unwrap().clone();
                let sse = format!(
                    "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"Yesterday: \"}},\"finish_reason\":null}}]}}\n\n\
                     data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"shipped #1.\"}},\"finish_reason\":\"{fin}\"}}]}}\n\n\
                     data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":90,\"completion_tokens\":7}}}}\n\n\
                     data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self {
            port,
            bodies,
            finish,
        }
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }

    fn set_finish(&self, f: &str) {
        *self.finish.lock().unwrap() = f.to_owned();
    }
}

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(port: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let cfg = root.join("config/muster");
        fs::create_dir_all(&cfg).unwrap();
        fs::write(
            cfg.join("config.toml"),
            format!(
                "[notifications]\nenabled = false\n\n[ai]\nprovider = \"fixture\"\n\n\
                 [ai.providers.fixture]\nkind = \"openai_compat\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\n\
                 api_key_env = \"FIXTURE_AI_KEY\"\ndefault_model = \"fixture-model\"\n"
            ),
        )
        .unwrap();
        Self { _dir: dir, root }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_muster"));
        c.args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "MUSTER_SECRET_STORE",
                format!("file:{}", self.root.join("secrets.json").display()),
            )
            .env("FIXTURE_AI_KEY", KEY)
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value, String) {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.run(&a);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!stdout.contains(KEY) && !stderr.contains(KEY), "key leaked");
        let v = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("bad JSON ({e}): {stdout}\n{stderr}"));
        (out.status.code().unwrap_or(-1), v, stderr)
    }

    fn store(&self) -> Store {
        Store::open(self.root.join("data/muster/muster.db")).unwrap()
    }
}

/// Personal tasks via the CLI; an `ai = false` company workspace with a secret task directly
/// in SQLite.
fn seed(sb: &Sandbox) {
    assert_eq!(sb.run(&["add", "Ship report"]).status.code(), Some(0));
    assert_eq!(sb.run(&["add", "Plan sprint"]).status.code(), Some(0));
    assert_eq!(sb.run(&["done", "1"]).status.code(), Some(0));
    assert_eq!(sb.run(&["start", "2"]).status.code(), Some(0));
    let mut store = sb.store();
    let now = Timestamp::now();
    let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
    store
        .batch(AuditActor::User, now, |b| {
            WorkspacesRepo::create(b, &acme)?;
            let mut t = NewTask::new("Acme merger secret", acme.id);
            t.status = muster_core::TaskStatus::InProgress;
            t.description = "acme-confidential-note".into();
            TasksRepo::create(b, t)
        })
        .unwrap();
}

fn grant(sb: &Sandbox) {
    let store = sb.store();
    let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap();
    AiRepo::grant_consent(
        store.connection(),
        "fixture",
        &[personal.id],
        Timestamp::now(),
    )
    .unwrap();
}

#[test]
fn summary_flag_matrix_end_to_end() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    seed(&sb);

    // --no-ai: template, nothing read from AI config, nothing sent.
    let (code, v, _) = sb.json(&["summary", "--daily", "--no-ai"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "template");
    assert_eq!(v["fallback"], "not_requested");
    assert!(v["text"].as_str().unwrap().contains("#1 Ship report"));
    assert!(
        v["text"].as_str().unwrap().contains("Acme merger secret"),
        "templates are local and cover every workspace"
    );

    // Default mode without a consent grant and without a terminal: nothing is sent.
    let (code, v, stderr) = sb.json(&["summary", "--standup"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "template");
    assert_eq!(v["fallback"], "consent_declined");
    assert!(stderr.contains("not sent"), "{stderr}");
    assert!(server.bodies().is_empty());

    // --preview: the exact redacted request, nothing sent.
    let (code, v, _) = sb.json(&["summary", "--daily", "--preview"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(v["provider"], "fixture");
    let body = v["body"].to_string();
    assert!(body.contains("Plan sprint"));
    assert!(!body.contains("Acme merger secret") && !body.contains("acme-confidential-note"));
    assert!(server.bodies().is_empty(), "preview sends nothing");

    // With consent: AI, streamed reply, footer for the excluded workspace, cached, usage row.
    grant(&sb);
    let (code, v, _) = sb.json(&["summary", "--standup", "--ai"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["mode"], "ai");
    assert_eq!(v["provider"], "fixture");
    assert_eq!(v["model"], "fixture-model");
    assert_eq!(v["cached"], true);
    assert!(
        v["text"]
            .as_str()
            .unwrap()
            .starts_with("Yesterday: shipped #1.")
    );
    let footer: Vec<String> = serde_json::from_value(v["footer"].clone()).unwrap();
    assert!(
        footer.iter().any(|l| l.starts_with("@acme (AI off)")),
        "{footer:?}"
    );
    assert_eq!(v["usage"]["input_tokens"], 90);
    let sent = server.bodies();
    assert_eq!(sent.len(), 1);
    for s in ["Acme", "acme-confidential-note", "Local only", KEY] {
        assert!(!sent[0].contains(s), "body leaked {s}: {}", sent[0]);
    }
    assert!(sent[0].contains("\"stream\":true"));
    let store = sb.store();
    assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 1);
    assert_eq!(
        AiRepo::totals_since(store.connection(), Timestamp::UNIX_EPOCH)
            .unwrap()
            .len(),
        1
    );

    // --model override reaches the body; --weekly routes to the weekly feature.
    let (code, v, _) = sb.json(&["summary", "--weekly", "--model", "other-model"]);
    assert_eq!(code, 0);
    assert_eq!(v["model"], "other-model");
    assert!(server.bodies()[1].contains("\"model\":\"other-model\""));

    // Refusal: logged, not cached, template with label.
    server.set_finish("content_filter");
    let (code, v, stderr) = sb.json(&["summary", "--daily"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "template");
    assert_eq!(v["fallback"], "refusal");
    assert_eq!(v["label"], "Template · AI declined to answer");
    assert!(stderr.contains("unusable"));

    // Unknown provider with --ai: exit 1 with the --no-ai hint.
    let (code, v, _) = sb.json(&["summary", "--ai", "--provider", "nosuch"]);
    assert_eq!(code, 1);
    assert!(v["error"]["hint"].as_str().unwrap().contains("--no-ai"));
    // --preview conflicts with --no-ai in practice.
    let (code, _, _) = sb.json(&["summary", "--no-ai", "--preview"]);
    assert_eq!(code, 1);
    assert_eq!(server.bodies().len(), 3);
}

#[test]
fn copy_emits_osc52_on_stderr() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    seed(&sb);
    let out = sb.run(&["summary", "--no-ai", "--copy"]);
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("\x1b]52;c;"), "{stderr:?}");
    assert!(stderr.ends_with('\x07'));
    assert!(String::from_utf8_lossy(&out.stdout).contains("copied to clipboard via OSC 52"));
    let (code, v, stderr) = sb.json(&["summary", "--no-ai", "--copy"]);
    assert_eq!(code, 0);
    assert_eq!(v["copied"], true);
    assert_eq!(v["copy_via"], "OSC 52");
    assert!(stderr.contains("\x1b]52;c;"));
    assert!(server.bodies().is_empty());
    // --preview has nothing to copy, so --copy is rejected and the clipboard untouched.
    let out = sb.run(&["summary", "--daily", "--preview", "--copy"]);
    assert_eq!(out.status.code(), Some(1), "usage error");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("\x1b]52"), "{stderr:?}");
    assert!(stderr.contains("cannot be used with"), "{stderr:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("copied"));
    assert!(server.bodies().is_empty());
}

#[test]
fn unconfigured_ai_falls_back_silently_by_default() {
    let sb = Sandbox::new(9);
    fs::write(
        sb.root.join("config/muster/config.toml"),
        "[notifications]\nenabled = false\n",
    )
    .unwrap();
    let out = sb
        .cmd(&["summary", "--json"])
        .env_remove("FIXTURE_AI_KEY")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["mode"], "template");
    assert_eq!(v["fallback"], "not_configured");
    assert_eq!(v["label"], "Template · AI not configured");
}

#[cfg(unix)]
#[path = "support/pty.rs"]
mod pty;
#[cfg(unix)]
#[path = "summary_cli/shown_text.rs"]
mod shown_text;
