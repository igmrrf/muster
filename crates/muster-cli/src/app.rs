//! Command dispatch: argument parsing with stable exit codes, the silent first-run bootstrap, and
//! routing to the synchronous command modules (SPEC §12.5, §13.2, §14).

use std::ffi::OsString;
use std::io::{IsTerminal as _, Write as _};

use clap::Parser as _;
use clap::error::ErrorKind as ClapErrorKind;
use clap_complete::{Shell, generate};
use muster_core::MusterPaths;
use muster_daemon::{init_file_logging, resolve_paths};
use muster_tui::onboarding::{OnboardingEnv, run_onboarding};
use muster_tui::shell_setup::{
    GhSignal, InstallOutcome, ShellEnv, ShellProbe, ai_key_signals, install_shell_block,
};
use serde_json::json;

use crate::bootstrap::{self, ConfigSeed, FileReport};
use crate::error::CliError;
use crate::output::Output;
use crate::summary::Period;
use crate::{Cli, Commands, ShellTarget, build_cli, doctor, feed, launch, summary, tasks};

/// Parse `args` and run; returns the process exit code. All printing happens here.
pub fn main_with_args(args: Vec<OsString>) -> u8 {
    let json = args.iter().any(|a| a == "--json");
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(err) => {
            return match err.kind() {
                ClapErrorKind::DisplayHelp
                | ClapErrorKind::DisplayVersion
                | ClapErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    let _ = err.print();
                    0
                }
                _ => {
                    if json {
                        let rendered = err.render().to_string();
                        let message = rendered
                            .lines()
                            .take_while(|l| !l.starts_with("Usage:"))
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let message = message.trim_start_matches("error: ").to_owned();
                        let usage = rendered
                            .lines()
                            .find(|l| l.starts_with("Usage:"))
                            .unwrap_or("Usage: muster --help")
                            .to_owned();
                        let e = CliError::user(message).with_hint(usage);
                        print_json(&e.to_json());
                    } else {
                        let _ = err.print();
                    }
                    1
                }
            };
        }
    };
    let json = cli.json;
    match run(cli) {
        Ok((out, code)) => {
            if json {
                print_json(&out.json);
            } else if !out.human.is_empty() {
                println!("{}", out.human);
            }
            code
        }
        Err(e) => {
            if json {
                print_json(&e.to_json());
            } else {
                eprintln!("{e}");
            }
            e.exit_code()
        }
    }
}

fn print_json(v: &serde_json::Value) {
    let text = serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_owned());
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
}

fn not_available(what: &str, ticket_hint: &str) -> CliError {
    CliError::user(format!("`muster {what}` is not available in this build"))
        .with_hint(ticket_hint.to_owned())
}

/// Execute a parsed command. Returns the output and the success exit code (doctor exits `1`
/// when a check fails while still printing its report).
pub fn run(cli: Cli) -> Result<(Output, u8), CliError> {
    let paths = resolve_paths().map_err(|e| CliError::user(e.to_string()))?;
    let Some(command) = cli.command else {
        return run_tui(&paths, cli.no_color).map(|()| (Output::new("", json!(null)), 0));
    };
    let ok = |o: Output| Ok((o, 0));
    match command {
        Commands::Doctor => {
            let env = ShellEnv::from_process();
            let lookup = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
            let checks = doctor::collect(&paths, &env, &lookup);
            let (out, failed) = doctor::render(&checks);
            Ok((out, u8::from(failed)))
        }
        Commands::Completions { shell, install } => ok(completions(shell, install)?),
        Commands::Launch { dry_run } => {
            let config = muster_daemon::load_all(&paths)?;
            ok(launch::launch(&config.config.launch, dry_run)?)
        }
        Commands::Init {
            defaults,
            no_shell,
            force,
        } => ok(init(&paths, defaults, no_shell, force)?),
        Commands::Plan { ai: true, .. } => Err(CliError::user(
            "AI plan re-roll (--ai) is not available in this build",
        )
        .with_hint("drop --ai: the deterministic planner always runs")),
        Commands::Sync { .. } => Err(not_available(
            "sync",
            "provider sync ships in a later release",
        )),
        Commands::Daemon { .. } => Err(not_available(
            "daemon",
            "the background daemon ships in a later release; the TUI works standalone",
        )),
        Commands::Auth { .. } => Err(not_available(
            "auth",
            "integration auth ships in a later release",
        )),
        Commands::Add { ai: true, .. } => Err(CliError::user(
            "AI parsing (--ai) is not available in this build",
        )
        .with_hint("drop --ai: the deterministic quick-add parser always runs")),
        Commands::Summary { ai: true, .. } => Err(CliError::user(
            "AI summaries (--ai) are not available in this build",
        )
        .with_hint("use --no-ai for the template summary")),
        other => {
            let (mut store, _report) = bootstrap::bootstrap(&paths)?;
            let config = bootstrap::load_config(&paths)?;
            let urgency = &config.config.urgency;
            let out = match other {
                Commands::Add {
                    text,
                    create,
                    preview,
                    ..
                } => tasks::add(&mut store, &text, create, preview, urgency)?,
                Commands::Ls { query } => tasks::ls(&mut store, query.as_deref(), urgency)?,
                Commands::Today => tasks::today(&mut store, urgency)?,
                Commands::Next => tasks::next(&mut store, urgency)?,
                Commands::Done { ids } => tasks::done(&mut store, &ids, urgency)?,
                Commands::Start { id } => tasks::start(&mut store, &id, urgency)?,
                Commands::Stop => tasks::stop(&mut store)?,
                Commands::Edit { id } => tasks::edit(&mut store, &id, urgency)?,
                Commands::Cal { week } => tasks::cal(&store, week)?,
                Commands::Plan {
                    day, week, apply, ..
                } => crate::plan::run(&mut store, &config.config, day.as_deref(), week, apply)?,
                Commands::Feed {
                    source,
                    sort,
                    limit,
                    all,
                    action,
                } => feed::run(
                    &paths,
                    &mut store,
                    &config.feeds,
                    feed::FeedArgs {
                        source,
                        sort,
                        limit,
                        all,
                        action,
                    },
                )?,
                Commands::Summary {
                    weekly,
                    standup,
                    copy,
                    ..
                } => {
                    let period = if weekly {
                        Period::Weekly
                    } else if standup {
                        Period::Standup
                    } else {
                        Period::Daily
                    };
                    let mut out = summary::summary(&store, period)?;
                    if copy {
                        let text = out.json["text"].as_str().unwrap_or_default().to_owned();
                        let tool = summary::copy_to_clipboard(&text)?;
                        out.json["copied"] = json!(true);
                        out.human
                            .push_str(&format!("\n(copied to clipboard via {tool})"));
                    }
                    out
                }
                _ => return Err(CliError::internal("unhandled command")),
            };
            ok(out)
        }
    }
}

fn shell_kind(target: ShellTarget) -> muster_tui::shell_setup::ShellKind {
    match target {
        ShellTarget::Zsh => muster_tui::shell_setup::ShellKind::Zsh,
        ShellTarget::Bash => muster_tui::shell_setup::ShellKind::Bash,
        ShellTarget::Fish => muster_tui::shell_setup::ShellKind::Fish,
    }
}

/// `muster completions <shell> [--install]`.
fn completions(target: ShellTarget, install: bool) -> Result<Output, CliError> {
    if !install {
        let shell = match target {
            ShellTarget::Zsh => Shell::Zsh,
            ShellTarget::Bash => Shell::Bash,
            ShellTarget::Fish => Shell::Fish,
        };
        let mut buf = Vec::new();
        generate(shell, &mut build_cli(), "muster", &mut buf);
        let script = String::from_utf8_lossy(&buf).trim_end().to_owned();
        return Ok(Output::new(
            script.clone(),
            json!({ "shell": shell_kind(target).name(), "script": script }),
        ));
    }
    let mut env = ShellEnv::from_process();
    env.shell = Some(shell_kind(target).name().to_owned());
    let probe = ShellProbe::probe(&env);
    let outcome = install_shell_block(&probe, true)?;
    let mut lines = Vec::new();
    let status = match &outcome {
        InstallOutcome::Installed { rc, lines: added } => {
            lines.push(format!("Added to {}:", rc.display()));
            lines.extend(added.iter().map(|l| format!("  {l}")));
            "installed"
        }
        InstallOutcome::AlreadyInstalled { rc } => {
            lines.push(format!(
                "Already installed in {} (nothing changed)",
                rc.display()
            ));
            "already_installed"
        }
        InstallOutcome::Unsupported => {
            lines.push("Could not determine the rc file (is HOME set?)".to_owned());
            "unsupported"
        }
    };
    if probe.mr.is_taken() {
        lines.push(String::new());
        lines.extend(probe.directives());
    }
    lines.push("Restart your shell (or source the rc file) to use it.".to_owned());
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "shell": shell_kind(target).name(),
            "status": status,
            "rc": probe.rc_path.as_ref().map(|p| p.display().to_string()),
            "mr_alias": probe.mr.is_free(),
            "mr_taken": probe.mr.is_taken(),
        }),
    ))
}

fn onboarding_env(
    paths: &MusterPaths,
    no_shell: bool,
    existing_config: bool,
    force: bool,
    opens_home: bool,
) -> (OnboardingEnv, ShellProbe) {
    let shell_env = ShellEnv::from_process();
    let probe = ShellProbe::probe(&shell_env);
    let env = OnboardingEnv {
        probe: probe.clone(),
        ai_keys: ai_key_signals(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())),
        gh: GhSignal::probe(&shell_env),
        no_shell,
        existing_config,
        force,
        now: None,
        existing: bootstrap::existing_data(paths),
        opens_home,
    };
    (env, probe)
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// `muster init [--defaults] [--no-shell] [--force]`.
fn init(
    paths: &MusterPaths,
    defaults: bool,
    no_shell: bool,
    force: bool,
) -> Result<Output, CliError> {
    let _log = init_file_logging(paths.logs_dir(), Vec::new()).ok();
    let existing_config = paths.config_file().exists();
    let (env, probe) = onboarding_env(paths, no_shell, existing_config, force, false);
    if !defaults && interactive() {
        let initial = muster_daemon::load_all(paths).unwrap_or_default();
        let outcome = run_onboarding(&initial, env).map_err(CliError::from)?;
        let report = bootstrap::apply_onboarding(paths, &outcome, &probe, force, no_shell)?;
        let lines = bootstrap::summary_lines(&report, &probe, no_shell, paths);
        return Ok(Output::new(
            lines.join("\n"),
            json!({ "mode": "wizard", "skipped": report.skipped, "summary": lines }),
        ));
    }
    let mut files = FileReport::default();
    bootstrap::write_config_files(paths, &ConfigSeed::default(), force, &mut files)?;
    bootstrap::open_store(paths, &mut files)?;
    let report = bootstrap::ApplyReport {
        files,
        ..bootstrap::ApplyReport::default()
    };
    let mut lines = vec![
        "muster init (headless): safe defaults written; shell rc files not modified.".to_owned(),
    ];
    lines.extend(bootstrap::summary_lines(&report, &probe, no_shell, paths));
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "mode": "headless",
            "created": report.files.created.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "kept": report.files.kept.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "backed_up": report.files.backed_up.iter().map(|(a, b)| json!({"file": a.display().to_string(), "backup": b.display().to_string()})).collect::<Vec<_>>(),
            "db_created": report.files.db_created,
            "shell_directives": if no_shell { Vec::new() } else { probe.directives() },
        }),
    ))
}

/// `muster` with no subcommand: first-run wizard (TTY, no config and no DB) or silent bootstrap,
/// then the TUI.
fn run_tui(paths: &MusterPaths, no_color: bool) -> Result<(), CliError> {
    let _log = init_file_logging(paths.logs_dir(), Vec::new()).ok();
    if bootstrap::is_first_run(paths) && interactive() {
        let (env, probe) = onboarding_env(paths, false, false, false, true);
        let outcome =
            run_onboarding(&muster_core::MusterConfig::default(), env).map_err(CliError::from)?;
        let report = bootstrap::apply_onboarding(paths, &outcome, &probe, false, false)?;
        tracing::info!(skipped = report.skipped, "first-run onboarding applied");
        for w in &report.warnings {
            tracing::warn!("first-run onboarding: {w}");
        }
    } else {
        let (store, _) = bootstrap::bootstrap(paths)?;
        drop(store);
    }
    let config = bootstrap::load_config(paths)?;
    muster_tui::run(&config, paths, no_color).map_err(CliError::from)
}
