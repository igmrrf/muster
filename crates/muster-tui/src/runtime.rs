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
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::daemon_link::{DaemonLink, LinkCmd, is_local_write};
use crate::db::{DbRequest, DbWorker};
use crate::editor::{ShellShortcutResult, encode_osc52, run_external_editor, run_shell_shortcut};
use crate::feeds::worker::{FeedRequest, FeedWorker, FeedWorkerConfig};
use crate::home::worker::WidgetWorker;
use crate::model::{EffectCmd, Message, Model};
use crate::motion::MotionEngine;
use crate::opener::{SystemOpener, UrlOpener};
use crate::theme::ColorCapability;
use crate::view;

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
    model.home.paths.workspace_trash_file =
        Some(paths.state_dir.join("workspace-config-trash.toml"));
    let mut motion = MotionEngine::new(config.config.ui.animations);
    let widgets = WidgetWorker::spawn(Some(paths.state_dir.join("weather-cache.json")));
    // Feeds: cached rows load at once (no network); the first Home visit schedules a refresh.
    model.init_feeds(Some(paths.feeds_file()));
    let feeds = FeedWorker::spawn(FeedWorkerConfig::new(
        paths.db_file(),
        config.feeds.clone(),
        Some(paths.feeds_file()),
    ));
    feeds.send(FeedRequest::LoadCache);

    // AI requests (ticket 22): real process env and the configured secret store.
    let ai_worker = crate::ai_worker::AiWorker::spawn();
    model.ai.env = std::sync::Arc::new(muster_ai::ProcessEnv);
    model.ai.secrets = muster_sync::default_store();

    let db = DbWorker::spawn_path(paths.db_file())?;
    db.send(DbRequest::LoadSnapshot);
    // Daemon socket subscription + scheduler lease participation (ticket 15).
    let link = DaemonLink::spawn(paths.clone(), config.clone());
    // Scheduled work (feed refresh, reminder polling) waits for the link's first lease report so
    // a second TUI never polls during startup.
    model.daemon.lease_held = false;

    // Inline reader images: one graphics-capability query (Kitty / Sixel / iTerm2) before the
    // event loop reads stdin; skipped in tmux / non-ttys, short timeout. It runs inside crossterm
    // raw mode (pristine termios saved first, restored by `leave_terminal`), and replies that
    // arrive after the timeout are dropped from the key stream by the reply filter.
    let probe = crate::feeds::images::probe_terminal_graphics(config.config.ui.images);
    let mut reply_filter =
        crate::feeds::images::ProbeReplyFilter::new(probe.queried, Instant::now());
    model.set_image_picker(probe.picker);

    install_panic_hook();
    let mut terminal = match enter_terminal() {
        Ok(terminal) => terminal,
        Err(err) => {
            if probe.queried {
                let _ = disable_raw_mode();
            }
            return Err(err);
        }
    };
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
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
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
        // Feed worker results (cache, refresh, article, comments; ticket 14).
        for resp in feeds.drain() {
            if crate::daemon_link::is_feed_write(&resp) {
                link.send(LinkCmd::NotifyChanged);
            }
            let cmds = model.update(Message::Feed(resp), now);
            handle_effects(terminal, model, motion, fx, cmds)?;
        }
        // AI request progress (ticket 22).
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
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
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
                suspend_terminal(terminal)?;
                model.dirty = true;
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

fn enter_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode().context("failed to enable raw terminal mode")?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)
        .context("failed to enter alternate screen")?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("failed to initialize ratatui terminal")?;
    terminal.clear().context("failed to clear terminal")?;
    Ok(terminal)
}

fn leave_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode().context("failed to disable raw terminal mode")?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )
    .context("failed to leave alternate screen")?;
    terminal.show_cursor().context("failed to restore cursor")?;
    Ok(())
}

fn reenter_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    enable_raw_mode().context("failed to re-enable raw mode after resume")?;
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        EnableMouseCapture
    )
    .context("failed to re-enter alternate screen after resume")?;
    terminal.clear().context("failed to redraw after resume")?;
    Ok(())
}

/// Suspend to the parent shell on `ctrl-z` without using any `unsafe` code.
fn suspend_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    leave_terminal(terminal)?;
    #[cfg(unix)]
    {
        let pid = std::process::id().to_string();
        let _ = std::process::Command::new("kill")
            .args(["-TSTP", &pid])
            .status();
    }
    reenter_terminal(terminal)
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
        prev(info);
    }));
}
