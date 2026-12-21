//! Headless scripted E2E of the v1 golden path, offline and with no AI key.
//!
//! bootstrap (`muster init --defaults`) -> quick-add (TUI `a`) -> triage (Inbox `T`) -> plan
//! (Today `P`, `enter`) -> focus timer (`f`, `s`) -> complete (`x`) -> undo (`u`) ->
//! `muster summary --json`.
//!
//! The CLI steps run the real `muster` binary against sandboxed XDG dirs and HOME with a
//! cleared environment (no AI key variables; proxies point at the discard port, so any network
//! attempt fails fast). The TUI steps drive `Model::update` with a real `DbWorker` on the same
//! SQLite file, executing each database effect synchronously; the effects the runtime would
//! perform outside SQLite (notifications, URLs, AI, shell) are asserted absent. Persisted
//! effects are checked in SQLite after every step.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::MusterConfig;
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, Screen,
};
use serde_json::Value;
use tempfile::TempDir;

/// Monday 2027-01-04 08:00 UTC: the TUI's pinned clock (the planner plans this day; the
/// Personal workspace's default hours put the block in the evening).
const PLAN_DAY_8AM: i64 = 1_799_049_600;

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
        self.root.join("data/muster/muster.db")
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
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{all:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}: {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

/// Effects the headless run may produce: database requests and UI-only motion / clipboard.
/// Anything that would leave the process (AI, URLs, notifications, shell) fails the run.
fn assert_local(cmds: &[EffectCmd]) {
    for c in cmds {
        assert!(
            !matches!(
                c,
                EffectCmd::Ai(_)
                    | EffectCmd::OpenUrl(_)
                    | EffectCmd::Notify(_)
                    | EffectCmd::RunShellShortcut { .. }
                    | EffectCmd::RunMacShortcut(_)
                    | EffectCmd::OpenExternalEditor(_)
            ),
            "unexpected external effect: {c:?}"
        );
    }
}

fn drain(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd], now: Instant) {
    assert_local(cmds);
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            let resp = db
                .recv_timeout(Duration::from_secs(5))
                .expect("db response");
            let follow = model.update(Message::Db(resp), now);
            drain(model, db, &follow, now);
        }
    }
}

fn send(model: &mut Model, db: &DbWorker, ev: KeyEvent) -> Vec<EffectCmd> {
    let now = Instant::now();
    let cmds = model.update(Message::Key(ev), now);
    drain(model, db, &cmds, now);
    cmds
}

fn type_str(model: &mut Model, db: &DbWorker, text: &str) {
    for ch in text.chars() {
        send(model, db, key(ch));
    }
}

fn sql<T: rusqlite::types::FromSql>(db: &Path, q: &str) -> T {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row(q, [], |r| r.get(0)).unwrap()
}

fn status_of(db: &Path, title: &str) -> String {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row(
        "SELECT status FROM tasks WHERE title = ?1 AND deleted_at IS NULL",
        [title],
        |r| r.get(0),
    )
    .unwrap()
}

/// Item texts of the summary's "Done today" section.
fn done_today(summary: &Value) -> Vec<String> {
    summary["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["title"] == "Done today")
        .expect("Done today section")["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            i.as_str()
                .map(str::to_owned)
                .or_else(|| i["title"].as_str().map(str::to_owned))
                .unwrap_or_else(|| i.to_string())
        })
        .collect()
}

fn select(model: &mut Model, title: &str) {
    let idx = model
        .ordered_visible_tasks()
        .iter()
        .position(|t| t.title == title)
        .unwrap_or_else(|| panic!("{title} visible"));
    model.selected_index = idx;
}

#[test]
fn golden_path_offline_without_an_ai_key() {
    let sb = Sandbox::new();

    // 1. Bootstrap: headless first run creates the DB, Personal workspace and configs.
    let init = sb.json(&["init", "--defaults"]);
    assert!(sb.db().exists(), "{init}");
    assert!(sb.root.join("config/muster/config.toml").exists());
    // Keep the headless TUI from posting desktop notifications.
    let cfg_path = sb.root.join("config/muster/config.toml");
    let mut cfg_text = fs::read_to_string(&cfg_path).unwrap();
    cfg_text.push_str("\n[notifications]\nenabled = false\n");
    fs::write(&cfg_path, cfg_text).unwrap();
    assert_eq!(
        sql::<i64>(
            &sb.db(),
            "SELECT COUNT(*) FROM tasks WHERE deleted_at IS NULL"
        ),
        0
    );

    // The TUI over the same database, clock pinned to Monday 08:00 UTC. No step may emit an
    // AI request (`assert_local`), whatever the test process environment holds.
    let config = MusterConfig::default();
    let mut model = Model::new(config, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(Timestamp::from_second(PLAN_DAY_8AM).unwrap());
    model.calendar.tz = TimeZone::UTC;
    let db = DbWorker::spawn_path(sb.db()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    model.update(Message::Db(resp), Instant::now());
    model.last_rollover_date = Some(model.today_date());

    // 2. Quick-add from Inbox: `a`, type, enter. The capture lands in the inbox.
    send(&mut model, &db, key('3'));
    assert_eq!(model.screen, Screen::Inbox);
    send(&mut model, &db, key('a'));
    assert!(matches!(model.overlay, Overlay::QuickAdd(_)));
    type_str(&mut model, &db, "Draft the release notes ~45m");
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(matches!(model.overlay, Overlay::None));
    let title = "Draft the release notes";
    assert_eq!(status_of(&sb.db(), title), "inbox");
    assert_eq!(
        sql::<i64>(
            &sb.db(),
            "SELECT estimate_min FROM tasks WHERE title = 'Draft the release notes'"
        ),
        45
    );

    // 3. Triage: `T`, then `n` makes it a Next action (persisted); inbox zero.
    send(&mut model, &db, key('T'));
    assert!(model.triage_active());
    assert_eq!(model.triage_current().unwrap().title, title);
    send(&mut model, &db, key('n'));
    assert_eq!(status_of(&sb.db(), title), "next");
    assert_eq!(model.inbox_count(), 0);
    send(&mut model, &db, code(KeyCode::Esc));

    // 4. Plan: Today `P` proposes a block for it; `enter` writes it.
    send(&mut model, &db, key('2'));
    assert_eq!(model.screen, Screen::Today);
    send(&mut model, &db, key('P'));
    let blocks: Vec<String> = model
        .planner
        .proposal
        .as_ref()
        .expect("proposal mode")
        .proposal
        .blocks
        .iter()
        .map(|b| b.title.clone())
        .collect();
    assert_eq!(blocks, vec![title.to_owned()]);
    send(&mut model, &db, code(KeyCode::Enter));
    assert!(model.planner.proposal.is_none());
    let start: String = sql(
        &sb.db(),
        "SELECT start_at FROM tasks WHERE title = 'Draft the release notes'",
    );
    assert!(
        start.starts_with("2027-01-04T"),
        "planned on the day: {start}"
    );

    // 5. Focus timer: `f` starts a session (running entry in SQLite), `s` stops and logs it.
    send(&mut model, &db, key('4'));
    select(&mut model, title);
    send(&mut model, &db, key('f'));
    assert!(model.time.focus_mode);
    assert_eq!(
        sql::<i64>(
            &sb.db(),
            "SELECT COUNT(*) FROM time_entries WHERE end_at IS NULL"
        ),
        1
    );
    send(&mut model, &db, key('s'));
    assert!(model.time.focus_session.is_none());
    assert_eq!(
        sql::<i64>(
            &sb.db(),
            "SELECT COUNT(*) FROM time_entries WHERE end_at IS NULL"
        ),
        0
    );
    // B25: sub-minute (< 60s) focus segments are dropped rather than logging a 0m row.
    assert_eq!(
        sql::<i64>(
            &sb.db(),
            "SELECT COUNT(*) FROM time_entries WHERE source = 'focus'"
        ),
        0
    );

    // 6. Complete (`x`), then undo (`u`): done, then back to next, both persisted.
    send(&mut model, &db, key('4'));
    select(&mut model, title);
    send(&mut model, &db, key('x'));
    assert_eq!(status_of(&sb.db(), title), "done");
    // The CLI summary sees the completion (written by the TUI's worker)...
    let summary = sb.json(&["summary"]);
    assert_eq!(
        done_today(&summary),
        vec![format!("#1 {title}")],
        "{summary:#}"
    );
    send(&mut model, &db, key('u'));
    assert_eq!(status_of(&sb.db(), title), "next");
    db.send(DbRequest::Shutdown);

    // 7. ...and, after the undo, `muster summary --json`: the template (no AI key, nothing
    // sent) with nothing done today.
    let summary = sb.json(&["summary"]);
    assert_eq!(summary["mode"], "template", "{summary:#}");
    assert_eq!(summary["fallback"], "not_configured");
    assert_eq!(summary["period"], "daily");
    assert!(summary["usage"].is_null());
    assert!(done_today(&summary).is_empty(), "{summary:#}");
    assert!(summary["text"].as_str().unwrap().contains("Done today"));
    // Nothing reached an AI provider: no usage, no cached summary.
    assert_eq!(sql::<i64>(&sb.db(), "SELECT COUNT(*) FROM ai_usage"), 0);
    // The CLI agrees with the TUI's final state.
    let ls = sb.json(&["ls", "status:next"]);
    assert!(ls.to_string().contains(title), "{ls:#}");
}
