//! `mr launch`: open the configured terminal app running Muster (SPEC §13.2 `[launch]`).

use std::process::Command;

use muster_core::config::LaunchConfig;
use serde_json::json;

use crate::error::CliError;
use crate::output::Output;

/// Known macOS terminals with built-in launch argument defaults.
pub const KNOWN_TERMINALS: [&str; 5] = ["Ghostty", "WezTerm", "Alacritty", "iTerm", "Terminal"];

/// Resolve the terminal app: `[launch] terminal_app`, else `$TERM_PROGRAM`, else `Terminal`.
#[must_use]
pub fn resolve_terminal(cfg: &LaunchConfig, term_program: Option<&str>) -> String {
    if let Some(app) = cfg.terminal_app.as_deref().filter(|a| !a.trim().is_empty()) {
        return app.trim().to_owned();
    }
    match term_program.unwrap_or_default() {
        "ghostty" => "Ghostty".to_owned(),
        "WezTerm" => "WezTerm".to_owned(),
        "iTerm.app" => "iTerm".to_owned(),
        "Apple_Terminal" => "Terminal".to_owned(),
        "alacritty" => "Alacritty".to_owned(),
        _ => "Terminal".to_owned(),
    }
}

/// Build the argv that opens `app` running `muster` (custom `terminal_args` replace defaults and
/// are passed to the app; `muster` is appended).
#[must_use]
pub fn launch_command(app: &str, cfg: &LaunchConfig) -> Vec<String> {
    let s = |v: &str| v.to_owned();
    if !cfg.terminal_args.is_empty() {
        let mut argv = vec![s("open"), s("-na"), s(app), s("--args")];
        argv.extend(cfg.terminal_args.iter().cloned());
        argv.push(s("muster"));
        return argv;
    }
    match app.to_ascii_lowercase().as_str() {
        "ghostty" => vec![
            s("open"),
            s("-na"),
            s("Ghostty"),
            s("--args"),
            s("-e"),
            s("muster"),
        ],
        "wezterm" => vec![
            s("open"),
            s("-na"),
            s("WezTerm"),
            s("--args"),
            s("start"),
            s("--"),
            s("muster"),
        ],
        "alacritty" => vec![
            s("open"),
            s("-na"),
            s("Alacritty"),
            s("--args"),
            s("-e"),
            s("muster"),
        ],
        "iterm" | "iterm2" => vec![
            s("osascript"),
            s("-e"),
            s(
                "tell application \"iTerm\" to create window with default profile command \"muster\"",
            ),
        ],
        "terminal" => vec![
            s("osascript"),
            s("-e"),
            s("tell application \"Terminal\" to do script \"muster\""),
            s("-e"),
            s("tell application \"Terminal\" to activate"),
        ],
        _ => vec![s("open"), s("-na"), s(app), s("--args"), s("muster")],
    }
}

/// Run (or with `dry_run`, only describe) the launch command.
pub fn launch(cfg: &LaunchConfig, dry_run: bool) -> Result<Output, CliError> {
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let app = resolve_terminal(cfg, term_program.as_deref());
    let argv = launch_command(&app, cfg);
    let j = json!({ "terminal": app, "command": argv, "dry_run": dry_run });
    if dry_run {
        return Ok(Output::new(format!("Would run: {}", shell_join(&argv)), j));
    }
    if !cfg!(target_os = "macos") {
        return Err(
            CliError::user("`muster launch` currently supports macOS terminals only")
                .with_hint("run `muster` directly in your terminal"),
        );
    }
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .map_err(|e| CliError::user(format!("failed to start `{}`: {e}", argv[0])))?;
    if !status.success() {
        return Err(
            CliError::user(format!("`{app}` launch exited with {status}"))
                .with_hint("set [launch] terminal_app / terminal_args in config.toml"),
        );
    }
    Ok(Output::new(format!("Opened {app} running muster"), j))
}

fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.chars().any(|c| c.is_whitespace() || c == '"') {
                format!("'{a}'")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_for_known_terminals() {
        let cfg = LaunchConfig::default();
        for app in KNOWN_TERMINALS {
            let argv = launch_command(app, &cfg);
            assert!(argv.iter().any(|a| a.contains("muster")), "{app}: {argv:?}");
        }
        assert_eq!(resolve_terminal(&cfg, Some("ghostty")), "Ghostty");
        assert_eq!(resolve_terminal(&cfg, None), "Terminal");
    }

    #[test]
    fn custom_app_and_args_win() {
        let cfg = LaunchConfig {
            autostart_tui: false,
            terminal_app: Some("WezTerm".to_owned()),
            terminal_args: vec!["start".to_owned(), "--always-new-process".to_owned()],
        };
        assert_eq!(resolve_terminal(&cfg, Some("ghostty")), "WezTerm");
        let argv = launch_command("WezTerm", &cfg);
        assert_eq!(
            argv,
            [
                "open",
                "-na",
                "WezTerm",
                "--args",
                "start",
                "--always-new-process",
                "muster"
            ]
        );
    }
}
