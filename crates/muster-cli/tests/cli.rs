//! CLI integration tests: every local command run as a real process against sandboxed XDG
//! dirs and a sandbox HOME / ZDOTDIR (never the user's real config, data, or shell rc).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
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
        for d in ["home", "config", "data", "state", "bin"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Self { _tmp: tmp, root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }
    fn config_dir(&self) -> PathBuf {
        self.root.join("config").join("muster")
    }
    fn data_dir(&self) -> PathBuf {
        self.root.join("data").join("muster")
    }
    fn db(&self) -> PathBuf {
        self.data_dir().join("muster.db")
    }
    fn zshrc(&self) -> PathBuf {
        self.home().join(".zshrc")
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_muster"));
        c.args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("ZDOTDIR", self.home())
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("SHELL", "/bin/zsh")
            .env("TZ", "UTC")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            );
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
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

    fn sql_string(&self, sql: &str) -> String {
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

/// Map of every file under `root` -> (len, mtime, content hash) for read-only assertions.
fn tree_fingerprint(root: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime, u64)> {
    use std::hash::{Hash, Hasher};
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                out.insert(p.clone(), (0, meta.modified().unwrap(), 0));
                stack.push(p);
            } else {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                fs::read(&p).unwrap().hash(&mut h);
                out.insert(p, (meta.len(), meta.modified().unwrap(), h.finish()));
            }
        }
    }
    out
}

#[test]
fn first_command_bootstraps_silently_without_touching_shell_or_launchd() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&["ls"]);
    assert_eq!(code, 0);
    assert_eq!(v, Value::Array(vec![]));
    for f in ["config.toml", "feeds.toml", "home.toml"] {
        assert!(sb.config_dir().join(f).is_file(), "{f} missing");
    }
    assert!(sb.db().is_file());
    assert_eq!(
        sb.sql_string("SELECT slug FROM workspaces WHERE kind = 'personal'"),
        "personal"
    );
    assert!(!sb.zshrc().exists(), "shell rc must not be created");
    assert!(!sb.home().join("Library").exists(), "no LaunchAgents");
    assert!(fs::read_dir(sb.home()).unwrap().next().is_none());
}

#[test]
fn existing_config_is_kept_and_db_bootstraps() {
    let sb = Sandbox::new();
    fs::create_dir_all(sb.config_dir()).unwrap();
    let custom = "[ui]\ntheme = \"nord\"\npreset = \"cockpit\"\n";
    fs::write(sb.config_dir().join("config.toml"), custom).unwrap();
    let out = sb.run(&["today"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(sb.config_dir().join("config.toml")).unwrap(),
        custom
    );
    assert!(sb.db().is_file());
    assert!(sb.config_dir().join("feeds.toml").is_file());
}

/// Carry-over: `muster add` prints the quick-add parser warnings that the TUI preview shows, in
/// the human output and as a `warnings` array in `--json`; `--preview` shows them too.
#[test]
fn add_prints_quick_add_parser_warnings() {
    let sb = Sandbox::new();
    let out = sb.run(&["add", "Write spec !1 !3 dep:99"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("Added #1 Write spec\n"), "{text}");
    assert!(
        text.contains("  warning: Duplicate priority: using !3 (overrode !1)"),
        "{text}"
    );
    assert!(
        text.contains("  warning: ") && text.contains("#99"),
        "{text}"
    );
    let (code, v) = sb.json(&["add", "Plain task"]);
    assert_eq!(code, 0);
    assert_eq!(v["warnings"], serde_json::json!([]));
    let (code, v) = sb.json(&["add", "Other !1 !2"]);
    assert_eq!(code, 0);
    assert_eq!(v["warnings"].as_array().unwrap().len(), 1, "{v}");
    let out = sb.run(&["add", "--preview", "Third !1 !2"]);
    assert!(
        stdout(&out).contains("  warning: Duplicate priority"),
        "{}",
        stdout(&out)
    );
}

/// `add --preview` prints the local due time when the text sets one.
#[test]
fn p123_add_preview_prints_the_due_time() {
    let sb = Sandbox::new();
    let out = sb.run(&["add", "--preview", "Call bank 2027-01-05 at 14:30"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(" due 2027-01-05 14:30"),
        "{}",
        stdout(&out)
    );
    let (code, v) = sb.json(&["add", "--preview", "Call bank 2027-01-05 at 14:30"]);
    assert_eq!(code, 0);
    assert_eq!(v["due_has_time"], true, "{v}");
    // A date without a time still prints the date alone.
    let out = sb.run(&["add", "--preview", "Call bank 2027-01-05"]);
    let text = stdout(&out);
    assert!(text.contains(" due 2027-01-05"), "{text}");
    assert!(!text.contains(" due 2027-01-05 "), "{text}");
}

#[test]
fn add_prints_id_and_persists_with_json_shape() {
    let sb = Sandbox::new();
    let out = sb.run(&["add", "Write spec @personal #docs !3 due:2026-12-20"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "Added #1 Write spec");
    let (code, v) = sb.json(&["add", "Second task #docs"]);
    assert_eq!(code, 0);
    assert_eq!(v["id"], 2);
    assert_eq!(v["title"], "Second task");
    assert_eq!(v["workspace"], "personal");
    assert_eq!(v["tags"][0], "docs");
    assert_eq!(v["status"], "inbox");
    for key in [
        "ulid", "priority", "due_at", "urgency", "overdue", "project",
    ] {
        assert!(v.get(key).is_some(), "missing {key}");
    }
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tasks WHERE deleted_at IS NULL"),
        2
    );
    assert_eq!(
        sb.sql_i64("SELECT priority FROM tasks WHERE short_id = 1"),
        3
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tags WHERE name = 'docs'"),
        1
    );
}

#[test]
fn add_unknown_entities_fail_with_closest_match_unless_create() {
    let sb = Sandbox::new();
    let out = sb.run(&["add", "Ship it +payments"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("unknown project +payments"));
    assert!(stderr(&out).contains("--create"));
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tasks"),
        0,
        "nothing saved on failure"
    );

    let (code, _) = sb.json(&["add", "Ship it +payments", "--create"]);
    assert_eq!(code, 0);
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM projects WHERE slug = 'payments'"),
        1
    );

    let (code, v) = sb.json(&["add", "Fix +paymnts bug"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
    let hint = v["error"]["hint"].as_str().unwrap();
    assert!(hint.contains("+payments"), "hint: {hint}");

    let (code, v) = sb.json(&["add", "Call bank @persnal"]);
    assert_eq!(code, 1);
    assert!(v["error"]["message"].as_str().unwrap().contains("@persnal"));
    assert!(v["error"]["hint"].as_str().unwrap().contains("@personal"));

    let (code, v) = sb.json(&["add", "Review ^Admn"]);
    assert_eq!(code, 1);
    assert!(v["error"]["message"].as_str().unwrap().contains("^Admn"));

    let (code, v) = sb.json(&["add", "Preview only +newproj", "--preview"]);
    assert_eq!(code, 0);
    assert_eq!(v["preview"], true);
    assert_eq!(sb.sql_i64("SELECT count(*) FROM tasks"), 1);
}

#[test]
fn ls_queries_and_invalid_query_exit_codes() {
    let sb = Sandbox::new();
    sb.run(&["add", "Alpha #ops !3"]);
    sb.run(&["add", "Beta #docs"]);
    sb.run(&["add", "Gamma #ops"]);
    sb.run(&["done", "3"]);
    let (code, v) = sb.json(&["ls", "#ops"]);
    assert_eq!(code, 0);
    let titles: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Alpha"], "done tasks hidden without status:");
    let (_, v) = sb.json(&["ls", "#ops status:done"]);
    assert_eq!(v.as_array().unwrap().len(), 1);
    let out = sb.run(&["ls"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(
        text.lines().next().unwrap().contains("Alpha"),
        "urgency order: {text}"
    );
    let (code, v) = sb.json(&["ls", "status:"]);
    assert_eq!(code, 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("invalid query")
    );
}

#[test]
fn today_and_next_are_single_lines() {
    let sb = Sandbox::new();
    let out = sb.run(&["today"]);
    assert_eq!(stdout(&out).lines().count(), 1);
    assert!(stdout(&out).contains("clear"));
    assert_eq!(stdout(&sb.run(&["next"])).trim(), "No next task");
    sb.run(&["add", "Urgent thing !4 today"]);
    sb.run(&["add", "Later thing"]);
    let out = sb.run(&["today"]);
    assert_eq!(out.status.code(), Some(0));
    let line = stdout(&out);
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(line.contains("1 due"), "{line}");
    assert!(line.contains("next #1 Urgent thing"), "{line}");
    let next = stdout(&sb.run(&["next"]));
    assert_eq!(next.lines().count(), 1);
    assert!(next.starts_with("#1 Urgent thing !4"), "{next}");
    let (_, v) = sb.json(&["today"]);
    assert_eq!(v["due_today"].as_array().unwrap().len(), 1);
    assert!(v["line"].is_string());
    let (_, v) = sb.json(&["next"]);
    assert_eq!(v["id"], 1);
}

#[test]
fn done_unknown_id_is_not_found_and_atomic() {
    let sb = Sandbox::new();
    sb.run(&["add", "One"]);
    let out = sb.run(&["done", "1", "99"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("task 99 not found"));
    assert_eq!(
        sb.sql_string("SELECT status FROM tasks WHERE short_id = 1"),
        "inbox"
    );
    let (code, v) = sb.json(&["done", "#99"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"]["kind"], "not_found");
    assert_eq!(v["error"]["code"], 2);
    let (code, _) = sb.json(&["done", "abc"]);
    assert_eq!(code, 1);
    let (code, v) = sb.json(&["done", "#1"]);
    assert_eq!(code, 0);
    assert_eq!(v["done"][0]["status"], "done");
    assert_eq!(
        sb.sql_string("SELECT status FROM tasks WHERE short_id = 1"),
        "done"
    );
    assert_eq!(sb.run(&["start", "42"]).status.code(), Some(2));
    assert_eq!(sb.run(&["edit", "42"]).status.code(), Some(2));
}

#[test]
fn start_stop_drive_the_single_timer() {
    let sb = Sandbox::new();
    sb.run(&["add", "A"]);
    sb.run(&["add", "B"]);
    let (code, v) = sb.json(&["start", "1"]);
    assert_eq!(code, 0);
    assert_eq!(v["task"]["status"], "in_progress");
    let (_, v) = sb.json(&["start", "2"]);
    assert_eq!(v["stopped_task"], 1);
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM time_entries WHERE end_at IS NULL"),
        1
    );
    let (code, v) = sb.json(&["stop"]);
    assert_eq!(code, 0);
    assert_eq!(v["stopped"], true);
    assert_eq!(v["task"], 2);
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM time_entries WHERE end_at IS NULL"),
        0
    );
    let (code, v) = sb.json(&["stop"]);
    assert_eq!(code, 0);
    assert_eq!(v["stopped"], false);
    sb.run(&["done", "1"]);
    assert_eq!(sb.run(&["start", "1"]).status.code(), Some(1));
}

#[test]
fn edit_round_trips_front_matter_through_scripted_editor() {
    let sb = Sandbox::new();
    sb.run(&["add", "Original title !1"]);
    let script = sb.root.join("bin").join("fake-editor");
    fs::write(
        &script,
        "#!/bin/sh\nsed -e 's/^title: .*/title: Edited title/' -e 's/^priority: .*/priority: high/' \"$1\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\nprintf 'Body from editor\\n' >> \"$1\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = sb
        .cmd(&["edit", "1", "--json"])
        .env("EDITOR", &script)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["changed"], true);
    assert_eq!(v["task"]["title"], "Edited title");
    assert_eq!(
        sb.sql_string("SELECT title FROM tasks WHERE short_id = 1"),
        "Edited title"
    );
    assert_eq!(
        sb.sql_i64("SELECT priority FROM tasks WHERE short_id = 1"),
        3
    );
    assert!(
        sb.sql_string("SELECT description FROM tasks WHERE short_id = 1")
            .contains("Body from editor")
    );
    // A no-op editor reports no changes.
    let out = sb
        .cmd(&["edit", "1"])
        .env("EDITOR", "true")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("No changes"));
}

#[test]
fn edit_preserves_date_only_and_timed_due_through_front_matter() {
    let sb = Sandbox::new();
    sb.run(&["add", "Write report #work today !2"]);
    sb.run(&["add", "Call bank tomorrow 15:00"]);
    let before_due_1 = sb.sql_string("SELECT due_at FROM tasks WHERE short_id = 1");
    let before_due_2 = sb.sql_string("SELECT due_at FROM tasks WHERE short_id = 2");
    assert_eq!(
        sb.sql_i64("SELECT due_has_time FROM tasks WHERE short_id = 1"),
        0
    );
    assert_eq!(
        sb.sql_i64("SELECT due_has_time FROM tasks WHERE short_id = 2"),
        1
    );
    let script = sb.root.join("bin").join("title-editor");
    fs::write(
        &script,
        "#!/bin/sh\nsed -e 's/^title: \\(.*\\)/title: \\1 (edited)/' -e 's/^priority: .*/priority: high/' \"$1\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for id in ["1", "2"] {
        let out = sb
            .cmd(&["edit", id, "--json"])
            .env("EDITOR", &script)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    assert_eq!(
        sb.sql_string("SELECT title FROM tasks WHERE short_id = 1"),
        "Write report (edited)"
    );
    assert_eq!(
        sb.sql_i64("SELECT due_has_time FROM tasks WHERE short_id = 1"),
        0
    );
    assert_eq!(
        sb.sql_string("SELECT due_at FROM tasks WHERE short_id = 1"),
        before_due_1
    );
    assert_eq!(
        sb.sql_i64("SELECT due_has_time FROM tasks WHERE short_id = 2"),
        1
    );
    assert_eq!(
        sb.sql_string("SELECT due_at FROM tasks WHERE short_id = 2"),
        before_due_2
    );
    let (_, v) = sb.json(&["ls"]);
    let s = v.to_string();
    assert!(!s.contains("\"overdue\":true"), "{s}");
}

#[test]
fn cal_and_summary_template_mode() {
    let sb = Sandbox::new();
    sb.run(&["add", "Block focus today 14:00-15:00"]);
    sb.run(&["add", "Wrap up"]);
    sb.run(&["done", "2"]);
    let (code, v) = sb.json(&["cal"]);
    assert_eq!(code, 0);
    let items = v["days"][0]["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|i| i["kind"] == "task" && i["title"] == "Block focus"),
        "{v}"
    );
    let (code, v) = sb.json(&["cal", "--week"]);
    assert_eq!(code, 0);
    assert_eq!(v["days"].as_array().unwrap().len(), 7);

    let (code, v) = sb.json(&["summary", "--no-ai"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "template");
    assert_eq!(v["period"], "daily");
    assert!(v["text"].as_str().unwrap().contains("#2 Wrap up"));
    // Weekly adds "Slipped": completed, slipped, by workspace, in progress.
    for (flag, n) in [("--weekly", 4), ("--standup", 3)] {
        let (code, v) = sb.json(&["summary", flag, "--no-ai"]);
        assert_eq!(code, 0, "{flag}");
        assert_eq!(v["sections"].as_array().unwrap().len(), n);
    }
    let (code, v) = sb.json(&["summary", "--ai"]);
    assert_eq!(code, 1);
    assert!(v["error"]["hint"].as_str().unwrap().contains("--no-ai"));
    assert_eq!(
        sb.run(&["summary", "--daily", "--weekly"]).status.code(),
        Some(1)
    );

    let clip = sb.root.join("clip.txt");
    let out = sb
        .cmd(&["summary", "--no-ai", "--copy"])
        .env("MUSTER_COPY_COMMAND", format!("tee {}", clip.display()))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        fs::read_to_string(&clip)
            .unwrap()
            .starts_with("Daily summary")
    );
}

#[test]
fn completions_print_and_install_conflict_aware() {
    let sb = Sandbox::new();
    let out = sb.run(&["completions", "zsh"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("#compdef muster"));
    assert!(!sb.zshrc().exists(), "printing never writes rc");

    let (code, v) = sb.json(&["completions", "zsh", "--install"]);
    assert_eq!(code, 0);
    assert_eq!(v["status"], "installed");
    let rc = fs::read_to_string(sb.zshrc()).unwrap();
    assert!(rc.contains("alias mr=muster"));
    assert!(rc.contains("source <(muster completions zsh)"));
    let (_, v) = sb.json(&["completions", "zsh", "--install"]);
    assert_eq!(v["status"], "already_installed");
    assert_eq!(
        fs::read_to_string(sb.zshrc())
            .unwrap()
            .matches("muster shell setup >>>")
            .count(),
        1
    );

    // `mr` taken by another binary: completions only, alias never added.
    let sb2 = Sandbox::new();
    let mr = sb2.root.join("bin").join("mr");
    fs::write(&mr, "#!/bin/sh\necho myrepos\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&mr, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = sb2.run(&["completions", "bash", "--install"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("alias mst=muster"));
    let bashrc = fs::read_to_string(sb2.home().join(".bashrc")).unwrap();
    assert!(!bashrc.contains("alias mr"), "{bashrc}");
    assert!(fs::read_to_string(&mr).unwrap().contains("myrepos"));

    // `mr` defined as a shell function in the rc: treated as taken, never shadowed by an alias.
    let sb3 = Sandbox::new();
    fs::create_dir_all(sb3.zshrc().parent().unwrap()).unwrap();
    let func = "mr() { myrepos \"$@\"; }\n";
    fs::write(sb3.zshrc(), func).unwrap();
    let (code, v) = sb3.json(&["completions", "zsh", "--install"]);
    assert_eq!(code, 0);
    assert_eq!(v["mr_taken"], true, "{v}");
    let rc = fs::read_to_string(sb3.zshrc()).unwrap();
    assert!(rc.starts_with(func));
    assert!(!rc.contains("alias mr"), "{rc}");
    assert!(!rc.contains("compdef mr=muster"), "{rc}");
}

#[test]
fn doctor_is_read_only_and_redacts_secrets() {
    let sb = Sandbox::new();
    // Fresh sandbox: doctor creates nothing.
    let out = sb.run(&["doctor"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!sb.config_dir().exists());
    assert!(!sb.data_dir().exists());
    assert!(!sb.root.join("state").join("muster").exists());

    sb.run(&["add", "Seed task"]);
    let before = tree_fingerprint(&sb.root);
    let fake = "sk-test-FAKE-0123456789abcdef";
    let out = sb
        .cmd(&["doctor"])
        .env("OPENAI_API_KEY", fake)
        .env("GH_TOKEN", "ghp_FAKEFAKEFAKE")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(
        !text.contains(fake) && !text.contains("ghp_FAKE"),
        "secret leaked"
    );
    assert!(text.contains("OPENAI_API_KEY") && text.contains("[REDACTED]"));
    assert!(text.contains("journal_mode") && text.contains("wal"));
    assert!(text.contains("migrations") && text.contains("(latest)"));
    let out = sb
        .cmd(&["doctor", "--json"])
        .env("ANTHROPIC_API_KEY", fake)
        .output()
        .unwrap();
    let raw = stdout(&out);
    assert!(!raw.contains(fake));
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["read_only"], true);
    assert_eq!(v["summary"]["fail"], 0);
    let checks = v["checks"].as_array().unwrap();
    for name in [
        "config.toml",
        "muster.db",
        "journal_mode",
        "migrations",
        "mr alias",
        "completions",
        "secret store",
        "ANTHROPIC_API_KEY",
    ] {
        assert!(
            checks.iter().any(|c| c["name"] == name),
            "missing check {name}"
        );
    }
    assert_eq!(before, tree_fingerprint(&sb.root), "doctor modified files");
}

#[test]
fn doctor_reports_invalid_config_with_exit_1() {
    let sb = Sandbox::new();
    fs::create_dir_all(sb.config_dir()).unwrap();
    fs::write(
        sb.config_dir().join("config.toml"),
        "[ui]\nanimations = nope\n",
    )
    .unwrap();
    let (code, v) = sb.json(&["doctor"]);
    assert_eq!(code, 1);
    assert_eq!(v["summary"]["fail"], 1);
}

#[test]
fn init_headless_idempotent_and_force_backup() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&["init", "--defaults"]);
    assert_eq!(code, 0);
    assert_eq!(v["mode"], "headless");
    assert_eq!(v["created"].as_array().unwrap().len(), 3);
    assert_eq!(v["db_created"], true);
    assert!(
        v["shell_directives"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l.as_str().unwrap().contains("alias mr=muster"))
    );
    assert!(!sb.zshrc().exists(), "headless init never edits rc");
    sb.run(&["add", "Keep me"]);

    fs::write(
        sb.config_dir().join("config.toml"),
        "[ui]\ntheme = \"nord\"\n",
    )
    .unwrap();
    // Non-TTY `init` without --defaults is headless too; re-runs keep everything.
    let (code, v) = sb.json(&["init"]);
    assert_eq!(code, 0);
    assert_eq!(v["created"].as_array().unwrap().len(), 0);
    assert_eq!(v["kept"].as_array().unwrap().len(), 3);
    assert!(!sb.config_dir().join("config.toml.bak").exists());
    assert!(
        fs::read_to_string(sb.config_dir().join("config.toml"))
            .unwrap()
            .contains("nord")
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tasks"),
        1,
        "db never dropped"
    );

    let (code, v) = sb.json(&["init", "--defaults", "--force", "--no-shell"]);
    assert_eq!(code, 0);
    assert_eq!(v["backed_up"].as_array().unwrap().len(), 3);
    // Rewritten files are not reported as created.
    assert_eq!(v["rewritten"].as_array().unwrap().len(), 3);
    assert_eq!(v["created"].as_array().unwrap().len(), 0);
    assert_eq!(v["shell_directives"].as_array().unwrap().len(), 0);
    assert!(
        fs::read_to_string(sb.config_dir().join("config.toml.bak"))
            .unwrap()
            .contains("nord")
    );
    assert!(
        fs::read_to_string(sb.config_dir().join("config.toml"))
            .unwrap()
            .contains("dusk")
    );
    assert_eq!(
        sb.sql_i64("SELECT count(*) FROM tasks"),
        1,
        "db kept with --force"
    );
}

#[test]
fn malformed_args_and_help_exit_codes() {
    let sb = Sandbox::new();
    let out = sb.run(&["frobnicate"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("Usage"));
    let (code, v) = sb.json(&["done"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
    assert!(v["error"]["hint"].as_str().unwrap().contains("Usage"));
    assert_eq!(sb.run(&["--help"]).status.code(), Some(0));
    assert_eq!(sb.run(&["add", "--help"]).status.code(), Some(0));
    assert_eq!(sb.run(&["--version"]).status.code(), Some(0));
    let (code, v) = sb.json(&["daemon"]);
    assert_eq!(code, 0, "daemon defaults to status");
    assert_eq!(v["running"], false);
    // `plan --ai` is real: with nothing to plan it never calls AI.
    let (code, v) = sb.json(&["plan", "--ai"]);
    assert_eq!(code, 0);
    assert_eq!(v["nothing_to_plan"], true);
    // `auth linear` is real: with no key on stdin it is a user error asking
    // for one, never "not available" (full flow in tests/linear_cli.rs).
    let (code, v) = sb.json(&["auth", "linear"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["kind"], "user_error");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no API key")
    );
    let (code, _) = sb.json(&["add", "x", "--ai"]);
    assert_eq!(code, 1);
}

#[test]
fn launch_dry_run_uses_config_or_builtin_defaults() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&["launch", "--dry-run"]);
    assert_eq!(code, 0);
    assert_eq!(v["terminal"], "Terminal");
    assert_eq!(v["dry_run"], true);
    fs::create_dir_all(sb.config_dir()).unwrap();
    fs::write(
        sb.config_dir().join("config.toml"),
        "[launch]\nterminal_app = \"Ghostty\"\n",
    )
    .unwrap();
    let (_, v) = sb.json(&["launch", "--dry-run"]);
    assert_eq!(v["terminal"], "Ghostty");
    assert_eq!(v["command"][2], "Ghostty");
    assert!(
        !sb.db().exists(),
        "launch must not bootstrap (the TUI decides on the wizard)"
    );
}

/// `muster doctor` warns about config that parses but is not in force: Google endpoint
/// overrides a release build ignores, two Google accounts binding one workspace, routing to
/// a workspace the database lacks, and unknown `home.toml` widget keys. Read-only as ever.
#[test]
fn doctor_warns_about_config_that_is_not_in_force() {
    let sb = Sandbox::new();
    sb.run(&["add", "Seed task"]);
    fs::write(
        sb.config_dir().join("config.toml"),
        "[integrations.google.accounts.alpha]\n\
         base_url = \"http://127.0.0.1:9\"\n\
         [integrations.google.accounts.beta]\n\
         [integrations.github.accounts.work]\n\
         default_workspace = \"acme\"\n",
    )
    .unwrap();
    fs::write(
        sb.config_dir().join("home.toml"),
        "[[page]]\nname = \"Home\"\n[[page.widget]]\ntype = \"brief\"\nx = 7\nw = 4\nh = 3\n",
    )
    .unwrap();
    let before = tree_fingerprint(&sb.root);
    let (code, v) = sb.json(&["doctor"]);
    assert_eq!(code, 0, "{v}");
    let checks = v["checks"].as_array().unwrap();
    let warn = |name: &str, needle: &str| {
        checks.iter().any(|c| {
            c["status"] == "warn"
                && c["name"] == name
                && c["detail"].as_str().unwrap_or_default().contains(needle)
        })
    };
    assert!(
        warn("github/work", "workspace `acme`, which does not exist"),
        "{v}"
    );
    assert!(
        warn(
            "google/alpha",
            "also binds workspace `personal` (google/beta)"
        ),
        "{v}"
    );
    assert!(warn("google/beta", "(google/alpha)"), "{v}");
    assert_eq!(
        warn("google/alpha", "`base_url` is a development override"),
        !muster_sync::config_check::DEV_OVERRIDES_HONOURED,
        "{v}"
    );
    assert!(warn("home.toml keys", "page[0].widget[0].x"), "{v}");
    assert_eq!(before, tree_fingerprint(&sb.root), "doctor modified files");
}

#[test]
fn ls_emits_hint_when_missing_colon_in_filter_operator() {
    let sb = Sandbox::new();
    let out = sb.run(&["ls", "due<2026-12-25"]);
    assert_eq!(out.status.code(), Some(0));
    let err = stderr(&out);
    assert!(
        err.contains("due:<2026-12-25"),
        "expected hint pointing to due:<2026-12-25>, got stderr: {err:?}"
    );
}
