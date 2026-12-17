//! `muster` binary entry point: parses arguments and maps results to stable exit codes
//! (0 ok, 1 user error, 2 not found, 3 sync/network error). Local commands run synchronously on
//! the main thread with no async runtime (SPEC §13.2).

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(muster_cli::app::main_with_args(
        std::env::args_os().collect(),
    ))
}
