//! Keep stray stderr output off the TUI screen (P-31).
//!
//! macOS frameworks write diagnostics straight to file descriptor 2. The best-known case is the
//! `muster[pid] ApplePersistence=NO` line that AppKit logs when `notify-rust` posts the first
//! desktop notification. While the TUI owns the alternate screen, such a write lands in the
//! middle of a rendered row or the quick-add modal. [`divert`] points fd 2 at a log file for as
//! long as the alternate screen is active, and [`restore`] puts the terminal back before the
//! screen is left (normal exit, `$EDITOR`, `ctrl-z`, and the panic hook), so panic messages and
//! later shell output still reach the terminal.
//!
//! The state is process-global because fd 2 is. Both calls are idempotent.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// File the TUI diverts stderr to, inside `logs_dir`.
pub const SINK_FILE_NAME: &str = "tui-stderr.log";

#[derive(Default)]
struct State {
    sink: Option<PathBuf>,
    #[cfg(unix)]
    saved: Option<std::os::fd::OwnedFd>,
}

static STATE: Mutex<State> = Mutex::new(State {
    sink: None,
    #[cfg(unix)]
    saved: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Set the file that [`divert`] sends stderr to. `None` disables diverting.
pub fn configure_sink(path: Option<&Path>) {
    state().sink = path.map(Path::to_path_buf);
}

/// Send fd 2 to the configured sink until [`restore`] runs. Returns whether stderr is diverted
/// after the call. A missing sink or an I/O error leaves stderr unchanged (the TUI still runs).
pub fn divert() -> bool {
    #[cfg(unix)]
    {
        let mut st = state();
        if st.saved.is_some() {
            return true;
        }
        let Some(sink) = st.sink.clone() else {
            return false;
        };
        if let Some(dir) = sink.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&sink)
        else {
            return false;
        };
        let Ok(saved) = rustix::io::dup(std::io::stderr()) else {
            return false;
        };
        if rustix::stdio::dup2_stderr(&file).is_err() {
            return false;
        }
        st.saved = Some(saved);
        true
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Point fd 2 back at the terminal it had before [`divert`]. A no-op when not diverted.
pub fn restore() {
    #[cfg(unix)]
    {
        let mut st = state();
        if let Some(saved) = st.saved.take() {
            let _ = rustix::stdio::dup2_stderr(&saved);
        }
    }
}

/// Whether stderr is currently diverted.
#[must_use]
pub fn is_diverted() -> bool {
    #[cfg(unix)]
    {
        state().saved.is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}
