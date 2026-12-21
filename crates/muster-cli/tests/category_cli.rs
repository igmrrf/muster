//! `muster category list | add | rename | rm` run as a real process against sandboxed XDG dirs
//! (never the user's real config or data): JSON output, error exit codes, audit rows, and `rm`
//! keeping tasks while clearing their category.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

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
            .env("ZDOTDIR", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("SHELL", "/bin/zsh")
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

    fn sql_i64(&self, sql: &str) -> i64 {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn list_shows_seeded_categories_with_task_counts() {
    let sb = Sandbox::new();
    let out = sb.run(&["add", "Review the PR ^Reviews"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let (code, v) = sb.json(&["category", "list"]);
    assert_eq!(code, 0);
    let all = names(&v);
    assert!(all.contains(&"Reviews".to_owned()), "{all:?}");
    let reviews = v
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Reviews")
        .unwrap();
    assert_eq!(reviews["tasks"], 1);
    assert!(reviews["id"].as_str().is_some_and(|id| !id.is_empty()));

    // `category` alone lists too.
    let out = sb.run(&["category"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stdout(&out).contains("^Reviews  (1 task(s)"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn add_creates_an_audited_category_and_refuses_duplicates_and_bad_input() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&[
        "category", "add", "Errands", "--color", "#ff8800", "--icon", "E",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["created"]["name"], "Errands");
    assert_eq!(v["created"]["color"], "#ff8800");
    assert_eq!(v["created"]["icon"], "E");
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM categories WHERE name = 'Errands' AND color = '#ff8800'"),
        1
    );
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM audit_log a JOIN categories c ON a.entity_id = c.id \
             WHERE a.entity_type = 'category' AND c.name = 'Errands' AND a.actor = 'user'"
        ),
        1,
        "create is audited"
    );

    // Duplicate in another case: exit 1, nothing new.
    let (code, v) = sb.json(&["category", "add", "errands"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{v}"
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM categories WHERE name = 'Errands' COLLATE NOCASE"),
        1
    );

    // Empty name and invalid colour: exit 1, human errors on stderr.
    let out = sb.run(&["category", "add", "  "]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("must not be empty"),
        "{}",
        stderr(&out)
    );
    let out = sb.run(&["category", "add", "Chores", "--color", "chartreuse-ish"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("invalid colour"), "{}", stderr(&out));
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM categories WHERE name = 'Chores'"),
        0
    );

    // A leading `^` is the quick-add sigil, not part of the name; quick-add then finds it.
    let (code, _) = sb.json(&["category", "add", "^Chores", "--color", "teal"]);
    assert_eq!(code, 0);
    let out = sb.run(&["add", "Sweep the floor ^chores"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM tasks t JOIN categories c ON t.category_id = c.id \
             WHERE c.name = 'Chores'"
        ),
        1
    );
}

#[test]
fn rename_keeps_tasks_and_refuses_unknown_and_taken_names() {
    let sb = Sandbox::new();
    sb.run(&["add", "Book dentist ^Health"]);
    let (code, v) = sb.json(&["category", "rename", "health", "Wellbeing"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["renamed"]["name"], "Wellbeing");
    assert_eq!(v["renamed"]["tasks"], 1);
    assert_eq!(v["from"], "Health");
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM tasks t JOIN categories c ON t.category_id = c.id \
             WHERE c.name = 'Wellbeing'"
        ),
        1
    );
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM audit_log WHERE entity_type = 'category' AND field = 'name' \
             AND old_value = '\"Health\"' AND new_value = '\"Wellbeing\"'"
        ),
        1,
        "rename is audited"
    );

    // The renamed seeded category is not seeded back on the next command.
    let (_, v) = sb.json(&["category", "list"]);
    assert!(!names(&v).contains(&"Health".to_owned()), "{v}");
    assert!(names(&v).contains(&"Wellbeing".to_owned()), "{v}");

    // Case-only rename of the same category is fine.
    let (code, _) = sb.json(&["category", "rename", "wellbeing", "WellBeing"]);
    assert_eq!(code, 0);

    let (code, v) = sb.json(&["category", "rename", "Wellbeing", "admin"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("^Admin already exists")
    );

    let (code, v) = sb.json(&["category", "rename", "Finanse", "Money"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown category ^Finanse")
    );
    assert!(
        v["error"]["hint"].as_str().unwrap().contains("^Finance"),
        "{v}"
    );

    let out = sb.run(&["category", "rename", "Finance", ""]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("must not be empty"));
}

#[test]
fn rm_needs_yes_when_used_and_uncategorises_tasks_with_audit() {
    let sb = Sandbox::new();
    sb.run(&["add", "Pay rent ^Finance"]);
    sb.run(&["add", "File taxes ^finance"]);
    sb.run(&["done", "2"]);

    let out = sb.run(&["category", "rm", "Finance"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("used by 2 task(s)") && stderr(&out).contains("--yes"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM categories WHERE name = 'Finance'"),
        1
    );

    let (code, v) = sb.json(&["category", "rm", "finance", "--yes"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["uncategorised"], 2);
    assert_eq!(v["deleted"]["name"], "Finance");
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM categories WHERE name = 'Finance'"),
        0
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tasks WHERE category_id IS NULL"),
        2,
        "tasks kept, uncategorised"
    );
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM audit_log WHERE entity_type = 'task' AND field = 'category_id' \
             AND new_value = 'null'"
        ),
        2,
        "each task's category change is audited"
    );
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM audit_log WHERE entity_type = 'category' AND field = '__delete__'"
        ),
        1
    );

    // Deleted for good: later commands do not seed it back.
    let (_, v) = sb.json(&["category", "list"]);
    assert!(!names(&v).contains(&"Finance".to_owned()), "{v}");

    // An unused category goes without --yes; an unknown one is a user error.
    let out = sb.run(&["category", "rm", "Errand"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("0 task(s) uncategorised"));
    let (code, v) = sb.json(&["category", "rm", "Nope"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
}

#[test]
fn quick_add_flags_an_unknown_category_when_none_exist() {
    let sb = Sandbox::new();
    sb.run(&["category"]);
    for name in [
        "Technical",
        "Research",
        "Reviews",
        "Meetings",
        "Admin",
        "Errand",
        "Health",
        "Finance",
    ] {
        let out = sb.run(&["category", "rm", name]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    assert_eq!(sb.sql_i64("SELECT count(*) FROM categories"), 0);
    // Without --create the unknown ^category fails instead of saving the task uncategorised.
    let out = sb.run(&["add", "Plan trip ^Travel"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("unknown category ^Travel"),
        "{}",
        stderr(&out)
    );
    assert_eq!(sb.sql_i64("SELECT count(*) FROM tasks"), 0);
    let out = sb.run(&["add", "Plan trip ^Travel", "--create"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        sb.sql_i64(
            "SELECT count(*) FROM tasks t JOIN categories c ON t.category_id = c.id \
             WHERE c.name = 'Travel'"
        ),
        1
    );
}
