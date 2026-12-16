//! Optional macOS Focus / Do Not Disturb toggle: runs `<program> run <name>` (the Shortcuts CLI)
//! for the `[focus]` `dnd_on_shortcut` / `dnd_off_shortcut` settings (ticket 10).
//!
//! The child process is spawned synchronously on the calling thread, so it has started before
//! any later quit. A helper thread reaps it, and [`ShortcutRunner::wait_pending`] lets the
//! runtime wait (bounded) for outstanding runs before the process exits (review R1-1).

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Upper bound the TUI waits for pending shortcut runs on exit.
pub const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Spawns shortcut runs and tracks them until they finish.
#[derive(Debug, Default)]
pub struct ShortcutRunner {
    pending: Mutex<Vec<JoinHandle<()>>>,
}

impl ShortcutRunner {
    /// Create an empty runner (usable in a `static`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
        }
    }

    /// Spawn `<program> run <name>` now. Failures are logged and returned, never fatal.
    pub fn run(&self, program: &str, name: &str) -> std::io::Result<()> {
        let mut child = Command::new(program)
            .args(["run", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .inspect_err(|err| {
                tracing::warn!(%err, shortcut = %name, "failed to run macOS shortcut");
            })?;
        let name = name.to_owned();
        let handle = std::thread::Builder::new()
            .name("muster-shortcut".to_owned())
            .spawn(move || match child.wait() {
                Ok(status) if !status.success() => {
                    tracing::warn!(%status, shortcut = %name, "macOS shortcut failed");
                }
                Ok(_) => {}
                Err(err) => tracing::warn!(%err, shortcut = %name, "macOS shortcut wait failed"),
            })?;
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|h| !h.is_finished());
            pending.push(handle);
        }
        Ok(())
    }

    /// Wait up to `timeout` for every pending run to finish. Returns `true` when all finished.
    pub fn wait_pending(&self, timeout: Duration) -> bool {
        let handles = self
            .pending
            .lock()
            .map(|mut p| std::mem::take(&mut *p))
            .unwrap_or_default();
        let deadline = Instant::now() + timeout;
        while !handles.iter().all(JoinHandle::is_finished) {
            if Instant::now() >= deadline {
                tracing::warn!("macOS shortcut still running at exit; not waiting longer");
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for h in handles {
            let _ = h.join();
        }
        true
    }
}

/// Process-wide runner used by the TUI runtime.
pub static RUNNER: ShortcutRunner = ShortcutRunner::new();

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for the Shortcuts CLI: never runs the real `shortcuts`.
    fn fake_program(dir: &std::path::Path, sleep_secs: &str) -> (String, std::path::PathBuf) {
        let log = dir.join("calls.log");
        let script = dir.join("fake-shortcuts.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep {sleep_secs}\nprintf '%s\\n' \"$*\" >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script.display().to_string(), log)
    }

    #[test]
    fn run_completes_before_wait_returns() {
        let dir = tempfile::tempdir().unwrap();
        let (program, log) = fake_program(dir.path(), "0.2");
        let runner = ShortcutRunner::new();
        runner.run(&program, "Focus Off").unwrap();
        assert!(runner.wait_pending(Duration::from_secs(5)));
        assert_eq!(std::fs::read_to_string(log).unwrap(), "run Focus Off\n");
    }

    #[test]
    fn wait_is_bounded_by_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let (program, _) = fake_program(dir.path(), "2");
        let runner = ShortcutRunner::new();
        runner.run(&program, "Slow").unwrap();
        let t = Instant::now();
        assert!(!runner.wait_pending(Duration::from_millis(100)));
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn missing_program_is_an_error_not_a_panic() {
        let runner = ShortcutRunner::new();
        assert!(runner.run("/nonexistent/muster-shortcuts", "x").is_err());
        assert!(runner.wait_pending(Duration::from_millis(10)));
    }
}
