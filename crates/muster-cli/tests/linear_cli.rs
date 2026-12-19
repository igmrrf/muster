//! Ticket 19 CLI tests (V2): `muster auth linear [account]` reads the API key from stdin,
//! verifies it with `viewer { id name }` against a local fake Linear GraphQL endpoint (raw
//! `Authorization: <KEY>` header) and stores it only in the dev file secret store; a rejected
//! key stores nothing; `muster sync linear` then pulls with the stored key; bad `status_map`
//! config is rejected. Real processes, sandboxed XDG dirs; never the Keychain or a real endpoint.
//! (The CLI crate may not depend on tokio, so the fake server is a plain std listener; the
//! wiremock coverage of `verify_key` lives in `muster-sync`.)

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

const KEY: &str = "lin_api_CLI-SECRET-4242";

/// Fake Linear GraphQL endpoint: records `(authorization, operation)` per request.
struct FakeLinear {
    port: u16,
    hits: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeLinear {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let h = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut len = 0usize;
                let mut auth = String::new();
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                        break;
                    }
                    let lower = l.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization:") {
                        auth = l["authorization:".len()..].trim().to_owned();
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let query = body["query"].as_str().unwrap_or_default();
                let op = query
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .split('(')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                h.lock().unwrap().push((auth.clone(), op.clone()));
                let (code, text) = if auth != KEY {
                    (
                        400,
                        json!({"errors": [{"message": "Authentication required, not authenticated",
                            "extensions": {"code": "AUTHENTICATION_ERROR"}}]}),
                    )
                } else {
                    let data = match op.as_str() {
                        "MusterViewer" => json!({"viewer": {"id": "user-me", "name": "Test User"}}),
                        "MusterAssigned" => json!({"viewer": {"id": "user-me", "assignedIssues": {
                            "nodes": [{
                                "id": "uuid-cli-1", "identifier": "ENG-7", "title": "Ship the parser",
                                "description": "", "url": "https://linear.example/acme/issue/ENG-7",
                                "priority": 2.0, "dueDate": null, "updatedAt": "2027-01-10T10:00:00.000Z",
                                "archivedAt": null, "trashed": false,
                                "assignee": {"id": "user-me", "isMe": true},
                                "state": {"id": "st-1", "name": "In Progress", "type": "started", "position": 2.0},
                                "team": {"id": "team-eng", "key": "ENG"},
                                "cycle": null, "labels": {"nodes": []}
                            }],
                            "pageInfo": {"hasNextPage": false, "endCursor": null}}}}),
                        _ => {
                            json!({"issues": {"nodes": [], "pageInfo": {"hasNextPage": false, "endCursor": null}}})
                        }
                    };
                    (200, json!({ "data": data }))
                };
                let text = text.to_string();
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self { port, hits }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn hits(&self) -> Vec<(String, String)> {
        self.hits.lock().unwrap().clone()
    }
}

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(config: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("config/muster/config.toml"), config).unwrap();
        Self { _tmp: tmp, root }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_muster"));
        cmd.args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "MUSTER_SECRET_STORE",
                format!("file:{}", self.root.join("secrets.json").display()),
            )
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin");
        cmd
    }

    /// Run with `stdin` piped in (not a terminal: no prompt, no `stty`).
    fn run_with_stdin(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command(args)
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

    fn json(&self, args: &[&str], stdin: &str) -> (i32, Value, String, String) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run_with_stdin(&all, stdin);
        let raw = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let v: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!("invalid JSON from {all:?}: {e}\nstdout: {raw}\nstderr: {err}")
        });
        (out.status.code().unwrap(), v, raw, err)
    }

    fn secrets(&self) -> String {
        fs::read_to_string(self.root.join("secrets.json")).unwrap_or_default()
    }
}

fn linear_config(base: &str) -> String {
    format!(
        r#"[notifications]
enabled = false

[integrations.linear.accounts.work]
default_workspace = "personal"
base_url = "{base}"

[integrations.linear.accounts.work.status_map.ENG]
"In Review" = "waiting"
"#
    )
}

#[test]
fn auth_linear_verifies_the_stdin_key_and_stores_it() {
    let fake = FakeLinear::start();
    let sb = Sandbox::new(&linear_config(&fake.base()));
    // A rejected key: user error, nothing stored, key not echoed.
    let (code, v, raw, err) = sb.json(&["auth", "linear", "work"], "lin_api_WRONG-0000\n");
    assert_eq!(code, 1, "{raw}\n{err}");
    assert_eq!(v["error"]["kind"], "user_error", "{raw}");
    assert!(v["error"]["message"].as_str().unwrap().contains("rejected"));
    assert!(!raw.contains("lin_api_WRONG") && !err.contains("lin_api_WRONG"));
    assert!(!sb.secrets().contains("linear_work_token"));
    // An empty stdin: user error.
    let (code, v, _, _) = sb.json(&["auth", "linear"], "\n");
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no API key")
    );

    // The good key: verified with `viewer`, raw header, stored under linear_work_token.
    let (code, v, raw, err) = sb.json(&["auth", "linear"], &format!("{KEY}\n"));
    assert_eq!(code, 0, "stdout {raw}\nstderr {err}");
    assert_eq!(v["account_id"], "work", "the only configured account");
    assert_eq!(v["key"], "linear_work_token");
    assert_eq!(v["viewer"]["name"], "Test User");
    assert_eq!(v["configured"], true);
    assert!(!raw.contains(KEY) && !err.contains(KEY), "key leaked");
    let hits = fake.hits();
    let last = hits.last().unwrap();
    assert_eq!(
        last,
        &(KEY.to_owned(), "MusterViewer".to_owned()),
        "no Bearer prefix"
    );
    let secrets = sb.secrets();
    assert!(secrets.contains("linear_work_token") && secrets.contains(KEY));

    // `muster sync linear` pulls with the stored key.
    let (code, v, raw, _) = sb.json(&["sync", "linear"], "");
    assert_eq!(code, 0, "{raw}");
    let acct = &v["report"]["accounts"][0];
    assert_eq!(acct["state"], "ok", "{raw}");
    assert_eq!(acct["created"], 1, "{raw}");
    assert!(!raw.contains(KEY));
    assert!(
        fake.hits()
            .iter()
            .any(|(a, op)| a == KEY && op == "MusterAssigned")
    );
    let (code, v, raw, _) = sb.json(&["auth", "status"], "");
    assert_eq!(code, 0, "{raw}");
    assert!(!raw.contains(KEY));
    let accounts = v["accounts"].as_array().unwrap();
    let work = accounts
        .iter()
        .find(|a| a["provider"] == "linear")
        .unwrap_or_else(|| panic!("{raw}"));
    assert_eq!(work["credential"], "present", "{raw}");
    assert_eq!(work["auth"], "ok", "{raw}");
    // The key never lands in config or SQLite.
    let config = fs::read_to_string(sb.root.join("config/muster/config.toml")).unwrap();
    assert!(!config.contains(KEY));
    let db = fs::read(sb.root.join("data/muster/muster.db")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains(KEY));
}

#[test]
fn several_accounts_need_a_name_and_bad_status_map_fails() {
    let sb =
        Sandbox::new("[integrations.linear.accounts.work]\n[integrations.linear.accounts.side]\n");
    let (code, v, _, _) = sb.json(&["auth", "linear"], &format!("{KEY}\n"));
    assert_eq!(code, 1);
    assert!(
        v["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("muster auth linear side")
    );
    let sb = Sandbox::new(
        "[integrations.linear.accounts.work.status_map.ENG]\n\"In Review\" = \"later\"\n",
    );
    let (code, v, raw, _) = sb.json(&["auth", "linear"], &format!("{KEY}\n"));
    assert_eq!(code, 1, "{raw}");
    assert!(raw.contains("status_map"), "{v}");
}
