//! Ticket 15 CLI tests: `muster daemon` as a real process in sandboxed XDG dirs (V2/V3-style).
//!
//! The daemon only ever sees a feeds.toml with no remote sources (or a 127.0.0.1 fixture), a
//! fake `launchctl` script, and a temp LaunchAgents dir: no network, no real launchd.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use muster_daemon::ipc::{Client, EventKind};
use serde_json::Value;
use tempfile::TempDir;

const NO_REMOTE_FEEDS: &str =
    "aggregators = []\noss_news = []\n\n[github_trending]\nenabled = false\n";

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state", "agents"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("config/muster/feeds.toml"), NO_REMOTE_FEEDS).unwrap();
        // Fake launchctl: records its arguments, always succeeds.
        let fake = root.join("fake-launchctl");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n",
                root.join("launchctl.log").display()
            ),
        )
        .unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
        Self { _tmp: tmp, root }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state/muster")
    }
    fn sock(&self) -> PathBuf {
        self.state().join("muster.sock")
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_muster"));
        c.args(args);
        self.sandbox_env(c)
    }

    /// Sandboxed environment for `c` (no inherited variables).
    fn sandbox_env(&self, mut c: Command) -> Command {
        c.env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("MUSTER_LAUNCH_AGENTS_DIR", self.root.join("agents"))
            .env("MUSTER_LAUNCHCTL", self.root.join("fake-launchctl"))
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
            // P-128: a daemon started by a test exits when its parent (this harness) dies,
            // also when the harness is SIGKILLed and the kill-on-drop guard cannot run.
            .env("MUSTER_EXIT_WITH_PARENT", "1");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let v = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().unwrap(), v)
    }

    fn start_daemon(&self) -> Daemon {
        let child = Daemon(
            self.cmd(&["daemon", "start"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        assert!(
            wait_for(|| self.sock().exists(), Duration::from_secs(10)),
            "daemon socket did not appear"
        );
        child
    }
}

/// A `muster daemon start` child that is always stopped when the test ends, also when an
/// assertion fails first (ticket 28 review R2-3): `std::process::Child` does not kill on drop, so
/// a failed test used to leave the daemon running against its deleted temp dir. Declared after
/// its [`Sandbox`], it drops (and is killed) before the temp dir is removed.
struct Daemon(Child);

impl std::ops::Deref for Daemon {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Daemon {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait_for(mut f: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    f()
}

fn signal(child: &Child, sig: &str) {
    let ok = Command::new("kill")
        .arg(format!("-{sig}"))
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

fn wait_exit(child: &mut Child) -> (i32, String, String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut out = String::new();
            let mut err = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut out)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            return (status.code().unwrap_or(-1), out, err);
        }
        assert!(Instant::now() < deadline, "daemon did not exit");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn assert_cleaned_up(sb: &Sandbox) {
    assert!(!sb.sock().exists(), "muster.sock removed");
    assert!(
        !sb.state().join("daemon.lock").exists(),
        "daemon.lock removed"
    );
    let (_, status) = sb.json(&["daemon", "status"]);
    assert_eq!(status["running"], false);
    assert_eq!(status["lease"]["held"], false);
}

fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Ticket 28 P-128: a daemon started with `MUSTER_EXIT_WITH_PARENT=1` shuts down cleanly when
/// its parent is SIGKILLed (the test-harness case, where no drop guard can run). The parent here
/// is a `sh` that starts the daemon in the background; the test kills it with `-KILL`.
#[test]
fn p128_daemon_exits_when_its_sigkilled_parent_dies() {
    let sb = Sandbox::new();
    let mut sh = Command::new("/bin/sh");
    sh.args([
        "-c",
        &format!(
            "'{}' daemon start >/dev/null 2>&1 & echo $!; wait",
            env!("CARGO_BIN_EXE_muster")
        ),
    ]);
    let mut harness = Daemon(
        sb.sandbox_env(sh)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(harness.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let daemon_pid: u32 = line.trim().parse().unwrap();
    // Whatever happens below, never leave the daemon running.
    struct KillPid(u32);
    impl Drop for KillPid {
        fn drop(&mut self) {
            let _ = Command::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .stderr(Stdio::null())
                .status();
        }
    }
    let _guard = KillPid(daemon_pid);
    assert!(
        wait_for(|| sb.sock().exists(), Duration::from_secs(10)),
        "daemon socket did not appear"
    );
    signal(&harness, "KILL");
    let _ = harness.wait();
    assert!(
        wait_for(|| !pid_alive(daemon_pid), Duration::from_secs(10)),
        "daemon {daemon_pid} outlived its SIGKILLed parent"
    );
    assert_cleaned_up(&sb);
}

#[test]
fn sigterm_drains_and_removes_socket_and_lock_and_second_start_fails() {
    let sb = Sandbox::new();
    let mut child = sb.start_daemon();

    let mode = {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(sb.sock()).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode, 0o600);

    // Second foreground start fails cleanly via daemon.lock.
    let (code, v) = sb.json(&["daemon", "start"]);
    assert_eq!(code, 1);
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("already running"), "{msg}");
    assert!(msg.contains(&format!("daemon pid {}", child.id())), "{msg}");

    // Under launchd (KeepAlive.SuccessfulExit = false) the same situation exits 0 after logging,
    // so launchd does not respawn the agent in a loop; the running daemon keeps serving.
    let out = sb.run(&["daemon", "start", "--launchd"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("already running"), "{err}");
    assert!(err.contains("exiting 0"), "{err}");
    assert!(sb.sock().exists());

    let (code, status) = sb.json(&["daemon", "status"]);
    assert_eq!(code, 0);
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], child.id());
    assert!(wait_for(
        || sb.json(&["daemon", "status"]).1["lease"]["held"] == true,
        Duration::from_secs(5)
    ));
    let (_, status) = sb.json(&["daemon", "status"]);
    assert_eq!(
        status["lease"]["holder"],
        format!("daemon pid {}", child.id())
    );
    assert_eq!(
        status["integrations"]["message"],
        "no integrations configured"
    );

    signal(&child, "TERM");
    let (code, out, err) = wait_exit(&mut child);
    assert_eq!(code, 0, "stdout: {out}\nstderr: {err}");
    assert!(out.contains("muster daemon stopped (SIGTERM)"), "{out}");
    assert!(err.contains("listening on"), "{err}");
    assert_cleaned_up(&sb);
}

#[test]
fn sigint_and_stop_request_shut_down_cleanly() {
    let sb = Sandbox::new();
    let mut child = sb.start_daemon();
    signal(&child, "INT");
    let (code, out, _) = wait_exit(&mut child);
    assert_eq!(code, 0);
    assert!(out.contains("(SIGINT)"), "{out}");
    assert_cleaned_up(&sb);

    let mut child = sb.start_daemon();
    let (code, v) = sb.json(&["daemon", "stop"]);
    assert_eq!(code, 0);
    assert_eq!(v["stopped"], true);
    assert_eq!(v["pid"], child.id());
    let (code, out, _) = wait_exit(&mut child);
    assert_eq!(code, 0);
    assert!(out.contains("(stop request)"), "{out}");
    assert_cleaned_up(&sb);

    // Stopping again is a harmless no-op.
    let (code, v) = sb.json(&["daemon", "stop"]);
    assert_eq!(code, 0);
    assert_eq!(v["running"], false);
}

#[test]
fn stale_socket_after_a_crash_is_reported_and_replaced() {
    let sb = Sandbox::new();
    let mut child = sb.start_daemon();
    signal(&child, "KILL");
    let _ = wait_exit(&mut child);
    assert!(sb.sock().exists(), "SIGKILL leaves the socket behind");

    let (_, status) = sb.json(&["daemon", "status"]);
    assert_eq!(status["running"], false);
    assert_eq!(status["socket_state"], "stale");
    let (_, doctor) = sb.json(&["doctor"]);
    let daemon = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["group"] == "daemon" && c["name"] == "daemon")
        .unwrap()
        .clone();
    assert_eq!(daemon["status"], "warn");
    assert!(daemon["detail"].as_str().unwrap().contains("stale socket"));

    // The kernel released the flock on SIGKILL: a new daemon starts and replaces the socket.
    let mut child = sb.start_daemon();
    assert!(wait_for(
        || sb.json(&["daemon", "status"]).1["running"] == true,
        Duration::from_secs(5)
    ));
    signal(&child, "TERM");
    let (code, _, err) = wait_exit(&mut child);
    assert_eq!(code, 0);
    assert!(err.contains("replaced a stale socket"), "{err}");
    assert_cleaned_up(&sb);
}

#[test]
fn cli_writes_notify_subscribers_and_never_hang_without_a_daemon() {
    let sb = Sandbox::new();
    // No daemon: writes are unaffected and fast.
    let t0 = Instant::now();
    let (code, _) = sb.json(&["add", "no daemon here"]);
    assert_eq!(code, 0);
    assert!(t0.elapsed() < Duration::from_secs(5));
    // A stale socket file (nobody listening) is not an error either.
    fs::create_dir_all(sb.state()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(sb.sock()).unwrap());
    let (code, _) = sb.json(&["add", "stale socket here"]);
    assert_eq!(code, 0);
    fs::remove_file(sb.sock()).unwrap();

    let mut child = sb.start_daemon();
    let mut sub = Client::connect(&sb.sock()).unwrap();
    sub.subscribe(Duration::from_secs(2)).unwrap();
    let (code, _) = sb.json(&["add", "with daemon"]);
    assert_eq!(code, 0);
    let ev = loop {
        let ev = sub
            .next_event(Duration::from_secs(3))
            .unwrap()
            .expect("db_changed");
        if ev.data["source"] == "cli" {
            break ev;
        }
    };
    assert_eq!(ev.event, EventKind::DbChanged);

    let (code, v) = sb.json(&["done", "1"]);
    assert_eq!(code, 0, "{v}");
    let ev = sub.next_event(Duration::from_secs(3)).unwrap().unwrap();
    assert_eq!(ev.event, EventKind::DbChanged);

    // `muster sync` delegates to the daemon (no integrations configured here).
    let (code, v) = sb.json(&["sync"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["via"], "daemon");
    assert_eq!(v["message"], "no integrations configured");
    // `--status` reads persisted health from SQLite and reports the daemon.
    let (code, v) = sb.json(&["sync", "--status"]);
    assert_eq!(code, 0);
    assert_eq!(v["daemon"]["connected"], true);
    assert_eq!(v["accounts"].as_array().unwrap().len(), 0);

    // Unknown source over IPC keeps the not-found exit code.
    let (code, v) = sb.json(&["feed", "refresh", "nope-xyz"]);
    assert_eq!(code, 2, "{v}");

    signal(&child, "TERM");
    assert_eq!(wait_exit(&mut child).0, 0);

    // Without the daemon, `sync` runs inline.
    let (code, v) = sb.json(&["sync"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["via"], "inline");
    assert_eq!(v["integrations"], 0);
}

/// Minimal local RSS server for the delegated refresh test.
fn rss_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Local</title>\
                <item><title>Daemon fetched item</title><link>http://127.0.0.1/daemon-item</link>\
                <pubDate>Mon, 14 Dec 2026 10:00:00 GMT</pubDate></item></channel></rss>";
            let mut s = stream;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    addr
}

#[test]
fn feed_refresh_is_delegated_to_the_daemon() {
    let sb = Sandbox::new();
    let base = rss_server();
    fs::write(
        sb.root.join("config/muster/feeds.toml"),
        format!("{NO_REMOTE_FEEDS}\n[[custom]]\nname = \"Local\"\nurl = \"{base}/feed.xml\"\n"),
    )
    .unwrap();
    let mut child = sb.start_daemon();
    let (code, v) = sb.json(&["feed", "refresh"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["via"], "daemon");
    let (code, list) = sb.json(&["feed"]);
    assert_eq!(code, 0);
    assert!(list.to_string().contains("Daemon fetched item"), "{list}");
    signal(&child, "TERM");
    assert_eq!(wait_exit(&mut child).0, 0);
}

fn lint(path: &Path) {
    if !Path::new("/usr/bin/plutil").exists() {
        return;
    }
    let out = Command::new("/usr/bin/plutil")
        .arg("-lint")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn install_uses_injected_agents_dir_and_fake_launchctl() {
    let sb = Sandbox::new();
    let agents = sb.root.join("agents");
    let (code, v) = sb.json(&["daemon", "install"]);
    assert_eq!(code, 0, "{v}");
    let plist = agents.join("dev.muster.daemon.plist");
    assert!(plist.exists());
    assert!(!agents.join("dev.muster.tui.plist").exists());
    lint(&plist);
    let text = fs::read_to_string(&plist).unwrap();
    assert!(text.contains(
        "<string>daemon</string>\n\t\t<string>start</string>\n\t\t<string>--launchd</string>"
    ));
    assert!(text.contains("<key>ThrottleInterval</key>\n\t<integer>30</integer>"));
    assert!(text.contains(&sb.root.join("state").display().to_string()));
    if cfg!(target_os = "macos") {
        let log = fs::read_to_string(sb.root.join("launchctl.log")).unwrap();
        assert!(log.contains("bootstrap gui/"), "{log}");
        assert!(log.contains("dev.muster.daemon.plist"), "{log}");
    }

    // [launch] autostart_tui adds the login TUI agent.
    fs::write(
        sb.root.join("config/muster/config.toml"),
        "[launch]\nautostart_tui = true\n",
    )
    .unwrap();
    let (code, v) = sb.json(&["daemon", "install", "--no-load"]);
    assert_eq!(code, 0, "{v}");
    let tui = agents.join("dev.muster.tui.plist");
    assert!(tui.exists());
    lint(&tui);
    assert_eq!(v["autostart_tui"], true);

    let (_, status) = sb.json(&["daemon", "status"]);
    assert_eq!(status["launchd"]["installed"], true);

    let (code, v) = sb.json(&["daemon", "uninstall"]);
    assert_eq!(code, 0);
    assert_eq!(v["removed"].as_array().unwrap().len(), 2);
    assert!(!plist.exists() && !tui.exists());
}

#[test]
fn socket_path_too_long_fails_with_a_clear_error() {
    let sb = Sandbox::new();
    let deep = sb.root.join("x".repeat(100));
    fs::create_dir_all(&deep).unwrap();
    let out = sb
        .cmd(&["daemon", "start"])
        .env("XDG_STATE_HOME", &deep)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Unix socket limit"), "{err}");
    // Permanent under launchd: logged, exit 0 (no KeepAlive respawn loop).
    let out = sb
        .cmd(&["daemon", "start", "--launchd"])
        .env("XDG_STATE_HOME", &deep)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("Unix socket limit"), "{err}");
    assert!(err.contains("permanent startup error"), "{err}");
    // Clients fail cleanly too.
    let out = sb
        .cmd(&["daemon", "status"])
        .env("XDG_STATE_HOME", &deep)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn invalid_config_fails_in_foreground_but_does_not_respawn_under_launchd() {
    let sb = Sandbox::new();
    fs::write(
        sb.root.join("config/muster/config.toml"),
        "[daemon]\nsync_minutes = 0\n",
    )
    .unwrap();
    let out = sb.run(&["daemon", "start"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("configuration error"), "{err}");

    let out = sb.run(&["daemon", "start", "--launchd"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("configuration error"), "{err}");
    assert!(err.contains("permanent startup error"), "{err}");
    assert!(!sb.sock().exists());
}

/// Ticket 28 P-49: `muster plan --apply` with nothing to plan writes nothing, so it does not
/// fan a `db_changed{cli}` out to every TUI; a real write still does.
#[test]
fn p49_plan_apply_with_nothing_to_plan_does_not_notify() {
    let sb = Sandbox::new();
    let mut child = sb.start_daemon();
    let mut sub = Client::connect(&sb.sock()).unwrap();
    sub.subscribe(Duration::from_secs(2)).unwrap();
    let (code, v) = sb.json(&["plan", "--apply"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["applied"], false, "{v}");
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        if let Some(ev) = sub.next_event(Duration::from_millis(200)).unwrap() {
            assert_ne!(ev.data["source"], "cli", "spurious db_changed: {ev:?}");
        }
    }
    let (code, _) = sb.json(&["add", "a real write"]);
    assert_eq!(code, 0);
    let got = loop {
        let ev = sub
            .next_event(Duration::from_secs(3))
            .unwrap()
            .expect("db_changed after a real write");
        if ev.data["source"] == "cli" {
            break ev;
        }
    };
    assert_eq!(got.event, EventKind::DbChanged);
    signal(&child, "TERM");
    assert_eq!(wait_exit(&mut child).0, 0);
}
