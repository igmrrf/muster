//! Crossterm terminal lifecycle, 60 fps capped Elm event loop, off-thread DB worker wiring,
//! `$EDITOR` suspend/resume, OSC 52 clipboard output, shell shortcuts, and safe `ctrl-z`
//! suspend/resume (SPEC §6.2, §11 #16, §12.3, §13.2).

use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use muster_core::{MusterConfig, MusterPaths};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::{Terminal, TerminalOptions, Viewport};

use crate::daemon_link::{DaemonLink, LinkCmd, is_local_write};
use crate::db::{DbRequest, DbWorker};
use crate::editor::{ShellShortcutResult, encode_osc52, run_external_editor, run_shell_shortcut};
use crate::feeds::worker::{FeedRequest, FeedWorker, FeedWorkerConfig};
use crate::home::worker::WidgetWorker;
use crate::model::{EffectCmd, Message, Model};
use crate::motion::MotionEngine;
use crate::opener::{SystemOpener, UrlOpener};
use crate::term_backend::AnchoredBackend;
use crate::theme::ColorCapability;
use crate::view;

/// A TUI screen on backend `B`, with complex grapheme clusters anchored.
type ScreenTerminal<B> = Terminal<AnchoredBackend<B>>;

/// The TUI terminal: crossterm on stdout.
type Tui = ScreenTerminal<CrosstermBackend<Stdout>>;

/// 60 fps frame interval (~16 ms).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Idle poll interval when no animations or pending prefixes are active (keeps idle CPU < 1%).
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Run the interactive Muster TUI shell.
pub fn run_tui(config: &MusterConfig, paths: &MusterPaths, no_color_flag: bool) -> Result<()> {
    let color_cap = ColorCapability::detect(no_color_flag || config.config.ui.no_color);
    let now = Instant::now();
    let mut model = Model::new(config.clone(), Some(paths.themes_dir()), color_cap, now);
    model.time.export_dir = paths.db_file().parent().map(|dir| dir.join("exports"));
    model.init_home(paths.home_file(), paths.config_file(), now);
    model.set_workspace_trash_file(Some(paths.state_dir.join("workspace-config-trash.toml")));
    let mut motion = MotionEngine::new(config.config.ui.animations);
    // Stray fd 2 writes (macOS NSLog on notification post) go to a log file while the
    // alternate screen is up instead of corrupting the rendered screen.
    crate::stderr_redirect::configure_sink(Some(
        &paths
            .logs_dir()
            .join(crate::stderr_redirect::SINK_FILE_NAME),
    ));
    let widgets = WidgetWorker::spawn(Some(paths.state_dir.join("weather-cache.json")));
    // Feeds: cached rows load at once (no network); the first Home visit schedules a refresh.
    model.init_feeds(Some(paths.feeds_file()));
    let feeds = FeedWorker::spawn(FeedWorkerConfig::new(
        paths.db_file(),
        config.feeds.clone(),
        Some(paths.feeds_file()),
    ));
    feeds.send(FeedRequest::LoadCache);

    // AI requests: real process env and the configured secret store.
    let ai_worker = crate::ai_worker::AiWorker::spawn();
    model.ai.env = std::sync::Arc::new(muster_ai::ProcessEnv);
    model.ai.secrets = muster_sync::default_store();

    // Hand-edited `[workspaces.<slug>]` privacy keys (`kind`, `ai`, `ai_provider`) apply to the
    // existing workspaces before the first snapshot loads or any AI request is built.
    // Later hand edits are picked up by `home::config_watch`, which compares the file's text
    // with the text applied here; a file that does not load is compared again on the first poll.
    let text = crate::home::config_watch::read_config_text(&paths.config_file()).ok();
    let fresh = text
        .as_ref()
        .and_then(|t| crate::home::config_watch::parse_config_text(t.as_deref()).ok());
    if fresh.is_some() {
        model.home.settings.config_watch.seen = text;
    }
    match muster_store::Store::open(paths.db_file()) {
        Ok(mut store) => {
            let current = fresh.as_ref().unwrap_or(&config.config);
            let warnings = muster_daemon::reconcile_workspace_tables(current, &mut store);
            model.toast_workspace_config_warnings(warnings, now);
        }
        Err(e) => tracing::warn!(error = %e, "cannot open the database to apply workspace keys"),
    }
    let db = DbWorker::spawn_path(paths.db_file())?;
    db.send(DbRequest::LoadSnapshot);
    // Daemon socket subscription + scheduler lease participation.
    let link = DaemonLink::spawn(paths.clone(), config.clone());
    // Scheduled work (feed refresh, reminder polling) waits for the link's first lease report so
    // a second TUI never polls during startup.
    model.daemon.lease_held = false;

    // Inline reader images: one graphics-capability query (Kitty / Sixel / iTerm2) before the
    // event loop reads stdin; skipped in tmux / non-ttys, short timeout. It runs inside crossterm
    // raw mode (pristine termios saved first, restored by `leave_terminal`), and replies that
    // arrive after the timeout are dropped from the key stream by the reply filter. It runs on
    // the alternate screen, which is cleared before the first paint, so a terminal that prints
    // the query instead of answering it (Terminal.app) leaves nothing in the shell.
    let started = with_panic_hook_installed(install_panic_hook, || {
        start_screen(
            enter_terminal,
            || crate::feeds::images::probe_terminal_graphics(config.config.ui.images),
            |terminal: &mut Tui| terminal.clear().context("failed to clear after the probe"),
        )
    });
    let (mut terminal, probe) = match started {
        Ok(started) => started,
        Err(err) => {
            // Raw mode may be on even when entering the alternate screen failed.
            let _ = disable_raw_mode();
            return Err(err);
        }
    };
    let mut reply_filter =
        crate::feeds::images::ProbeReplyFilter::new(probe.queried, Instant::now());
    model.set_image_picker(probe.picker);

    // A hung-up terminal (closed window, `screen -X quit`) leaves crossterm spinning on
    // end-of-file reads, so exit from a watcher thread like the default SIGHUP action would.
    #[cfg(unix)]
    let _ = crate::tty_watch::spawn_exit_on_hangup(Some(paths.logs_dir()));
    let fx = Fx {
        db: &db,
        widgets: &widgets,
        feeds: &feeds,
        link: &link,
        ai: &ai_worker,
    };
    let loop_result = run_event_loop(
        &mut terminal,
        &mut model,
        &mut motion,
        &fx,
        &mut reply_filter,
    );
    let restore_result = leave_terminal(&mut terminal);

    db.send(DbRequest::Shutdown);
    link.shutdown();
    // Let an in-flight Focus/DND shortcut (e.g. "off" from `[s] Stop timer & quit`) finish.
    crate::mac_shortcut::RUNNER.wait_pending(crate::mac_shortcut::EXIT_WAIT);

    loop_result?;
    restore_result?;
    Ok(())
}

fn run_event_loop(
    terminal: &mut Tui,
    model: &mut Model,
    motion: &mut MotionEngine,
    fx: &Fx<'_>,
    reply_filter: &mut crate::feeds::images::ProbeReplyFilter,
) -> Result<()> {
    let mut last_frame = Instant::now();
    let (db, widgets, feeds, link) = (fx.db, fx.widgets, fx.feeds, fx.link);

    loop {
        let now = Instant::now();

        // Drain off-thread DB responses without blocking the UI thread.
        for resp in db.drain_responses() {
            if is_local_write(&resp) {
                link.send(LinkCmd::NotifyChanged);
            }
            let cmds = model.update(Message::Db(resp), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // Daemon events (db_changed, reminders) and lease/connection changes.
        for ev in link.drain() {
            let cmds = model.update(Message::Daemon(ev), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // Async Home widget results (weather, command, system, pinned files).
        for resp in widgets.drain() {
            let cmds = model.update(Message::Widget(resp), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // Feed worker results (cache, refresh, article, comments).
        for resp in feeds.drain() {
            if crate::daemon_link::is_feed_write(&resp) {
                link.send(LinkCmd::NotifyChanged);
            }
            let cmds = model.update(Message::Feed(resp), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // AI request progress.
        for ev in fx.ai.drain() {
            let cmds = model.update(Message::Ai(ev), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // Settings can toggle `ui.animations` live.
        let want_motion = model.config.config.ui.animations;
        if want_motion != motion.is_enabled() && (want_motion || motion.is_enabled()) {
            let next = MotionEngine::new(want_motion);
            if next.is_enabled() != motion.is_enabled() {
                *motion = next;
            }
        }

        if model.should_quit {
            break;
        }

        // Render only on state change or active animation tick, capped at 60 fps.
        let elapsed = now.saturating_duration_since(last_frame);
        let should_render = model.dirty || (motion.is_active() && elapsed >= FRAME_INTERVAL);
        if should_render && (model.dirty || elapsed >= FRAME_INTERVAL) {
            terminal.draw(|frame| {
                let area = frame.area();
                view::render(frame, model);
                if motion.is_active() {
                    motion.process(elapsed, frame.buffer_mut(), area);
                }
            })?;
            model.dirty = false;
            last_frame = now;
        }

        // A buffered burst that was not a late probe reply is replayed as normal keys.
        for key in reply_filter.flush_stale(Instant::now()) {
            let cmds = model.update(Message::Key(key), Instant::now());
            handle_effects(terminal, model, motion, fx, cmds)?;
        }

        // Compute adaptive poll timeout: 16ms during animation, 50ms when idle.
        let poll_wait =
            if motion.is_active() || model.pending_prefix.is_some() || reply_filter.is_pending() {
                FRAME_INTERVAL
            } else {
                IDLE_POLL_INTERVAL
            };

        if event::poll(poll_wait).context("crossterm event poll failed")? {
            let ev = event::read().context("crossterm event read failed")?;
            let ev_now = Instant::now();
            match ev {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    // Late replies to the startup graphics probe never reach the model.
                    for key in reply_filter.push(key, ev_now) {
                        let cmds = model.update(Message::Key(key), ev_now);
                        handle_effects(terminal, model, motion, fx, cmds)?;
                    }
                }
                Event::Mouse(mouse) => {
                    let cmds = model.update(Message::Mouse(mouse), ev_now);
                    handle_effects(terminal, model, motion, fx, cmds)?;
                }
                Event::Resize(w, h) => {
                    let cmds = model.update(Message::Resize(w, h), ev_now);
                    handle_effects(terminal, model, motion, fx, cmds)?;
                }
                _ => {}
            }
        }

        // Periodic tick for 300ms which-key, toast expiry, and 2s WAL data_version check.
        let tick_now = Instant::now();
        let tick_cmds = model.update(Message::Tick(tick_now), tick_now);
        handle_effects(terminal, model, motion, fx, tick_cmds)?;

        if model.should_quit {
            break;
        }
    }

    Ok(())
}

/// Background workers that effects are dispatched to.
struct Fx<'a> {
    db: &'a DbWorker,
    widgets: &'a WidgetWorker,
    feeds: &'a FeedWorker,
    link: &'a DaemonLink,
    ai: &'a crate::ai_worker::AiWorker,
}

fn handle_effects(
    terminal: &mut Tui,
    model: &mut Model,
    motion: &mut MotionEngine,
    fx: &Fx<'_>,
    cmds: Vec<EffectCmd>,
) -> Result<()> {
    for cmd in cmds {
        match cmd {
            EffectCmd::Db(req) => fx.db.send(req),
            EffectCmd::Widget(req) => fx.widgets.send(req),
            EffectCmd::Feed(req) => fx.feeds.send(req),
            EffectCmd::TriggerMotion(crate::motion::MotionEvent::NewsRefresh) => {
                let areas = model.feeds.news_rects.borrow().clone();
                motion.trigger_news_fade(model.preset, model.theme.tokens.bg, &areas);
            }
            EffectCmd::Daemon(cmd) => fx.link.send(cmd),
            EffectCmd::Ai(job) => fx.ai.send(job),
            EffectCmd::TriggerMotion(ev) => {
                motion.trigger(
                    model.preset,
                    ev,
                    model.theme.tokens.bg,
                    model.theme.tokens.accent,
                );
            }
            EffectCmd::OpenExternalEditor(task) => {
                leave_terminal(terminal)?;
                let res = run_external_editor(&task, None).map_err(|e| e.to_string());
                reenter_terminal(terminal)?;
                let follow_up =
                    model.update(Message::EditorFinished(Box::new(res)), Instant::now());
                handle_effects(terminal, model, motion, fx, follow_up)?;
            }
            EffectCmd::RunShellShortcut {
                slot,
                command,
                task,
            } => {
                let res = match run_shell_shortcut(slot, &command, &task) {
                    Ok(r) => r,
                    Err(e) => ShellShortcutResult {
                        slot,
                        success: false,
                        output: e.to_string(),
                    },
                };
                let follow_up = model.update(Message::ShellFinished(res), Instant::now());
                handle_effects(terminal, model, motion, fx, follow_up)?;
            }
            EffectCmd::CopyOsc52(text) => {
                let seq = encode_osc52(&text);
                let _ = io::stdout().write_all(seq.as_bytes());
                let _ = io::stdout().flush();
            }
            EffectCmd::OpenUrl(url) => {
                // Injectable opener: `MUSTER_URL_OPENER` swaps the platform launcher; http(s) only.
                if let Err(err) = SystemOpener::from_env().open(&url) {
                    model.push_toast(
                        crate::model::ToastLevel::Error,
                        format!("Open link failed: {err}"),
                        Instant::now(),
                    );
                }
            }
            EffectCmd::Suspend => {
                if suspend_terminal(terminal)? == SuspendOutcome::NotSupported {
                    model.push_toast(
                        crate::model::ToastLevel::Warn,
                        "Suspend unavailable (no job-control shell) — press ctrl-t for terminal pane",
                        Instant::now(),
                    );
                }
                model.dirty = true;
            }
            EffectCmd::OpenTerminal { size } => {
                open_terminal_pane(terminal, model, size)?;
            }
            EffectCmd::Quit => {
                model.should_quit = true;
            }
            EffectCmd::Notify(list) => post_notifications(&model.config.config.notifications, list),
            EffectCmd::RunMacShortcut(name) => {
                let program = &model.config.config.focus.shortcuts_command;
                let _ = crate::mac_shortcut::RUNNER.run(program, &name);
            }
        }
    }
    Ok(())
}

/// Post notifications off the UI thread so a slow notification backend never stalls rendering.
fn post_notifications(
    cfg: &muster_core::config::NotificationsConfig,
    list: Vec<muster_daemon::Notification>,
) {
    let notifier = muster_daemon::notifier_from_config(cfg);
    let _ = std::thread::Builder::new()
        .name("muster-notify".to_owned())
        .spawn(move || {
            for n in &list {
                if let Err(err) = notifier.notify(n) {
                    tracing::warn!(%err, "failed to post notification");
                }
            }
        });
}

fn enter_terminal() -> Result<Tui> {
    enable_raw_mode().context("failed to enable raw terminal mode")?;
    open_screen(CrosstermBackend::new(io::stdout()), Viewport::Fullscreen)
}

fn leave_terminal(terminal: &mut Tui) -> Result<()> {
    close_screen(terminal, disable_raw_mode)
}

fn reenter_terminal(terminal: &mut Tui) -> Result<()> {
    enable_raw_mode().context("failed to re-enable raw mode after resume")?;
    resume_screen(terminal)
}

/// Enter the alternate screen on `backend`, wrapped in the anchored backend, and divert stderr
/// while the screen is up. Raw mode is the caller's (it needs a real tty).
fn open_screen<B>(mut backend: B, viewport: Viewport) -> Result<ScreenTerminal<B>>
where
    B: Backend + Write,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    execute!(backend, EnterAlternateScreen, EnableMouseCapture)
        .context("failed to enter alternate screen")?;
    let backend = AnchoredBackend::new(backend);
    let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport })
        .context("failed to initialize ratatui terminal")?;
    terminal.clear().context("failed to clear terminal")?;
    crate::stderr_redirect::divert();
    Ok(terminal)
}

/// Point stderr back at the terminal, then leave the alternate screen (`$EDITOR`, `ctrl-z`,
/// exit). `raw_off` turns raw mode off in between.
fn close_screen<B>(
    terminal: &mut ScreenTerminal<B>,
    raw_off: impl FnOnce() -> io::Result<()>,
) -> Result<()>
where
    B: Backend + Write,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    crate::stderr_redirect::restore();
    raw_off().context("failed to disable raw terminal mode")?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )
    .context("failed to leave alternate screen")?;
    terminal.show_cursor().context("failed to restore cursor")?;
    Ok(())
}

/// Re-enter the alternate screen after `$EDITOR` / `ctrl-z` and divert stderr again.
fn resume_screen<B>(terminal: &mut ScreenTerminal<B>) -> Result<()>
where
    B: Backend + Write,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        EnableMouseCapture
    )
    .context("failed to re-enter alternate screen after resume")?;
    terminal.clear().context("failed to redraw after resume")?;
    crate::stderr_redirect::divert();
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuspendOutcome {
    Suspended,
    NotSupported,
}

fn suspend_outcome_from_run(success: bool, elapsed: Duration) -> SuspendOutcome {
    if success && elapsed >= Duration::from_millis(100) {
        SuspendOutcome::Suspended
    } else {
        SuspendOutcome::NotSupported
    }
}

/// Suspend to the parent shell on `ctrl-z` without using any `unsafe` code.
fn suspend_terminal(terminal: &mut Tui) -> Result<SuspendOutcome> {
    #[cfg(not(unix))]
    {
        let _ = terminal;
        return Ok(SuspendOutcome::NotSupported);
    }
    #[cfg(unix)]
    {
        leave_terminal(terminal)?;
        let before = Instant::now();
        let pid = std::process::id().to_string();
        let ok = std::process::Command::new("kill")
            .args(["-TSTP", &pid])
            .status()
            .is_ok_and(|s| s.success());
        let elapsed = before.elapsed();
        reenter_terminal(terminal)?;
        Ok(suspend_outcome_from_run(ok, elapsed))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TerminalLaunchPlan {
    Multiplexer {
        program: &'static str,
        args: Vec<String>,
        label: &'static str,
    },
    Subshell {
        shell: String,
    },
}

fn plan_terminal_launch(
    size: crate::model::TerminalPaneSize,
    rex_block: Option<&str>,
    tmux: Option<&str>,
    shell: Option<&str>,
    cwd: &std::path::Path,
) -> TerminalLaunchPlan {
    let cwd_str = cwd.to_string_lossy().into_owned();
    if let Some(block) = rex_block.map(str::trim).filter(|s| !s.is_empty()) {
        return match size {
            crate::model::TerminalPaneSize::Split => TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "split".into(),
                    "-b".into(),
                    block.to_owned(),
                    "--split=bottom".into(),
                    "--ratio=35".into(),
                    "--cwd".into(),
                    cwd_str,
                ],
                label: "Rex split",
            },
            crate::model::TerminalPaneSize::Full => TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "window".into(),
                    "new".into(),
                    "muster-shell".into(),
                    "--cwd".into(),
                    cwd_str,
                ],
                label: "Rex window",
            },
        };
    }
    if let Some(_tmux) = tmux.map(str::trim).filter(|s| !s.is_empty()) {
        return match size {
            crate::model::TerminalPaneSize::Split => TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec![
                    "split-window".into(),
                    "-v".into(),
                    "-l".into(),
                    "35%".into(),
                    "-c".into(),
                    cwd_str,
                ],
                label: "tmux split",
            },
            crate::model::TerminalPaneSize::Full => TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec!["new-window".into(), "-c".into(), cwd_str],
                label: "tmux window",
            },
        };
    }
    let shell = shell
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/bin/sh")
        .to_owned();
    TerminalLaunchPlan::Subshell { shell }
}

fn open_terminal_pane(
    terminal: &mut Tui,
    model: &mut Model,
    size: crate::model::TerminalPaneSize,
) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let rex_block = std::env::var("REX_BLOCK").ok();
    let tmux = std::env::var("TMUX").ok();
    let shell = std::env::var("SHELL").ok();
    let plan = plan_terminal_launch(
        size,
        rex_block.as_deref(),
        tmux.as_deref(),
        shell.as_deref(),
        &cwd,
    );

    match plan {
        TerminalLaunchPlan::Multiplexer {
            program,
            args,
            label,
        } => {
            match std::process::Command::new(program)
                .args(&args)
                .current_dir(&cwd)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                Ok(mut child) => {
                    let _ = std::thread::Builder::new()
                        .name("muster-term-spawn".to_owned())
                        .spawn(move || {
                            if let Ok(status) = child.wait()
                                && !status.success()
                            {
                                tracing::warn!(%status, program, "terminal multiplexer command failed");
                            }
                        });
                    model.push_toast(
                        crate::model::ToastLevel::Info,
                        format!("Opened {label} (ctrl-y to toggle split/full)"),
                        Instant::now(),
                    );
                }
                Err(err) => {
                    model.push_toast(
                        crate::model::ToastLevel::Error,
                        format!("{label} failed: {err}"),
                        Instant::now(),
                    );
                }
            }
        }
        TerminalLaunchPlan::Subshell { shell } => {
            leave_terminal(terminal)?;
            eprintln!("Muster shell ({}) — type 'exit' to return", size.label());
            let res = std::process::Command::new(&shell)
                .current_dir(&cwd)
                .status();
            reenter_terminal(terminal)?;
            model.dirty = true;
            if let Err(err) = res {
                model.push_toast(
                    crate::model::ToastLevel::Error,
                    format!("Shell `{shell}` failed: {err}"),
                    Instant::now(),
                );
            }
        }
    }
    Ok(())
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(panic_hook(
        || {
            // The panic message (printed by `prev`) must reach the terminal, not the log.
            crate::stderr_redirect::restore();
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
        },
        prev,
    )));
}

type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync + 'static>;

/// The TUI panic hook: restore the terminal, then run the previous hook (prints the message).
/// A panic that a `catch_unwind_guarded` call will stop leaves the terminal and the screen
/// alone, so the TUI keeps running in raw mode on the alternate screen.
fn panic_hook(restore: impl Fn() + Send + Sync + 'static, prev: PanicHook) -> PanicHook {
    Box::new(move |info| {
        if muster_core::panic_guard::is_guarded() {
            tracing::warn!(%info, "caught panic inside a guarded call; terminal left as is");
            return;
        }
        restore();
        prev(info);
    })
}

/// Take over the terminal and run the startup graphics `probe`: enter the alternate screen
/// first, so whatever the probe writes (a terminal that does not understand the Kitty query
/// prints its payload, e.g. Terminal.app's `Gi=31,…;AAAA`) lands on the alternate screen, never
/// in the shell's scrollback; then `redraw` clears it before the first paint. A failed clear is
/// only logged: the first draw then fails the same way and exits through the normal restore
/// path.
fn start_screen<T, P>(
    enter: impl FnOnce() -> Result<T>,
    probe: impl FnOnce() -> P,
    redraw: impl FnOnce(&mut T) -> Result<()>,
) -> Result<(T, P)> {
    let mut screen = enter()?;
    let probed = probe();
    if let Err(err) = redraw(&mut screen) {
        tracing::debug!(%err, "clear after the graphics probe failed");
    }
    Ok((screen, probed))
}

/// Install the panic hook before the terminal is taken over and the graphics probe runs: a
/// panic while the probe holds raw mode or the alternate screen must already restore the
/// terminal.
fn with_panic_hook_installed<P>(install: impl FnOnce(), probe: impl FnOnce() -> P) -> P {
    install();
    probe()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// Every test in this binary that swaps the process-global panic hook holds this lock, so
    /// two swaps never interleave and lose the default hook.
    static HOOK_SWAP: Mutex<()> = Mutex::new(());

    /// Tests that open a screen (which diverts the process-global fd 2) hold this lock.
    static SCREEN: Mutex<()> = Mutex::new(());

    fn screen_lock() -> std::sync::MutexGuard<'static, ()> {
        SCREEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A caught (guarded) panic does not tear the terminal down; an uncaught one does.
    #[test]
    fn p20_guarded_panic_skips_terminal_restore() {
        let _lock = HOOK_SWAP
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let restores = Arc::new(AtomicUsize::new(0));
        let previous = Arc::new(AtomicUsize::new(0));
        let me = std::thread::current().id();
        let (r, p) = (Arc::clone(&restores), Arc::clone(&previous));
        let saved = Arc::new(std::panic::take_hook());
        let forward = Arc::clone(&saved);
        let hook = panic_hook(
            move || {
                if std::thread::current().id() == me {
                    r.fetch_add(1, Ordering::SeqCst);
                }
            },
            // Another test thread panicking meanwhile keeps its message.
            Box::new(move |info| {
                if std::thread::current().id() == me {
                    p.fetch_add(1, Ordering::SeqCst);
                } else {
                    forward(info);
                }
            }),
        );
        std::panic::set_hook(hook);
        // Test-only panic inside a guarded call (as `interim_parse` guards `interim`).
        let caught = muster_core::panic_guard::catch_unwind_guarded(|| -> u8 {
            panic!("test-only interim panic")
        });
        let guarded = (
            restores.load(Ordering::SeqCst),
            previous.load(Ordering::SeqCst),
        );
        // An unguarded panic (would end the program) still restores the terminal.
        let unguarded = std::panic::catch_unwind(|| -> u8 { panic!("test-only fatal panic") });
        drop(std::panic::take_hook());
        match Arc::try_unwrap(saved) {
            Ok(saved) => std::panic::set_hook(saved),
            Err(_) => unreachable!("the test hook (the only other owner) was just dropped"),
        }
        assert!(caught.is_err() && unguarded.is_err());
        assert_eq!(guarded, (0, 0), "guarded panic: no restore, no message");
        assert_eq!(restores.load(Ordering::SeqCst), 1);
        assert_eq!(previous.load(Ordering::SeqCst), 1);
    }

    /// The hook is installed before the probe can enter raw mode.
    #[test]
    fn p39_panic_hook_is_installed_before_the_probe() {
        let order = std::cell::RefCell::new(Vec::new());
        with_panic_hook_installed(
            || order.borrow_mut().push("hook"),
            || order.borrow_mut().push("probe"),
        );
        assert_eq!(*order.borrow(), vec!["hook", "probe"]);
    }

    /// A writer whose bytes the test can read back.
    #[derive(Clone, Default)]
    struct Sink(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn fixed(w: u16, h: u16) -> Viewport {
        Viewport::Fixed(ratatui::layout::Rect::new(0, 0, w, h))
    }

    /// Crossterm on a [`Sink`], except that the cursor-position query (which needs a real tty)
    /// answers the origin.
    struct NoTty(CrosstermBackend<Sink>);

    fn no_tty(sink: &Sink) -> NoTty {
        NoTty(CrosstermBackend::new(sink.clone()))
    }

    impl Write for NoTty {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Write::flush(&mut self.0)
        }
    }

    impl Backend for NoTty {
        type Error = io::Error;
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            self.0.draw(content)
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            self.0.hide_cursor()
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            self.0.show_cursor()
        }
        fn get_cursor_position(&mut self) -> io::Result<ratatui::layout::Position> {
            Ok(ratatui::layout::Position::ORIGIN)
        }
        fn set_cursor_position<P: Into<ratatui::layout::Position>>(
            &mut self,
            position: P,
        ) -> io::Result<()> {
            self.0.set_cursor_position(position)
        }
        fn clear(&mut self) -> io::Result<()> {
            self.0.clear()
        }
        fn clear_region(&mut self, clear_type: ratatui::backend::ClearType) -> io::Result<()> {
            self.0.clear_region(clear_type)
        }
        fn size(&self) -> io::Result<ratatui::layout::Size> {
            Ok(ratatui::layout::Size::new(20, 3))
        }
        fn window_size(&mut self) -> io::Result<ratatui::backend::WindowSize> {
            Err(io::Error::other("no tty"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Backend::flush(&mut self.0)
        }
    }

    /// The runtime's screen lifecycle diverts fd 2 while the alternate screen is up (open and
    /// resume) and points it back before leaving (close). This is the only test in this
    /// binary that swaps fd 2 (other screen tests wait on [`SCREEN`]); it checks with
    /// `contains`, so a stray write from another test cannot make it fail.
    #[cfg(unix)]
    #[test]
    fn r1_1_screen_lifecycle_diverts_fd2_only_while_the_screen_is_up() {
        let _lock = screen_lock();
        fn raw(bytes: &[u8]) {
            // Bypasses Rust's stderr buffering and libtest capture, like an NSLog call.
            rustix::io::write(io::stderr(), bytes).expect("raw fd 2 write");
        }
        let dir = tempfile::tempdir().unwrap();
        let term_path = dir.path().join("terminal.txt");
        let sink = dir
            .path()
            .join("logs")
            .join(crate::stderr_redirect::SINK_FILE_NAME);
        let real = rustix::io::dup(io::stderr()).unwrap();
        let term_file = std::fs::File::create(&term_path).unwrap();
        rustix::stdio::dup2_stderr(&term_file).unwrap();
        crate::stderr_redirect::configure_sink(Some(&sink));

        let screen = Sink::default();
        let result = (|| -> Result<(bool, bool, bool)> {
            raw(b"r11-before\n");
            let mut terminal = open_screen(no_tty(&screen), fixed(20, 3))?;
            let opened = crate::stderr_redirect::is_diverted();
            raw(b"r11-open\n");
            close_screen(&mut terminal, || Ok(()))?;
            let closed = !crate::stderr_redirect::is_diverted();
            raw(b"r11-editor\n");
            resume_screen(&mut terminal)?;
            let resumed = crate::stderr_redirect::is_diverted();
            raw(b"r11-resumed\n");
            close_screen(&mut terminal, || Ok(()))?;
            raw(b"r11-after\n");
            Ok((opened, closed, resumed))
        })();

        crate::stderr_redirect::restore();
        rustix::stdio::dup2_stderr(&real).unwrap();
        crate::stderr_redirect::configure_sink(None);
        let (opened, closed, resumed) = result.unwrap();
        let on_terminal = std::fs::read_to_string(&term_path).unwrap();
        let in_sink = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(opened && closed && resumed, "{opened} {closed} {resumed}");
        for line in ["r11-before", "r11-editor", "r11-after"] {
            assert!(
                on_terminal.contains(line),
                "{line} on the terminal: {on_terminal:?}"
            );
            assert!(
                !in_sink.contains(line),
                "{line} not in the sink: {in_sink:?}"
            );
        }
        for line in ["r11-open", "r11-resumed"] {
            assert!(in_sink.contains(line), "{line} in the sink: {in_sink:?}");
            assert!(!on_terminal.contains(line), "{line} kept off the screen");
        }
        let out = String::from_utf8(screen.0.borrow().clone()).unwrap();
        assert_eq!(
            out.matches("\u{1b}[?1049h").count(),
            2,
            "enter twice: {out:?}"
        );
        assert_eq!(
            out.matches("\u{1b}[?1049l").count(),
            2,
            "leave twice: {out:?}"
        );
    }

    /// The startup graphics probe writes only while the alternate screen is up, and the screen
    /// is cleared after it, before the first paint, so a terminal that prints the Kitty query
    /// (Terminal.app) leaves nothing in the shell's scrollback.
    #[test]
    fn r1t_1_graphics_probe_writes_only_inside_the_cleared_alternate_screen() {
        let _lock = screen_lock();
        const QUERY: &str = "\u{1b}_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\u{1b}\\";
        let screen = Sink::default();
        let mut probe_out = screen.clone();
        let started = start_screen(
            || open_screen(no_tty(&screen), Viewport::Fullscreen),
            || probe_out.write_all(QUERY.as_bytes()).unwrap(),
            |t: &mut ScreenTerminal<NoTty>| t.clear().context("clear"),
        );
        let (mut terminal, ()) = match started {
            Ok(started) => started,
            Err(err) => {
                crate::stderr_redirect::restore();
                panic!("start_screen failed: {err:#}");
            }
        };
        close_screen(&mut terminal, || Ok(())).unwrap();
        let out = String::from_utf8(screen.0.borrow().clone()).unwrap();
        let enter = out
            .find("\u{1b}[?1049h")
            .expect("entered the alternate screen");
        let query = out.find(QUERY).expect("probe wrote its query");
        let leave = out
            .rfind("\u{1b}[?1049l")
            .expect("left the alternate screen");
        assert!(
            enter < query && query < leave,
            "probe bytes outside the alternate screen: {out:?}"
        );
        let after = &out[query..leave];
        assert!(
            after.contains("\u{1b}[2J") || after.contains("\u{1b}[J"),
            "screen cleared after the probe, before the first paint: {out:?}"
        );
    }

    /// The runtime's terminal draws through the anchored backend, so text
    /// after a Devanagari conjunct starts with an explicit cursor move.
    #[test]
    fn r1_1_runtime_terminal_anchors_text_after_a_devanagari_cluster() {
        let _lock = screen_lock();
        let screen = Sink::default();
        let mut terminal = open_screen(no_tty(&screen), fixed(20, 1)).unwrap();
        crate::stderr_redirect::restore();
        screen.0.borrow_mut().clear();
        terminal
            .draw(|f| {
                f.render_widget(
                    ratatui::widgets::Paragraph::new("ab\u{928}\u{94d}\u{926}\u{940}cd"),
                    f.area(),
                );
            })
            .unwrap();
        let out = String::from_utf8(screen.0.borrow().clone()).unwrap();
        let cluster = out.find('\u{928}').expect("cluster drawn");
        let c = out.rfind('c').expect("c drawn");
        assert!(
            out[cluster..c].contains("\u{1b}[1;6H"),
            "cursor move to column 6 before `c`: {out:?}"
        );
    }

    #[test]
    fn b20_suspend_outcome_detects_non_job_control_instant_return() {
        assert_eq!(
            suspend_outcome_from_run(true, Duration::from_millis(5)),
            SuspendOutcome::NotSupported
        );
        assert_eq!(
            suspend_outcome_from_run(false, Duration::from_secs(2)),
            SuspendOutcome::NotSupported
        );
        assert_eq!(
            suspend_outcome_from_run(true, Duration::from_millis(250)),
            SuspendOutcome::Suspended
        );
    }

    #[test]
    fn b20_terminal_launch_plan_prefers_rex_then_tmux_then_subshell() {
        let cwd = std::path::Path::new("/tmp/work");

        let rex_split = plan_terminal_launch(
            crate::model::TerminalPaneSize::Split,
            Some("blk-42"),
            Some("/tmp/tmux"),
            Some("/bin/zsh"),
            cwd,
        );
        assert_eq!(
            rex_split,
            TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "split".into(),
                    "-b".into(),
                    "blk-42".into(),
                    "--split=bottom".into(),
                    "--ratio=35".into(),
                    "--cwd".into(),
                    "/tmp/work".into(),
                ],
                label: "Rex split",
            }
        );

        let rex_full = plan_terminal_launch(
            crate::model::TerminalPaneSize::Full,
            Some("blk-42"),
            None,
            Some("/bin/zsh"),
            cwd,
        );
        assert_eq!(
            rex_full,
            TerminalLaunchPlan::Multiplexer {
                program: "rex",
                args: vec![
                    "window".into(),
                    "new".into(),
                    "muster-shell".into(),
                    "--cwd".into(),
                    "/tmp/work".into(),
                ],
                label: "Rex window",
            }
        );

        let tmux_split = plan_terminal_launch(
            crate::model::TerminalPaneSize::Split,
            None,
            Some("/tmp/tmux-1"),
            Some("/bin/zsh"),
            cwd,
        );
        assert_eq!(
            tmux_split,
            TerminalLaunchPlan::Multiplexer {
                program: "tmux",
                args: vec![
                    "split-window".into(),
                    "-v".into(),
                    "-l".into(),
                    "35%".into(),
                    "-c".into(),
                    "/tmp/work".into(),
                ],
                label: "tmux split",
            }
        );

        let subshell = plan_terminal_launch(
            crate::model::TerminalPaneSize::Full,
            Some("  "),
            None,
            Some("/bin/zsh"),
            cwd,
        );
        assert_eq!(
            subshell,
            TerminalLaunchPlan::Subshell {
                shell: "/bin/zsh".into(),
            }
        );
    }
}
