//! Ticket 28 P-120: `run_tui` starts the tty hang-up watcher. The real `muster` TUI runs in a
//! pty under `script(1)` with `SIGHUP` ignored (as when the kernel signals only another session
//! leader, e.g. under GNU screen). Killing `script` hangs the pty up; the TUI must log
//! "terminal hung up; exiting" and exit on its own.
//!
//! `#[ignore]`d: it needs `script` and a pty. CI runs it in its own step
//! (`.github/workflows/ci.yml`, "TTY hang-up exit (pty)"); locally:
//! `cargo test -p muster-cli --test p120_tty_hangup -- --ignored`.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn kill9(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stderr(Stdio::null())
        .status();
}

fn sandboxed(cmd: &mut Command, root: &Path) {
    cmd.env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("TZ", "UTC")
        .env("TERM", "xterm-256color")
        .env("PATH", "/usr/bin:/bin")
        .env("MUSTER_SECRET_STORE", "memory")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost");
}

fn log_text(root: &Path) -> String {
    let dir = root.join("state/muster/logs");
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with("muster.log"))
                .filter_map(|e| fs::read_to_string(e.path()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
#[ignore = "spawns script(1) with a pty; run explicitly"]
fn p120_tui_exits_and_logs_when_its_terminal_hangs_up() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for d in ["home", "config", "data", "state"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let muster = env!("CARGO_BIN_EXE_muster");
    // Config and database first, so the TUI starts without the first-run wizard.
    let mut init = Command::new(muster);
    init.args(["init", "--defaults", "--no-shell"]);
    sandboxed(&mut init, root);
    let out = init.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = root.join("config/muster/config.toml");
    let mut text = fs::read_to_string(&cfg).unwrap();
    text.push_str("\n[notifications]\nenabled = false\n");
    fs::write(&cfg, text).unwrap();

    // `trap '' HUP` is inherited through exec: only the watcher can end the TUI.
    let inner = format!("trap '' HUP; echo MUSTER_PID=$$; exec '{muster}'");
    let mut script = Command::new("script");
    if cfg!(target_os = "macos") {
        script.args(["-q", "/dev/null", "sh", "-c", &inner]);
    } else {
        script.args(["-qec", &inner, "/dev/null"]);
    }
    sandboxed(&mut script, root);
    let mut script = script
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Play the terminal: report the pid line and answer every cursor-position query
    // (`ESC [ 6 n`) so the TUI can enter its screen; keep draining the pty output.
    let mut out = script.stdout.take().unwrap();
    let mut input = script.stdin.take().unwrap();
    let (pid_tx, pid_rx) = std::sync::mpsc::channel();
    let pump = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let mut seen: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        let mut answered = 0usize;
        let mut sent_pid = false;
        loop {
            let n = match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            seen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&seen).into_owned();
            if !sent_pid
                && let Some(rest) = text.split("MUSTER_PID=").nth(1)
                && let Some(num) = rest.split(['\r', '\n']).next()
                && rest.contains('\n')
            {
                sent_pid = true;
                let _ = pid_tx.send(num.trim().parse::<u32>().ok());
            }
            let queries = text.matches("\u{1b}[6n").count();
            while answered < queries {
                answered += 1;
                let _ = input.write_all(b"\x1b[1;1R");
                let _ = input.flush();
            }
        }
    });
    let pid = pid_rx
        .recv_timeout(Duration::from_secs(10))
        .ok()
        .flatten()
        .expect("muster pid from the pty");
    struct Kill(u32);
    impl Drop for Kill {
        fn drop(&mut self) {
            kill9(self.0);
        }
    }
    let _guard = Kill(pid);
    // Let the TUI start (alternate screen up, watcher running).
    std::thread::sleep(Duration::from_secs(3));
    assert!(alive(pid), "the TUI is running");

    // Hang up: kill `script`, which closes the pty master.
    kill9(script.id());
    let _ = script.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !alive(pid),
        "the TUI kept running after its terminal hung up"
    );
    let log = log_text(root);
    assert!(log.contains("terminal hung up; exiting"), "log: {log}");
    let _ = pump.join();
}
