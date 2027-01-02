//! An update replaces the program, not the daemon that runs: `muster daemon status` and
//! `muster doctor` say so when the two have different versions.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

use serde_json::{Value, json};
use tempfile::TempDir;

const OWN: &str = env!("CARGO_PKG_VERSION");

struct Sandbox(TempDir);

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        for dir in ["home", "config", "data", "state/muster", "agents"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        Self(tmp)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Answers every `status` request like a daemon of this version would.
    fn daemon(&self, version: Option<&str>) {
        let listener = UnixListener::bind(self.path("state/muster/muster.sock")).unwrap();
        let mut status = json!({
            "running": true, "pid": 4242, "uptime_secs": 5, "subscribers": 0,
            "lease": { "held": true, "holder": "daemon pid 4242" },
            "integrations": { "configured": 0, "message": "no integrations configured" },
            "jobs": {},
        });
        if let Some(version) = version {
            status["version"] = json!(version);
        }
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["cmd"], "status");
                let reply = json!({ "type": "response", "id": request["id"], "ok": true,
                                    "cmd": "status", "data": status });
                let _ = writeln!(stream, "{reply}");
            }
        });
    }

    /// The output of a command that must succeed.
    fn run(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("MUSTER_LAUNCH_AGENTS_DIR", self.path("agents"))
            .env("MUSTER_LAUNCHCTL", "/usr/bin/false")
            .env("MUSTER_SECRET_STORE", "memory")
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{args:?}: {text}");
        text
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }

    /// Status and detail of the daemon in `muster doctor`.
    fn doctor(&self) -> (String, String) {
        let report = self.json(&["doctor", "--json"]);
        let checks = report["checks"].as_array().unwrap();
        let of_daemon = |c: &&Value| c["group"] == "daemon" && c["name"] == "daemon";
        let check = checks.iter().find(of_daemon).unwrap();
        let text = |key: &str| check[key].as_str().unwrap().to_owned();
        (text("status"), text("detail"))
    }
}

/// What the two commands say beside a daemon of this version, after the two version numbers.
fn advice(version: Option<&str>, installed: bool) -> String {
    let sb = Sandbox::new();
    sb.daemon(version);
    if installed {
        fs::write(sb.path("agents/dev.muster.daemon.plist"), "").unwrap();
    }
    let human = sb.run(&["daemon", "status"]);
    let warning = human.lines().find(|l| l.contains("warning")).unwrap();
    let (status, detail) = sb.doctor();
    assert_eq!(status, "warn", "{detail}");
    let daemon = version.unwrap_or("?");
    let versions = format!("the daemon is v{daemon}, this program v{OWN}: ");
    let [(_, advice), (_, in_doctor)] = [warning, &detail].map(|text| {
        let parts = text.split_once(&versions);
        parts.unwrap_or_else(|| panic!("{versions} is not in: {text}"))
    });
    assert_eq!(advice, in_doctor);
    // A script compares the two itself.
    let json = sb.json(&["daemon", "status", "--json"]);
    assert_eq!(json["version"].as_str(), version);
    assert_eq!(json["program_version"], OWN);
    advice.to_owned()
}

#[test]
fn an_older_daemon_is_a_warning_with_the_two_commands() {
    for (installed, start) in [(true, "install"), (false, "start")] {
        assert_eq!(
            advice(Some("0.0.9"), installed),
            format!("run `muster daemon stop`, then `muster daemon {start}`")
        );
    }
}

#[test]
fn a_newer_daemon_is_not_to_be_replaced_with_this_program() {
    for installed in [true, false] {
        let text = advice(Some("999.0.0"), installed);
        assert!(text.contains("this program is older"), "{text}");
        assert!(text.contains("`which -a muster`"), "{text}");
        assert!(!text.contains("muster daemon"), "{text}");
    }
}

#[test]
fn a_version_that_cannot_be_compared_gets_no_advice_to_replace_anything() {
    for version in [None, Some("next"), Some("999.0.0-beta.1")] {
        let text = advice(version, true);
        assert!(text.contains("cannot tell which one is newer"), "{text}");
        assert!(text.contains("`which -a muster`"), "{text}");
        assert!(!text.contains("muster daemon"), "{text}");
    }
}

#[test]
fn the_same_version_or_no_daemon_is_no_warning() {
    let sb = Sandbox::new();
    let human = sb.run(&["daemon", "status"]);
    assert!(!human.contains("warning"), "{human}");
    assert_eq!(sb.doctor().0, "info");

    sb.daemon(Some(OWN));
    let human = sb.run(&["daemon", "status"]);
    assert!(human.contains("running (pid 4242"), "{human}");
    assert!(!human.contains("warning"), "{human}");
    let (status, detail) = sb.doctor();
    assert_eq!(status, "ok", "{detail}");
    assert!(!detail.contains("muster daemon"), "{detail}");
}
