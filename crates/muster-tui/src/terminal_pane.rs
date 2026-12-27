//! Terminal pane (B5 / B20): `ctrl-t` opens a shell pane, `ctrl-y` toggles its size.
//!
//! Inside Rex (`REX_BLOCK` set) the pane is a `rex split --split=below` block; inside tmux
//! (`TMUX` set) a `tmux split-window -v` pane. Both commands print the new pane's id, which is
//! kept on the model so `ctrl-y` can zoom / unzoom that pane (`rex zoom <block> --on|--off`,
//! `tmux resize-pane -Z -t <pane>`). With no pane open, `ctrl-y` only changes the size the next
//! `ctrl-t` uses. Without a multiplexer `ctrl-t` falls back to a full-screen subshell.
//!
//! The multiplexer commands run to completion (they return as soon as the pane exists), so a
//! non-zero exit (e.g. a value Rex rejects) shows an error toast instead of "Opened …".

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::keymap::Action;
use crate::model::{Model, TerminalPaneSize, ToastLevel};

/// Ratio / percentage of the window the split pane takes.
const SPLIT_PERCENT: u8 = 35;

/// An open terminal pane muster created, so `ctrl-y` can resize it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenPane {
    /// A Rex block id (`block:…`) split off below muster.
    Rex(String),
    /// The Rex block of a window (tab) opened at Full size.
    RexWindow(String),
    /// A tmux pane id (`%12`).
    Tmux(String),
}

/// How `ctrl-t` opens the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLaunchPlan {
    Multiplexer {
        program: &'static str,
        args: Vec<String>,
        label: &'static str,
    },
    Subshell {
        shell: String,
    },
}

/// Multiplexer environment of this process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalEnv {
    pub rex_block: Option<String>,
    pub tmux: Option<String>,
    pub shell: Option<String>,
}

impl TerminalEnv {
    /// Read `REX_BLOCK`, `TMUX` and `SHELL`.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            rex_block: std::env::var("REX_BLOCK").ok(),
            tmux: std::env::var("TMUX").ok(),
            shell: std::env::var("SHELL").ok(),
        }
    }

    fn rex(&self) -> Option<&str> {
        self.rex_block
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn in_tmux(&self) -> bool {
        self.tmux.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    /// Rex or tmux is available for a split pane.
    #[must_use]
    pub fn has_multiplexer(&self) -> bool {
        self.rex().is_some() || self.in_tmux()
    }
}

/// Plan the `ctrl-t` command for `size`: Rex first, then tmux, then a subshell.
#[must_use]
pub fn plan_terminal_launch(
    size: TerminalPaneSize,
    env: &TerminalEnv,
    cwd: &Path,
) -> TerminalLaunchPlan {
    let cwd_str = cwd.to_string_lossy().into_owned();
    if let Some(block) = env.rex() {
        return match size {
            TerminalPaneSize::Split => TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "split".into(),
                    "-b".into(),
                    block.to_owned(),
                    // `rex split --help`: DIRECTION is right, left, above or below.
                    "--split=below".into(),
                    format!("--ratio={SPLIT_PERCENT}"),
                    "--cwd".into(),
                    cwd_str,
                    "--json".into(),
                ],
                label: "Rex split",
            },
            TerminalPaneSize::Full => TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "window".into(),
                    "new".into(),
                    "muster-shell".into(),
                    "--cwd".into(),
                    cwd_str,
                    "--json".into(),
                ],
                label: "Rex window",
            },
        };
    }
    if env.in_tmux() {
        return match size {
            TerminalPaneSize::Split => TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec![
                    "split-window".into(),
                    "-v".into(),
                    "-l".into(),
                    format!("{SPLIT_PERCENT}%"),
                    "-c".into(),
                    cwd_str,
                    "-P".into(),
                    "-F".into(),
                    "#{pane_id}".into(),
                ],
                label: "tmux split",
            },
            TerminalPaneSize::Full => TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec!["new-window".into(), "-c".into(), cwd_str],
                label: "tmux window",
            },
        };
    }
    let shell = env
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/bin/sh")
        .to_owned();
    TerminalLaunchPlan::Subshell { shell }
}

/// The pane a successful launch created, from the command's stdout (the first `block_ids`
/// entry of `rex split --json` / `rex window new --json`, or tmux's `-P -F '#{pane_id}'`
/// line). A Rex reply with a `window_id` is a new window, not a split.
#[must_use]
pub fn created_pane(program: &str, stdout: &str) -> Option<OpenPane> {
    match program {
        "rex" => {
            let reply = serde_json::from_str::<serde_json::Value>(stdout).ok()?;
            let id = reply.get("block_ids")?.as_array()?.first()?.as_str()?;
            Some(if reply.get("window_id").is_some_and(|w| !w.is_null()) {
                OpenPane::RexWindow(id.to_owned())
            } else {
                OpenPane::Rex(id.to_owned())
            })
        }
        "tmux" => {
            let id = stdout.trim();
            id.starts_with('%').then(|| OpenPane::Tmux(id.to_owned()))
        }
        _ => None,
    }
}

/// Command that resizes `pane` to `size`: Rex zooms the block (`--on` = full, `--off` =
/// split); tmux toggles the pane's zoom. A Rex window going to split is moved below
/// `anchor` (muster's own block) instead, which makes it a split pane.
#[must_use]
pub fn resize_command(
    pane: &OpenPane,
    size: TerminalPaneSize,
    anchor: Option<&str>,
) -> (&'static str, Vec<String>) {
    match (pane, size, anchor) {
        (OpenPane::RexWindow(block), TerminalPaneSize::Split, Some(anchor)) => (
            "rex",
            vec![
                "move".into(),
                block.clone(),
                "below".into(),
                anchor.to_owned(),
                format!("--ratio={SPLIT_PERCENT}"),
            ],
        ),
        (OpenPane::Rex(block) | OpenPane::RexWindow(block), ..) => (
            "rex",
            vec![
                "zoom".into(),
                block.clone(),
                match size {
                    TerminalPaneSize::Full => "--on".into(),
                    TerminalPaneSize::Split => "--off".into(),
                },
            ],
        ),
        (OpenPane::Tmux(id), ..) => (
            "tmux",
            vec!["resize-pane".into(), "-Z".into(), "-t".into(), id.clone()],
        ),
    }
}

/// Run `program args` to completion: stdout on success, the first stderr line (or the exit
/// status) on failure.
fn run(program: &str, args: &[String], cwd: &Path) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let first = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches("Error: ").to_owned());
    Err(first.unwrap_or_else(|| out.status.to_string()))
}

/// `ctrl-t` through a multiplexer: run the command and report the real outcome.
pub fn open_in_multiplexer(
    model: &mut Model,
    program: &'static str,
    args: &[String],
    label: &'static str,
    cwd: &Path,
) {
    open_with(model, program, args, label, cwd, run);
}

fn open_with(
    model: &mut Model,
    program: &'static str,
    args: &[String],
    label: &'static str,
    cwd: &Path,
    runner: impl FnOnce(&str, &[String], &Path) -> Result<String, String>,
) {
    let now = Instant::now();
    match runner(program, args, cwd) {
        Ok(stdout) => {
            if let Some(pane) = created_pane(program, &stdout) {
                model.terminal_pane = Some(pane);
            }
            let toggle = model
                .global_key(Action::ToggleTerminalSize)
                .map_or_else(String::new, |k| format!(" ({k} to toggle split/full)"));
            model.push_toast(ToastLevel::Info, format!("Opened {label}{toggle}"), now);
        }
        Err(err) => {
            tracing::warn!(program, %err, "terminal multiplexer command failed");
            model.push_toast(ToastLevel::Error, format!("{label} failed: {err}"), now);
        }
    }
}

/// `ctrl-y`: the model already flipped `terminal_size` to `size`. Resize the open pane, or
/// explain that the size applies to the next `ctrl-t`.
pub fn resize_open_pane(model: &mut Model, size: TerminalPaneSize, env: &TerminalEnv) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    resize_with(model, size, env, &cwd, run);
}

fn resize_with(
    model: &mut Model,
    size: TerminalPaneSize,
    env: &TerminalEnv,
    cwd: &Path,
    mut runner: impl FnMut(&str, &[String], &Path) -> Result<String, String>,
) {
    let now = Instant::now();
    if let Some(pane) = model.terminal_pane.clone() {
        let (program, args) = resize_command(&pane, size, env.rex());
        match runner(program, &args, cwd) {
            Ok(_) => {
                // A window moved below muster is a split pane from now on.
                if let (OpenPane::RexWindow(block), "move") = (&pane, args[0].as_str()) {
                    model.terminal_pane = Some(OpenPane::Rex(block.clone()));
                }
                model.push_toast(
                    ToastLevel::Info,
                    format!("Terminal pane: {}", size.label()),
                    now,
                );
                return;
            }
            // The pane was closed (or the multiplexer is gone): forget it.
            Err(err) => {
                tracing::debug!(%err, "terminal pane resize failed; pane forgotten");
                model.terminal_pane = None;
            }
        }
    }
    let open = model.global_key(Action::OpenTerminal);
    let (why, opens) = if env.has_multiplexer() {
        ("no pane open", "opens one")
    } else {
        (
            "split unavailable without Rex or tmux",
            "opens a full-screen subshell",
        )
    };
    let open = open.map_or_else(String::new, |k| format!("; {k} {opens}"));
    let msg = format!("Terminal pane size: {} ({why}{open})", size.label());
    model.push_toast(ToastLevel::Info, msg, now);
}

#[cfg(test)]
mod tests {
    use muster_core::MusterConfig;

    use super::*;
    use crate::theme::ColorCapability;

    fn model() -> Model {
        Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::Ansi16,
            Instant::now(),
        )
    }

    fn rex_env() -> TerminalEnv {
        TerminalEnv {
            rex_block: Some("blk-42".into()),
            tmux: Some("/tmp/tmux".into()),
            shell: Some("/bin/zsh".into()),
        }
    }

    fn last_toast(m: &Model) -> (ToastLevel, String) {
        let t = m.toasts.last().expect("a toast");
        (t.level, t.message.clone())
    }

    #[test]
    fn b20_terminal_launch_plan_prefers_rex_then_tmux_then_subshell() {
        let cwd = Path::new("/tmp/work");

        let rex_split = plan_terminal_launch(TerminalPaneSize::Split, &rex_env(), cwd);
        assert_eq!(
            rex_split,
            TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "split".into(),
                    "-b".into(),
                    "blk-42".into(),
                    "--split=below".into(),
                    "--ratio=35".into(),
                    "--cwd".into(),
                    "/tmp/work".into(),
                    "--json".into(),
                ],
                label: "Rex split",
            }
        );

        let rex_only = TerminalEnv {
            tmux: None,
            ..rex_env()
        };
        assert_eq!(
            plan_terminal_launch(TerminalPaneSize::Full, &rex_only, cwd),
            TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "window".into(),
                    "new".into(),
                    "muster-shell".into(),
                    "--cwd".into(),
                    "/tmp/work".into(),
                    "--json".into(),
                ],
                label: "Rex window",
            }
        );

        let tmux = TerminalEnv {
            rex_block: None,
            tmux: Some("/tmp/tmux-1".into()),
            shell: Some("/bin/zsh".into()),
        };
        assert_eq!(
            plan_terminal_launch(TerminalPaneSize::Split, &tmux, cwd),
            TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec![
                    "split-window".into(),
                    "-v".into(),
                    "-l".into(),
                    "35%".into(),
                    "-c".into(),
                    "/tmp/work".into(),
                    "-P".into(),
                    "-F".into(),
                    "#{pane_id}".into(),
                ],
                label: "tmux split",
            }
        );

        let none = TerminalEnv {
            rex_block: Some("  ".into()),
            tmux: None,
            shell: Some("/bin/zsh".into()),
        };
        assert_eq!(
            plan_terminal_launch(TerminalPaneSize::Full, &none, cwd),
            TerminalLaunchPlan::Subshell {
                shell: "/bin/zsh".into(),
            }
        );
    }

    /// AC-A1: the direction must be one `rex split` accepts (right, left, above, below).
    #[test]
    fn rex_split_direction_is_one_rex_accepts() {
        let TerminalLaunchPlan::Multiplexer { args, .. } =
            plan_terminal_launch(TerminalPaneSize::Split, &rex_env(), Path::new("/"))
        else {
            panic!("expected rex");
        };
        let dir = args
            .iter()
            .find_map(|a| a.strip_prefix("--split="))
            .expect("--split flag");
        assert!(
            ["right", "left", "above", "below"].contains(&dir),
            "rex rejects --split={dir}"
        );
        assert_eq!(dir, "below");
    }

    #[test]
    fn created_pane_parses_rex_json_and_tmux_pane_id() {
        let rex = r#"{"anchor_id":"block:a","block_ids":["block:new"],"split_ids":["split:1"]}"#;
        assert_eq!(
            created_pane("rex", rex),
            Some(OpenPane::Rex("block:new".into()))
        );
        assert_eq!(created_pane("rex", "not json"), None);
        assert_eq!(
            created_pane("tmux", "%17\n"),
            Some(OpenPane::Tmux("%17".into()))
        );
        assert_eq!(created_pane("tmux", ""), None);
    }

    /// AC-A1: a failing multiplexer command is an error toast, never "Opened …".
    #[test]
    fn failed_split_shows_error_toast_not_opened() {
        let mut m = model();
        open_with(
            &mut m,
            "rex",
            &["split".into()],
            "Rex split",
            Path::new("/"),
            |_, _, _| Err("invalid split direction \"bottom\"".into()),
        );
        let (level, msg) = last_toast(&m);
        assert_eq!(level, ToastLevel::Error);
        assert!(msg.contains("Rex split failed"), "{msg}");
        assert!(!msg.contains("Opened"), "{msg}");
        assert_eq!(m.terminal_pane, None);
    }

    #[test]
    fn successful_split_remembers_the_pane() {
        let mut m = model();
        open_with(
            &mut m,
            "rex",
            &["split".into()],
            "Rex split",
            Path::new("/"),
            |_, _, _| Ok(r#"{"block_ids":["block:7"]}"#.into()),
        );
        assert_eq!(m.terminal_pane, Some(OpenPane::Rex("block:7".into())));
        assert!(last_toast(&m).1.starts_with("Opened Rex split"));
    }

    /// AC-A2: with a pane open, `ctrl-y` zooms that pane (Rex) / toggles its zoom (tmux).
    #[test]
    fn toggle_resizes_the_open_pane() {
        let mut m = model();
        m.terminal_pane = Some(OpenPane::Rex("block:7".into()));
        let mut calls = Vec::new();
        resize_with(
            &mut m,
            TerminalPaneSize::Full,
            &rex_env(),
            Path::new("/"),
            |p, a, _| {
                calls.push((p.to_owned(), a.to_vec()));
                Ok(String::new())
            },
        );
        assert_eq!(
            calls,
            vec![(
                "rex".to_owned(),
                vec!["zoom".into(), "block:7".into(), "--on".into()]
            )]
        );
        assert_eq!(last_toast(&m).1, "Terminal pane: full");

        assert_eq!(
            resize_command(
                &OpenPane::Rex("block:7".into()),
                TerminalPaneSize::Split,
                None
            )
            .1,
            vec!["zoom".to_owned(), "block:7".into(), "--off".into()]
        );
        assert_eq!(
            resize_command(&OpenPane::Tmux("%3".into()), TerminalPaneSize::Full, None),
            (
                "tmux",
                vec!["resize-pane".into(), "-Z".into(), "-t".into(), "%3".into()]
            )
        );
    }

    /// AC-A2: no open pane keeps the old behaviour (size for the next `ctrl-t`) and says so; a
    /// pane that is gone is forgotten.
    #[test]
    fn toggle_without_open_pane_sets_next_size_and_says_so() {
        let mut m = model();
        m.terminal_pane = Some(OpenPane::Rex("block:gone".into()));
        resize_with(
            &mut m,
            TerminalPaneSize::Full,
            &rex_env(),
            Path::new("/"),
            |_, _, _| Err("no such block".into()),
        );
        assert_eq!(m.terminal_pane, None);
        let msg = last_toast(&m).1;
        assert!(
            msg.contains("full") && msg.contains("no pane open"),
            "{msg}"
        );

        let mut runs = 0;
        resize_with(
            &mut m,
            TerminalPaneSize::Split,
            &TerminalEnv::default(),
            Path::new("/"),
            |_, _, _| {
                runs += 1;
                Ok(String::new())
            },
        );
        assert_eq!(runs, 0, "nothing to resize");
        let msg = last_toast(&m).1;
        assert!(msg.contains("split unavailable"), "{msg}");
    }
    /// A window opened at Full size in Rex is recorded, and the next size toggle moves it
    /// below muster as a split pane instead of reporting that no pane is open.
    #[test]
    fn full_size_rex_window_is_tracked_and_toggled() {
        let env = TerminalEnv {
            tmux: None,
            ..rex_env()
        };
        let TerminalLaunchPlan::Multiplexer {
            program,
            args,
            label,
        } = plan_terminal_launch(TerminalPaneSize::Full, &env, Path::new("/tmp/work"))
        else {
            panic!("expected rex");
        };
        let mut m = model();
        open_with(&mut m, program, &args, label, Path::new("/"), |_, a, _| {
            assert!(a.contains(&"--json".to_owned()), "ids are requested: {a:?}");
            Ok(r#"{"window_id":"window:9","block_ids":["block:w1"],"revision":2}"#.into())
        });
        assert_eq!(
            m.terminal_pane,
            Some(OpenPane::RexWindow("block:w1".into()))
        );

        let mut calls = Vec::new();
        let mut toggle = |m: &mut Model, size| {
            resize_with(m, size, &env, Path::new("/"), |p, a, _| {
                calls.push(format!("{p} {}", a.join(" ")));
                Ok(String::new())
            });
        };
        toggle(&mut m, TerminalPaneSize::Split);
        assert_eq!(last_toast(&m).1, "Terminal pane: split");
        assert_eq!(m.terminal_pane, Some(OpenPane::Rex("block:w1".into())));
        toggle(&mut m, TerminalPaneSize::Full);
        assert_eq!(last_toast(&m).1, "Terminal pane: full");
        assert_eq!(
            calls,
            vec![
                "rex move block:w1 below blk-42 --ratio=35",
                "rex zoom block:w1 --on"
            ]
        );
    }
}
