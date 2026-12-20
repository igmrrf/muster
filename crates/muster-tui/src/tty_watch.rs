//! Exit when the terminal goes away (t28c R1-5).
//!
//! When a terminal window, `screen` session or ssh connection closes, the pty is hung up. The
//! kernel sends `SIGHUP` only to the session leader; under `screen` that is a `login` process, so
//! the TUI gets no signal. Reads from the hung-up tty then return end-of-file, and crossterm's
//! event poll retries that read in a loop of its own, so the event loop never regains control
//! and the process spins at 100 % CPU with no terminal.
//!
//! [`spawn`] starts a small thread that polls the terminal fd for `POLLHUP` without reading from
//! it (a live tty never reports it), and calls the given handler once when it appears. The
//! runtime starts it through [`spawn_exit_on_hangup`]: its [`hangup_handler`] writes the log line
//! synchronously and exits the process with status 129 (128 + `SIGHUP`), the same outcome as
//! the default `SIGHUP` action.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

/// How often the watcher checks the terminal.
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Exit status after a hang-up (128 + `SIGHUP`).
pub const HANGUP_EXIT_CODE: i32 = 129;

/// Log message written before the hang-up exit.
pub const HANGUP_LOG_MESSAGE: &str = "terminal hung up; exiting";

/// The runtime's hang-up handler: write [`HANGUP_LOG_MESSAGE`] to the log file in `logs_dir`
/// synchronously (P-120: the non-blocking tracing appender would drop it at `process::exit`),
/// then call `exit` with [`HANGUP_EXIT_CODE`].
pub fn hangup_handler<E>(logs_dir: Option<PathBuf>, exit: E) -> impl FnOnce() + Send + 'static
where
    E: FnOnce(i32) + Send + 'static,
{
    move || {
        if let Some(dir) = &logs_dir {
            let _ = muster_daemon::append_log_line_sync(
                dir,
                "WARN",
                module_path!(),
                HANGUP_LOG_MESSAGE,
            );
        }
        exit(HANGUP_EXIT_CODE);
    }
}

/// What `run_tui` starts (P-120): watch the TUI's terminal and, on a hang-up, log to
/// `logs_dir` and exit the process with [`HANGUP_EXIT_CODE`]. `None` when there is no terminal
/// to watch or the thread cannot start.
pub fn spawn_exit_on_hangup(logs_dir: Option<PathBuf>) -> Option<()> {
    spawn(hangup_handler(logs_dir, |code| std::process::exit(code)))
}

/// Whether `fd` reports a hang-up (`POLLHUP`). Never blocks and never consumes input. An
/// error or `POLLNVAL` (macOS cannot poll `/dev/tty` itself) counts as "not hung up".
#[must_use]
pub fn hung_up(fd: BorrowedFd<'_>) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    let mut fds = [PollFd::from_borrowed_fd(fd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match rustix::event::poll(&mut fds, Some(&zero)) {
        Ok(_) => fds[0].revents().contains(PollFlags::HUP),
        Err(_) => false,
    }
}

/// Watch `fd` on a background thread; call `on_hangup` once when it hangs up. The thread ends
/// after the call. `None` when the thread cannot be spawned (the TUI still runs).
pub fn spawn_watch<F>(fd: OwnedFd, interval: Duration, on_hangup: F) -> Option<()>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name("muster-tty-watch".to_owned())
        .spawn(move || {
            loop {
                if hung_up(fd.as_fd()) {
                    on_hangup();
                    return;
                }
                std::thread::sleep(interval);
            }
        })
        .ok()
        .map(|_| ())
}

/// Watch the TUI's terminal (stdin when it is a tty, else stdout) and run `on_hangup` when it
/// hangs up. Does nothing when neither is a terminal.
pub fn spawn<F>(on_hangup: F) -> Option<()>
where
    F: FnOnce() + Send + 'static,
{
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let fd = if rustix::termios::isatty(&stdin) {
        rustix::io::dup(stdin.as_fd()).ok()?
    } else if rustix::termios::isatty(&stdout) {
        rustix::io::dup(stdout.as_fd()).ok()?
    } else {
        return None;
    };
    spawn_watch(fd, POLL_INTERVAL, on_hangup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::sync::mpsc;

    fn pipe() -> (OwnedFd, std::fs::File) {
        let (r, w) = std::io::pipe().unwrap();
        (OwnedFd::from(r), std::fs::File::from(OwnedFd::from(w)))
    }

    #[test]
    fn r1_5_open_pipe_is_not_hung_up_even_with_pending_input() {
        let (r, mut w) = pipe();
        assert!(!hung_up(r.as_fd()));
        w.write_all(b"x").unwrap();
        assert!(!hung_up(r.as_fd()), "pending input is not a hang-up");
    }

    #[test]
    fn r1_5_closed_peer_is_a_hang_up() {
        let (r, w) = pipe();
        drop(w);
        assert!(hung_up(r.as_fd()));
    }

    /// P-120: the runtime handler writes "terminal hung up; exiting" to the log file before it
    /// exits (the non-blocking tracing appender would drop it at `process::exit`), and exits
    /// with 129.
    #[test]
    fn p120_hangup_handler_logs_synchronously_then_exits_129() {
        let logs = tempfile::tempdir().unwrap();
        let dir = logs.path().to_path_buf();
        let (r, w) = pipe();
        let (tx, rx) = mpsc::channel();
        let read_dir = dir.clone();
        let handler = hangup_handler(Some(dir), move |code| {
            // What is on disk at the moment the process would exit.
            let text: String = std::fs::read_dir(&read_dir)
                .unwrap()
                .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
                .collect();
            tx.send((code, text)).unwrap();
        });
        spawn_watch(r, Duration::from_millis(10), handler).unwrap();
        drop(w);
        let (code, text) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(code, HANGUP_EXIT_CODE);
        assert!(text.contains(HANGUP_LOG_MESSAGE), "{text:?}");
        assert!(text.contains("WARN"), "{text:?}");
    }

    #[test]
    fn r1_5_watch_calls_the_handler_once_after_the_hang_up() {
        let (r, w) = pipe();
        let (tx, rx) = mpsc::channel();
        spawn_watch(r, Duration::from_millis(10), move || {
            tx.send(()).unwrap();
        })
        .unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "no call while the peer is open"
        );
        drop(w);
        rx.recv_timeout(Duration::from_secs(5))
            .expect("handler runs after the hang-up");
        // The sender was moved into the handler, which ran once; the channel is now closed.
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_err());
    }
}
