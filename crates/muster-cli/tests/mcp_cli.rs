//! `muster mcp` and the `[mcp]` doctor check as real processes against sandboxed XDG dirs.
//! No daemon runs and nothing leaves the machine: the server only speaks on its own stdio.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

const BASE: &str = "[notifications]\nenabled = false\n";

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let sb = Self { _dir: dir, root };
        sb.write_config("");
        sb
    }

    fn write_config(&self, extra: &str) {
        fs::write(
            self.root.join("config/muster/config.toml"),
            format!("{BASE}\n{extra}"),
        )
        .unwrap();
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_muster"));
        c.args(args)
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
            .env("NO_PROXY", "127.0.0.1,localhost");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        let out = self.cmd(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// A personal task plus a company workspace (AI off, so hidden by default) with a task.
    fn seed(&self) {
        self.run(&["add", "Water the ferns due:today"]);
        self.run(&["add", "Draft zebracorn memo @northwind", "--create"]);
    }

    /// Run `muster mcp`, send the lines, close stdin and collect the answers.
    fn session(&self, lines: &[Value]) -> (Vec<Value>, String, Option<i32>) {
        let mut child = self
            .cmd(&["mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            for line in lines {
                writeln!(stdin, "{line}").unwrap();
            }
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let answers = stdout
            .lines()
            .map(|l| {
                serde_json::from_str(l)
                    .unwrap_or_else(|e| panic!("stdout line is not JSON-RPC ({e}): {l}"))
            })
            .collect();
        (
            answers,
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = rusqlite::Connection::open(self.root.join("data/muster/muster.db")).unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn doctor(&self) -> (i32, Vec<Value>) {
        let out = self.cmd(&["doctor", "--json"]).output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let checks = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["group"] == "mcp")
            .cloned()
            .collect();
        (out.status.code().unwrap(), checks)
    }
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn call(id: i64, tool: &str, arguments: Value) -> Value {
    request(
        id,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
}

fn text(answer: &Value) -> Value {
    serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn find<'a>(checks: &'a [Value], name: &str) -> &'a Value {
    checks
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no mcp check `{name}` in {checks:?}"))
}

#[test]
fn default_session_is_read_only_keeps_stdout_pure_and_hides_the_company_workspace() {
    let sb = Sandbox::new();
    sb.seed();
    let tasks = sb.count("SELECT count(*) FROM tasks");
    let audit = sb.count("SELECT count(*) FROM audit_log");
    let (answers, stderr, code) = sb.session(&[
        request(
            1,
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
        ),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        request(2, "tools/list", json!({})),
        call(3, "list_tasks", json!({})),
        call(4, "create_task", json!({ "text": "Sneak in" })),
        call(5, "list_workspaces", json!({})),
        request(6, "resources/read", json!({ "uri": "muster://today" })),
        request(7, "ping", json!({})),
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        answers.len(),
        7,
        "one answer per request, none for the notification"
    );
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "muster");
    assert_eq!(answers[1]["result"]["tools"].as_array().unwrap().len(), 8);
    let listed = text(&answers[2]);
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["tasks"][0]["title"], "Water the ferns");
    assert_eq!(answers[3]["error"]["code"], -32602);
    assert_eq!(text(&answers[4])["workspaces"].as_array().unwrap().len(), 1);
    let whole = answers.iter().map(Value::to_string).collect::<String>();
    assert!(
        !whole.contains("northwind") && !whole.contains("zebracorn"),
        "{whole}"
    );
    assert!(stderr.contains("read-only"), "{stderr}");
    assert!(stderr.contains("1 of 2 workspace(s) exposed"), "{stderr}");
    assert_eq!(sb.count("SELECT count(*) FROM tasks"), tasks);
    assert_eq!(sb.count("SELECT count(*) FROM audit_log"), audit);
}

#[test]
fn read_write_session_persists_with_actor_mcp_and_needs_no_daemon() {
    let sb = Sandbox::new();
    sb.seed();
    sb.write_config("[mcp]\nread_only = false\n");
    let (answers, stderr, code) = sb.session(&[
        request(1, "tools/list", json!({})),
        call(
            2,
            "create_task",
            json!({ "text": "Repot the orchid #plants !2" }),
        ),
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(answers[0]["result"]["tools"].as_array().unwrap().len(), 14);
    assert_eq!(text(&answers[1])["task"]["title"], "Repot the orchid");
    assert!(stderr.contains("read-write"), "{stderr}");
    assert_eq!(
        sb.count("SELECT count(*) FROM tasks WHERE title = 'Repot the orchid' AND priority = 2"),
        1
    );
    assert!(
        sb.count(
            "SELECT count(*) FROM audit_log a JOIN tasks t ON t.id = a.entity_id
             WHERE t.title = 'Repot the orchid' AND a.actor = 'mcp'"
        ) >= 1
    );
    // The ordinary CLI sees the task.
    let ls = String::from_utf8(sb.run(&["ls"]).stdout).unwrap();
    assert!(ls.contains("Repot the orchid"), "{ls}");
}

#[test]
fn a_malformed_mcp_section_stops_the_server_with_nothing_on_stdout() {
    let sb = Sandbox::new();
    sb.seed();
    for bad in [
        "[mcp]\nread_only = \"no\"\n",
        "[mcp]\nexcluded_workspace = [\"northwind\"]\n",
    ] {
        sb.write_config(bad);
        let (answers, stderr, code) = sb.session(&[request(1, "ping", json!({}))]);
        assert!(answers.is_empty(), "{answers:?}");
        assert_ne!(code, Some(0));
        assert!(
            stderr.contains("mcp") || stderr.contains("config"),
            "{stderr}"
        );
    }
}

#[test]
fn doctor_reports_the_mcp_section_mode_exposure_and_unknown_slugs() {
    let sb = Sandbox::new();
    // Before anything exists.
    let (code, checks) = sb.doctor();
    assert_eq!(code, 0);
    assert_eq!(find(&checks, "[mcp]")["status"], "info");
    assert!(
        find(&checks, "workspaces")["detail"]
            .as_str()
            .unwrap()
            .contains("not created")
    );

    sb.seed();
    // Absent section: defaults.
    let (code, checks) = sb.doctor();
    assert_eq!(code, 0);
    assert!(
        find(&checks, "[mcp]")["detail"]
            .as_str()
            .unwrap()
            .contains("not present")
    );
    assert!(
        find(&checks, "mode")["detail"]
            .as_str()
            .unwrap()
            .starts_with("read-only")
    );
    assert_eq!(
        find(&checks, "workspaces")["detail"],
        "1 of 2 exposed: personal"
    );

    // Valid section.
    sb.write_config("[mcp]\nread_only = false\nallowed_workspaces = [\"northwind\"]\n");
    let (code, checks) = sb.doctor();
    assert_eq!(code, 0);
    assert_eq!(find(&checks, "[mcp]")["status"], "ok");
    assert!(
        find(&checks, "mode")["detail"]
            .as_str()
            .unwrap()
            .starts_with("read-write")
    );
    assert_eq!(
        find(&checks, "workspaces")["detail"],
        "1 of 2 exposed: northwind"
    );

    // Slugs that match nothing are named, per list.
    sb.write_config(
        "[mcp]\nallowed_workspaces = [\"personal\", \"nowhere\"]\nexcluded_workspaces = [\"gone\"]\n",
    );
    let (code, checks) = sb.doctor();
    assert_eq!(code, 0, "an unknown slug is a warning, not a failure");
    let allowed = find(&checks, "allowed_workspaces");
    assert_eq!(allowed["status"], "warn");
    assert!(allowed["detail"].as_str().unwrap().contains("nowhere"));
    let excluded = find(&checks, "excluded_workspaces");
    assert_eq!(excluded["status"], "warn");
    assert!(excluded["detail"].as_str().unwrap().contains("gone"));

    // Everything excluded: a warning that nothing is exposed.
    sb.write_config("[mcp]\nexcluded_workspaces = [\"personal\"]\n");
    let (_, checks) = sb.doctor();
    assert_eq!(find(&checks, "workspaces")["status"], "warn");

    // Malformed section: a failure and exit 1.
    sb.write_config("[mcp]\nread_only = \"sometimes\"\n");
    let (code, checks) = sb.doctor();
    assert_eq!(code, 1);
    let section = find(&checks, "[mcp]");
    assert_eq!(section["status"], "fail");
    assert!(
        section["detail"]
            .as_str()
            .unwrap()
            .contains("does not parse")
    );

    // A file that is not TOML at all is one failure, for the file; this group only warns.
    sb.write_config("[mcp\n");
    let (code, checks) = sb.doctor();
    assert_eq!(code, 1);
    assert_eq!(checks.len(), 1);
    assert_eq!(find(&checks, "[mcp]")["status"], "warn");
}
