//! Ticket 21: `muster plan [--day DATE | --week] [--apply] [--json]` run as a real process
//! against sandboxed XDG dirs (never the user's real config or data). Uses a far-future Monday
//! so the `now` cutoff never applies and results are deterministic.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

/// 2030-01-07 is a Monday: Personal work hours 18:30-21:30, 2h focus cap.
const DAY: &str = "2030-01-07";

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Self { _tmp: tmp, root }
    }

    fn db(&self) -> PathBuf {
        self.root.join("data").join("muster").join("muster.db")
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

    fn add(&self, text: &str) {
        let out = self.run(&["add", text]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn blocked(&self) -> Vec<(String, String)> {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT title, start_at FROM tasks WHERE start_at IS NOT NULL ORDER BY start_at",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn seed(sb: &Sandbox) {
    sb.add(&format!("Alpha prep ~45m energy:low sched:{DAY}"));
    sb.add(&format!("Beta errand ~30m sched:{DAY}"));
    sb.add(&format!("Gamma long read ~1h sched:{DAY}"));
}

#[test]
fn empty_store_prints_nothing_to_plan() {
    let sb = Sandbox::new();
    let out = sb.run(&["plan", "--day", DAY]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "Nothing to plan"
    );
    let (code, v) = sb.json(&["plan", "--day", DAY]);
    assert_eq!(code, 0);
    assert_eq!(v["nothing_to_plan"], true);
    assert_eq!(v["blocks"], Value::Array(vec![]));
}

#[test]
fn plan_prints_table_and_json_without_writing() {
    let sb = Sandbox::new();
    seed(&sb);
    let out = sb.run(&["plan", "--day", DAY]);
    assert_eq!(out.status.code(), Some(0));
    let human = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        human.contains("Proposal · Day · Mon 07 Jan 2030"),
        "{human}"
    );
    assert!(human.contains("18:30-19:15"), "{human}");
    assert!(human.contains("Unplaced (1)"), "{human}");
    assert!(human.contains("cap reached: @personal 2h limit"), "{human}");
    assert!(human.contains("Run with --apply"), "{human}");

    let (code, v) = sb.json(&["plan", "--day", DAY]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "day");
    assert_eq!(v["span"]["start"], DAY);
    let blocks = v["blocks"].as_array().unwrap();
    let got: Vec<(&str, &str, &str)> = blocks
        .iter()
        .map(|b| {
            (
                b["title"].as_str().unwrap(),
                b["start_local"].as_str().unwrap(),
                b["end_local"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("Alpha prep", "18:30", "19:15"),
            ("Beta errand", "19:15", "19:45")
        ]
    );
    assert_eq!(blocks[0]["energy"], "low");
    assert_eq!(blocks[0]["id"], 1, "display id, like other task JSON");
    assert_eq!(blocks[0]["ulid"].as_str().unwrap().len(), 26);
    assert_eq!(v["unplaced"][0]["reason_code"], "cap_reached");
    assert_eq!(v["load"][0]["proposed_min"], 75);
    assert_eq!(v["applied"], false);
    assert!(
        sb.blocked().is_empty(),
        "plan without --apply writes nothing"
    );
}

#[test]
fn apply_writes_blocks_atomically_and_replans_cleanly() {
    let sb = Sandbox::new();
    seed(&sb);
    let (code, v) = sb.json(&["plan", "--day", DAY, "--apply"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["applied"], true);
    assert_eq!(v["written"], 2);
    assert_eq!(v["outbox_enqueued"], 0, "no Google calendar linked");
    assert!(v["undo_batch_id"].as_str().is_some());
    let rows = sb.blocked();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "Alpha prep");
    assert!(rows[0].1.starts_with("2030-01-07T18:30"), "{rows:?}");
    // One audit batch for the whole proposal.
    let conn = rusqlite::Connection::open(sb.db()).unwrap();
    let batches: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT batch_id) FROM audit_log WHERE batch_id = ?1",
            [v["undo_batch_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(batches, 1);
    // Re-planning: blocked tasks are excluded, the cap is already used by existing blocks.
    let (_, v2) = sb.json(&["plan", "--day", DAY]);
    assert_eq!(v2["blocks"], Value::Array(vec![]));
    assert_eq!(v2["unplaced"][0]["title"], "Gamma long read");
    assert_eq!(v2["load"][0]["existing_min"], 75);
    // Human --apply output.
    let sb2 = Sandbox::new();
    seed(&sb2);
    let out = sb2.run(&["plan", "--day", DAY, "--apply"]);
    let human = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        human.contains("Applied 2 blocks (1h15m) in one batch."),
        "{human}"
    );
}

#[test]
fn week_mode_and_dependency_cascade() {
    let sb = Sandbox::new();
    seed(&sb);
    let (code, v) = sb.json(&["plan", "--week"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "week");
    assert_eq!(v["span"]["days"], 7);
    // Cascade skip: a prerequisite that cannot fit blocks its dependent.
    let sb = Sandbox::new();
    sb.add("Delta ~4h sched:2030-01-07");
    sb.add("Epsilon ~90m sched:2030-01-07 dep:#1");
    let out = sb.run(&["plan", "--day", DAY]);
    let human = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(human.contains("blocked by Delta"), "{human}");
}

#[test]
fn invalid_or_past_dates_and_conflicting_flags_are_user_errors() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&["plan", "--day", "31/02/2030"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid --day")
    );
    let out = sb.run(&["plan", "--day", "2030-02-30"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("expected YYYY-MM-DD"));
    let (code, v) = sb.json(&["plan", "--day", "2020-01-06"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("in the past")
    );
    let out = sb.run(&["plan", "--week", "--day", DAY]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot be used with"));
    // `plan --ai` (ticket 24) without any AI credentials: a clear routing error, exit 1,
    // and nothing applied.
    sb.add("Zeta ~30m sched:2030-01-07");
    let (code, v) = sb.json(&["plan", "--ai", "--apply", "--day", DAY]);
    assert_eq!(code, 1);
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("AI") || msg.contains("provider"), "{msg}");
}

/// P-44: `plan --apply` help no longer promises an undo (there is no CLI undo).
#[test]
fn p44_apply_help_promises_an_audited_batch_not_an_undo() {
    let sb = Sandbox::new();
    let out = sb.run(&["plan", "--help"]);
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("one audited batch"), "{help}");
    assert!(!help.contains("undoable"), "{help}");
}
