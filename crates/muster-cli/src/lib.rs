//! Clap CLI definition for the `muster` binary (shared with `xtask` for man pages and completions)
//! plus the synchronous local command layer (SPEC §13.2, §14).
//!
//! Local commands (`add`, `ls`, `today`, `next`, `done`, `start`, `stop`, `edit`, `cal`, `plan`,
//! `summary --no-ai`, `launch`, `completions`, `doctor`, `init`, `mcp`, and every `feed` subcommand
//! except `feed refresh`) open SQLite directly on the main thread through `muster-store`; no async runtime
//! is ever constructed on these paths. `feed refresh` is the only network command: its short-lived
//! runtime lives inside `muster_feeds::refresh_blocking`.

pub mod ai;
pub mod ai_interactive;
pub mod app;
pub mod atlassian;
pub mod bootstrap;
pub mod category;
pub mod comment;
pub mod daemon;
pub mod doctor;
pub mod error;
pub mod feed;
pub mod github_auth;
pub mod google_auth;
pub mod launch;
pub mod linear_auth;
pub mod mcp;
pub mod output;
pub mod plan;
pub mod summary;
pub mod sync;
pub mod tasks;

use clap::{ArgGroup, CommandFactory, Parser, Subcommand, ValueEnum};

pub use error::{CliError, ErrorKind};

/// Muster — terminal-first personal command centre for tasks, calendar, summaries, and feeds.
#[derive(Debug, Parser)]
#[command(
    name = "muster",
    version,
    about = "Terminal-first personal command centre for tasks, calendar, summaries, and feeds",
    long_about = "Muster is a local-first terminal command centre uniting tasks, calendar, summaries, and curated news/work feeds.\n\nRun `muster` with no arguments to open the TUI (the first run shows a 4-step setup wizard). Local commands open SQLite directly and never block on the wizard: the first command silently creates muster.db (Personal workspace) and default config.toml / feeds.toml / home.toml.\n\nExit codes: 0 ok, 1 user error (bad arguments, unknown entity, invalid query), 2 not found (unknown task id), 3 sync/network error. With --json, errors are printed as a JSON object {\"error\": {...}} on stdout.",
    after_help = "Alias: install `mr` as a shorter name with `muster init` or `muster completions <shell> --install` (never overrides an existing `mr`)."
)]
pub struct Cli {
    /// Disable coloured output (also honours NO_COLOR).
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Output machine-readable JSON (errors become {"error": {...}} objects).
    #[arg(long, global = true)]
    pub json: bool,

    /// Subcommand to execute (defaults to launching the TUI when omitted).
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Supported shell targets for completion generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ShellTarget {
    Zsh,
    Bash,
    Fish,
}

/// Top-level CLI subcommands (SPEC §14).
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Open the configured terminal application running Muster ([launch] terminal_app / terminal_args).
    Launch {
        /// Print the command that would be run instead of opening a terminal window.
        #[arg(long)]
        dry_run: bool,
    },

    /// Capture a task using quick-add syntax (--ai: parse natural language with AI); prints the new task id.
    #[command(
        after_help = "Unknown +project, @workspace or ^category tokens fail with exit code 1 and a closest-match suggestion unless --create is passed. Unknown #tags are created automatically.\n\n--ai parses natural language with the configured AI provider (feature `parse`): the text, now, the timezone and the AI-enabled workspaces, projects and tags are sent; the reply is rewritten as quick-add syntax and saved through the same path. A workspace with ai = false (or pinned to another provider) is refused before anything is sent. --ai --preview prints the exact redacted request and sends nothing. See docs/ai.md."
    )]
    Add {
        /// Quick-add task text (e.g. "Ship release @acme +v1 #ops tomorrow !3").
        text: String,
        /// Create unknown +project / @workspace / ^category instead of failing.
        #[arg(long)]
        create: bool,
        /// Parse natural language with AI (explicit only; never silent).
        #[arg(long)]
        ai: bool,
        /// Override AI provider for this call (requires --ai).
        #[arg(long, requires = "ai")]
        provider: Option<String>,
        /// Override AI model for this call (requires --ai).
        #[arg(long, requires = "ai")]
        model: Option<String>,
        /// Preview parsed fields without saving (with --ai: print the exact AI request, send nothing).
        #[arg(long)]
        preview: bool,
    },

    /// List tasks matching an optional query (default: open tasks by urgency).
    #[command(
        after_help = "Query language: status:open @acme +payments #review due:<=eow -#someday priority:>=high text:\"phrase\". Without a status: term only open tasks are listed. See docs/queries.md."
    )]
    Ls {
        /// Filter query expression (SPEC §6.5).
        query: Option<String>,
    },

    /// Print today's agenda as a single status-bar line (full buckets with --json).
    Today,

    /// Print the single highest-urgency next task as one line.
    Next,

    /// Mark one or more tasks as done (ids like 12 or #12).
    Done {
        /// Task IDs to complete.
        #[arg(required = true)]
        ids: Vec<String>,
    },

    /// Start working on a task: sets it in progress and starts its timer (auto-stops any other).
    Start {
        /// Task ID to start.
        id: String,
    },

    /// Stop the running task timer (no-op when none is running).
    Stop,

    /// Edit a task in $VISUAL / $EDITOR with YAML front-matter.
    Edit {
        /// Task ID to edit.
        id: String,
    },

    /// Run the deterministic planner and print the proposal (--ai: validated AI re-roll); --apply writes it as time blocks.
    #[command(
        after_help = "Plans today by default (from the next 5-minute mark), --day DATE (YYYY-MM-DD, today, tomorrow) for one day, or --week for the rest of the current Monday-Sunday week (unplaced tasks spill to the next day; future scheduled_for tasks are never pulled earlier). Tasks are placed in their own workspace's work hours, around blocks_planner events (10m buffers) and existing time blocks, within each workspace's daily focus cap, never split. --apply writes every proposed block in one audited batch. With --ai the proposal is re-rolled by the configured AI provider (feature `plan`): ai = false and other-provider workspaces are sent only as opaque \"Busy\" intervals, and the reply must pass the planner invariants; on any failure the deterministic proposal is printed and nothing is applied (exit 0). --ai --preview prints the exact redacted request. Exit codes: 0 ok (including \"Nothing to plan\"), 1 invalid date, past day, or stale proposal. See docs/planner.md and docs/ai.md."
    )]
    Plan {
        /// Plan a single day: YYYY-MM-DD, today, or tomorrow (default: today).
        #[arg(long, value_name = "DATE", conflicts_with = "week")]
        day: Option<String>,
        /// Plan the current week (Monday-Sunday) day by day from today.
        #[arg(long)]
        week: bool,
        /// Write the proposal as time blocks (one audited batch; no CLI undo, see docs/planner.md).
        #[arg(long)]
        apply: bool,
        /// AI re-roll of the proposal, validated by the planner invariants (deterministic fallback).
        #[arg(long)]
        ai: bool,
        /// Override AI provider for this call (requires --ai).
        #[arg(long, requires = "ai")]
        provider: Option<String>,
        /// Override AI model for this call (requires --ai).
        #[arg(long, requires = "ai")]
        model: Option<String>,
        /// Print the exact AI request without sending it (requires --ai).
        #[arg(long, requires = "ai")]
        preview: bool,
    },

    /// Daily, weekly, or standup summary: AI when a provider is configured, else the template.
    #[command(group(ArgGroup::new("period").args(["daily", "weekly", "standup"])))]
    #[command(group(ArgGroup::new("mode").args(["ai", "no_ai"])))]
    Summary {
        /// Summarise today (default).
        #[arg(long)]
        daily: bool,
        /// Summarise the current week (wins, slipped items, time by workspace).
        #[arg(long)]
        weekly: bool,
        /// Yesterday / today / blockers standup format.
        #[arg(long)]
        standup: bool,
        /// Require AI (exit 1 when no provider is configured).
        #[arg(long)]
        ai: bool,
        /// Deterministic template only: no AI, no network.
        #[arg(long)]
        no_ai: bool,
        /// One-shot AI provider override (e.g. `ollama`).
        #[arg(long, value_name = "ID", conflicts_with = "no_ai")]
        provider: Option<String>,
        /// One-shot AI model override.
        #[arg(long, value_name = "ID", conflicts_with = "no_ai")]
        model: Option<String>,
        /// Print the exact redacted AI request (keys hidden) and send nothing.
        #[arg(long)]
        preview: bool,
        /// Copy the summary to the clipboard (OSC 52, or $MUSTER_COPY_COMMAND when set).
        #[arg(long, conflicts_with = "preview")]
        copy: bool,
    },

    /// Manage task categories (`^name`): list (default), add, rename, rm.
    #[command(
        after_help = "Category names are unique ignoring case. `rm` deletes a category used by tasks only with --yes; those tasks are kept without a category. Every change is written to the audit log (actor `user`); there is no CLI undo, so restore a deleted category with `category add` (the TUI `c` key re-assigns it). Exit codes: 0 ok, 1 empty / duplicate / unknown name, invalid --color, or rm of a used category without --yes."
    )]
    Category {
        /// Category action (default: list).
        #[command(subcommand)]
        action: Option<CategoryAction>,
    },

    /// Print the calendar agenda (events, time blocks, scheduled tasks) for today or this week.
    Cal {
        /// Show the full week (Monday-Sunday).
        #[arg(long)]
        week: bool,
    },

    /// Print cached feed headlines (no network); `feed refresh` fetches, other subcommands manage feeds.toml / OPML.
    #[command(
        args_conflicts_with_subcommands = true,
        after_help = "SOURCE is a provider (hn, lobsters, devto, github_trending, rss, releases, arxiv), a source key (hn:top, rss:<url>) or a source name. The merged view sorts by rank (recency + interest + multi-source boosts); a single source sorts newest first. Muted items are hidden unless --all is given; saved items are never hidden. Exit codes: 0 ok, 1 user error (bad feeds.toml, invalid OPML), 2 unknown source, 3 every polled source failed (refresh)."
    )]
    Feed {
        /// Optional source filter (provider, source key or name).
        source: Option<String>,
        /// Sort order (default: rank for the merged view, newest for one source).
        #[arg(long, value_enum)]
        sort: Option<FeedSortArg>,
        /// Maximum number of items to print.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Include muted items (marked as muted).
        #[arg(long)]
        all: bool,
        /// Feed management subcommand.
        #[command(subcommand)]
        action: Option<FeedAction>,
    },

    /// Force external provider sync (pull + immediate outbox flush) or inspect sync health. Delegated to `muster daemon` over IPC when it is running, otherwise run inline. Exit 3 when an account ends in an error state (auth expired/missing, rate-limited, network), an outbox op failed or a push ended in a 409/412 conflict.
    #[command(
        after_help = "--status reads the persisted health from SQLite without touching the network: per-account last sync, rate-limit countdown, auth health, open conflicts (resolve with Keep Local / Keep Remote in Settings > Sync) and pending/failed outbox ops. Accounts are configured under [integrations.<provider>.accounts.<id>] in config.toml; tokens live in the macOS Keychain (service \"muster\", key <provider>_<id>_token), never in config or SQLite. See docs/sync.md."
    )]
    Sync {
        /// Only this provider (`github`) or account (`github/work`).
        provider: Option<String>,
        /// Force a full reconcile (also detects items removed or reassigned remotely).
        #[arg(long)]
        full: bool,
        /// Inspect accounts, conflicts and outbox ops (read-only, no network).
        #[arg(long)]
        status: bool,
    },

    /// Manage the optional background daemon (scheduler lease, NDJSON socket IPC, launchd agent); default action: status. `daemon start` exits 1 when a daemon already runs; with --launchd (the LaunchAgent) it logs and exits 0.
    #[command(
        after_help = "The daemon runs integration sync (configured accounts), reminders, feed refresh (at twice the TUI interval, never more often than [refresh] daemon_floor_minutes) and housekeeping while no TUI is open. It listens on $XDG_STATE_HOME/muster/muster.sock (mode 0600) and holds daemon.lock / scheduler.lock (flock). Open TUIs yield the scheduler to it and refresh instantly on its db_changed events. Environment: MUSTER_LAUNCH_AGENTS_DIR overrides ~/Library/LaunchAgents, MUSTER_LAUNCHCTL overrides /bin/launchctl. See docs/daemon.md."
    )]
    Daemon {
        /// Daemon action (default: status).
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },

    /// Inspect integration credentials or sign in to a provider. `muster auth status` (the default) lists configured accounts, whether a credential exists in the secret store (macOS Keychain; never its value) and the last auth state. `muster auth google [account] [--client-json PATH]` signs in to Google Calendar with your own Desktop OAuth client JSON (PKCE, loopback redirect on 127.0.0.1) and stores the refresh token under google_<account>_token. `muster auth github [account]` signs a GitHub account in (reuses `gh auth token` for the default account, else reads a personal access token from stdin without echo). `muster auth linear [account]` reads a Linear personal API key from stdin without echo, verifies it and stores it under linear_<account>_token. `muster auth ai [provider] [--no-verify]` lists AI credential sources and routing, or verifies and stores an AI provider key in the Keychain (ai_<provider>_api_key). `muster auth atlassian [account]` (alias `muster auth jira`) signs in to Jira Cloud: scoped or classic API token read from stdin, or oauth_3lo with your own app (--client-id); stored under atlassian_<account>_token. Sign-in for other providers ships with each integration.
    #[command(
        after_help = "Google Calendar: `muster auth google [account] --client-json <client_secret_*.json>` signs in with your own Desktop OAuth client (Personal mode; Muster ships no client id) using PKCE and a loopback redirect on 127.0.0.1:{random port}, then stores the refresh token in the Keychain (key google_<account>_token). Later sign-ins reuse the stored client. See docs/calendar-sync.md.\n\nGitHub: with no account, the only configured [integrations.github.accounts.<id>] is used, else `default`. The default account first tries `gh auth token --hostname <host>` (host from the account's base_url, default github.com); otherwise, or when GitHub rejects that token, a personal access token is read from stdin (hidden on a terminal; pipe it in for scripts). The token is verified with GET /user and stored in the macOS Keychain (service \"muster\", key github_<account>_token); it is never printed or written to config.toml or SQLite. See docs/integrations.md.\n\nLinear: `muster auth linear [account]` reads a personal API key from stdin (hidden on a terminal; pipe it in for scripts), verifies it with `viewer { id name }` (header `Authorization: <KEY>`, no Bearer) and stores it in the Keychain (key linear_<account>_token); it is never printed or written to config.toml or SQLite. See docs/integrations.md.\n\nAtlassian / Jira: `muster auth atlassian [account]` (alias `muster auth jira`) signs an account in with its auth mode: scoped_api_token (default; email + API token, routed through api.atlassian.com/ex/jira/{cloudId} after _edge/tenant_info discovery), classic_api_token (email + API token against https://<site>.atlassian.net) or oauth_3lo (your own Developer Console app: --client-id plus the client secret on stdin, browser sign-in on the app's fixed loopback callback, default http://127.0.0.1:8742/callback; rotating refresh tokens). API tokens and client secrets are read from stdin (hidden on a terminal), verified against Jira and stored in the Keychain as atlassian_<account>_token / atlassian_<account>_oauth; never printed. --mode, --site and --email override the account's config.toml settings. See docs/integrations.md.\n\nAI providers: `muster auth ai` lists every AI provider's credential source (env / Keychain / none) and the resolved provider and model per feature. `muster auth ai <provider>` (anthropic, openai, gemini, xai, deepseek, openrouter, or a custom [ai.providers.<id>]) reads an API key from stdin (hidden on a terminal), verifies it against the provider's model list (no tokens spent; skip with --no-verify) and stores it in the macOS Keychain as ai_<provider>_api_key. Env vars (ANTHROPIC_API_KEY, ...) take precedence over stored keys. Exit codes: 1 unknown provider, empty or rejected key; 3 verification failed on the network. See docs/ai.md."
    )]
    Auth {
        /// `status` (default), a provider name, or `ai`.
        provider: Option<String>,
        /// Account id for a provider sign-in (for `ai`: the AI provider id).
        account: Option<String>,
        /// Google: path to the downloaded Desktop OAuth client JSON.
        #[arg(long, value_name = "PATH")]
        client_json: Option<std::path::PathBuf>,
        /// `auth ai <provider>`: store the key without verifying it against the provider.
        #[arg(long)]
        no_verify: bool,
        /// Atlassian: auth mode (scoped_api_token, oauth_3lo, classic_api_token); default from config.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Atlassian: site name or host (`acme` = acme.atlassian.net); default from config.
        #[arg(long, value_name = "SITE")]
        site: Option<String>,
        /// Atlassian API-token modes: the account email; default from config.
        #[arg(long, value_name = "EMAIL")]
        email: Option<String>,
        /// Atlassian oauth_3lo: your Developer Console app's client id (secret read from stdin).
        #[arg(long, value_name = "ID")]
        client_id: Option<String>,
    },

    /// Post a comment to the remote item (GitHub issue / PR, Linear or Jira issue) a synced task mirrors. Comments are only ever sent on this explicit action; the op is queued in the sync outbox and sent by the next `muster sync` (or the daemon). Refused when the task's provider cannot post comments.
    Comment {
        /// Task id (`12`, `#12`) or ULID.
        id: String,
        /// Comment text (Markdown).
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },

    /// Queue Jira worklogs for a synced task's finished time entries (at least a minute each, rounded up) that have none yet; the next `muster sync` (or the daemon) sends them. Needs push_worklogs = true on the account. Timer stops queue them automatically.
    Worklog {
        /// Task id (`12`, `#12`) or ULID.
        id: String,
    },

    /// Read-only health check: TOML configs, SQLite WAL/migrations, mr alias/completions, Keychain, [mcp] exposure, environment (secrets redacted).
    Doctor,

    /// Serve Muster to an AI agent as a Model Context Protocol (MCP) server on stdin/stdout. Read-only unless [mcp] read_only = false.
    #[command(
        after_help = "Speaks MCP (JSON-RPC 2.0, one message per line) on stdin/stdout until stdin closes; diagnostics go to stderr. Needs no daemon and no network.\n\nTools: list_tasks, get_task, get_today, get_calendar, search, get_summary, list_workspaces, propose_plan. With [mcp] read_only = false also create_task, update_task, complete_task, start_timer, stop_timer, log_time. Nothing can be deleted. Resources: muster://today, muster://focus/current, muster://workspaces.\n\nPrivacy: by default only workspaces whose AI setting is on are exposed (company and client workspaces are off unless you turn AI on for them). [mcp] allowed_workspaces = [...] exposes exactly the listed workspaces and their children; excluded_workspaces = [...] always hides its entries. A hidden workspace cannot be read, searched or written, and its tasks answer like missing ones.\n\nEvery write is recorded in the audit log with actor `mcp` and can be undone in the TUI. `muster doctor` shows what is exposed. See docs/mcp.md."
    )]
    Mcp,

    /// Run the first-run setup wizard (or headless `--defaults` bootstrap); idempotent.
    #[command(
        after_help = "Interactive terminals get the 4-step wizard; --defaults or a non-TTY run is headless and prints copy-paste alias directives. Re-runs never overwrite muster.db and only create missing files; --force backs up existing TOML files to *.bak before rewriting them. The `mr` alias is only added after explicit confirmation and never over an existing `mr` binary or alias."
    )]
    Init {
        /// Run headlessly and write safe defaults.
        #[arg(long)]
        defaults: bool,
        /// Skip shell alias and completion setup.
        #[arg(long)]
        no_shell: bool,
        /// Rewrite existing config files after backing them up to `*.bak`.
        #[arg(long)]
        force: bool,
    },

    /// Print or install shell completions for `muster` (and `mr` when it is free).
    Completions {
        /// Target shell.
        shell: ShellTarget,
        /// Install into the shell rc (conflict-aware; never overrides an existing `mr`).
        #[arg(long)]
        install: bool,
    },
}

/// `muster category` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum CategoryAction {
    /// List categories with their open task counts.
    List,
    /// Create a category (fails when the name exists in any case).
    Add {
        /// Category name (a leading `^` is ignored).
        name: String,
        /// Colour: #rrggbb or a named colour (red, green, yellow, blue, magenta, cyan, gray, ...).
        #[arg(long, value_name = "COLOR")]
        color: Option<String>,
        /// Icon glyph shown before the name.
        #[arg(long, value_name = "GLYPH")]
        icon: Option<String>,
    },
    /// Rename a category (tasks keep it).
    Rename {
        /// Current name (any case).
        old: String,
        /// New name.
        new: String,
    },
    /// Delete a category; its tasks are kept without a category.
    Rm {
        /// Category name (any case).
        name: String,
        /// Delete even when tasks use it (they become uncategorised).
        #[arg(long)]
        yes: bool,
    },
}

/// `muster daemon` subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum DaemonAction {
    /// Write the launchd LaunchAgent (plus a login TUI agent when [launch] autostart_tui = true) and load it.
    Install {
        /// Only write the plist files; do not call launchctl.
        #[arg(long)]
        no_load: bool,
    },
    /// Unload and delete the muster LaunchAgents.
    Uninstall {
        /// Only delete the plist files; do not call launchctl.
        #[arg(long)]
        no_unload: bool,
    },
    /// Run the daemon in the foreground until SIGTERM / SIGINT or `muster daemon stop` (a second instance exits 1).
    Start {
        /// Run as the launchd LaunchAgent: exit 0 (after logging) when another daemon already holds daemon.lock or the startup error is permanent (invalid config, socket path too long), so KeepAlive does not respawn it in a loop.
        #[arg(long)]
        launchd: bool,
    },
    /// Ask the running daemon to shut down cleanly (removes muster.sock and daemon.lock).
    Stop,
    /// Show whether the daemon runs, its pid, socket, scheduler lease holder, jobs and launchd state.
    Status,
}

/// `muster feed --sort` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FeedSortArg {
    /// Recency decay + interest / multi-source boosts + popularity tiebreaker.
    Ranked,
    /// Newest first.
    Newest,
}

/// Mute rule types for `muster feed mute` / `unmute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MuteKindArg {
    /// A source key, provider or name (also pauses polling).
    Source,
    /// A host and all its subdomains.
    Domain,
    /// A whole word or phrase in titles and tags.
    Keyword,
}

/// `muster feed` subcommands.
#[derive(Debug, Subcommand)]
pub enum FeedAction {
    /// Fetch feed sources now (conditional GET, retries, 50 items per source; aggregators at most every 5 minutes).
    Refresh {
        /// Only refresh this source (provider, key or name).
        source: Option<String>,
        /// Only poll sources whose refresh interval elapsed (scheduler mode).
        #[arg(long)]
        due: bool,
    },
    /// List feed sources with their fetch status.
    Sources,
    /// Reconcile SQLite feed sources and mutes with feeds.toml (feeds.toml is the source of truth).
    SyncConfig,
    /// Write SQLite-side feed edits (mutes, enabled flags) back to feeds.toml, keeping comments; old file saved as feeds.toml.bak.
    ExportConfig {
        /// Print the resulting feeds.toml instead of writing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Import RSS/Atom feeds from an OPML file into feeds.toml ([[custom]]) and sync.
    Import {
        /// OPML file to import.
        file: std::path::PathBuf,
    },
    /// Export the RSS/Atom feeds in feeds.toml as OPML (stdout, or FILE).
    Export {
        /// Output file (default: stdout).
        file: Option<std::path::PathBuf>,
    },
    /// Add a mute rule in SQLite (persist with `feed export-config`).
    Mute {
        /// Rule type.
        #[arg(value_enum)]
        kind: MuteKindArg,
        /// Source, domain or keyword.
        value: String,
    },
    /// Remove a mute rule in SQLite (persist with `feed export-config`).
    Unmute {
        /// Rule type.
        #[arg(value_enum)]
        kind: MuteKindArg,
        /// Source, domain or keyword.
        value: String,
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

    /// The CLI crate must not depend on an async runtime: local commands run synchronously on the
    /// main thread (SPEC §13.2). This guards the manifest and every source file of this crate.
    #[test]
    fn cli_crate_has_no_async_runtime() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            !manifest.contains("tokio"),
            "muster-cli must not depend on tokio"
        );
        let needle_rt = concat!("tok", "io::");
        let needle_async = concat!("async", " fn");
        for (name, src) in [
            ("lib.rs", include_str!("lib.rs")),
            ("ai.rs", include_str!("ai.rs")),
            ("ai_interactive.rs", include_str!("ai_interactive.rs")),
            ("app.rs", include_str!("app.rs")),
            ("bootstrap.rs", include_str!("bootstrap.rs")),
            ("category.rs", include_str!("category.rs")),
            ("daemon.rs", include_str!("daemon.rs")),
            ("doctor.rs", include_str!("doctor.rs")),
            ("error.rs", include_str!("error.rs")),
            ("feed.rs", include_str!("feed.rs")),
            ("github_auth.rs", include_str!("github_auth.rs")),
            ("tasks.rs", include_str!("tasks.rs")),
            ("summary.rs", include_str!("summary.rs")),
            ("launch.rs", include_str!("launch.rs")),
            ("linear_auth.rs", include_str!("linear_auth.rs")),
            ("mcp.rs", include_str!("mcp.rs")),
            ("output.rs", include_str!("output.rs")),
            ("plan.rs", include_str!("plan.rs")),
            ("atlassian.rs", include_str!("atlassian.rs")),
            ("main.rs", include_str!("main.rs")),
        ] {
            assert!(
                !src.contains(needle_rt),
                "{name} references an async runtime"
            );
            assert!(
                !src.contains(needle_async),
                "{name} defines an async function"
            );
        }
    }
}
