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

use crate::bootstrap::{self, FileReport};
use crate::error::{CliError, ErrorKind};
use crate::output::{Output, shown_json, shown_text};
use crate::summary::Period;
use crate::{
    CategoryAction, Cli, Commands, DaemonAction, FeedAction, ShellTarget, build_cli, daemon,
    doctor, feed, launch, summary, tasks,
};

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
    // `muster mcp` owns stdout for the protocol: nothing else may be printed there.
    if matches!(cli.command, Some(Commands::Mcp)) {
        return match run(cli) {
            Ok((_, code)) => code,
            Err(e) => {
                eprintln!("{e}");
                e.exit_code()
            }
        };
    }
    match run(cli) {
        Ok((out, code)) => {
            if json {
                print_json(&out.json);
            } else if !out.human.is_empty() {
                println!("{}", shown_text(&out.human));
            }
            code
        }
        Err(e) => {
            if json {
                print_json(&e.to_json());
            } else {
                eprintln!("{}", shown_text(&e.to_string()));
            }
            e.exit_code()
        }
    }
}

fn print_json(v: &serde_json::Value) {
    let mut text = serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_owned());
    let mut stdout = std::io::stdout().lock();
    if stdout.is_terminal() {
        text = shown_json(&text);
    }
    let _ = writeln!(stdout, "{text}");
}

fn not_available(what: &str, ticket_hint: &str) -> CliError {
    CliError::user(format!("`muster {what}` is not available in this build"))
        .with_hint(ticket_hint.to_owned())
}

/// Execute a parsed command. Returns the output and the success exit code (doctor exits `1`
/// when a check fails while still printing its report).
pub fn run(cli: Cli) -> Result<(Output, u8), CliError> {
    let launchd_start = matches!(
        cli.command,
        Some(Commands::Daemon {
            action: Some(DaemonAction::Start { launchd: true })
        })
    );
    let paths = match resolve_paths() {
        Ok(paths) => paths,
        Err(e) if launchd_start => {
            return launchd_start_outcome(Err(CliError::user(e.to_string())));
        }
        Err(e) => return Err(CliError::user(e.to_string())),
    };
    let json_mode = cli.json;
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
        Commands::Mcp => crate::mcp::run(&paths).map(|code| (Output::new("", json!(null)), code)),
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
        Commands::Sync {
            provider,
            full,
            status,
        } => {
            let connected = daemon::connected(&paths);
            let provider = provider.map(|p| crate::atlassian::provider_alias(&p));
            if status {
                ok(crate::sync::status(&paths, connected)?)
            } else if connected {
                daemon::delegate_sync(&paths, provider, full)
            } else {
                crate::sync::run_inline(&paths, provider, full, &muster_sync::default_store())
            }
        }
        Commands::Daemon { action } => run_daemon(&paths, action.unwrap_or(DaemonAction::Status)),
        Commands::Feed {
            action: Some(FeedAction::Refresh { source, due }),
            ..
        } if daemon::connected(&paths) => ok(daemon::delegate_refresh(&paths, source, due)?),
        // AI provider keys.
        Commands::Auth {
            provider: Some(p),
            account,
            no_verify,
            ..
        } if p == "ai" => ok(crate::ai::auth_ai(
            &paths,
            account.as_deref(),
            no_verify,
            muster_sync::default_store().as_ref(),
            &muster_ai::ProcessEnv,
            &mut crate::ai::read_key_from_stdin,
        )?),
        Commands::Auth { provider, .. } if provider.as_deref().is_none_or(|p| p == "status") => ok(
            crate::sync::auth_status(&paths, &muster_sync::default_store())?,
        ),
        Commands::Auth {
            provider: Some(p),
            account,
            client_json,
            ..
        } if p == "google" => ok(crate::google_auth::run(
            &paths,
            account,
            client_json,
            &muster_sync::default_store(),
        )?),
        Commands::Auth {
            provider: Some(p),
            account,
            ..
        } if p == "github" => ok(crate::github_auth::auth(
            &paths,
            account,
            &muster_sync::default_store(),
            None,
        )?),
        Commands::Auth {
            provider: Some(p),
            account,
            mode,
            site,
            email,
            client_id,
            ..
        } if p == "atlassian" || p == "jira" => ok(crate::atlassian::auth(
            &paths,
            account,
            &crate::atlassian::AuthOptions {
                mode,
                site,
                email,
                client_id,
            },
            &muster_sync::default_store(),
        )?),
        Commands::Comment { id, text } => {
            ok(crate::comment::comment(&paths, &id, &text.join(" "))?)
        }
        Commands::Auth {
            provider: Some(p),
            account,
            ..
        } if p == "linear" => ok(crate::linear_auth::run(
            &paths,
            account,
            &muster_sync::default_store(),
        )?),
        Commands::Auth { provider, .. } => Err(not_available(
            &format!("auth {}", provider.unwrap_or_default()),
            "provider sign-in ships with each integration; inspect credentials with `muster auth status`",
        )),
        Commands::Add {
            ai: true,
            text,
            create,
            provider,
            model,
            preview,
        } => {
            let (mut store, _report) = bootstrap::bootstrap(&paths)?;
            let config = bootstrap::load_config(&paths)?;
            let secrets = muster_sync::default_store();
            let out = crate::ai_interactive::add(
                &mut store,
                &config.config,
                &text,
                create,
                &crate::ai_interactive::AiOptions {
                    provider,
                    model,
                    preview,
                },
                crate::ai_interactive::AiEnv {
                    env: &muster_ai::ProcessEnv,
                    secrets: secrets.as_ref(),
                },
            )?;
            drop(store);
            if !preview {
                daemon::notify_changed(&paths);
            }
            ok(out)
        }
        Commands::Plan {
            ai: true,
            day,
            week,
            apply,
            provider,
            model,
            preview,
        } => {
            let (mut store, _report) = bootstrap::bootstrap(&paths)?;
            let config = bootstrap::load_config(&paths)?;
            let secrets = muster_sync::default_store();
            let out = crate::ai_interactive::plan(
                &mut store,
                &config.config,
                day.as_deref(),
                week,
                apply,
                &crate::ai_interactive::AiOptions {
                    provider,
                    model,
                    preview,
                },
                crate::ai_interactive::AiEnv {
                    env: &muster_ai::ProcessEnv,
                    secrets: secrets.as_ref(),
                },
            )?;
            drop(store);
            if apply && !preview && plan_wrote(&out) {
                daemon::notify_changed(&paths);
            }
            ok(out)
        }
        other => {
            let is_plan = matches!(other, Commands::Plan { .. });
            let writes = is_write(&other);
            let (mut store, _report) = bootstrap::bootstrap(&paths)?;
            let config = bootstrap::load_config(&paths)?;
            if writes {
                // Push flags edited in config.toml apply to this write, not only after the
                // next sync. Read-only when nothing changed.
                if let Err(e) = muster_sync::engine::mirror_account_settings(
                    &config.config,
                    &store,
                    jiff::Timestamp::now(),
                ) {
                    tracing::warn!(error = %e, "could not refresh sync account settings");
                }
            }
            let urgency = &config.config.urgency;
            let out = match other {
                Commands::Add {
                    text,
                    create,
                    preview,
                    ..
                } => tasks::add(
                    &mut store,
                    &text,
                    create,
                    preview,
                    urgency,
                    Some(&paths.config_file()),
                )?,
                Commands::Ls { query } => tasks::ls(&mut store, query.as_deref(), urgency)?,
                Commands::Today => tasks::today(&mut store, urgency)?,
                Commands::Next => tasks::next(&mut store, urgency)?,
                Commands::Done { ids } => tasks::done(&mut store, &ids, urgency)?,
                Commands::Start { id } => tasks::start(&mut store, &id, urgency)?,
                Commands::Stop => tasks::stop(&mut store)?,
                Commands::Worklog { id } => crate::atlassian::worklog(&mut store, &id)?,
                Commands::Edit { id } => tasks::edit(&mut store, &id, urgency)?,
                Commands::Cal { week } => tasks::cal(&store, week)?,
                Commands::Category { action } => match action.unwrap_or(CategoryAction::List) {
                    CategoryAction::List => crate::category::list(&store)?,
                    CategoryAction::Add { name, color, icon } => {
                        crate::category::add(&mut store, &name, color, icon)?
                    }
                    CategoryAction::Rename { old, new } => {
                        crate::category::rename(&mut store, &old, &new)?
                    }
                    CategoryAction::Rm { name, yes } => {
                        crate::category::rm(&mut store, &name, yes)?
                    }
                },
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
                    ai,
                    no_ai,
                    provider,
                    model,
                    preview,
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
                    let mode = if no_ai {
                        summary::Mode::NoAi
                    } else if ai {
                        summary::Mode::Ai
                    } else {
                        summary::Mode::Auto
                    };
                    summary::run(
                        &store,
                        &config,
                        &summary::SummaryArgs {
                            period,
                            mode,
                            provider,
                            model,
                            preview,
                            copy,
                            json: json_mode,
                        },
                    )?
                }
                _ => return Err(CliError::internal("unhandled command")),
            };
            drop(store);
            // `plan --apply` with nothing to plan wrote nothing: no spurious `db_changed`
            // for every TUI.
            if writes && (!is_plan || plan_wrote(&out)) {
                // Instant refresh for open TUIs; returns at once when no daemon runs.
                daemon::notify_changed(&paths);
            }
            ok(out)
        }
    }
}

/// Whether a `plan` output reports blocks written to SQLite.
fn plan_wrote(out: &Output) -> bool {
    out.json["written"].as_u64().is_some_and(|n| n > 0)
}

/// Commands that write SQLite (followed by a best-effort `notify_changed` to the daemon).
fn is_write(cmd: &Commands) -> bool {
    match cmd {
        Commands::Add { preview, .. } => !preview,
        Commands::Plan { apply, .. } => *apply,
        Commands::Done { .. } | Commands::Start { .. } | Commands::Stop | Commands::Edit { .. } => {
            true
        }
        Commands::Worklog { .. } => true,
        Commands::Category { action } => !matches!(action, None | Some(CategoryAction::List)),
        Commands::Feed { action, .. } => matches!(
            action,
            Some(
                FeedAction::Refresh { .. }
                    | FeedAction::SyncConfig
                    | FeedAction::Import { .. }
                    | FeedAction::Mute { .. }
                    | FeedAction::Unmute { .. }
            )
        ),
        _ => false,
    }
}

/// `muster daemon <action>`.
fn run_daemon(paths: &MusterPaths, action: DaemonAction) -> Result<(Output, u8), CliError> {
    match action {
        DaemonAction::Status => Ok((daemon::status(paths), 0)),
        DaemonAction::Stop => Ok((daemon::stop(paths)?, 0)),
        DaemonAction::Uninstall { no_unload } => Ok((daemon::uninstall(no_unload)?, 0)),
        DaemonAction::Install { no_load } => {
            let config = bootstrap::load_config(paths)?;
            Ok((daemon::install(paths, &config, no_load)?, 0))
        }
        DaemonAction::Start { launchd } => {
            let _log = init_file_logging(paths.logs_dir(), Vec::new()).ok();
            let started = (|| {
                let (store, _) = bootstrap::bootstrap(paths)?;
                drop(store);
                let config = bootstrap::load_config(paths)?;
                daemon::start(paths, config, launchd)
            })();
            if launchd {
                launchd_start_outcome(started)
            } else {
                started.map(|out| (out, 0))
            }
        }
    }
}

/// Exit policy for `muster daemon start --launchd` (the LaunchAgent uses
/// `KeepAlive.SuccessfulExit = false`): a permanent startup error (user error: invalid config,
/// socket path too long, no home directory) is logged to stderr (`daemon.err.log`) and exits `0`
/// so launchd does not respawn the agent every `ThrottleInterval`. Internal errors (e.g. the
/// database is briefly unavailable) keep their non-zero exit and are retried by launchd.
fn launchd_start_outcome(started: Result<Output, CliError>) -> Result<(Output, u8), CliError> {
    match started {
        Ok(out) => Ok((out, 0)),
        Err(e) if e.kind == ErrorKind::User => {
            tracing::error!(error = %e, "daemon start failed permanently; not asking launchd to restart");
            eprintln!(
                "{e}\nmuster daemon: permanent startup error; exiting 0 so launchd does not restart the agent. Fix the problem, then run `muster daemon install` again."
            );
            Ok((
                Output::new(
                    "",
                    json!({ "started": false, "restart": false, "error": e.to_json()["error"] }),
                ),
                0,
            ))
        }
        Err(e) => Err(e),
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
    bootstrap::write_default_config_files(paths, force, &mut files)?;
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
            "rewritten": report.files.rewritten.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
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
        // The TUI applies the `[workspaces.*]` privacy keys itself and shows any warning.
        let (store, _) = bootstrap::bootstrap_without_reconcile(paths)?;
        drop(store);
    }
    let config = bootstrap::load_config(paths)?;
    muster_tui::run(&config, paths, no_color).map_err(CliError::from)
}
