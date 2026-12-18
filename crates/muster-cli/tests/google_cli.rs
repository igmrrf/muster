//! Ticket 17 CLI tests (V2): `muster auth google` with the fake browser opener against a local
//! fake Google (consent redirect, PKCE code exchange), then `muster sync google` and
//! `muster sync --status` with the stored credential; config validation of the calendar
//! settings. Real processes, sandboxed XDG dirs, the dev file secret store; never the Keychain,
//! a real browser or a real endpoint.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

const REFRESH: &str = "rt-cli-SECRET-42";
const ACCESS: &str = "at-cli-SECRET-43";
const CLIENT_SECRET: &str = "cs-cli-SECRET-44";

/// Tiny fake Google on 127.0.0.1: one response per connection.
struct FakeGoogle {
    port: u16,
    hits: Arc<Mutex<Vec<(String, String, String)>>>,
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

impl FakeGoogle {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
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
                let body = String::from_utf8_lossy(&body).into_owned();
                h.lock()
                    .unwrap()
                    .push((method.clone(), target.clone(), body.clone()));
                let path = target.split('?').next().unwrap_or("").to_owned();
                let (code, text, location) = match (method.as_str(), path.as_str()) {
                    ("GET", "/auth") => {
                        let redirect = query_param(&target, "redirect_uri").unwrap_or_default();
                        let state = query_param(&target, "state").unwrap_or_default();
                        (302, String::new(), Some(format!("{redirect}/?code=code-1&state={state}")))
                    }
                    ("POST", "/token") if body.contains("grant_type=authorization_code") => (
                        200,
                        format!(
                            r#"{{"access_token":"{ACCESS}","refresh_token":"{REFRESH}","expires_in":3600}}"#
                        ),
                        None,
                    ),
                    ("POST", "/token") => (
                        200,
                        format!(r#"{{"access_token":"{ACCESS}","expires_in":3600}}"#),
                        None,
                    ),
                    ("GET", "/users/me/calendarList") => (
                        200,
                        r#"{"items":[{"id":"me@example.com","summary":"me","primary":true,"accessRole":"owner"},{"id":"m@group.example","summary":"Muster","accessRole":"owner"}]}"#.to_owned(),
                        None,
                    ),
                    ("GET", p) if p.ends_with("/events") => (
                        200,
                        r#"{"items":[{"id":"e1","etag":"\"1\"","status":"confirmed","summary":"Planning","start":{"dateTime":"2030-01-01T09:00:00Z"},"end":{"dateTime":"2030-01-01T10:00:00Z"}}],"nextSyncToken":"s1"}"#.to_owned(),
                        None,
                    ),
                    _ => (404, "{}".to_owned(), None),
                };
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

    fn hits(&self, method: &str, path: &str) -> Vec<(String, String, String)> {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, t, _)| m == method && t.split('?').next() == Some(path))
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
        fs::write(
            root.join("client.json"),
            format!(
                r#"{{"installed":{{"client_id":"client-example.apps.example","client_secret":"{CLIENT_SECRET}"}}}}"#
            ),
        )
        .unwrap();
        Self { _tmp: tmp, root }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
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
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value, String, String) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let raw = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let v: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!("invalid JSON from {all:?}: {e}\nstdout: {raw}\nstderr: {err}")
        });
        (out.status.code().unwrap(), v, raw, err)
    }
}

fn google_config(base: &str) -> String {
    format!(
        r#"[notifications]
enabled = false

[integrations.google.accounts.work]
default_workspace = "personal"
base_url = "{base}"
auth_url = "{base}/auth"
token_url = "{base}/token"
"#
    )
}

#[test]
fn auth_google_runs_the_loopback_flow_and_stores_the_credential() {
    let g = FakeGoogle::start();
    let sb = Sandbox::new(&google_config(&g.base()));
    let client = sb.root.join("client.json");
    let (code, v, raw, err) = sb.json(&[
        "auth",
        "google",
        "work",
        "--client-json",
        client.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stdout {raw}\nstderr {err}");
    assert_eq!(v["account_id"], "work");
    assert_eq!(v["key"], "google_work_token");
    assert_eq!(v["configured"], true);
    // PKCE + state on the consent URL, verifier on the exchange, nothing secret printed.
    let auth = g.hits("GET", "/auth");
    assert_eq!(auth.len(), 1);
    assert!(auth[0].1.contains("code_challenge_method=S256"));
    assert!(auth[0].1.contains("calendar.app.created"));
    let token = g.hits("POST", "/token");
    assert!(token[0].2.contains("code_verifier=") && token[0].2.contains("code=code-1"));
    for s in [REFRESH, ACCESS, CLIENT_SECRET] {
        assert!(!raw.contains(s) && !err.contains(s), "{s} leaked");
    }
    let secrets = fs::read_to_string(sb.root.join("secrets.json")).unwrap();
    assert!(secrets.contains("google_work_token") && secrets.contains("rt-cli"));

    // The stored credential syncs: refresh, calendar list, events.
    let (code, v, raw, _) = sb.json(&["sync", "google"]);
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["report"]["accounts"][0]["state"], "ok", "{raw}");
    assert!(!raw.contains(ACCESS) && !raw.contains(REFRESH));
    let (code, v, raw, _) = sb.json(&["sync", "--status"]);
    assert_eq!(code, 0);
    let cals = v["calendars"].as_array().unwrap();
    assert_eq!(cals.len(), 2, "{raw}");
    assert!(cals.iter().all(|c| c["enabled"] == true));
    let (code, v, _, _) = sb.json(&["auth", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["accounts"][0]["credential"], "present");

    // Re-auth reuses the stored client: no --client-json needed.
    let (code, _, raw, err) = sb.json(&["auth", "google"]);
    assert_eq!(code, 0, "{raw}{err}");
    assert_eq!(g.hits("GET", "/auth").len(), 2);
}

#[test]
fn auth_google_without_a_client_is_a_user_error_with_a_hint() {
    let g = FakeGoogle::start();
    let sb = Sandbox::new(&google_config(&g.base()));
    let out = sb.run(&["auth", "google", "work"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--client-json"), "{err}");
    assert!(g.hits("GET", "/auth").is_empty());
    let out = sb.run(&["auth", "google", "Bad Id", "--client-json", "/nope.json"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn invalid_calendar_settings_fail_validation() {
    let sb = Sandbox::new("[integrations.google.accounts.work]\ntransparency = \"busy\"\n");
    let out = sb.run(&["sync", "--status"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("transparency"), "{err}");
    let sb = Sandbox::new("[integrations.ics.accounts.h]\npoll_minutes = 30\n");
    let out = sb.run(&["sync", "--status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("url"));
}

#[test]
fn ics_subscriptions_need_no_credential() {
    let sb = Sandbox::new(
        "[notifications]\nenabled = false\n\n[integrations.ics.accounts.holidays]\nurl = \"https://example.com/h.ics\"\n",
    );
    let (code, v, raw, _) = sb.json(&["auth", "status"]);
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["accounts"][0]["credential"], "not needed");
    let out = sb.run(&["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("no credential needed"), "{text}");
}

#[test]
fn auth_help_and_man_page_document_google_sign_in() {
    // AC5 (R1-3): `muster --help`, `muster auth --help` and the committed muster(1) page all
    // describe `muster auth google` and `--client-json`.
    let sb = Sandbox::new("");
    let out = sb.run(&["auth", "--help"]);
    let help = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(help.contains("muster auth google"), "{help}");
    assert!(help.contains("--client-json"), "{help}");
    let top = String::from_utf8_lossy(&sb.run(&["--help"]).stdout).into_owned();
    assert!(top.contains("sign in to a provider"), "{top}");
    let man = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/man/muster.1"
    ))
    .unwrap();
    assert!(
        man.contains("muster auth google"),
        "muster.1 lacks auth google"
    );
    assert!(
        man.contains(r"\-\-client\-json"),
        "muster.1 lacks --client-json"
    );
    assert!(
        !man.contains("(`muster auth github`, ...)"),
        "stale auth text"
    );
}
