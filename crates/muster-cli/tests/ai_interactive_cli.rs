//! Ticket 24 V2: `muster add --ai` and `muster plan --ai` as real processes with a cleared
//! environment, sandboxed XDG dirs and a loopback server standing in for a custom
//! `openai_compat` provider (`auth = "none"`, so no key is ever involved). The server logs every
//! request body; tests check `--preview` sends nothing, consent / `ai = false` refusals send
//! nothing, `--provider` / `--model` overrides, `--json`, and that an invalid AI plan falls
//! back to the deterministic proposal without writing anything (even with `--apply`).

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::{AuditActor, TaskStatus, Workspace, WorkspaceKind};
use muster_store::{AiRepo, NewTask, Store, TasksRepo, WorkspacesRepo};
use serde_json::{Value, json};
use tempfile::TempDir;

const DAY: &str = "2030-01-07";

/// Loopback chat-completions server: answers queued contents in order, logs request bodies.
struct Server {
    port: u16,
    bodies: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<VecDeque<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let replies: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let (b, r) = (Arc::clone(&bodies), Arc::clone(&replies));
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
                    .push(String::from_utf8_lossy(&body).to_string());
                let content = r.lock().unwrap().pop_front().unwrap_or_default();
                let text = json!({
                    "id": "chatcmpl-fx", "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                                 "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 80, "completion_tokens": 20}
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self {
            port,
            bodies,
            replies,
        }
    }

    fn reply(&self, content: &str) {
        self.replies.lock().unwrap().push_back(content.to_owned());
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(port: u16) -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(
            root.join("config/muster/config.toml"),
            format!(
                "[ai]\nprovider = \"fixture\"\n\n[ai.providers.fixture]\nkind = \"openai_compat\"\n\
                 base_url = \"http://127.0.0.1:{port}/v1\"\nauth = \"none\"\ndefault_model = \"fx-model\"\n\n\
                 [notifications]\nenabled = false\n"
            ),
        )
        .unwrap();
        Self { _dir: dir, root }
    }

    fn db(&self) -> PathBuf {
        self.root.join("data/muster/muster.db")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
            .env("MUSTER_SECRET_STORE", "memory")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().unwrap(), v)
    }

    /// Bootstrap, then seed Acme (company, `ai = false`) and planner tasks.
    fn seed(&self, consent: bool) {
        assert_eq!(self.run(&["ls"]).status.code(), Some(0));
        let mut store = Store::open(self.db()).unwrap();
        let now: Timestamp = "2026-12-18T08:00:00Z".parse().unwrap();
        let day: Date = DAY.parse().unwrap();
        let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap();
        let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                WorkspacesRepo::create(b, &acme)?;
                for (title, est, ws) in [
                    ("Alpha", 45, personal.id),
                    ("Beta", 30, personal.id),
                    ("ACME-SECRET-TITLE", 30, acme.id),
                ] {
                    let mut t = NewTask::new(title, ws);
                    t.status = TaskStatus::Todo;
                    t.estimate_min = Some(est);
                    t.scheduled_for = Some(day);
                    TasksRepo::create(b, t)?;
                }
                Ok(())
            })
            .unwrap();
        if consent {
            AiRepo::grant_consent(store.connection(), "fixture", &[personal.id], now).unwrap();
        }
    }

    fn query(&self, sql: &str) -> Vec<String> {
        let store = Store::open_unmigrated(self.db()).unwrap();
        let mut stmt = store.connection().prepare(sql).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

const PARSED: &str = r#"{"title":"Renew passport","workspace":"personal","project":"","tags":["errands"],"priority":2,"due":"2030-01-08T17:00","scheduled":"","estimate_min":60,"energy":"","description":""}"#;

#[test]
fn add_ai_preview_consent_privacy_overrides_and_save() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    sb.seed(false);

    // --preview: exact request printed, nothing sent, nothing saved.
    let (code, v) = sb.json(&[
        "add",
        "--ai",
        "--preview",
        "renew passport tue 5pm 1h #errands",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(v["model"], "fx-model");
    let body = v["body"].to_string();
    assert!(body.contains("renew passport tue 5pm"));
    assert!(
        !body.contains("ACME") && !body.contains("\\\"acme\\\""),
        "{body}"
    );
    let out = sb.run(&["add", "--ai", "--preview", "renew passport"]);
    let human = String::from_utf8_lossy(&out.stdout);
    assert!(human.contains("Preview: nothing was sent") && human.contains("POST http://127.0.0.1"));
    assert!(server.bodies().is_empty());

    // No consent yet: refused before sending.
    let (code, v) = sb.json(&["add", "--ai", "renew passport"]);
    assert_eq!(code, 1);
    assert!(v["error"]["message"].as_str().unwrap().contains("consent"));
    assert!(server.bodies().is_empty());

    // ai = false target workspace: refused before anything is prepared or sent.
    let (code, v) = sb.json(&["add", "--ai", "Budget review @acme"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ai = false"),
        "{v}"
    );
    assert!(server.bodies().is_empty());

    // Unknown --provider: actionable error, nothing sent.
    let (code, _) = sb.json(&["add", "--ai", "--provider", "nope", "x"]);
    assert_eq!(code, 1);
    // --provider / --model require --ai.
    assert_eq!(sb.run(&["add", "--model", "m", "x"]).status.code(), Some(1));
    assert!(server.bodies().is_empty());

    // Consent granted: one request, the parsed task is saved through the normal path.
    let store = Store::open(sb.db()).unwrap();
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
    drop(store);
    server.reply(PARSED);
    let (code, v) = sb.json(&[
        "add",
        "--ai",
        "--provider",
        "fixture",
        "--model",
        "fx-override",
        "renew passport tue 5pm 1h #errands",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["title"], "Renew passport");
    assert_eq!(v["ai"]["model"], "fx-override");
    assert_eq!(
        v["ai"]["quick_add"],
        "Renew passport @personal #errands !2 due:2030-01-08 17:00 ~1h"
    );
    let bodies = server.bodies();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("\"model\":\"fx-override\""));
    assert!(!bodies[0].contains("ACME"), "excluded data never sent");
    let usage = sb.query("SELECT provider || '|' || model || '|' || feature FROM ai_usage");
    assert_eq!(usage, vec!["fixture|fx-override|parse"]);
    let saved = sb.query("SELECT title FROM tasks WHERE title = 'Renew passport'");
    assert_eq!(saved.len(), 1);

    // Invalid reply: nothing saved, text error.
    server.reply(r#"{"title":"","priority":9}"#);
    let (code, v) = sb.json(&["add", "--ai", "something else"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nothing was saved")
    );
}

fn blocked(sb: &Sandbox) -> Vec<String> {
    sb.query(
        "SELECT title || '@' || start_at FROM tasks WHERE start_at IS NOT NULL ORDER BY start_at",
    )
}

#[test]
fn plan_ai_preview_revised_and_invalid_fallback_without_writes() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    sb.seed(true);

    // Deterministic proposal (Personal Mon 18:30-21:30 UTC; Acme 09:00-18:00).
    let (code, det) = sb.json(&["plan", "--day", DAY]);
    assert_eq!(code, 0);
    let ids: Vec<(String, u64)> = det["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["title"].as_str().unwrap().to_owned(),
                b["id"].as_u64().unwrap(),
            )
        })
        .collect();
    let id = |t: &str| ids.iter().find(|(x, _)| x == t).unwrap().1;
    assert_eq!(ids.len(), 3, "{det}");

    // --preview: request printed (Busy for Acme), nothing sent.
    let (code, v) = sb.json(&["plan", "--ai", "--preview", "--day", DAY]);
    assert_eq!(code, 0);
    let body = v["body"].to_string();
    assert!(body.contains("Busy") && body.contains("Alpha"), "{body}");
    assert!(!body.contains("ACME-SECRET-TITLE"));
    assert!(server.bodies().is_empty());

    // Invalid plan (outside work hours) with --apply: deterministic fallback, nothing written.
    server.reply(
        &json!({"blocks": [
            {"id": id("Alpha"), "start": "2030-01-07T12:00", "end": "2030-01-07T12:45"},
            {"id": id("Beta"), "start": "2030-01-07T19:15", "end": "2030-01-07T19:45"}],
            "rationale": "x"})
        .to_string(),
    );
    let tasks_before =
        sb.query("SELECT id || coalesce(start_at, '-') || updated_at FROM tasks ORDER BY id");
    let (code, v) = sb.json(&["plan", "--ai", "--apply", "--day", DAY]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ai"]["status"], "fallback");
    assert!(
        v["ai"]["reason"].as_str().unwrap().contains("work hours"),
        "{v}"
    );
    assert_eq!(v["applied"], false);
    assert_eq!(v["blocks"], det["blocks"], "deterministic proposal printed");
    assert!(blocked(&sb).is_empty());
    assert_eq!(
        sb.query("SELECT id || coalesce(start_at, '-') || updated_at FROM tasks ORDER BY id"),
        tasks_before,
        "zero task mutations"
    );
    let sent = server.bodies();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].contains("ACME-SECRET-TITLE") && sent[0].contains("Busy"));

    // Valid re-roll: Beta first, then Alpha; --apply writes the AI schedule.
    server.reply(
        &json!({"blocks": [
            {"id": id("Beta"), "start": "2030-01-07T18:30", "end": "2030-01-07T19:00"},
            {"id": id("Alpha"), "start": "2030-01-07T19:00", "end": "2030-01-07T19:45"}],
            "rationale": "Quick call first."})
        .to_string(),
    );
    let (code, v) = sb.json(&["plan", "--ai", "--apply", "--day", DAY]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ai"]["status"], "revised");
    assert_eq!(v["ai"]["rationale"], "Quick call first.");
    assert_eq!(v["applied"], true);
    let rows = blocked(&sb);
    assert!(
        rows.iter().any(|r| r.starts_with("Beta@2030-01-07T18:30")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with("Alpha@2030-01-07T19:00")),
        "{rows:?}"
    );
    assert_eq!(
        sb.query("SELECT feature FROM ai_usage ORDER BY rowid"),
        vec!["plan", "plan"]
    );
}

/// R1-1 / R1-3 / R1-4: `add --ai` fails closed on a workspace pinned to another provider or one
/// that does not exist, and a reply naming a workspace that was not offered (`ai = false` acme)
/// is filed in the checked target instead.
#[test]
fn add_ai_fails_closed_on_pinned_or_unknown_workspace_and_ignores_unoffered_reply_names() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    sb.seed(true);
    {
        let mut store = Store::open(sb.db()).unwrap();
        let now: Timestamp = "2026-12-18T08:00:00Z".parse().unwrap();
        let mut side =
            Workspace::new("SideCo", "side", WorkspaceKind::Personal, None, now).unwrap();
        side.ai_provider = Some("ollama".into());
        store
            .batch(AuditActor::User, now, |b| {
                WorkspacesRepo::create(b, &side)?;
                Ok(())
            })
            .unwrap();
    }

    let (code, v) = sb.json(&["add", "--ai", "SIDEPIN-LEAK-PROBE roadmap @side"]);
    assert_eq!(code, 1, "{v}");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("pinned to ollama") && msg.contains("nothing was sent"),
        "{v}"
    );
    let (code, v) = sb.json(&["add", "--ai", "--preview", "SIDEPIN-LEAK-PROBE @side"]);
    assert_eq!(code, 1, "preview refuses too: {v}");
    let (code, v) = sb.json(&["add", "--ai", "NEW-WS-PROBE @brandnew"]);
    assert_eq!(code, 1, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not an existing workspace"),
        "{v}"
    );
    assert!(server.bodies().is_empty(), "nothing sent");

    server.reply(
        r#"{"title":"Budget review","workspace":"acme","project":"Secret Plan","tags":[],"priority":0,"due":"","scheduled":"","estimate_min":0,"energy":"","description":""}"#,
    );
    let (code, v) = sb.json(&["add", "--ai", "budget review"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ai"]["quick_add"], "Budget review @personal");
    let filed = sb.query(
        "SELECT w.slug FROM tasks t JOIN workspaces w ON w.id = t.workspace_id \
         WHERE t.title = 'Budget review'",
    );
    assert_eq!(filed, vec!["personal"]);
    let bodies = server.bodies();
    assert_eq!(bodies.len(), 1);
    assert!(!bodies[0].contains("SIDEPIN") && !bodies[0].contains("SideCo"));
}

/// P-108: the reply names another eligible workspace, but the user typed `@fixpin`: the
/// capture stays in `@fixpin`.
#[test]
fn add_ai_keeps_the_explicit_workspace_over_the_reply() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    sb.seed(false);
    {
        let mut store = Store::open(sb.db()).unwrap();
        let now: Timestamp = "2026-12-18T08:00:00Z".parse().unwrap();
        let pin = Workspace::new("FixPin", "fixpin", WorkspaceKind::Personal, None, now).unwrap();
        let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                WorkspacesRepo::create(b, &pin)?;
                Ok(())
            })
            .unwrap();
        AiRepo::grant_consent(store.connection(), "fixture", &[personal.id, pin.id], now).unwrap();
    }
    server.reply(PARSED); // workspace "personal"
    let (code, v) = sb.json(&["add", "--ai", "Renew passport @fixpin"]);
    assert_eq!(code, 0, "{v}");
    let filed = sb.query(
        "SELECT w.slug FROM tasks t JOIN workspaces w ON w.id = t.workspace_id \
         WHERE t.title = 'Renew passport'",
    );
    assert_eq!(filed, vec!["fixpin"], "{v}");

    // Without an explicit token the reply's eligible workspace is still used.
    server.reply(PARSED);
    let (code, v) = sb.json(&["add", "--ai", "renew the passport"]);
    assert_eq!(code, 0, "{v}");
    let filed = sb.query(
        "SELECT w.slug FROM tasks t JOIN workspaces w ON w.id = t.workspace_id \
         WHERE t.title = 'Renew passport' ORDER BY t.short_id",
    );
    assert_eq!(filed, vec!["fixpin", "personal"], "{v}");
}
