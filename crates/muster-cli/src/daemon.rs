//! `muster daemon [install|uninstall|start|stop|status]` plus the IPC delegation helpers used by
//! other commands (SPEC §6.8, §13.2, §14).
//!
//! The client side talks to `muster.sock` with blocking std sockets, so `status`, `stop`, the
//! best-effort `notify_changed` after writes, and `sync` / `feed refresh` delegation never start an
//! async runtime. `start` runs the daemon in the foreground (this is what the LaunchAgent runs).

use std::os::unix::fs::FileTypeExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use muster_core::{MusterConfig, MusterPaths};
use muster_daemon::daemon::{self, DaemonError, DaemonOptions, ReadyInfo};
use muster_daemon::ipc::{self, IpcError, Request};
use muster_daemon::launchd::{self, InstallOptions, SystemLaunchctl};
use muster_daemon::lease::{LockProbe, probe};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::Output;

/// Timeout for a delegated feed refresh (the daemon does the network work).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(180);
/// Timeout for a delegated sync.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

fn ipc_error(e: IpcError) -> CliError {
    match e {
        IpcError::PathTooLong { .. } => CliError::user(e.to_string()),
        IpcError::Remote { code, message } => match code.as_str() {
            "not_found" => CliError::not_found(message),
            "network" => CliError::sync(message),
            "user" | "malformed" => CliError::user(message),
            _ => CliError::internal(message),
        },
        IpcError::NotRunning(_) => CliError::user("muster daemon is not running")
            .with_hint("start it with `muster daemon start` or `muster daemon install`"),
        other => CliError::internal(other.to_string()),
    }
}

/// `muster daemon start`: run in the foreground until `SIGTERM`/`SIGINT` or `muster daemon stop`.
///
/// When another daemon already holds `daemon.lock`, a foreground start fails (exit 1); under
/// launchd (`launchd = true`) it logs the holder and returns success (exit 0), so
/// `KeepAlive.SuccessfulExit = false` does not respawn the agent in a loop.
pub fn start(paths: &MusterPaths, config: MusterConfig, launchd: bool) -> Result<Output, CliError> {
    let mut opts = DaemonOptions::production(paths.clone(), config);
    // Test harnesses set this so the daemon exits when they die, even by SIGKILL.
    if std::env::var_os("MUSTER_EXIT_WITH_PARENT").is_some_and(|v| v == "1") {
        opts.exit_with_parent = Some(std::os::unix::process::parent_id());
    }
    opts.on_ready = Some(Box::new(|info: &ReadyInfo| {
        let stale = if info.stale_socket_replaced {
            " (replaced a stale socket)"
        } else {
            ""
        };
        eprintln!(
            "muster daemon: listening on {} (pid {}){stale}; stop with `muster daemon stop` or Ctrl-C",
            info.socket.display(),
            info.pid
        );
    }));
    match daemon::run(opts) {
        Ok(exit) => Ok(Output::new(
            format!("muster daemon stopped ({})", exit.reason),
            json!({ "stopped": true, "reason": exit.reason }),
        )),
        Err(e @ DaemonError::AlreadyRunning { .. }) if launchd => {
            tracing::info!(error = %e, "another daemon already runs; launchd agent exits 0");
            eprintln!("{e}; exiting 0 (launchd agent; the running daemon keeps serving)");
            Ok(Output::new(
                "",
                json!({ "started": false, "already_running": true }),
            ))
        }
        Err(e @ DaemonError::AlreadyRunning { .. }) => Err(CliError::user(e.to_string())
            .with_hint("check it with `muster daemon status`; stop it with `muster daemon stop`")),
        Err(e @ DaemonError::SocketPath(_)) => Err(CliError::user(e.to_string())),
        Err(e) => Err(CliError::internal(e.to_string())),
    }
}

/// `muster daemon stop`: ask a running daemon to shut down and wait for its cleanup.
pub fn stop(paths: &MusterPaths) -> Result<Output, CliError> {
    let sock = paths.socket_file();
    let reply = match ipc::request_once(&sock, Request::Stop, ipc::SHORT_TIMEOUT) {
        Ok(v) => v,
        Err(IpcError::NotRunning(_)) => {
            return Ok(Output::new(
                "muster daemon is not running (nothing to stop)",
                json!({ "stopped": false, "running": false }),
            ));
        }
        Err(e) => return Err(ipc_error(e)),
    };
    let pid = reply["pid"].clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let lock = paths.daemon_lock_file();
    while Instant::now() < deadline {
        if !sock.exists() && !probe(&lock).map(|p| p.is_held()).unwrap_or(false) {
            return Ok(Output::new(
                format!("muster daemon stopped (pid {pid})"),
                json!({ "stopped": true, "pid": pid }),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(
        CliError::internal("muster daemon accepted the stop request but is still shutting down")
            .with_hint("check again with `muster daemon status`"),
    )
}

fn socket_state(sock: &Path) -> &'static str {
    match std::fs::symlink_metadata(sock) {
        Ok(m) if m.file_type().is_socket() => "stale",
        Ok(_) => "not_a_socket",
        Err(_) => "absent",
    }
}

fn uptime(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        s => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

/// Probe daemon state without changing anything (shared by `daemon status` and `doctor`).
#[derive(Debug, Clone)]
pub struct DaemonProbe {
    /// `status` payload when a daemon answered.
    pub status: Option<Value>,
    /// `absent`, `stale`, `not_a_socket` (only meaningful when `status` is `None`).
    pub socket: &'static str,
    pub lease: LockProbe,
    pub installed: Option<std::path::PathBuf>,
}

impl DaemonProbe {
    /// What to do when the running daemon has another version than this program. An update
    /// replaces the file only, and the old daemon keeps its jobs until somebody restarts it.
    #[must_use]
    pub fn version_warning(&self) -> Option<String> {
        let daemon = self.status.as_ref()?["version"].as_str().unwrap_or("?");
        let own = env!("CARGO_PKG_VERSION");
        let start = if self.installed.is_some() {
            "install"
        } else {
            "start"
        };
        (daemon != own).then(|| {
            format!(
                "the daemon is v{daemon}, this program v{own}: run `muster daemon stop`, then `muster daemon {start}`"
            )
        })
    }
}

/// Read-only probe of the daemon, scheduler lease and LaunchAgent.
#[must_use]
pub fn probe_daemon(paths: &MusterPaths) -> DaemonProbe {
    let sock = paths.socket_file();
    let status = ipc::request_once(&sock, Request::Status, ipc::SHORT_TIMEOUT).ok();
    let lease = probe(&paths.scheduler_lock_file()).unwrap_or(LockProbe::Missing);
    let installed = launchd::launch_agents_dir()
        .ok()
        .map(|d| launchd::plist_path(&d, launchd::DAEMON_LABEL))
        .filter(|p| p.exists());
    DaemonProbe {
        socket: if status.is_some() {
            "listening"
        } else {
            socket_state(&sock)
        },
        status,
        lease,
        installed,
    }
}

/// `muster daemon status` (also the default action).
#[must_use]
pub fn status(paths: &MusterPaths) -> Output {
    let p = probe_daemon(paths);
    let sock = paths.socket_file();
    let launchd_line = p.installed.as_ref().map_or_else(
        || "not installed (run `muster daemon install`)".to_owned(),
        |path| format!("installed ({})", path.display()),
    );
    let mut lines = Vec::new();
    let json = if let Some(s) = &p.status {
        lines.push(format!(
            "muster daemon: running (pid {}, up {}, v{})",
            s["pid"],
            uptime(s["uptime_secs"].as_u64().unwrap_or(0)),
            s["version"].as_str().unwrap_or("?")
        ));
        if let Some(warning) = p.version_warning() {
            lines.push(format!("  warning       {warning}"));
        }
        lines.push(format!("  socket        {}", sock.display()));
        lines.push(format!(
            "  lease         {}",
            if s["lease"]["held"] == true {
                format!(
                    "held by {}",
                    s["lease"]["holder"].as_str().unwrap_or("daemon")
                )
            } else {
                s["lease"]["holder"].as_str().unwrap_or("?").to_owned()
            }
        ));
        lines.push(format!("  subscribers   {}", s["subscribers"]));
        lines.push(format!(
            "  integrations  {}",
            s["integrations"]["message"].as_str().unwrap_or("?")
        ));
        if let Some(jobs) = s["jobs"].as_object() {
            lines.extend(format_job_lines(jobs, &jiff::tz::TimeZone::system()));
        }
        lines.push(format!("  launchd       {launchd_line}"));
        let mut v = s.clone();
        // `version` is the one of the daemon.
        v["program_version"] = json!(env!("CARGO_PKG_VERSION"));
        v["launchd"] = json!({ "installed": p.installed.is_some(), "plist": p.installed.as_ref().map(|x| x.display().to_string()) });
        v
    } else {
        lines.push("muster daemon: not running (optional; the TUI runs jobs itself)".to_owned());
        lines.push(format!(
            "  socket        {}",
            match p.socket {
                "stale" => format!(
                    "stale socket at {} (replaced on next start)",
                    sock.display()
                ),
                "not_a_socket" => format!("{} exists but is not a socket", sock.display()),
                _ => "none".to_owned(),
            }
        ));
        lines.push(format!("  lease         {}", p.lease.describe()));
        lines.push(format!("  launchd       {launchd_line}"));
        json!({
            "running": false,
            "socket": sock.display().to_string(),
            "socket_state": p.socket,
            "lease": {
                "held": p.lease.is_held(),
                "holder": match &p.lease { LockProbe::Held(h) => h.clone(), _ => None },
            },
            "launchd": { "installed": p.installed.is_some(), "plist": p.installed.as_ref().map(|x| x.display().to_string()) },
        })
    };
    Output::new(lines.join("\n"), json)
}

/// `muster daemon install [--no-load]`.
pub fn install(
    paths: &MusterPaths,
    config: &MusterConfig,
    no_load: bool,
) -> Result<Output, CliError> {
    let agents_dir = launchd::launch_agents_dir().map_err(|e| CliError::user(e.to_string()))?;
    let exe = std::env::current_exe()
        .map_err(|e| CliError::internal(format!("cannot locate the muster binary: {e}")))?;
    let load = !no_load && cfg!(target_os = "macos");
    let opts = InstallOptions {
        agents_dir,
        exe,
        paths: paths.clone(),
        environment: launchd::forwarded_environment(|k| std::env::var(k).ok()),
        keep_alive: config.config.daemon.keep_alive,
        autostart_tui: config.config.launch.autostart_tui,
        load,
    };
    let lc = SystemLaunchctl::from_env();
    let report = launchd::install(&opts, &lc).map_err(|e| {
        CliError::user(e.to_string())
            .with_hint("the plist was written; load it later with `muster daemon install`")
    })?;
    let mut lines = Vec::new();
    for p in &report.written {
        lines.push(format!("wrote   {}", p.display()));
    }
    for p in &report.removed {
        lines.push(format!("removed {} (autostart_tui = false)", p.display()));
    }
    if report.loaded.is_empty() {
        lines.push("not loaded (--no-load); it starts at next login".to_owned());
    } else {
        lines.push(format!(
            "loaded  {} via {}",
            report.loaded.join(", "),
            lc.program().display()
        ));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "written": report.written.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "removed": report.removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "loaded": report.loaded,
            "autostart_tui": opts.autostart_tui,
        }),
    ))
}

/// `muster daemon uninstall [--no-unload]`.
pub fn uninstall(no_unload: bool) -> Result<Output, CliError> {
    let agents_dir = launchd::launch_agents_dir().map_err(|e| CliError::user(e.to_string()))?;
    let lc = SystemLaunchctl::from_env();
    let unload = !no_unload && cfg!(target_os = "macos");
    let report =
        launchd::uninstall(&agents_dir, unload, &lc).map_err(|e| CliError::user(e.to_string()))?;
    let mut lines: Vec<String> = report
        .removed
        .iter()
        .map(|p| format!("removed {}", p.display()))
        .collect();
    lines.extend(report.warnings.iter().map(|w| format!("warning {w}")));
    if report.removed.is_empty() {
        lines.push("no muster LaunchAgents installed".to_owned());
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "removed": report.removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "warnings": report.warnings,
        }),
    ))
}

/// Whether a daemon is listening (connect only; returns immediately when the socket is absent).
#[must_use]
pub fn connected(paths: &MusterPaths) -> bool {
    let sock = paths.socket_file();
    sock.exists() && ipc::daemon_alive(&sock)
}

/// Best-effort `notify_changed` after a local write; never blocks for long, never fails.
pub fn notify_changed(paths: &MusterPaths) {
    let _ = ipc::notify_changed_best_effort(&paths.socket_file(), "cli");
}

/// `muster sync` delegated to the daemon (exit `3` when an account ends in an error state).
pub fn delegate_sync(
    paths: &MusterPaths,
    provider: Option<String>,
    full: bool,
) -> Result<(Output, u8), CliError> {
    let sock = paths.socket_file();
    let data = ipc::request_once(&sock, Request::Sync { provider, full }, SYNC_TIMEOUT)
        .map_err(ipc_error)?;
    Ok(crate::sync::delegated_output(
        &data,
        &crate::doctor::config_warnings(paths),
    ))
}

/// `muster feed refresh` delegated to the daemon.
pub fn delegate_refresh(
    paths: &MusterPaths,
    source: Option<String>,
    due: bool,
) -> Result<Output, CliError> {
    let data = ipc::request_once(
        &paths.socket_file(),
        Request::Refresh { source, due },
        REFRESH_TIMEOUT,
    )
    .map_err(ipc_error)?;
    let sources = data["sources"].as_array().cloned().unwrap_or_default();
    let width = sources
        .iter()
        .filter_map(|s| s["key"].as_str().map(str::len))
        .max()
        .unwrap_or(0)
        .min(48);
    let mut lines: Vec<String> = sources
        .iter()
        .map(|s| {
            format!(
                "{:<width$}  {}: {}",
                s["key"].as_str().unwrap_or("?"),
                s["status"].as_str().unwrap_or("?"),
                s["detail"].as_str().unwrap_or("")
            )
        })
        .collect();
    let polled = data["polled"].as_u64().unwrap_or(0);
    let failed = data["failed"].as_u64().unwrap_or(0);
    lines.push(format!(
        "{polled} polled, {failed} failed, {} pruned by retention (via daemon)",
        data["pruned"]
    ));
    if polled > 0 && failed == polled {
        return Err(CliError::sync(format!(
            "all {polled} polled feed sources failed (via daemon); cached items were kept"
        ))
        .with_hint("check your network, or `muster feed sources` for per-source errors"));
    }
    let mut json = data;
    json["via"] = json!("daemon");
    Ok(Output::new(lines.join("\n"), json))
}

/// Format an RFC3339 timestamp string from daemon status into local time.
fn format_status_timestamp(raw: &str, tz: &jiff::tz::TimeZone) -> String {
    match raw.parse::<jiff::Timestamp>() {
        Ok(ts) => ts
            .to_zoned_datetime(tz.clone())
            .strftime("%Y-%m-%d %H:%M:%S %Z")
            .to_string(),
        Err(_) => raw.to_owned(),
    }
}

fn format_job_lines(jobs: &serde_json::Map<String, Value>, tz: &jiff::tz::TimeZone) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, j) in jobs {
        if j["enabled"] != true {
            continue;
        }
        let logged = &j["last_logged"];
        let (last, outcome, detail) = if logged.is_object() {
            let started = logged["started_at"]
                .as_str()
                .map_or_else(|| "?".to_owned(), |s| format_status_timestamp(s, tz));
            (
                format!("{started} by {}", logged["holder"].as_str().unwrap_or("?")),
                logged["outcome"].as_str().unwrap_or("-"),
                logged["detail"].as_str().unwrap_or(""),
            )
        } else {
            let last_run = j["last_run_at"]
                .as_str()
                .map_or_else(|| "never".to_owned(), |s| format_status_timestamp(s, tz));
            (
                last_run,
                j["last_outcome"].as_str().unwrap_or("-"),
                j["last_detail"].as_str().unwrap_or(""),
            )
        };
        lines.push(format!(
            "  job {name:<22} runs {:<3} last {last} {outcome} {detail}",
            j["runs"]
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_formats_job_times_in_local_time_not_raw_utc() {
        let tz = jiff::tz::TimeZone::get("America/New_York").unwrap();
        let status = json!({
            "reminders": {
                "enabled": true,
                "runs": 2,
                "last_run_at": "2026-12-21T14:34:19.027719Z",
                "last_outcome": "ok",
                "last_detail": "0 fired"
            },
            "feed_refresh": {
                "enabled": true,
                "runs": 1,
                "last_logged": {
                    "started_at": "2026-12-21T14:34:19.027719Z",
                    "holder": "daemon",
                    "outcome": "ok",
                    "detail": "3 polled"
                }
            },
            "never_ran": {
                "enabled": true,
                "runs": 0,
                "last_run_at": null
            }
        });
        let lines = format_job_lines(status.as_object().unwrap(), &tz);
        assert_eq!(lines.len(), 3);
        let reminders = lines.iter().find(|l| l.contains("reminders")).unwrap();
        let feed = lines.iter().find(|l| l.contains("feed_refresh")).unwrap();
        let never = lines.iter().find(|l| l.contains("never_ran")).unwrap();
        for line in [reminders, feed] {
            assert!(!line.contains("14:34:19.027719Z"), "raw UTC leaked: {line}");
            assert!(
                line.contains("2026-12-21 09:34:19 EST"),
                "expected local time in: {line}"
            );
        }
        assert!(never.contains("last never"), "expected never: {never}");
    }
}
