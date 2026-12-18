//! macOS `launchd` LaunchAgent management for `muster daemon install|uninstall` (SPEC §6.8,
//! §13.2).
//!
//! Both side effects are injectable so tests and sandboxes never touch the real user session:
//!
//! - the LaunchAgents directory: `MUSTER_LAUNCH_AGENTS_DIR`, else `~/Library/LaunchAgents`;
//! - the `launchctl` program: `MUSTER_LAUNCHCTL`, else `/bin/launchctl`, behind the
//!   [`Launchctl`] trait (tests use [`RecordingLaunchctl`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use muster_core::MusterPaths;
use thiserror::Error;

/// LaunchAgent label for `muster daemon start`.
pub const DAEMON_LABEL: &str = "dev.muster.daemon";
/// LaunchAgent label for the optional login TUI launch (`[launch] autostart_tui = true`).
pub const TUI_LABEL: &str = "dev.muster.tui";

/// Environment override for the LaunchAgents directory.
pub const AGENTS_DIR_ENV: &str = "MUSTER_LAUNCH_AGENTS_DIR";
/// Environment override for the `launchctl` program.
pub const LAUNCHCTL_ENV: &str = "MUSTER_LAUNCHCTL";

/// Errors from install/uninstall.
#[derive(Debug, Error)]
pub enum LaunchdError {
    #[error("cannot resolve the LaunchAgents directory: HOME is not set")]
    NoHome,
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("launchctl {args} failed: {message}")]
    Launchctl { args: String, message: String },
}

/// Output of one `launchctl` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchctlOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `launchctl` (real or fake).
pub trait Launchctl {
    /// Run `launchctl <args>`.
    fn run(&self, args: &[String]) -> io::Result<LaunchctlOutput>;
}

/// The real `launchctl`, or the program named by `MUSTER_LAUNCHCTL`.
#[derive(Debug, Clone)]
pub struct SystemLaunchctl {
    program: PathBuf,
}

impl SystemLaunchctl {
    /// `MUSTER_LAUNCHCTL` when set, else `/bin/launchctl`.
    #[must_use]
    pub fn from_env() -> Self {
        let program = std::env::var_os(LAUNCHCTL_ENV)
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from("/bin/launchctl"), PathBuf::from);
        Self { program }
    }

    /// Program that will be executed.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }
}

impl Launchctl for SystemLaunchctl {
    fn run(&self, args: &[String]) -> io::Result<LaunchctlOutput> {
        let out = Command::new(&self.program).args(args).output()?;
        Ok(LaunchctlOutput {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).trim().to_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// Test double that records calls and always succeeds.
#[derive(Debug, Clone, Default)]
pub struct RecordingLaunchctl {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl RecordingLaunchctl {
    /// New empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Calls received so far.
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

impl Launchctl for RecordingLaunchctl {
    fn run(&self, args: &[String]) -> io::Result<LaunchctlOutput> {
        if let Ok(mut c) = self.calls.lock() {
            c.push(args.to_vec());
        }
        Ok(LaunchctlOutput {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

/// Resolve the LaunchAgents directory (`MUSTER_LAUNCH_AGENTS_DIR` or `~/Library/LaunchAgents`).
pub fn launch_agents_dir() -> Result<PathBuf, LaunchdError> {
    if let Some(dir) = std::env::var_os(AGENTS_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or(LaunchdError::NoHome)?;
    Ok(PathBuf::from(home).join("Library").join("LaunchAgents"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// A LaunchAgent definition rendered as an XML property list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    pub label: String,
    pub program_arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub run_at_load: bool,
    /// Restart after an unsuccessful exit (`KeepAlive.SuccessfulExit = false`).
    pub keep_alive: bool,
    /// Minimum seconds between launchd (re)starts (`ThrottleInterval`; launchd's default is 10).
    pub throttle_interval: Option<u32>,
    pub stdout_path: Option<PathBuf>,
    pub stderr_path: Option<PathBuf>,
    /// `LimitLoadToSessionType = Aqua` (GUI login sessions only).
    pub aqua_only: bool,
    pub process_type: Option<&'static str>,
}

impl AgentSpec {
    /// Render the property list XML.
    #[must_use]
    pub fn to_plist(&self) -> String {
        let mut x = String::new();
        x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        x.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
        x.push_str("<plist version=\"1.0\">\n<dict>\n");
        let key =
            |x: &mut String, k: &str| x.push_str(&format!("\t<key>{}</key>\n", xml_escape(k)));
        let string = |x: &mut String, v: &str| {
            x.push_str(&format!("\t<string>{}</string>\n", xml_escape(v)));
        };
        key(&mut x, "Label");
        string(&mut x, &self.label);
        if !self.environment.is_empty() {
            key(&mut x, "EnvironmentVariables");
            x.push_str("\t<dict>\n");
            for (k, v) in &self.environment {
                x.push_str(&format!(
                    "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                    xml_escape(k),
                    xml_escape(v)
                ));
            }
            x.push_str("\t</dict>\n");
        }
        if self.keep_alive {
            key(&mut x, "KeepAlive");
            x.push_str("\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
        }
        if self.aqua_only {
            key(&mut x, "LimitLoadToSessionType");
            string(&mut x, "Aqua");
        }
        if let Some(pt) = self.process_type {
            key(&mut x, "ProcessType");
            string(&mut x, pt);
        }
        key(&mut x, "ProgramArguments");
        x.push_str("\t<array>\n");
        for a in &self.program_arguments {
            x.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(a)));
        }
        x.push_str("\t</array>\n");
        key(&mut x, "RunAtLoad");
        x.push_str(if self.run_at_load {
            "\t<true/>\n"
        } else {
            "\t<false/>\n"
        });
        if let Some(p) = &self.stderr_path {
            key(&mut x, "StandardErrorPath");
            string(&mut x, &p.display().to_string());
        }
        if let Some(p) = &self.stdout_path {
            key(&mut x, "StandardOutPath");
            string(&mut x, &p.display().to_string());
        }
        if let Some(secs) = self.throttle_interval {
            key(&mut x, "ThrottleInterval");
            x.push_str(&format!("\t<integer>{secs}</integer>\n"));
        }
        x.push_str("</dict>\n</plist>\n");
        x
    }
}

/// XDG variables forwarded into the LaunchAgent so the daemon uses the same directories as the
/// installing shell (launchd does not inherit the shell environment).
pub const FORWARDED_ENV: [&str; 3] = ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"];

/// Collect [`FORWARDED_ENV`] values that are set in `lookup`.
pub fn forwarded_environment(lookup: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    FORWARDED_ENV
        .iter()
        .filter_map(|k| {
            lookup(k)
                .filter(|v| !v.is_empty())
                .map(|v| ((*k).to_owned(), v))
        })
        .collect()
}

/// Seconds launchd waits between daemon restarts. A transient failure (e.g. the database is
/// briefly unavailable) is retried at this pace instead of launchd's 10 s default.
pub const DAEMON_THROTTLE_SECS: u32 = 30;

/// LaunchAgent for `muster daemon start --launchd`.
///
/// `--launchd` makes "another daemon already holds `daemon.lock`" and permanent startup errors
/// (invalid configuration, socket path too long) exit `0` after logging, so
/// `KeepAlive.SuccessfulExit = false` does not respawn the agent in a loop.
#[must_use]
pub fn daemon_agent(
    exe: &Path,
    paths: &MusterPaths,
    environment: BTreeMap<String, String>,
    keep_alive: bool,
) -> AgentSpec {
    let logs = paths.logs_dir();
    AgentSpec {
        label: DAEMON_LABEL.to_owned(),
        program_arguments: vec![
            exe.display().to_string(),
            "daemon".to_owned(),
            "start".to_owned(),
            "--launchd".to_owned(),
        ],
        environment,
        run_at_load: true,
        keep_alive,
        throttle_interval: Some(DAEMON_THROTTLE_SECS),
        stdout_path: Some(logs.join("daemon.out.log")),
        stderr_path: Some(logs.join("daemon.err.log")),
        aqua_only: false,
        process_type: Some("Background"),
    }
}

/// LaunchAgent that opens the configured terminal running Muster at login (`muster launch`).
#[must_use]
pub fn tui_agent(exe: &Path, environment: BTreeMap<String, String>) -> AgentSpec {
    AgentSpec {
        label: TUI_LABEL.to_owned(),
        program_arguments: vec![exe.display().to_string(), "launch".to_owned()],
        environment,
        run_at_load: true,
        keep_alive: false,
        throttle_interval: None,
        stdout_path: None,
        stderr_path: None,
        aqua_only: true,
        process_type: Some("Interactive"),
    }
}

/// Inputs for [`install`].
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub agents_dir: PathBuf,
    pub exe: PathBuf,
    pub paths: MusterPaths,
    pub environment: BTreeMap<String, String>,
    pub keep_alive: bool,
    pub autostart_tui: bool,
    /// Load the agents with `launchctl bootstrap` after writing them.
    pub load: bool,
}

/// What [`install`] / [`uninstall`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub loaded: Vec<String>,
    pub warnings: Vec<String>,
}

/// Plist file path for `label` in `dir`.
#[must_use]
pub fn plist_path(dir: &Path, label: &str) -> PathBuf {
    dir.join(format!("{label}.plist"))
}

fn gui_domain(dir: &Path) -> String {
    // The installing user owns the LaunchAgents directory; use its uid (no unsafe getuid()).
    let uid = fs::metadata(dir).map(|m| m.uid()).unwrap_or(0);
    format!("gui/{uid}")
}

fn run_ok(lc: &dyn Launchctl, args: &[String]) -> Result<(), LaunchdError> {
    let joined = args.join(" ");
    match lc.run(args) {
        Ok(o) if o.success => Ok(()),
        Ok(o) => Err(LaunchdError::Launchctl {
            args: joined,
            message: if o.stderr.is_empty() {
                o.stdout
            } else {
                o.stderr
            },
        }),
        Err(e) => Err(LaunchdError::Launchctl {
            args: joined,
            message: e.to_string(),
        }),
    }
}

fn write_plist(path: &Path, body: &str) -> Result<(), LaunchdError> {
    let err = |source| LaunchdError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    let tmp = path.with_extension("plist.tmp");
    fs::write(&tmp, body).map_err(err)?;
    fs::rename(&tmp, path).map_err(err)
}

/// Write the daemon LaunchAgent (plus the TUI agent when `autostart_tui`, removing a stale one
/// otherwise) and optionally (re)load them via `launchctl bootout` + `bootstrap`.
pub fn install(opts: &InstallOptions, lc: &dyn Launchctl) -> Result<InstallReport, LaunchdError> {
    let mut report = InstallReport::default();
    fs::create_dir_all(opts.paths.logs_dir()).map_err(|source| LaunchdError::Write {
        path: opts.paths.logs_dir(),
        source,
    })?;
    let mut agents = vec![daemon_agent(
        &opts.exe,
        &opts.paths,
        opts.environment.clone(),
        opts.keep_alive,
    )];
    if opts.autostart_tui {
        agents.push(tui_agent(&opts.exe, opts.environment.clone()));
    } else {
        let stale = plist_path(&opts.agents_dir, TUI_LABEL);
        if stale.exists() {
            if opts.load {
                let domain = gui_domain(&opts.agents_dir);
                let _ = lc.run(&["bootout".to_owned(), format!("{domain}/{TUI_LABEL}")]);
            }
            fs::remove_file(&stale).map_err(|source| LaunchdError::Write {
                path: stale.clone(),
                source,
            })?;
            report.removed.push(stale);
        }
    }
    for agent in &agents {
        let path = plist_path(&opts.agents_dir, &agent.label);
        write_plist(&path, &agent.to_plist())?;
        report.written.push(path);
    }
    if opts.load {
        let domain = gui_domain(&opts.agents_dir);
        for agent in &agents {
            let path = plist_path(&opts.agents_dir, &agent.label);
            // Reload: unload any previous copy first (fails harmlessly when not loaded).
            let _ = lc.run(&["bootout".to_owned(), format!("{domain}/{}", agent.label)]);
            run_ok(
                lc,
                &[
                    "bootstrap".to_owned(),
                    domain.clone(),
                    path.display().to_string(),
                ],
            )?;
            report.loaded.push(agent.label.clone());
        }
    }
    Ok(report)
}

/// Unload (when `unload`) and delete both LaunchAgents.
pub fn uninstall(
    agents_dir: &Path,
    unload: bool,
    lc: &dyn Launchctl,
) -> Result<InstallReport, LaunchdError> {
    let mut report = InstallReport::default();
    let domain = gui_domain(agents_dir);
    for label in [DAEMON_LABEL, TUI_LABEL] {
        let path = plist_path(agents_dir, label);
        if !path.exists() {
            continue;
        }
        if unload && let Err(e) = run_ok(lc, &["bootout".to_owned(), format!("{domain}/{label}")]) {
            report.warnings.push(e.to_string());
        }
        fs::remove_file(&path).map_err(|source| LaunchdError::Write {
            path: path.clone(),
            source,
        })?;
        report.removed.push(path);
    }
    Ok(report)
}

/// Whether the daemon LaunchAgent plist exists in `agents_dir`.
#[must_use]
pub fn daemon_installed(agents_dir: &Path) -> bool {
    plist_path(agents_dir, DAEMON_LABEL).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> MusterPaths {
        MusterPaths::from_roots(
            "/Users/dev/.config/muster",
            "/Users/dev/.local/share/muster",
            "/Users/dev/.local/state/muster",
        )
    }

    #[test]
    fn daemon_plist_golden() {
        let env = forwarded_environment(|k| {
            (k == "XDG_STATE_HOME").then(|| "/Users/dev/.local/state".to_owned())
        });
        let spec = daemon_agent(Path::new("/opt/homebrew/bin/muster"), &paths(), env, true);
        let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>dev.muster.daemon</string>
	<key>EnvironmentVariables</key>
	<dict>
		<key>XDG_STATE_HOME</key>
		<string>/Users/dev/.local/state</string>
	</dict>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Background</string>
	<key>ProgramArguments</key>
	<array>
		<string>/opt/homebrew/bin/muster</string>
		<string>daemon</string>
		<string>start</string>
		<string>--launchd</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>StandardErrorPath</key>
	<string>/Users/dev/.local/state/muster/logs/daemon.err.log</string>
	<key>StandardOutPath</key>
	<string>/Users/dev/.local/state/muster/logs/daemon.out.log</string>
	<key>ThrottleInterval</key>
	<integer>30</integer>
</dict>
</plist>
"#;
        assert_eq!(spec.to_plist(), expected);
    }

    #[test]
    fn tui_plist_is_aqua_only_without_keepalive() {
        let x = tui_agent(Path::new("/usr/local/bin/muster"), BTreeMap::new()).to_plist();
        assert!(x.contains("<string>dev.muster.tui</string>"));
        assert!(x.contains("<string>launch</string>"));
        assert!(x.contains("<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>"));
        assert!(!x.contains("KeepAlive"));
        assert!(!x.contains("ThrottleInterval"));
        assert!(!x.contains("EnvironmentVariables"));
    }

    #[test]
    fn values_are_xml_escaped() {
        let mut env = BTreeMap::new();
        env.insert("XDG_DATA_HOME".to_owned(), "/tmp/a&b <c>".to_owned());
        let x = tui_agent(Path::new("/tmp/m\"q"), env).to_plist();
        assert!(x.contains("/tmp/a&amp;b &lt;c&gt;"));
        assert!(x.contains("/tmp/m&quot;q"));
    }

    #[test]
    fn install_writes_agents_and_bootstraps_with_fake_launchctl() {
        let dir = tempfile::tempdir().unwrap();
        let agents = dir.path().join("LaunchAgents");
        let state = dir.path().join("state");
        let opts = InstallOptions {
            agents_dir: agents.clone(),
            exe: PathBuf::from("/usr/local/bin/muster"),
            paths: MusterPaths::from_roots(dir.path().join("c"), dir.path().join("d"), &state),
            environment: BTreeMap::new(),
            keep_alive: true,
            autostart_tui: true,
            load: true,
        };
        let lc = RecordingLaunchctl::new();
        let report = install(&opts, &lc).unwrap();
        assert_eq!(report.written.len(), 2);
        assert!(plist_path(&agents, DAEMON_LABEL).exists());
        assert!(plist_path(&agents, TUI_LABEL).exists());
        assert_eq!(report.loaded, vec![DAEMON_LABEL, TUI_LABEL]);
        let calls = lc.calls();
        assert!(calls.iter().any(|c| c[0] == "bootstrap"
            && c[1].starts_with("gui/")
            && c[2].ends_with("dev.muster.daemon.plist")));

        // Turning autostart off removes the TUI agent on the next install.
        let opts2 = InstallOptions {
            autostart_tui: false,
            load: false,
            ..opts
        };
        let lc2 = RecordingLaunchctl::new();
        let report = install(&opts2, &lc2).unwrap();
        assert_eq!(report.removed, vec![plist_path(&agents, TUI_LABEL)]);
        assert!(lc2.calls().is_empty());
        assert!(daemon_installed(&agents));

        let report = uninstall(&agents, true, &lc2).unwrap();
        assert_eq!(report.removed, vec![plist_path(&agents, DAEMON_LABEL)]);
        assert!(!daemon_installed(&agents));
        assert_eq!(lc2.calls()[0][0], "bootout");
    }

    #[test]
    fn generated_plists_pass_plutil_lint_when_available() {
        if !Path::new("/usr/bin/plutil").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let env = forwarded_environment(|_| Some("/tmp/x".to_owned()));
        for (name, spec) in [
            (
                "d.plist",
                daemon_agent(
                    Path::new("/usr/local/bin/muster"),
                    &paths(),
                    env.clone(),
                    true,
                ),
            ),
            (
                "t.plist",
                tui_agent(Path::new("/usr/local/bin/muster"), env),
            ),
        ] {
            let p = dir.path().join(name);
            fs::write(&p, spec.to_plist()).unwrap();
            let out = Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(&p)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "plutil -lint failed: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
}
