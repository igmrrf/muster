//! Ticket 18 CLI tests: `muster auth github [account]` (gh reuse through a sandbox `MUSTER_GH`
//! shim, PAT on stdin, rejected tokens) and `muster comment`, run as real processes against
//! sandboxed XDG dirs, the dev file secret store and a loopback HTTP server. The real `gh`, the
//! Keychain and real endpoints are never touched.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

const GH_TOKEN: &str = "gho-shim-SECRET-4242";
const PAT: &str = "ghp-pat-SECRET-1717";

/// Loopback server: `GET /user` answers 200 for the accepted tokens, 401 otherwise.
struct UserServer {
    port: u16,
    auth_headers: Arc<Mutex<Vec<String>>>,
}

impl UserServer {
    fn start(accepted: &'static [&'static str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let auth_headers: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&auth_headers);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut auth = String::new();
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                        break;
                    }
                    if let Some(v) = l.to_ascii_lowercase().strip_prefix("authorization:") {
                        auth = v.trim().to_owned();
                    }
                }
                seen.lock().unwrap().push(auth.clone());
                let ok = line.starts_with("GET /user ")
                    && accepted
                        .iter()
                        .any(|t| auth == format!("bearer {}", t.to_ascii_lowercase()));
                let (code, body) = if ok {
                    (200, r#"{"login":"octo-fixture"}"#)
                } else {
                    (401, r#"{"message":"Bad credentials"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self { port, auth_headers }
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
    fn new(server: &UserServer, accounts: &[&str]) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state", "bin"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let mut cfg = "[notifications]\nenabled = false\n".to_owned();
        for a in accounts {
            cfg.push_str(&format!(
                "\n[integrations.github.accounts.{a}]\nbase_url = \"{}\"\n",
                server.base()
            ));
        }
        fs::write(root.join("config/muster/config.toml"), cfg).unwrap();
        fs::write(root.join("secrets.json"), "{}").unwrap();
        // `gh` shim: prints a dummy token for the requested host, like `gh auth token`.
        let shim = root.join("bin/gh");
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\necho \"$@\" >> \"{}\"\necho {GH_TOKEN}\n",
                root.join("gh-calls.log").display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { _tmp: tmp, root }
    }

    fn cmd(&self, args: &[&str], gh: bool) -> Command {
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
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            );
        if gh {
            c.env("MUSTER_GH", "gh");
        }
        c
    }

    fn run(&self, args: &[&str], gh: bool, stdin: &str) -> Output {
        let mut child = self
            .cmd(args, gh)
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

    fn json(&self, args: &[&str], gh: bool, stdin: &str) -> (i32, Value, String) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all, gh, stdin);
        let raw = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("invalid JSON from {all:?}: {e}\n{raw}"));
        (out.status.code().unwrap(), v, raw)
    }

    fn secrets(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.root.join("secrets.json")).unwrap()).unwrap()
    }

    fn gh_calls(&self) -> String {
        fs::read_to_string(self.root.join("gh-calls.log")).unwrap_or_default()
    }
}

#[test]
fn auth_github_reuses_gh_for_the_default_account() {
    let server = UserServer::start(&[GH_TOKEN]);
    let sb = Sandbox::new(&server, &["default"]);
    let (code, v, raw) = sb.json(&["auth", "github"], true, "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["source"], "gh");
    assert_eq!(v["account_id"], "default");
    assert_eq!(v["login"], "octo-fixture");
    assert_eq!(v["key"], "github_default_token");
    assert!(!raw.contains(GH_TOKEN), "token never printed");
    assert_eq!(sb.secrets()["github_default_token"], GH_TOKEN);
    assert_eq!(sb.gh_calls().trim(), "auth token --hostname 127.0.0.1");

    // Human output names the key, never the value.
    let out = sb.run(&["auth", "github"], true, "");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Signed in to GitHub as octo-fixture"),
        "{text}"
    );
    assert!(!text.contains(GH_TOKEN));
    let (_, status, raw) = sb.json(&["auth", "status"], false, "");
    assert!(!raw.contains(GH_TOKEN));
    assert_eq!(status["accounts"][0]["credential"], "present");
    assert_eq!(status["accounts"][0]["auth"], "unknown");
}

#[test]
fn auth_github_reads_a_pat_for_named_accounts() {
    let server = UserServer::start(&[PAT]);
    let sb = Sandbox::new(&server, &["work"]);
    // The only configured account is picked; gh is not consulted for a named account.
    let (code, v, raw) = sb.json(&["auth", "github"], true, &format!("{PAT}\n"));
    assert_eq!(code, 0, "{raw}");
    assert_eq!(
        (v["source"].as_str(), v["account_id"].as_str()),
        (Some("pat"), Some("work"))
    );
    assert!(!raw.contains(PAT));
    assert_eq!(sb.secrets()["github_work_token"], PAT);
    assert!(sb.gh_calls().is_empty());
    assert_eq!(
        server.auth_headers.lock().unwrap().as_slice(),
        [format!("bearer {}", PAT.to_ascii_lowercase())]
    );
}

#[test]
fn auth_github_rejects_bad_or_missing_tokens_and_stores_nothing() {
    let server = UserServer::start(&["something-else"]);
    let sb = Sandbox::new(&server, &["work"]);
    let (code, v, raw) = sb.json(&["auth", "github", "work"], false, "ghp-wrong-token\n");
    assert_eq!(code, 1, "{raw}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("rejected"),
        "{v}"
    );
    assert!(!raw.contains("ghp-wrong-token"));
    assert_eq!(sb.secrets(), serde_json::json!({}));
    let (code, v, _) = sb.json(&["auth", "github", "work"], false, "");
    assert_eq!(code, 1);
    assert!(v["error"]["message"].as_str().unwrap().contains("no token"));
    let (code, _, _) = sb.json(&["auth", "github", "Bad Id"], false, "x\n");
    assert_eq!(code, 1);
}

#[test]
fn comment_is_queued_only_for_linked_tasks() {
    let server = UserServer::start(&[]);
    let sb = Sandbox::new(&server, &["work"]);
    let out = sb.run(&["add", "Local only"], false, "");
    assert!(out.status.success());
    let out = sb.run(&["add", "Mirrored PR"], false, "");
    assert!(out.status.success());
    let db = sb.root.join("data/muster/muster.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE tasks SET external_ref_json = ?1 WHERE short_id = 2",
        [r#"{"provider":"github","account_id":"work","id":"PR_7","url":null,"synced_at":null,"remote_status":"open","assigned_to_me":true}"#],
    )
    .unwrap();
    drop(conn);

    let (code, v, _) = sb.json(&["comment", "1", "hello"], false, "");
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not linked")
    );

    let (code, v, raw) = sb.json(&["comment", "#2", "Looks", "good"], false, "");
    assert_eq!(code, 0, "{raw}");
    assert_eq!(v["queued"], true);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let (op, payload, account): (String, String, String) = conn
        .query_row(
            "SELECT operation, payload_json, account_id FROM sync_outbox",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((op.as_str(), account.as_str()), ("comment", "work"));
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["body"], "Looks good");
    assert_eq!(payload["remote_id"], "PR_7");
}

#[test]
fn sync_status_shows_skipped_github_side_data() {
    let server = UserServer::start(&[]);
    let sb = Sandbox::new(&server, &["work"]);
    let out = sb.run(&["add", "bootstrap the database"], false, "");
    assert!(out.status.success());
    let conn = rusqlite::Connection::open(sb.root.join("data/muster/muster.db")).unwrap();
    conn.execute(
        "INSERT INTO github_side_skips (account_id, source, message, skipped_at)
         VALUES ('work', 'notifications', 'HTTP 403: Resource not accessible by personal access token', '2026-12-18T10:00:00Z')",
        [],
    )
    .unwrap();
    drop(conn);

    let out = sb.run(&["sync", "--status"], false, "");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("skipped notifications")
            && text.contains("HTTP 403: Resource not accessible by personal access token"),
        "{text}"
    );
    let (code, v, raw) = sb.json(&["sync", "--status"], false, "");
    assert_eq!(code, 0, "{raw}");
    let skipped = &v["accounts"][0]["skipped"][0];
    assert_eq!(skipped["source"], "notifications");
    assert!(skipped["message"].as_str().unwrap().contains("HTTP 403"));
}

/// R2-2: inline `muster sync` shows stored skips only for accounts whose pull completed this
/// run (an aborted pull records none), and with their age.
#[test]
fn inline_sync_omits_stale_skips_when_the_pull_aborts() {
    let server = UserServer::start(&[]);
    let sb = Sandbox::new(&server, &["work"]);
    fs::write(
        sb.root.join("secrets.json"),
        r#"{"github_work_token": "ghp-fixture-revoked-0000"}"#,
    )
    .unwrap();
    let out = sb.run(&["add", "bootstrap the database"], false, "");
    assert!(out.status.success());
    let conn = rusqlite::Connection::open(sb.root.join("data/muster/muster.db")).unwrap();
    conn.execute(
        "INSERT INTO github_side_skips (account_id, source, message, skipped_at)
         VALUES ('work', 'notifications', 'HTTP 403: stale', '2026-12-18T10:00:00Z')",
        [],
    )
    .unwrap();
    drop(conn);

    // Every request 401s: the pull aborts with `auth_expired`.
    let out = sb.run(&["sync"], false, "");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(3), "{text}");
    assert!(text.contains("auth_expired"), "{text}");
    assert!(!text.contains("skipped"), "no stale skip rows: {text}");
    assert!(!text.contains("ghp-fixture-revoked-0000"));
}

/// Ticket 28 P-83: a comment is refused when it is queued if the task's provider cannot post
/// comments (here a task mirrored from a Google Calendar account), or its account is not
/// configured, instead of failing later at push time. Nothing is queued.
#[test]
fn comment_is_refused_for_providers_without_comments() {
    let server = UserServer::start(&[]);
    let sb = Sandbox::new(&server, &["work"]);
    let cfg_path = sb.root.join("config/muster/config.toml");
    let mut cfg = fs::read_to_string(&cfg_path).unwrap();
    cfg.push_str("\n[integrations.google.accounts.work]\ndefault_workspace = \"personal\"\n");
    fs::write(&cfg_path, cfg).unwrap();
    assert!(
        sb.run(&["add", "Calendar mirror"], false, "")
            .status
            .success()
    );
    assert!(sb.run(&["add", "Old account"], false, "").status.success());
    let db = sb.root.join("data/muster/muster.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE tasks SET external_ref_json = ?1 WHERE short_id = 1",
        [r#"{"provider":"google","account_id":"work","id":"ev-1","url":null,"synced_at":null,"remote_status":null,"assigned_to_me":true}"#],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET external_ref_json = ?1 WHERE short_id = 2",
        [r#"{"provider":"github","account_id":"gone","id":"PR_9","url":null,"synced_at":null,"remote_status":"open","assigned_to_me":true}"#],
    )
    .unwrap();
    drop(conn);
    let (code, v, raw) = sb.json(&["comment", "1", "hello"], false, "");
    assert_eq!(code, 1, "{raw}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cannot post comments"),
        "{v}"
    );
    let (code, v, raw) = sb.json(&["comment", "2", "hello"], false, "");
    assert_eq!(code, 1, "{raw}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("github/gone, which is not configured"),
        "{v}"
    );
    let conn = rusqlite::Connection::open(&db).unwrap();
    let queued: i64 = conn
        .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(queued, 0, "nothing queued");
}
