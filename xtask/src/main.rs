use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use clap_complete::{Shell, generate_to};
use clap_mangen::Man;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use xtask::{dist, hygiene, perf};

#[derive(Debug, Parser)]
#[command(name = "xtask", about = "Muster workspace automation tasks")]
struct Xtask {
    #[command(subcommand)]
    command: XtaskCommand,
}

#[derive(Debug, Subcommand)]
enum XtaskCommand {
    /// Generate man pages (`muster.1` and `muster-keys.5`).
    Man {
        /// Output directory (defaults to `docs/man`).
        #[arg(long, default_value = "docs/man")]
        out_dir: PathBuf,
    },
    /// Generate shell completions for zsh, bash, and fish.
    Completions {
        /// Output directory (defaults to `docs/completions`).
        #[arg(long, default_value = "docs/completions")]
        out_dir: PathBuf,
    },
    /// Measure the SPEC §13.4 budgets on a seeded 10k-task + 5k-feed-item database; prints a
    /// table and exits non-zero when a budget is missed. Re-runs itself with `--release`.
    Perf(PerfArgs),
    /// Build, strip, ad-hoc sign and package a release tarball plus its `.sha256` file.
    Dist {
        /// Target triple (`aarch64-apple-darwin` or `x86_64-apple-darwin`).
        #[arg(long, default_value = "aarch64-apple-darwin")]
        target: String,
        /// Output directory.
        #[arg(long, default_value = "dist")]
        out_dir: PathBuf,
        /// Package this already-built binary instead of running `cargo build`.
        #[arg(long)]
        bin: Option<PathBuf>,
    },
    /// Render the Homebrew formula from the `.sha256` files written by `dist`.
    Formula {
        /// Directory holding both targets' `.sha256` files.
        #[arg(long, default_value = "dist")]
        dist_dir: PathBuf,
        /// Version (defaults to the workspace version).
        #[arg(long)]
        version: Option<String>,
        /// Output file.
        #[arg(long, default_value = "dist/muster.rb")]
        out: PathBuf,
    },
    /// Scan tracked and untracked files for personal data, e-mails, credentials and OAuth
    /// client IDs; exits non-zero on any finding.
    Hygiene {
        /// Extra identity terms to deny (also `MUSTER_HYGIENE_DENY`, comma-separated).
        #[arg(long = "deny")]
        deny: Vec<String>,
        /// Also scan `.scratch/` (internal planning notes, excluded by default).
        #[arg(long)]
        include_scratch: bool,
    },
}

#[derive(Debug, clap::Args)]
struct PerfArgs {
    /// Seeded tasks.
    #[arg(long, default_value_t = 10_000)]
    tasks: usize,
    /// Seeded cached feed items.
    #[arg(long, default_value_t = 5_000)]
    feed_items: usize,
    /// Seed for the deterministic data generator.
    #[arg(long, default_value_t = 26)]
    seed: u64,
    /// Measured cold starts (after one warm-up).
    #[arg(long, default_value_t = 5)]
    runs: usize,
    /// Idle CPU sampling window in seconds.
    #[arg(long, default_value_t = 10)]
    idle_secs: u64,
    /// Binary for cold start / idle CPU / memory (default: a `dev-fixtures` release-profile
    /// build in `target/perf`, whose secret store never reads the Keychain).
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Release binary for the size budget (default: `cargo build --release -p muster-cli`).
    #[arg(long)]
    release_bin: Option<PathBuf>,
    /// Use the existing default binaries instead of building them.
    #[arg(long)]
    skip_build: bool,
    /// Skip cold start, idle CPU and memory.
    #[arg(long)]
    skip_runtime: bool,
    /// Skip the binary size budget.
    #[arg(long)]
    skip_size: bool,
    /// In-process terminal sizes, e.g. `120x40,200x60`.
    #[arg(long, default_value = "120x40,200x60")]
    sizes: String,
    /// Keep the seeded sandbox in this (new) directory.
    #[arg(long)]
    keep_dir: Option<PathBuf>,
    /// Also write the table to this file.
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Xtask::parse();
    match args.command {
        XtaskCommand::Man { out_dir } => generate_man_pages(&out_dir),
        XtaskCommand::Completions { out_dir } => generate_completions(&out_dir),
        XtaskCommand::Perf(perf_args) => run_perf(&perf_args),
        XtaskCommand::Dist {
            target,
            out_dir,
            bin,
        } => run_dist(&target, &out_dir, bin),
        XtaskCommand::Formula {
            dist_dir,
            version,
            out,
        } => {
            let ws = workspace_root();
            let template = fs::read_to_string(ws.join(dist::FORMULA_TEMPLATE))?;
            let version = version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
            let formula = dist::render_formula_from_dist(&template, &version, &dist_dir)?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&out, formula)?;
            println!("Generated {}", out.display());
            Ok(())
        }
        XtaskCommand::Hygiene {
            deny,
            include_scratch,
        } => run_hygiene(&deny, include_scratch),
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn parse_sizes(s: &str) -> Result<Vec<(u16, u16)>> {
    s.split(',')
        .map(|part| {
            let (w, h) = part
                .trim()
                .split_once('x')
                .with_context(|| format!("size `{part}` is not WxH"))?;
            Ok((w.parse()?, h.parse()?))
        })
        .collect()
}

fn run_perf(a: &PerfArgs) -> Result<()> {
    // Latency numbers from an unoptimised harness are meaningless: re-run in release.
    if cfg!(debug_assertions) && std::env::var_os("MUSTER_PERF_IN_RELEASE").is_none() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .current_dir(workspace_root())
            .args(["run", "--release", "-p", "xtask", "--", "perf"])
            .args(std::env::args().skip(2))
            .env("MUSTER_PERF_IN_RELEASE", "1")
            .status()
            .context("re-running xtask perf with --release")?;
        std::process::exit(status.code().unwrap_or(1));
    }
    let ws = workspace_root();
    let runtime_bin = if a.skip_runtime {
        None
    } else if let Some(bin) = &a.bin {
        Some(bin.clone())
    } else if a.skip_build {
        Some(ws.join("target/perf/release/muster"))
    } else {
        Some(perf::build_muster(&ws, true)?)
    };
    let release_bin = if a.skip_size {
        None
    } else if let Some(bin) = &a.release_bin {
        Some(bin.clone())
    } else if a.skip_build {
        Some(ws.join("target/release/muster"))
    } else {
        Some(perf::build_muster(&ws, false)?)
    };
    let opts = perf::PerfOptions {
        seed: perf::SeedSpec {
            tasks: a.tasks,
            feed_items: a.feed_items,
            seed: a.seed,
        },
        runtime_bin,
        release_bin,
        runs: a.runs,
        idle: Duration::from_secs(a.idle_secs),
        sizes: parse_sizes(&a.sizes)?,
        keep_dir: a.keep_dir.clone(),
    };
    let report = perf::run(&opts)?;
    let table = report.table();
    print!("{table}");
    if let Some(out) = &a.out {
        fs::write(out, &table)?;
    }
    if !report.all_pass() {
        bail!("one or more SPEC §13.4 budgets were missed");
    }
    Ok(())
}

fn run_dist(target: &str, out_dir: &Path, bin: Option<PathBuf>) -> Result<()> {
    if !dist::TARGETS.contains(&target) {
        bail!(
            "unsupported target `{target}` (expected one of {:?})",
            dist::TARGETS
        );
    }
    let ws = workspace_root();
    let bin = match bin {
        Some(bin) => bin,
        None => dist::build_release(&ws, target)?,
    };
    let opts = dist::DistOptions {
        workspace: ws,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        target: target.to_owned(),
        out_dir: out_dir.to_path_buf(),
        bin,
        strip_and_sign: true,
        size_budget: dist::size_budget_for(target),
    };
    let gen_docs = |man: &Path, comp: &Path| -> Result<()> {
        generate_man_pages(man)?;
        generate_completions(comp)
    };
    let art = dist::package(&opts, &gen_docs)?;
    if opts.size_budget.is_none() && art.binary_bytes >= perf::BINARY_BUDGET_BYTES {
        eprintln!(
            "warning: {target} bin/muster is {} B, over the {} B Apple Silicon budget \
             (reported, not gated)",
            art.binary_bytes,
            perf::BINARY_BUDGET_BYTES
        );
    }
    println!(
        "Packaged {} ({} B binary)\nsha256 {}  {}",
        art.tarball.display(),
        art.binary_bytes,
        art.sha256,
        art.sha_file.display()
    );
    Ok(())
}

fn run_hygiene(deny: &[String], include_scratch: bool) -> Result<()> {
    let excludes: Vec<String> = if include_scratch {
        Vec::new()
    } else {
        hygiene::DEFAULT_EXCLUDES
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    };
    let report = hygiene::scan_repo(&workspace_root(), &excludes, deny)?;
    for f in &report.findings {
        println!("{f}");
    }
    println!(
        "hygiene: {} files scanned ({} binary skipped, excluded {:?}), {} identity terms, {} findings",
        report.files_scanned,
        report.skipped_binary,
        excludes,
        report.identity_terms,
        report.findings.len()
    );
    if !report.findings.is_empty() {
        bail!("hygiene scan found {} problem(s)", report.findings.len());
    }
    Ok(())
}

fn generate_man_pages(out_dir: &Path) -> Result<()> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create man output dir `{}`", out_dir.display()))?;

    let cmd = muster_cli::build_cli();
    let man = Man::new(cmd);
    let mut buffer = Vec::new();
    man.render(&mut buffer)
        .context("failed to render muster(1) man page")?;

    let muster_1 = out_dir.join("muster.1");
    fs::write(&muster_1, buffer)
        .with_context(|| format!("failed to write `{}`", muster_1.display()))?;

    let muster_keys_5 = out_dir.join("muster-keys.5");
    fs::write(&muster_keys_5, render_muster_keys_man())
        .with_context(|| format!("failed to write `{}`", muster_keys_5.display()))?;

    println!("Generated {}", muster_1.display());
    println!("Generated {}", muster_keys_5.display());
    Ok(())
}

fn generate_completions(out_dir: &Path) -> Result<()> {
    fs::create_dir_all(out_dir).with_context(|| {
        format!(
            "failed to create completions output dir `{}`",
            out_dir.display()
        )
    })?;

    for shell in [Shell::Zsh, Shell::Bash, Shell::Fish] {
        let mut cmd = muster_cli::build_cli();
        let path = generate_to(shell, &mut cmd, "muster", out_dir)
            .with_context(|| format!("failed to generate {shell} completions"))?;
        println!("Generated {}", path.display());
    }
    Ok(())
}

fn render_muster_keys_man() -> &'static str {
    r#".TH MUSTER-KEYS 5 "2026-12-16" "muster 0.1.0" "File Formats Manual"
.SH NAME
muster-keys \- default keybindings and keys.toml configuration for Muster
.SH SYNOPSIS
.I ~/.config/muster/keys.toml
.SH DESCRIPTION
Muster uses Vim-style default keybindings alongside arrow keys. Every binding can be remapped in
.I ~/.config/muster/keys.toml
using scoped TOML tables. Bind an action to the empty string
.RB ( "" )
to unbind it.
.PP
Dispatch precedence is:
.B Modal/Overlay
->
.B Focused Pane
->
.B Screen
->
.BR Global .
Same-scope collisions detected at startup emit a warning toast and fall back to the default binding for the conflicting key.
.SH SCOPES AND DEFAULTS
.SS [global]
.TP
.B 1\-7
Switch screens (Home, Today, Inbox, Tasks, Calendar, Feeds, Review).
.TP
.B tab / shift-tab / ctrl-b
Cycle focused panes / toggle left navigation rail.
.TP
.B ctrl-k / :
Open command palette (fuzzy search); type /words for global FTS5 search over tasks, events and feed items, or ?question then enter for Ask Muster (answers stream from AI-enabled workspaces; tab selects a #id reference, enter on an empty input jumps to it, esc closes and forgets the in-memory history).
.TP
.B a / A
Context-aware quick-add / bare quick-add. In Quick-add, ctrl-a parses the text with AI and fills the preview chips (nothing is saved until enter; declined with nothing sent when the target workspace has ai = false, is pinned to another provider or is outside the context).
.TP
.B / / ? / , / @ (or gc) / b
Live query filter (see QUERY LANGUAGE) / help / settings / switch context / Daily Brief.
.TP
.B R / u / ctrl-r / f / ctrl-s
Sync & refresh now / undo / redo / focus mode (start a Pomodoro on the selected task, auto-stopping any other timer or session, or return to the running session when it is on that task) / scramble mode.
.TP
.B backspace / esc / q / Q / ctrl-z
History back / close overlay / timer-aware quit prompt (y keep timer running & quit, s stop timer & quit, esc cancel) / quit immediately leaving any timer running / suspend.
.TP
.B g prefix
Go-to chords: gg (top), gt (today), gi (inbox), gp (projects screen), gw (workspace), gd (date), gr (review picker; grs Shutdown review, grw Weekly review), gc (context switcher), gv (saved views / smart lists).
.SS [lists]
j/k move, G bottom, enter/l open detail, x mark done, space start/stop (toggles in_progress/todo and the single task timer; starting auto-stops any other timer), e/E edit title or $EDITOR front-matter round-trip, d/D due or scheduled, >/< push due +/-1d, t tags, m move, c category, p0\-p4 priority, st/sn/sp/sw/ss/sc status (todo/next/in-progress/waiting/someday/cancelled), zt/zw/zm/zd snooze (za/zo/zc folds in Tree view), zs skip recurring occurrence (EXDATE + next instance), v/V visual select, J/K fractional reorder (H/L move the card to the previous/next Board status column, undoable), w cycle Tasks layout (List / Board / Tree), y OSC 52 yank, o open external URL, # soft-delete (with undo toast), X toggle Trash view (r restores in Trash), ctrl-g cycle group-by (status/due/project/workspace/category/tag), i urgency breakdown, B AI task breakdown (checklist: space ticks, a all, enter creates the ticked subtasks in one undoable batch, esc discards), !1\-!9 shell shortcuts (MR_TASK_ID, MR_TASK_URL).
.SS Tasks layouts (w)
Board: columns inbox, todo, next, in_progress, waiting, done; h/l focus column, j/k move in column, H/L move card (persisted, undo with u), mouse click selects and drag moves a card. WIP limits come from [board] wip_limits in config.toml (default in_progress = 3); an exceeded column header turns amber and shows WIP!. Tree: project -> task -> subtask outline, three levels expanded by default; za toggle, zo open, zc close fold.
.SS Saved views and smart lists (gv / command palette)
Apply one of the 11 built-in smart lists (Next up, Today, Overdue, This week, Waiting, Someday, No due date, Quick wins, Low energy, Assigned to me (external), Recently completed) or a saved view; save the current filter as a view, edit its query, rename or delete it (undoable). esc clears the / filter, then the active view.
.SS Quick-Add Modal (a / A)
enter save and close, shift-enter save and open detail, ctrl-enter save and keep open, tab/up/down fuzzy autocomplete (@workspace, +project, #tag, ^category), y/s/n confirm create or accept suggestion on unknown entity, esc close.
.SS Task Detail Pane (enter / l)
j/k navigate fields, enter/e/space edit or cycle field (tui-textarea-2 on Description, ctrl-s/esc to save; Repeat sets every:/every!: recurrence with a next-5-dates preview), a add subtask, E $EDITOR round-trip, i urgency breakdown, o open external URL, T time entries (planned vs actual, add/edit/delete), f focus on this task, esc/h close detail.
.SS Recurring edit scope (modal)
i this instance only, f this and following (splits the series; completed instances are never rewritten), j/k + enter select, esc cancel.
.SS Focus Mode (f, full screen)
space/p pause/resume, enter/c complete (then enter starts the next break or work session), +/= extend by focus.extend_min, s stop early and leave, b break (long break every focus.long_break_every sessions), n new work session on the same task, esc/f leave (session keeps running), q/Q quit prompt/quit immediately.
.SS Time Entries (T in Detail)
j/k move, a log time (45m note, 09:00-10:30 note, 09:00 45m, YYYY-MM-DD 09:00-10:30 note), e/enter edit, #/d delete, u undo, esc/q close.
.SS Weekly Time Report (palette: Time: Weekly report)
[ / ] or h/l previous/next week, T current week, e export week as CSV to $XDG_DATA_HOME/muster/exports, esc/q close.
.SS Projects Screen (gp)
j/k move between projects grouped by workspace, enter/l drill down into project tasks (esc clears project filter).
.SS Review Screen (7 / gr, fixed keys)
Picker: s Shutdown review, w Weekly review, j/k + enter (palette: Shutdown review / Weekly review). Wizard: n or ] next step (n on step 5 finishes), N or [ previous, j/k move, gg/G first/last row, esc back to the picker; u / ctrl-r undo / redo every change. Shutdown: 1 incomplete today: x done, > tomorrow, zt/zw/zm/zd defer, ss someday; 2 stale rolled (3+ rollovers, \(dqStill relevant?\(dq): d defer a week, s someday, # delete (y confirms), right-arrow/l keep (rollover count unchanged); 3 time & focus: a log time, e/enter time entries; 4 daily summary (today): enter show, r regenerate, y copy (OSC 52); 5 tomorrow: P planner for tomorrow. Weekly: 1 inbox: T triage; 2 waiting & someday (idle 30+ days): f follow up today, o reopen, c archive, x done; 3 project health (flags no next action): enter open project; 4 stats; 5 weekly summary: enter, r, y. R stays sync/refresh.
.SS [today]
[ / ] prev/next day, T jump to today, gd jump to date, S schedule selected task at the next free slot today (task pane; work hours, buffers, now and the end of a time-blocked prerequisite respected, a warning when an open prerequisite has no block, daily focus cap bypassed, undo with u), P run the deterministic planner and open Proposal mode. The task pane (default focus) keeps [lists] bindings and is bucketed into OVERDUE, DUE TODAY, SCHEDULED and UNSCHEDULED NEXT; tab focuses the timeline, where j/k move the cursor by 30-minute rows, h/l cycle overlapping blocks, a creates an event at the cursor slot (t: prefix creates a time-blocked task), enter opens the block, m moves it (hjkl in 15-minute / 1-day steps, +/- resize, enter or m save, esc cancel), +/- resize by 15 minutes, and o joins the meeting (http/https links only).
.SS [calendar]
[ / ] or N/n prev/next period, T today, gd jump to date, v cycle view (3-day, Week, Month, Year heatmap), hjkl move the cursor, a new event/task at cursor slot, enter open (Month drills into the day, Year opens Month), c select the next overlapping block under the cursor (3-day / Week; the footer shows c next 1/2), m move block (hjkl 15-minute / 1-day steps), +/- resize by 15 minutes, o open link / join call (http/https only), P run the planner for the current period (3-day view: those days; other views: the week). Every create, move, resize and accepted proposal is undoable with u. Mouse: click selects, drag moves (drag the last row to resize), wheel scrolls time.
.SS [home]
[ / ] or H/L switch pages, tab/shift-tab widget focus (reading order), enter opens the widget target (inbox: Triage, tasks: its saved view, agenda/capacity: Today, focus: start or open the Pomodoro, stats: weekly time report) or expands the widget (esc collapses), e edit layout (inside the editor tab selects the next widget and a opens the widget catalog: j/k, enter add, esc cancel; widgets never overlap or leave the 12-column grid; esc saves home.toml with comments preserved), r refresh widget (news widgets refresh the feeds), o open link, s save to read-later, a turn item into task (quick-add on local widgets). On a news widget j/k select a row, o/s/a act on it and enter opens it in the Feeds reader. See docs/home-widgets.md.
.SS Settings (, fixed keys)
h/l or [ / ] switch tab (Appearance, Workspaces, Home layout, Sync, AI), j/k move. Appearance: enter/space cycle UI preset, theme, icons, animations (applied live and saved to config.toml, comments preserved) or scramble. Workspaces: a add, r rename, # delete (y confirms; refused while tasks or child workspaces remain), enter edits kind, parent, work hours (HH:MM-HH:MM Mon-Fri, empty inherits) and AI (inherit/on/off), esc back. Home layout: j/k live preview of a preset, enter then y applies it (home.toml.bak backup), e opens the Layout Editor. Sync: per-account last sync, rate-limit countdown and auth health, then open conflicts and pending/failed outbox ops; j/k select, r retry the op now, R retry all, d discard, enter inspect (esc closes), 1 Keep Local / 2 Keep Remote on a conflict. The status bar is silent while sync is healthy and otherwise shows one pill (Syncing, N sync errors, Rate-limited (4m), <provider> auth expired); one toast per healthy-to-error transition. See docs/sync.md. AI: provider credentials (env / Keychain / none), this month's tokens and estimated cost per provider, the weighted monthly budget bar (warning banner at 80%) and per-feature routing; t sends a test request through the consent / preview / budget path, + / - raise or lower ai.monthly_token_budget by 1M, p toggles ai.always_preview, r refreshes (all saved to config.toml). AI dialog (modal): consent y allows and sends, esc cancels; ctrl-p shows the exact redacted request (j/k scroll, enter or esc back); at 100% of the budget o allows once and s opens Settings > AI; esc cancels a streaming reply. The title is the scope pill (AI \(bu Provider \(bu Scope \(bu N excluded). Summary overlay (b): esc cancels a streaming reply or closes, y copies (OSC 52), r regenerates, j/k scroll; on Home, r on a focused brief or digest widget regenerates. See docs/ai.md.
.SS [feeds]
Three panes: sources (All sources, Read later, then each feeds.toml source) / items (deduplicated, combined source badges such as HN 412 \(bu Lobsters 45, interest badges, unread dot) / preview. h/l or left/right and tab/shift-tab move between panes, j/k move (scroll in the preview; space/PageDown page), G last item, enter loads the article (readability view, fetched only on open and cached 7 days, forever when saved), esc back. o open in browser, s save to / remove from read-later (saved items are exempt from mutes and retention), a turn item into task (Read: <title> with the link and #reading), c comments (HN or Lobsters thread as a tree; a picker when both exist), m mute (compact picker: source / domain / editable keyword; applied at once, then y saves the rule to feeds.toml with comments preserved, n keeps it in the database only), r refresh feed (the selected source, or all), t toggle Ranked / Newest (default Newest for one source, Ranked for the merged view). R refreshes all feeds from Home or Feeds. See docs/feeds.md.
.SS [proposal]
Proposal mode (P on Today or Calendar) shows ghost blocks on the timeline and an Unplaced (N) drawer with one-line reasons (cap reached, no free slot, needs X; max slot Y \- press B, blocked by <task>) plus focus-cap usage. j/k select a ghost block (fixed keys), enter accepts all (one SQLite batch: a single u removes every block), x rejects the selected ghost block and re-plans the freed time (after a validated AI re-roll it only removes the block), r AI re-roll (validated against the planner invariants; any failure keeps the deterministic proposal), w toggles Day/Week, esc cancels without writing anything. See docs/planner.md.
.SS [triage]
T (enter, on the Inbox screen) starts one-at-a-time Triage mode; t todo, n next, s someday, d due, m move, # delete, right-arrow skip, u undo, esc exit. An empty inbox shows an inbox-zero celebration.
.SS [layout_editor]
hjkl move widget, HJKL resize widget, a add widget from catalog, # remove widget, esc save & exit.
.SS Onboarding wizard (muster first run / muster init)
Shown by
.B muster
only when neither config.toml nor muster.db exists, and by interactive
.BR "muster init" .
enter next step, shift-tab previous step, esc skip setup on any step (persists safe defaults plus choices so far; never edits shell rc files or launchd), ctrl-c same as esc. Step 1 Appearance: j/k (or up/down) select Preset / Theme / Icons, h/l (or left/right, space) change the value; the preview pane renders the real preset live. Step 2 Workspaces: type a name, left/right pick kind (company / product / client, with automatic ai privacy default), enter adds, enter on an empty name continues. Step 3 Shell: j/k select row, space toggles the explicit "add alias + completions to rc" confirmation (offered only when mr is free and --no-shell is absent) or the optional daemon checkbox. Step 4 First task: real quick-add input pre-filled with a starter task; typing replaces it, backspace / ctrl-u edit, enter creates the task and opens Home (interactive muster init: finishes setup and prints a summary), tab skips task creation. A new +project is created (previewed as (new)); an unknown @workspace or ^category is never created: the task is filed under @personal or saved without a category, and the preview warns before enter.
.SH QUERY LANGUAGE
Used by the / filter, saved views, smart lists, the CLI and MCP. Terms: field:value with operators : :> :< :>= :<=; sigils @workspace +project #tag ^category; - or not to negate; and / or / parentheses (and binds tighter; juxtaposition means and). Fields: status (open, closed, blocked or a status), priority, due, sched, created, updated, completed (today, tomorrow, yesterday, sow, eow, som, eom, -3d, +1w, +2m, YYYY-MM-DD, none, any), est (15m, 1h30m, none), energy, ext (provider, any, none), is (assigned, blocked, overdue, external, recurring, subtask, deferred), text "phrase". Bare words search title and description. See docs/queries.md.
.SH ENVIRONMENT
.TP
.B MUSTER_URL_OPENER
Command used instead of the platform launcher (open on macOS, xdg-open elsewhere) when o opens a link.
.TP
.B TZ
Time zone used to display the Today timeline and Calendar views (defaults to the system zone).
.SH FILES
.I ~/.config/muster/keys.toml
(or
.I $XDG_CONFIG_HOME/muster/keys.toml
when set).
.SH SEE ALSO
.BR muster (1)
"#
}
