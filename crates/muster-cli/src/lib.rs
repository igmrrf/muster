//! Clap CLI definition for the `muster` binary (shared with `xtask` for man pages and completions).

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};

/// Muster — terminal-first personal command centre for tasks, calendar, summaries, and feeds.
#[derive(Debug, Parser)]
#[command(
    name = "muster",
    version,
    about = "Terminal-first personal command centre for tasks, calendar, summaries, and feeds",
    long_about = "Muster is a local-first terminal command centre uniting tasks, calendar, summaries, and curated news/work feeds."
)]
pub struct Cli {
    /// Disable coloured output (also honours NO_COLOR).
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Subcommand to execute (defaults to launching the TUI when omitted).
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Supported shell targets for completion generation.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ShellTarget {
    Zsh,
    Bash,
    Fish,
}

/// Top-level CLI subcommands (SPEC §14).
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Open the configured terminal application running Muster.
    Launch,

    /// Capture a task using quick-add syntax.
    Add {
        /// Quick-add task text (e.g. "Ship release @acme +v1 #ops tomorrow !3").
        text: String,
        /// Use AI fallback for natural-language parsing.
        #[arg(long)]
        ai: bool,
        /// Override AI provider for this call.
        #[arg(long)]
        provider: Option<String>,
        /// Override AI model for this call.
        #[arg(long)]
        model: Option<String>,
        /// Preview parsed fields without saving.
        #[arg(long)]
        preview: bool,
    },

    /// List tasks matching an optional query.
    Ls {
        /// Filter query expression.
        query: Option<String>,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print today's agenda and scheduled tasks.
    Today {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print the single highest-urgency next task.
    Next {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Mark one or more tasks as done.
    Done {
        /// Task IDs to complete.
        #[arg(required = true)]
        ids: Vec<String>,
    },

    /// Start working on a task and begin its timer.
    Start {
        /// Task ID to start.
        id: String,
    },

    /// Stop the active task timer.
    Stop,

    /// Edit a task in $EDITOR with front-matter.
    Edit {
        /// Task ID to edit.
        id: String,
    },

    /// Run the deterministic planner (optionally with AI assistance).
    Plan {
        /// Target date (YYYY-MM-DD).
        #[arg(long)]
        day: Option<String>,
        /// Plan across the full week.
        #[arg(long)]
        week: bool,
        /// Apply the generated proposal to the calendar.
        #[arg(long)]
        apply: bool,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
        /// Enable AI plan re-roll.
        #[arg(long)]
        ai: bool,
    },

    /// Generate a daily, weekly, or standup summary.
    Summary {
        /// Generate a daily summary.
        #[arg(long)]
        daily: bool,
        /// Generate a weekly summary.
        #[arg(long)]
        weekly: bool,
        /// Generate a standup summary.
        #[arg(long)]
        standup: bool,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print calendar agenda.
    Cal {
        /// Show the full week.
        #[arg(long)]
        week: bool,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print feed headlines.
    Feed {
        /// Optional feed source filter.
        source: Option<String>,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },

    /// Force external provider sync or inspect sync health.
    Sync {
        /// Optional provider name.
        provider: Option<String>,
        /// Perform a full reconciliation.
        #[arg(long)]
        full: bool,
        /// Inspect sync and outbox status.
        #[arg(long)]
        status: bool,
    },

    /// Manage the optional background daemon.
    Daemon {
        /// Action: install, start, stop, or status.
        action: Option<String>,
    },

    /// Configure or inspect integration and AI credentials.
    Auth {
        /// Provider name or `status`.
        provider: Option<String>,
    },

    /// Run read-only environment, config, SQLite, and integration diagnostics.
    Doctor,

    /// Run first-run onboarding wizard (or headless `--defaults` bootstrap).
    Init {
        /// Run headlessly and write safe defaults.
        #[arg(long)]
        defaults: bool,
        /// Skip shell alias and completion setup.
        #[arg(long)]
        no_shell: bool,
        /// Overwrite existing config files after backing them up to `*.bak`.
        #[arg(long)]
        force: bool,
    },

    /// Print or install shell completions for `muster` (and `mr` when available).
    Completions {
        /// Target shell.
        shell: ShellTarget,
        /// Install into the shell configuration.
        #[arg(long)]
        install: bool,
    },
}

/// Build the canonical [`clap::Command`] for `muster` (used by CLI execution and `xtask`).
pub fn build_cli() -> clap::Command {
    Cli::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        build_cli().debug_assert();
    }
}
