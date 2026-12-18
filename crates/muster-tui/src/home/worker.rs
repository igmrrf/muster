//! Background worker for Home widgets that touch the network, processes, or the filesystem
//! (`weather`, `command`, `system`, `markdown` / `quote` files). The UI thread only sends
//! [`WidgetRequest`]s and drains [`WidgetResponse`]s; nothing here ever runs on the render loop.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::home::weather::{OPEN_METEO_BASE, WeatherClient, WeatherOutcome, WeatherQuery};

/// Maximum bytes of command output / pinned file content kept for rendering.
pub const MAX_CAPTURE_BYTES: usize = 64 * 1024;

/// Default `command` widget timeout.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Work requested by the Home model.
#[derive(Debug, Clone, PartialEq)]
pub enum WidgetRequest {
    /// Fetch (or serve cached) weather for `query`.
    Weather { key: String, query: WeatherQuery },
    /// Run `sh -c command` with a timeout.
    Command {
        key: String,
        command: String,
        timeout: Duration,
    },
    /// Read a pinned text file (`markdown`, custom `quote` file).
    ReadFile { key: String, path: PathBuf },
    /// Sample CPU / memory / battery.
    SampleSystem,
}

/// How a `command` widget run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandStatus {
    /// Exit code 0.
    Success,
    /// Non-zero exit (code, if any).
    Failed(Option<i32>),
    /// Killed after exceeding the timeout.
    TimedOut,
    /// Could not be started.
    SpawnError(String),
}

/// Captured output of one `command` widget run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: CommandStatus,
    pub stdout: String,
    pub stderr: String,
}

/// One CPU / memory / battery sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemSample {
    /// Global CPU usage, percent.
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    /// Battery charge percent when a battery is present.
    pub battery: Option<u8>,
}

/// Results delivered back to the Home model.
#[derive(Debug, Clone, PartialEq)]
pub enum WidgetResponse {
    Weather {
        key: String,
        result: Result<WeatherOutcome, String>,
    },
    Command {
        key: String,
        output: CommandOutput,
    },
    File {
        key: String,
        result: Result<String, String>,
    },
    System(SystemSample),
}

/// Run `sh -c command`, capturing stdout/stderr, killing it after `timeout`.
#[must_use]
pub fn run_command(command: &str, timeout: Duration) -> CommandOutput {
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            return CommandOutput {
                status: CommandStatus::SpawnError(err.to_string()),
                stdout: String::new(),
                stderr: String::new(),
            };
        }
    };
    let out_reader = child.stdout.take().map(spawn_reader);
    let err_reader = child.stderr.take().map(spawn_reader);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                break if st.success() {
                    CommandStatus::Success
                } else {
                    CommandStatus::Failed(st.code())
                };
            }
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break CommandStatus::TimedOut;
            }
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(err) => break CommandStatus::SpawnError(err.to_string()),
        }
    };
    let collect =
        |h: Option<thread::JoinHandle<String>>| h.and_then(|h| h.join().ok()).unwrap_or_default();
    // A timed-out command's grandchildren may keep the pipes open: don't wait on them.
    let (stdout, stderr) = if status == CommandStatus::TimedOut {
        (String::new(), String::new())
    } else {
        (collect(out_reader), collect(err_reader))
    };
    CommandOutput {
        status,
        stdout,
        stderr,
    }
}

fn spawn_reader<R: Read + Send + 'static>(mut src: R) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match src.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < MAX_CAPTURE_BYTES {
                        let take = n.min(MAX_CAPTURE_BYTES - buf.len());
                        buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Expand a leading `~/` using `$HOME`.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Path::new(&home).join(rest);
    }
    PathBuf::from(path)
}

/// Read a pinned text file (size-capped, lossy UTF-8).
pub fn read_text_file(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("file not found: {}", path.display()),
        _ => format!("cannot read {}: {e}", path.display()),
    })?;
    let mut buf = Vec::new();
    file.take(MAX_CAPTURE_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Best-effort battery percentage (macOS `pmset`, Linux sysfs); `None` without a battery.
#[must_use]
pub fn read_battery() -> Option<u8> {
    if cfg!(target_os = "linux") {
        let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
        for entry in dir.flatten() {
            let cap = entry.path().join("capacity");
            if let Ok(s) = std::fs::read_to_string(cap) {
                return s.trim().parse().ok();
            }
        }
        return None;
    }
    if cfg!(target_os = "macos") {
        let out = Command::new("pmset")
            .args(["-g", "batt"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        return parse_pmset(&String::from_utf8_lossy(&out.stdout));
    }
    None
}

/// Extract `NN%` from `pmset -g batt` output.
#[must_use]
pub fn parse_pmset(text: &str) -> Option<u8> {
    let pct = text.find('%')?;
    let digits: String = text[..pct]
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

/// Handle to the background widget worker thread.
pub struct WidgetWorker {
    tx: Sender<WidgetRequest>,
    rx: Receiver<WidgetResponse>,
}

impl WidgetWorker {
    /// Spawn the worker (`weather_cache` persists the last forecasts between launches).
    ///
    /// `MUSTER_WEATHER_URL` overrides the Open-Meteo host (self-hosted instance or test mock).
    #[must_use]
    pub fn spawn(weather_cache: Option<PathBuf>) -> Self {
        let base = std::env::var("MUSTER_WEATHER_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| OPEN_METEO_BASE.to_owned());
        Self::spawn_with(base, weather_cache)
    }

    /// Spawn against an explicit weather base URL.
    #[must_use]
    pub fn spawn_with(weather_base: String, weather_cache: Option<PathBuf>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<WidgetRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<WidgetResponse>();
        let _ = thread::Builder::new()
            .name("muster-widgets".to_owned())
            .spawn(move || worker_loop(&req_rx, &resp_tx, weather_base, weather_cache));
        Self {
            tx: req_tx,
            rx: resp_rx,
        }
    }

    /// Queue a request (never blocks).
    pub fn send(&self, req: WidgetRequest) {
        let _ = self.tx.send(req);
    }

    /// Drain all ready responses without blocking.
    pub fn drain(&self) -> Vec<WidgetResponse> {
        self.rx.try_iter().collect()
    }

    /// Wait for one response (tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<WidgetResponse> {
        self.rx.recv_timeout(timeout).ok()
    }
}

fn worker_loop(
    rx: &Receiver<WidgetRequest>,
    tx: &Sender<WidgetResponse>,
    weather_base: String,
    weather_cache: Option<PathBuf>,
) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("muster-weather")
        .build()
        .ok();
    let client = Arc::new(WeatherClient::new(
        weather_base,
        crate::home::weather::DEFAULT_TTL,
        weather_cache,
    ));
    let mut system: Option<sysinfo::System> = None;
    let mut battery: Option<u8> = None;
    let mut battery_at: Option<Instant> = None;

    while let Ok(req) = rx.recv() {
        match req {
            WidgetRequest::Weather { key, query } => {
                let Some(rt) = runtime.as_ref() else {
                    let _ = tx.send(WidgetResponse::Weather {
                        key,
                        result: Err("async runtime unavailable".to_owned()),
                    });
                    continue;
                };
                let client = Arc::clone(&client);
                let tx = tx.clone();
                rt.spawn(async move {
                    let result = client.get(&query).await.map_err(|e| e.to_string());
                    let _ = tx.send(WidgetResponse::Weather { key, result });
                });
            }
            WidgetRequest::Command {
                key,
                command,
                timeout,
            } => {
                let tx = tx.clone();
                let _ = thread::Builder::new()
                    .name("muster-widget-cmd".to_owned())
                    .spawn(move || {
                        let output = run_command(&command, timeout);
                        let _ = tx.send(WidgetResponse::Command { key, output });
                    });
            }
            WidgetRequest::ReadFile { key, path } => {
                let result = read_text_file(&path);
                let _ = tx.send(WidgetResponse::File { key, result });
            }
            WidgetRequest::SampleSystem => {
                let sys = system.get_or_insert_with(|| {
                    // CPU usage is a delta: prime it and wait one minimum interval so the
                    // first sample is meaningful (this runs on the worker, never the UI).
                    let mut s = sysinfo::System::new();
                    s.refresh_cpu_usage();
                    thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
                    s
                });
                sys.refresh_cpu_usage();
                sys.refresh_memory();
                if battery_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                    battery = read_battery();
                    battery_at = Some(Instant::now());
                }
                let _ = tx.send(WidgetResponse::System(SystemSample {
                    cpu: sys.global_cpu_usage(),
                    mem_used: sys.used_memory(),
                    mem_total: sys.total_memory(),
                    battery,
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pmset_percentage_is_parsed() {
        let text = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t87%; charged; 0:00";
        assert_eq!(parse_pmset(text), Some(87));
        assert_eq!(parse_pmset("No batteries"), None);
    }

    #[cfg(unix)]
    #[test]
    fn command_success_failure_and_timeout() {
        let ok = run_command("printf 'hi\\033[1mB\\033[0m'", Duration::from_secs(5));
        assert_eq!(ok.status, CommandStatus::Success);
        assert!(ok.stdout.starts_with("hi"));

        let fail = run_command("echo boom >&2; exit 3", Duration::from_secs(5));
        assert_eq!(fail.status, CommandStatus::Failed(Some(3)));
        assert_eq!(fail.stderr.trim(), "boom");

        let started = Instant::now();
        let slow = run_command("sleep 5", Duration::from_millis(200));
        assert_eq!(slow.status, CommandStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn missing_file_reports_inline_message() {
        let err = read_text_file(Path::new("/nonexistent/muster-goals.md")).unwrap_err();
        assert!(err.contains("file not found"));
    }

    #[test]
    fn expand_home_only_touches_tilde_prefix() {
        assert_eq!(expand_home("/abs/x.md"), PathBuf::from("/abs/x.md"));
        assert_eq!(expand_home("rel/x.md"), PathBuf::from("rel/x.md"));
    }
}
