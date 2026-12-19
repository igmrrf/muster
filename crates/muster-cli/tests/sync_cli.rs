//! Ticket 16 CLI tests: `muster sync`, `muster sync --status`, `muster auth status` and doctor's
//! account health, run as real processes against sandboxed XDG dirs, the dev file secret store
//! (`MUSTER_SECRET_STORE=file:`) and a scripted loopback HTTP server speaking the `fixture`
//! provider protocol. Never the Keychain, never a real endpoint.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

const TOKEN_A: &str = "tok-alpha-SECRET-777";
const TOKEN_B: &str = "tok-beta-SECRET-888";

type Script = Arc<Mutex<HashMap<String, VecDeque<(u16, String, Vec<(String, String)>)>>>>;

/// Scripted reply: status, body, extra headers.
type Reply<'a> = (u16, &'a str, Vec<(&'a str, &'a str)>);

/// Minimal scripted HTTP/1.1 server on 127.0.0.1 (one response per connection).
struct FixtureServer {
    port: u16,
    script: Script,
    hits: Arc<Mutex<Vec<String>>>,
}

impl FixtureServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let script: Script = Arc::default();
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let (s, h) = (Arc::clone(&script), Arc::clone(&hits));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts
                    .next()
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .to_owned();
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
                let key = format!("{method} {path}");
                h.lock().unwrap().push(key.clone());
                let (code, text, headers) = {
                    let mut map = s.lock().unwrap();
                    let q = map.entry(key).or_default();
                    if q.len() > 1 {
                        q.pop_front().unwrap()
                    } else {
                        q.front()
                            .cloned()
                            .unwrap_or((404, "no script".into(), vec![]))
                    }
                };
                let mut resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    text.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                resp.push_str(&text);
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self { port, script, hits }
    }

    fn on(&self, route: &str, seq: Vec<Reply<'_>>) {
        self.script.lock().unwrap().insert(
            route.to_owned(),
            seq.into_iter()
                .map(|(c, b, h)| {
                    (
                        c,
                        b.to_owned(),
                        h.into_iter()
                            .map(|(k, v)| (k.to_owned(), v.to_owned()))
                            .collect(),
                    )
                })
                .collect(),
        );
    }

    fn hits(&self, route: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| *h == route)
            .count()
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(server: &FixtureServer) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(
            root.join("config/muster/config.toml"),
            format!(
                r#"[notifications]
enabled = false

[integrations.fixture.accounts.alpha]
label = "Alpha"
base_url = "{base}"
push_status = true

[[integrations.fixture.accounts.alpha.rules]]
match = "acme/*"
workspace = "personal"
auto_accept = true

[integrations.fixture.accounts.beta]
base_url = "{base}"

[integrations.fixture.accounts.gamma]
base_url = "{base}"
"#,
                base = server.base()
            ),
        )
        .unwrap();
        fs::write(
            root.join("secrets.json"),
            format!(r#"{{"fixture_alpha_token": "{TOKEN_A}", "fixture_beta_token": "{TOKEN_B}"}}"#),
        )
        .unwrap();
        Self { _tmp: tmp, root }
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
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value, String) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let raw = String::from_utf8_lossy(&out.stdout).into_owned();
        let v: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}\nstdout: {raw}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().unwrap(), v, raw)
    }

    fn db(&self) -> PathBuf {
        self.root.join("data/muster/muster.db")
    }

    fn sql_i64(&self, sql: &str) -> i64 {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn account<'a>(v: &'a Value, path: &str, id: &str) -> &'a Value {
    v.pointer(path)
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .find(|a| a["account_id"] == id)
        .unwrap_or_else(|| panic!("account {id} missing in {v}"))
}

#[test]
fn sync_status_and_auth_status_end_to_end() {
    let server = FixtureServer::start();
    server.on(
        "GET /alpha/pull",
        vec![(
            200,
            r#"{"items": [{"id": "r1", "key": "acme/web#1", "title": "Fix login", "status": "open", "scope": "acme/web"}], "cursor": "c1"}"#,
            vec![],
        )],
    );
    server.on(
        "POST /alpha/push",
        vec![
            (429, "slow down", vec![("Retry-After", "120")]),
            (500, "boom", vec![]),
            (200, r#"{"remote_id": "r1"}"#, vec![]),
        ],
    );
    server.on("GET /beta/pull", vec![(401, "bad token", vec![])]);
    let sb = Sandbox::new(&server);

    // First sync: alpha pulls one item (auto-accepted), beta is rejected, gamma has no token.
    let (code, v, raw) = sb.json(&["sync"]);
    assert_eq!(code, 3, "errors exit 3: {v}");
    assert_eq!(v["via"], "inline");
    assert_eq!(account(&v, "/report/accounts", "alpha")["state"], "ok");
    assert_eq!(account(&v, "/report/accounts", "alpha")["created"], 1);
    assert_eq!(
        account(&v, "/report/accounts", "beta")["state"],
        "auth_expired"
    );
    assert_eq!(
        account(&v, "/report/accounts", "gamma")["state"],
        "auth_missing"
    );
    assert_eq!(
        server.hits("GET /gamma/pull"),
        0,
        "no request without a token"
    );
    assert!(!raw.contains(TOKEN_A) && !raw.contains(TOKEN_B));

    // Completing the pulled task queues a status push (push_status = true).
    let (code, v, _) = sb.json(&["done", "1"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(
        sb.sql_i64(
            "SELECT COUNT(*) FROM sync_outbox WHERE status = 'pending' AND account_id = 'alpha'"
        ),
        1
    );

    // Second sync: 429 → rate-limited with Retry-After honoured.
    let (code, v, _) = sb.json(&["sync", "fixture/alpha"]);
    assert_eq!(code, 3, "{v}");
    let a = account(&v, "/report/accounts", "alpha");
    assert_eq!(a["state"], "rate_limited", "{v}");
    assert_eq!(
        v["report"]["accounts"].as_array().unwrap().len(),
        1,
        "filtered to alpha"
    );

    let (code, st, raw) = sb.json(&["sync", "--status"]);
    assert_eq!(code, 0);
    let a = account(&st, "/accounts", "alpha");
    assert_eq!(a["auth"], "ok");
    let secs = a["rate_limited_secs"].as_i64().unwrap();
    assert!((100..=120).contains(&secs), "{secs}");
    assert_eq!(account(&st, "/accounts", "beta")["auth"], "expired");
    assert_eq!(account(&st, "/accounts", "gamma")["auth"], "missing");
    assert_eq!(st["outbox"]["pending"], 1);
    let op = &st["outbox"]["ops"][0];
    assert_eq!(op["operation"], "status");
    assert_eq!(op["retries"], 0, "429 does not consume the retry budget");
    assert!(op["target"].as_str().unwrap().contains("Fix login"));
    assert!(!raw.contains(TOKEN_A));
    let human = String::from_utf8_lossy(&sb.run(&["sync", "--status"]).stdout).into_owned();
    assert!(human.contains("rate-limited"), "{human}");
    assert!(human.contains("Outbox: 1 pending"), "{human}");

    // While rate-limited, an explicit sync sends nothing.
    let pushes = server.hits("POST /alpha/push");
    let _ = sb.json(&["sync", "fixture/alpha"]);
    assert_eq!(server.hits("POST /alpha/push"), pushes);

    // Unknown provider filter: not found (exit 2).
    let (code, v, _) = sb.json(&["sync", "nope"]);
    assert_eq!(code, 2, "{v}");

    // auth status: presence only, never values.
    let (code, v, raw) = sb.json(&["auth", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["store"]["kind"], "file");
    assert_eq!(v["service"], "muster");
    assert_eq!(account(&v, "/accounts", "alpha")["credential"], "present");
    assert_eq!(
        account(&v, "/accounts", "alpha")["key"],
        "fixture_alpha_token"
    );
    assert_eq!(account(&v, "/accounts", "beta")["auth"], "expired");
    assert_eq!(account(&v, "/accounts", "gamma")["credential"], "missing");
    assert!(!raw.contains(TOKEN_A) && !raw.contains(TOKEN_B));
    let (code, _, _) = sb.json(&["auth"]);
    assert_eq!(code, 0, "bare `auth` is `auth status`");

    // doctor: store + account health, no secret values.
    let (_, v, raw) = sb.json(&["doctor"]);
    let checks = v["checks"].as_array().unwrap();
    let find = |n: &str| checks.iter().find(|c| c["name"] == n).unwrap().clone();
    assert_eq!(find("secret store")["status"], "ok");
    assert_eq!(find("fixture/alpha")["status"], "ok");
    assert_eq!(find("fixture/beta")["status"], "fail");
    assert_eq!(find("fixture/gamma")["status"], "warn");
    assert!(!raw.contains(TOKEN_A) && !raw.contains(TOKEN_B));

    // Tokens never land in config or SQLite.
    let cfg = fs::read_to_string(sb.root.join("config/muster/config.toml")).unwrap();
    assert!(!cfg.contains(TOKEN_A));
    for f in ["muster.db", "muster.db-wal"] {
        if let Ok(bytes) = fs::read(sb.root.join("data/muster").join(f)) {
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(TOKEN_A) && !text.contains(TOKEN_B), "{f}");
        }
    }
}

#[test]
fn no_integrations_is_a_clean_noop() {
    let server = FixtureServer::start();
    let sb = Sandbox::new(&server);
    fs::write(sb.root.join("config/muster/config.toml"), "").unwrap();
    let (code, v, _) = sb.json(&["sync"]);
    assert_eq!(code, 0);
    assert_eq!(v["integrations"], 0);
    let (code, v, _) = sb.json(&["sync", "--status"]);
    assert_eq!(code, 0);
    assert_eq!(v["accounts"].as_array().unwrap().len(), 0);
    assert_eq!(v["daemon"]["connected"], false);
}

#[test]
fn pasted_token_in_config_is_rejected() {
    let server = FixtureServer::start();
    let sb = Sandbox::new(&server);
    fs::write(
        sb.root.join("config/muster/config.toml"),
        "[integrations.fixture.accounts.alpha]\ntoken = \"oops-123\"\n",
    )
    .unwrap();
    let (code, v, raw) = sb.json(&["sync"]);
    assert_eq!(code, 1, "{v}");
    assert!(raw.contains("never stored in config.toml"));
    assert!(!raw.contains("oops-123"));
}

// ------------------------------------------------------------ ticket 28 (batch d)

/// Config with only the `alpha` fixture account (`push_status` as given, auto-accepted items).
fn alpha_only(sb: &Sandbox, server: &FixtureServer, push_status: bool) {
    fs::write(
        sb.root.join("config/muster/config.toml"),
        format!(
            r#"[notifications]
enabled = false

[integrations.fixture.accounts.alpha]
base_url = "{base}"
push_status = {push_status}

[[integrations.fixture.accounts.alpha.rules]]
match = "acme/*"
workspace = "personal"
auto_accept = true
"#,
            base = server.base()
        ),
    )
    .unwrap();
}

const ONE_ITEM: &str = r#"{"items": [{"id": "r1", "key": "acme/web#1", "title": "Fix login", "status": "open", "scope": "acme/web"}], "cursor": "c1"}"#;

/// P-55: `muster sync` exits 3 when an op ends in a 409/412 conflict.
#[test]
fn p55_conflict_exits_3() {
    let server = FixtureServer::start();
    server.on("GET /alpha/pull", vec![(200, ONE_ITEM, vec![])]);
    server.on(
        "POST /alpha/push",
        vec![(412, "precondition failed", vec![])],
    );
    let sb = Sandbox::new(&server);
    alpha_only(&sb, &server, true);
    let (code, v, _) = sb.json(&["sync"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = sb.json(&["done", "1"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = sb.json(&["sync"]);
    assert_eq!(
        account(&v, "/report/accounts", "alpha")["conflicts"],
        1,
        "{v}"
    );
    assert_eq!(code, 3, "a conflict is a sync error: {v}");
    assert_eq!(v["ok"], false);
}

/// P-62: a drain lease left behind by a `muster sync` that died mid-push (Ctrl-C / SIGKILL) no
/// longer blocks the next run for 5 minutes.
#[test]
fn p62_lease_of_a_dead_drainer_is_reclaimed() {
    let server = FixtureServer::start();
    server.on("GET /alpha/pull", vec![(200, ONE_ITEM, vec![])]);
    server.on(
        "POST /alpha/push",
        vec![(200, r#"{"remote_id": "r1"}"#, vec![])],
    );
    let sb = Sandbox::new(&server);
    alpha_only(&sb, &server, true);
    assert_eq!(sb.json(&["sync"]).0, 0);
    assert_eq!(sb.json(&["done", "1"]).0, 0);
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    {
        let conn = rusqlite::Connection::open(sb.db()).unwrap();
        conn.execute(
            "INSERT INTO sync_drain_locks (provider, account_id, owner, expires_at)
             VALUES ('fixture', 'alpha', ?1, '2999-01-01T00:00:00Z')",
            [format!("pid{dead}-0")],
        )
        .unwrap();
        conn.execute(
            "UPDATE sync_outbox SET status = 'in_flight', attempts = 1,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
            [],
        )
        .unwrap();
    }
    let (code, v, _) = sb.json(&["sync", "fixture/alpha"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(account(&v, "/report/accounts", "alpha")["pushed"], 1, "{v}");
    assert_eq!(server.hits("POST /alpha/push"), 1);
}

/// P-86: switching `push_status` from false to true takes effect for the next local status
/// change, before any sync refreshes the account row.
#[test]
fn p86_push_status_flip_applies_before_the_next_sync() {
    let server = FixtureServer::start();
    server.on("GET /alpha/pull", vec![(200, ONE_ITEM, vec![])]);
    server.on(
        "POST /alpha/push",
        vec![(200, r#"{"remote_id": "r1"}"#, vec![])],
    );
    let sb = Sandbox::new(&server);
    alpha_only(&sb, &server, false);
    assert_eq!(sb.json(&["sync"]).0, 0);
    alpha_only(&sb, &server, true);
    let (code, v, _) = sb.json(&["done", "1"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(
        sb.sql_i64(
            "SELECT COUNT(*) FROM sync_outbox WHERE status = 'pending' AND account_id = 'alpha'"
        ),
        1,
        "the flip is honoured at once"
    );
    let (code, v, _) = sb.json(&["sync", "fixture/alpha"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(account(&v, "/report/accounts", "alpha")["pushed"], 1, "{v}");
}
