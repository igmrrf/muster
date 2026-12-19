//! Ticket 20 CLI tests (V2): `muster auth atlassian` / `muster auth jira` per auth mode against
//! a local fake Atlassian (tenant_info discovery, `/myself` verification, the 3LO loopback flow
//! with the fake browser and `accessible-resources`), then `muster sync atlassian`, the
//! explicit `muster worklog` action and the help / man page. Real processes, sandboxed XDG
//! dirs, the dev file secret store; never the Keychain, a real browser or a real endpoint.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

const TOKEN: &str = "tok-cli-SECRET-20";
const CLIENT_SECRET: &str = "cs-cli-SECRET-21";
const REFRESH: &str = "rt-cli-SECRET-22";
const ACCESS: &str = "at-cli-SECRET-23";

type Hits = Arc<Mutex<Vec<(String, String, String, String)>>>;

/// Tiny fake Atlassian on 127.0.0.1: one response per connection.
struct FakeAtlassian {
    port: u16,
    /// `(method, target, body, authorization)`.
    hits: Hits,
}

fn query_param(target: &str, key: &str) -> Option<String> {
    let q = target.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            let v = v.replace('+', " ");
            let mut out = Vec::new();
            let b = v.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%'
                    && let Some(h) = v.get(i + 1..i + 3)
                    && let Ok(x) = u8::from_str_radix(h, 16)
                {
                    out.push(x);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            String::from_utf8(out).unwrap()
        })
    })
}

const ISSUE: &str = r#"{"id":"101","key":"ENG-1","fields":{"summary":"Fix login redirect","status":{"name":"In Progress","statusCategory":{"key":"indeterminate"}},"priority":{"name":"High"},"assignee":{"accountId":"acct-me"},"labels":[],"project":{"key":"ENG"},"updated":"2027-01-15T08:00:00.000+0000"}}"#;

fn route(method: &str, target: &str, body: &str, auth: &str) -> (u16, String, Option<String>) {
    let path = target.split('?').next().unwrap_or("");
    let authed = !auth.is_empty() && !auth.contains("d3Jvbmc"); // base64 of "wrong"
    match (method, path) {
        ("GET", "/acme/_edge/tenant_info") => (200, r#"{"cloudId":"cloud-acme"}"#.into(), None),
        ("GET", "/authorize") => {
            let redirect = query_param(target, "redirect_uri").unwrap_or_default();
            let state = query_param(target, "state").unwrap_or_default();
            (
                302,
                String::new(),
                Some(format!("{redirect}?code=code-1&state={state}")),
            )
        }
        ("POST", "/oauth/token") if body.contains("authorization_code") => (
            200,
            format!(
                r#"{{"access_token":"{ACCESS}","refresh_token":"{REFRESH}","expires_in":3600}}"#
            ),
            None,
        ),
        ("GET", "/oauth/token/accessible-resources") if authed => (
            200,
            r#"[{"id":"cloud-acme","url":"https://acme.atlassian.net","name":"acme","scopes":["read:jira-work","write:jira-work"]}]"#.into(),
            None,
        ),
        (_, p) if p.contains("/rest/api/3/") && !authed => (
            401,
            r#"{"errorMessages":["Client must be authenticated to access this resource."]}"#.into(),
            None,
        ),
        ("GET", p) if p.ends_with("/rest/api/3/myself") => (
            200,
            r#"{"accountId":"acct-me","timeZone":"UTC","emailAddress":"me@example.com"}"#.into(),
            None,
        ),
        ("GET", p) if p.ends_with("/rest/api/3/field") => (200, "[]".into(), None),
        ("POST", p) if p.ends_with("/rest/api/3/search/jql") => {
            (200, format!(r#"{{"issues":[{ISSUE}],"isLast":true}}"#), None)
        }
        ("POST", p) if p.ends_with("/worklog") => (201, r#"{"id":"wl-77"}"#.into(), None),
        _ => (404, "{}".into(), None),
    }
}

impl FakeAtlassian {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits: Hits = Arc::default();
        let h = Arc::clone(&hits);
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
                let target = parts.next().unwrap_or("").to_owned();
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
                let body = String::from_utf8_lossy(&body).into_owned();
                h.lock().unwrap().push((
                    method.clone(),
                    target.clone(),
                    body.clone(),
                    auth.clone(),
                ));
                let (code, text, location) = route(&method, &target, &body, &auth);
                let mut resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    text.len()
                );
                if let Some(l) = location {
                    resp.push_str(&format!("Location: {l}\r\n"));
                }
                resp.push_str("\r\n");
                resp.push_str(&text);
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self { port, hits }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn hits(&self, method: &str, needle: &str) -> Vec<(String, String, String, String)> {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, t, _, _)| m == method && t.contains(needle))
            .cloned()
            .collect()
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

    fn run_with(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "MUSTER_SECRET_STORE",
                format!("file:{}", self.root.join("secrets.json").display()),
            )
            .env("MUSTER_BROWSER_OPENER", "fetch")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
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
        let out = self.run_with(&all, stdin);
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

fn scoped_config(base: &str, extra: &str) -> String {
    format!(
        r#"[notifications]
enabled = false

[integrations.atlassian.accounts.work]
site = "acme"
email = "me@example.com"
base_url = "{base}"
site_base_url = "{base}/acme"
{extra}
"#
    )
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn auth_jira_scoped_token_is_verified_stored_and_syncs() {
    let a = FakeAtlassian::start();
    let sb = Sandbox::new(&scoped_config(&a.base(), "push_worklogs = true"));
    let (code, v, raw, err) = sb.json(&["auth", "jira", "work"], &format!("{TOKEN}\n"));
    assert_eq!(code, 0, "stdout {raw}\nstderr {err}");
    assert_eq!(v["provider"], "atlassian");
    assert_eq!(v["auth_mode"], "scoped_api_token");
    assert_eq!(v["key"], "atlassian_work_token");
    assert_eq!(v["sites"][0]["cloud_id"], "cloud-acme");
    assert_eq!(v["configured"], true);
    // Discovery, then verification through the gateway with Basic auth.
    assert_eq!(a.hits("GET", "/_edge/tenant_info").len(), 1);
    let me = a.hits("GET", "/ex/jira/cloud-acme/rest/api/3/myself");
    assert_eq!(me.len(), 1);
    assert!(me[0].3.starts_with("Basic "));
    assert!(!raw.contains(TOKEN) && !err.contains(TOKEN), "token leaked");
    assert!(sb.secrets().contains("atlassian_work_token"));

    // The stored token syncs the assigned issue into Inbox (`jira` aliases `atlassian`).
    let (code, v, raw, _) = sb.json(&["sync", "jira/work"], "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["report"]["accounts"][0]["state"], "ok", "{raw}");
    assert!(!raw.contains(TOKEN));
    let (_, v, raw, _) = sb.json(&["ls"], "");
    let task = v
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "Fix login redirect")
        .unwrap_or_else(|| panic!("{raw}"))
        .clone();
    let (_, v, _, _) = sb.json(&["auth", "status"], "");
    assert_eq!(v["accounts"][0]["credential"], "present");

    // Explicit worklog action: no entries yet -> nothing queued; a finished 90 s entry -> one
    // worklog (2 min), sent once by the next sync; a second action queues nothing.
    let id = task["id"].to_string();
    let (code, v, raw, _) = sb.json(&["worklog", &id], "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["queued"], 0);
    {
        let db = rusqlite::Connection::open(sb.root.join("data/muster/muster.db")).unwrap();
        let ulid: String = db
            .query_row(
                "SELECT id FROM tasks WHERE title = 'Fix login redirect'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO time_entries (id, task_id, start_at, end_at, source) VALUES
             ('01JTESTENTRY000000000000AA', ?1, '2027-01-15T08:00:00.000000000Z',
              '2027-01-15T08:01:30.000000000Z', 'manual')",
            [ulid],
        )
        .unwrap();
    }
    let (code, v, raw, _) = sb.json(&["worklog", &id], "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["queued"], 1);
    let (code, v, raw, _) = sb.json(&["sync", "atlassian"], "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["report"]["accounts"][0]["pushed"], 1, "{raw}");
    let posts = a.hits("POST", "/worklog");
    assert_eq!(posts.len(), 1);
    assert!(
        posts[0].2.contains("\"timeSpentSeconds\":120"),
        "{}",
        posts[0].2
    );
    let (_, v, _, _) = sb.json(&["worklog", &id], "");
    assert_eq!(v["queued"], 0);
    sb.json(&["sync", "atlassian"], "");
    assert_eq!(a.hits("POST", "/worklog").len(), 1, "never twice");
}

#[test]
fn auth_atlassian_classic_mode_flag_goes_to_the_site() {
    let a = FakeAtlassian::start();
    let sb = Sandbox::new(&scoped_config(&a.base(), ""));
    let (code, v, raw, err) = sb.json(
        &["auth", "atlassian", "work", "--mode", "classic_api_token"],
        &format!("{TOKEN}\n"),
    );
    assert_eq!(code, 0, "stdout {raw}\nstderr {err}");
    assert_eq!(v["auth_mode"], "classic_api_token");
    assert_eq!(a.hits("GET", "/acme/rest/api/3/myself").len(), 1);
    assert!(a.hits("GET", "/ex/jira/").is_empty());
}

#[test]
fn rejected_or_incomplete_credentials_are_user_errors() {
    let a = FakeAtlassian::start();
    let sb = Sandbox::new(&scoped_config(&a.base(), ""));
    // "wrong" token -> 401 -> exit 1, nothing stored, token not echoed.
    let out = sb.run_with(&["auth", "jira", "work"], "wrong\n");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rejected the credential"), "{err}");
    assert!(!sb.secrets().contains("atlassian_work_token"));
    // Empty stdin.
    let out = sb.run_with(&["auth", "jira", "work"], "");
    assert_eq!(out.status.code(), Some(1));
    // API-token mode without an email.
    let sb2 = Sandbox::new("[integrations.atlassian.accounts.x]\nsite = \"acme\"\n");
    let out = sb2.run_with(&["auth", "atlassian", "x"], "t\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--email"));
    // 3LO without a stored app.
    let out = sb2.run_with(&["auth", "atlassian", "x", "--mode", "oauth_3lo"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--client-id"));
    // Unknown mode / bad config value.
    let out = sb2.run_with(&["auth", "atlassian", "x", "--mode", "magic"], "");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn auth_atlassian_oauth_3lo_runs_the_fixed_loopback_flow() {
    let a = FakeAtlassian::start();
    let port = free_port();
    let sb = Sandbox::new(&format!(
        r#"[notifications]
enabled = false

[integrations.atlassian.accounts.cloud]
auth_mode = "oauth_3lo"
base_url = "{base}"
auth_url = "{base}/authorize"
token_url = "{base}/oauth/token"
callback_url = "http://127.0.0.1:{port}/callback"
"#,
        base = a.base()
    ));
    let (code, v, raw, err) = sb.json(
        &["auth", "atlassian", "cloud", "--client-id", "app-example"],
        &format!("{CLIENT_SECRET}\n"),
    );
    assert_eq!(code, 0, "stdout {raw}\nstderr {err}");
    assert_eq!(v["auth_mode"], "oauth_3lo");
    assert_eq!(v["sites"][0]["url"], "https://acme.atlassian.net");
    let consent = a.hits("GET", "/authorize");
    assert_eq!(consent.len(), 1);
    assert!(consent[0].1.contains("offline_access"));
    assert!(
        consent[0]
            .1
            .contains(&format!("127.0.0.1%3A{port}%2Fcallback"))
    );
    let exchange = a.hits("POST", "/oauth/token");
    assert!(exchange[0].2.contains(CLIENT_SECRET) && exchange[0].2.contains("code-1"));
    let res = a.hits("GET", "/oauth/token/accessible-resources");
    assert_eq!(res[0].3, format!("Bearer {ACCESS}"));
    for s in [CLIENT_SECRET, REFRESH, ACCESS] {
        assert!(!raw.contains(s) && !err.contains(s), "{s} leaked");
    }
    let secrets = sb.secrets();
    assert!(secrets.contains("atlassian_cloud_oauth") && secrets.contains("atlassian_cloud_token"));
    // Re-auth reuses the stored app (no --client-id, nothing on stdin).
    let (code, _, raw, err) = sb.json(&["auth", "atlassian", "cloud"], "");
    assert_eq!(code, 0, "{raw}{err}");
    assert_eq!(a.hits("GET", "/authorize").len(), 2);
}

#[test]
fn worklog_needs_a_linked_task_and_help_documents_jira() {
    let sb = Sandbox::new("");
    let (code, _, raw, _) = sb.json(&["add", "Local only"], "");
    assert_eq!(code, 0, "{raw}");
    let out = sb.run_with(&["worklog", "1"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not linked"));
    let help = String::from_utf8_lossy(&sb.run_with(&["auth", "--help"], "").stdout).into_owned();
    assert!(help.contains("muster auth atlassian"), "{help}");
    assert!(help.contains("muster auth jira"), "{help}");
    assert!(help.contains("--client-id"), "{help}");
    let man = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/man/muster.1"
    ))
    .unwrap();
    assert!(
        man.contains("muster auth atlassian"),
        "muster.1 lacks auth atlassian"
    );
    assert!(man.contains("worklog"), "muster.1 lacks worklog");
}
