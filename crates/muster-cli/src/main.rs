use anyhow::Result;
use clap::Parser;
use muster_cli::{Cli, Commands};
use muster_daemon::{init_file_logging, load_all, resolve_paths};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = resolve_paths()?;
    let _log_guard = init_file_logging(paths.logs_dir(), Vec::new()).ok();
    let config = load_all(&paths)?;

    match cli.command {
        None => muster_tui::run(&config, &paths, cli.no_color),
        Some(Commands::Doctor) => {
            println!("config_dir: {}", paths.config_dir.display());
            println!("data_dir:   {}", paths.data_dir.display());
            println!("state_dir:  {}", paths.state_dir.display());
            println!("preset:     {:?}", config.config.ui.preset);
            println!("theme:      {}", config.config.ui.theme);
            Ok(())
        }
        Some(other) => {
            println!("subcommand not yet implemented in Phase 0 scaffold: {other:?}");
            Ok(())
        }
    }
}
