//! Ticket 22 CLI tests: `muster auth ai [provider] [--no-verify]` and the `muster doctor` AI
//! section, run as real processes with a cleared environment (explicit fake keys only),
//! sandboxed XDG dirs, the dev file secret store (`MUSTER_SECRET_STORE=file:`) and a loopback
//! server standing in for a custom OpenAI-compatible provider. Never the Keychain, never a
//! real endpoint, never the real AI key env vars.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

const GOOD: &str = "fixture-good-KEY-4242";
const BAD: &str = "fixture-bad-KEY-1313";

/// Loopback server: `GET /v1/models` answers 200 for `Bearer GOOD`, 401 otherwise.
struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let h = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut auth = String::new();
                let mut len = 0usize;
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                        break;
                    }
                    let lower = l.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("authorization:") {
                        auth = l[l.len() - v.len()..].trim().to_owned();
                    }
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                let req = line
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ");
                h.lock().unwrap().push(req.clone());
                let (code, text) = if req == "GET /v1/models" && auth == format!("Bearer {GOOD}") {
                    (
                        200,
                        r#"{"object":"list","data":[{"id":"fixture-model"}]}"#.to_owned(),
                    )
                } else {
                    (
                        401,
                        format!(r#"{{"error":{{"message":"invalid key {auth}"}}}}"#),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self { port, hits }
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
    env: Vec<(String, String)>,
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
                 api_key_env = \"FIXTURE_AI_KEY\"\ndefault_model = \"fixture-model\"\n\n\
                 [ai.features.parse]\nenabled = false\n"
            ),
        )
        .unwrap();
        Self {
            _dir: dir,
            root,
            env: Vec::new(),
        }
    }

    fn secrets(&self) -> PathBuf {
        self.root.join("secrets.json")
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
                format!("file:{}", self.secrets().display()),
            )
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin");
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn json(&self, args: &[&str], stdin: &str) -> (i32, Value, String) {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.run(&a, stdin);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !stdout.contains(GOOD) && !stderr.contains(GOOD),
            "key leaked"
        );
        assert!(!stdout.contains(BAD) && !stderr.contains(BAD), "key leaked");
        let v = serde_json::from_str(&stdout).unwrap_or(Value::Null);
        (out.status.code().unwrap_or(-1), v, stdout + &stderr)
    }

    fn stored(&self) -> Value {
        fs::read_to_string(self.secrets())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    }

    /// Every file under the sandbox except the dev secret store.
    fn grep_everything(&self, needle: &str) -> Vec<PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.root, &mut files);
        files
            .into_iter()
            .filter(|p| *p != self.secrets())
            .filter(|p| {
                fs::read(p)
                    .map(|b| String::from_utf8_lossy(&b).contains(needle))
                    .unwrap_or(false)
            })
            .collect()
    }
}

#[test]
fn auth_ai_verifies_then_stores_and_rejects_bad_keys() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);

    // Rejected key: exit 1, nothing stored.
    let (code, v, _) = sb.json(&["auth", "ai", "fixture"], &format!("{BAD}\n"));
    assert_eq!(code, 1, "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains("rejected"));
    assert_eq!(sb.stored(), Value::Null);

    // Good key: verified against GET /v1/models, stored as ai_fixture_api_key.
    let (code, v, _) = sb.json(&["auth", "ai", "fixture"], &format!("  {GOOD}  \n"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["account"], "ai_fixture_api_key");
    assert_eq!(v["verified"], true);
    assert_eq!(v["store"], "file");
    assert_eq!(sb.stored()["ai_fixture_api_key"], GOOD);
    assert_eq!(
        server.hits(),
        vec!["GET /v1/models".to_owned(), "GET /v1/models".to_owned()]
    );

    // Human output names the store, never the key.
    let out = sb.run(&["auth", "ai", "fixture"], &format!("{GOOD}\n"));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Stored the fixture API key as `ai_fixture_api_key`"),
        "{text}"
    );
    assert!(!text.contains(GOOD));

    // The key never lands in config, SQLite or logs.
    assert!(
        sb.grep_everything(GOOD).is_empty(),
        "{:?}",
        sb.grep_everything(GOOD)
    );
}

#[test]
fn no_verify_network_errors_unknown_and_keyless_providers() {
    let server = Server::start();
    let sb = Sandbox::new(server.port);
    let (code, v, _) = sb.json(
        &["auth", "ai", "fixture", "--no-verify"],
        &format!("{BAD}\n"),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["verified"], false);
    assert!(server.hits().is_empty(), "--no-verify sends nothing");
    assert_eq!(sb.stored()["ai_fixture_api_key"], BAD);

    // Unreachable provider: exit 3, nothing new stored.
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let sb2 = Sandbox::new(closed);
    let (code, v, _) = sb2.json(&["auth", "ai", "fixture"], &format!("{GOOD}\n"));
    assert_eq!(code, 3, "{v}");
    assert!(v["error"]["hint"].as_str().unwrap().contains("--no-verify"));
    assert_eq!(sb2.stored(), Value::Null);

    let (code, v, _) = sb.json(&["auth", "ai", "nope"], "");
    assert_eq!(code, 1);
    assert!(v["error"]["hint"].as_str().unwrap().contains("anthropic"));

    // Ollama needs no key: no stdin read, nothing stored, never probed.
    let (code, v, _) = sb.json(&["auth", "ai", "ollama"], "");
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["auth"], "none");

    let (code, v, _) = sb.json(&["auth", "ai", "fixture"], "\n");
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no API key")
    );
}

#[test]
fn status_and_doctor_report_sources_routing_and_budget_without_values() {
    let server = Server::start();
    let mut sb = Sandbox::new(server.port);
    let (code, v, _) = sb.json(&["auth", "ai"], "");
    assert_eq!(code, 0);
    let fixture = v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "fixture")
        .unwrap()
        .clone();
    assert_eq!(fixture["credential"]["source"], "none");
    assert!(
        v["features"][1]["error"]
            .as_str()
            .unwrap()
            .contains("muster auth ai fixture")
    );

    sb.json(
        &["auth", "ai", "fixture", "--no-verify"],
        &format!("{GOOD}\n"),
    );
    let (_, v, _) = sb.json(&["auth", "ai"], "");
    let src = |v: &Value, id: &str| {
        v["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()["credential"]["source"]
            .clone()
    };
    assert_eq!(src(&v, "fixture"), "file");
    assert_eq!(src(&v, "ollama"), "not_required");
    assert_eq!(v["features"][1]["provider"], "fixture");
    assert_eq!(v["features"][1]["model"], "fixture-model");
    assert_eq!(
        v["features"][0]["error"],
        "the `parse` AI feature is turned off ([ai.features.parse] enabled = false)"
    );

    // Env beats the store (explicit fake env var only).
    sb.env
        .push(("FIXTURE_AI_KEY".into(), "fixture-env-KEY-9".into()));
    sb.env
        .push(("ANTHROPIC_API_KEY".into(), "fixture-anthropic-KEY-7".into()));
    let (_, v, all) = sb.json(&["auth", "ai"], "");
    assert_eq!(src(&v, "fixture"), "env");
    assert_eq!(src(&v, "anthropic"), "env");
    assert!(!all.contains("fixture-env-KEY-9") && !all.contains("fixture-anthropic-KEY-7"));

    // Doctor: ai group with credentials, routing and budget; no inference calls, no values.
    let (_, v, _) = sb.json(&["doctor"], "");
    let none = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "monthly budget")
        .unwrap()
        .clone();
    assert_eq!(none["detail"], "no database yet");
    sb.json(&["ls"], "");
    let hits_before = server.hits().len();
    let (_, v, all) = sb.json(&["doctor"], "");
    assert!(!all.contains("fixture-env-KEY-9") && !all.contains("fixture-anthropic-KEY-7"));
    let checks = v["checks"].as_array().unwrap();
    let ai: Vec<&Value> = checks.iter().filter(|c| c["group"] == "ai").collect();
    let find = |name: &str| ai.iter().find(|c| c["name"] == name).unwrap();
    assert_eq!(
        find("credential fixture")["detail"],
        "env FIXTURE_AI_KEY ([REDACTED])"
    );
    assert_eq!(find("credential anthropic")["status"], "ok");
    assert_eq!(find("credential openai")["detail"], "none");
    assert_eq!(find("credential ollama")["status"], "info");
    assert_eq!(
        find("feature brief")["detail"],
        "fixture / fixture-model / medium"
    );
    assert_eq!(
        find("feature plan")["detail"],
        "fixture / fixture-model / high"
    );
    assert_eq!(find("feature parse")["detail"], "disabled");
    assert!(
        find("monthly budget")["detail"]
            .as_str()
            .unwrap()
            .contains("/ 5M weighted cloud tokens")
    );
    assert_eq!(
        server.hits().len(),
        hits_before,
        "doctor makes no AI requests"
    );
}
