//! `muster mcp`: serve the local store to an AI agent over stdio (Model Context Protocol).
//!
//! A local command like `ls` or `add`: it opens SQLite directly on the main thread, needs no
//! daemon and builds no async runtime. The protocol lives in `muster-mcp`; this module only
//! wires it to the process: bootstrap, `[mcp]` settings, stdin/stdout, the daemon ping after a
//! write, and a clean exit on SIGTERM.

use std::io;

use muster_core::MusterPaths;
use muster_daemon::ipc;
use muster_mcp::{Gate, Server, Settings};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::bootstrap;
use crate::error::CliError;

/// Run the server until stdin closes. Returns the process exit code.
pub fn run(paths: &MusterPaths) -> Result<u8, CliError> {
    let (store, _report) = bootstrap::bootstrap(paths)?;
    let config = bootstrap::load_config(paths)?;
    let settings = Settings::from_config(&config.config);
    if settings.mcp.read_only {
        // Belt and braces: the write tools are not registered, and SQLite itself refuses
        // writes on this connection.
        store
            .connection()
            .pragma_update(None, "query_only", true)
            .map_err(|e| CliError::internal(format!("cannot open the database read-only: {e}")))?;
    } else if let Err(e) =
        muster_sync::engine::mirror_account_settings(&config.config, &store, jiff::Timestamp::now())
    {
        // Push flags edited in config.toml apply to this session's writes, like any CLI write.
        eprintln!("muster mcp: could not refresh sync account settings: {e}");
    }
    let exposed = muster_store::WorkspacesRepo::list(store.connection())
        .map(|all| muster_mcp::visibility::exposure(&settings.mcp, &all))?;
    eprintln!(
        "muster mcp: serving on stdio ({}, {} of {} workspace(s) exposed)",
        if settings.mcp.read_only {
            "read-only"
        } else {
            "read-write"
        },
        exposed.exposed.len(),
        exposed.total,
    );
    let socket = paths.socket_file();
    let mut server = Server::new(store, settings).on_change(move || {
        // Instant refresh for open TUIs; returns at once when no daemon runs.
        let _ = ipc::notify_changed_best_effort(&socket, "mcp");
    });
    exit_on_signal(server.gate());
    match server.serve(io::stdin().lock(), io::stdout()) {
        Ok(()) => Ok(0),
        // The client went away mid-answer: nothing left to do.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
        Err(e) => Err(CliError::internal(format!("stdio failed: {e}"))),
    }
}

/// Exit 0 on SIGTERM / SIGINT / SIGHUP, but only between messages: the handler thread takes the
/// server's gate first, so a request in flight is finished and its answer line fully written.
fn exit_on_signal(gate: Gate) {
    let Ok(mut signals) = Signals::new([SIGTERM, SIGINT, SIGHUP]) else {
        return;
    };
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            let _held = gate.lock();
            std::process::exit(0);
        }
    });
}
