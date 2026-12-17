use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use clap_complete::{Shell, generate_to};
use clap_mangen::Man;
use std::fs;
use std::path::{Path, PathBuf};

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
}

fn main() -> Result<()> {
    let args = Xtask::parse();
    match args.command {
        XtaskCommand::Man { out_dir } => generate_man_pages(&out_dir),
        XtaskCommand::Completions { out_dir } => generate_completions(&out_dir),
    }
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
Open command palette (fuzzy search).
.TP
.B a / A
Context-aware quick-add / bare quick-add.
.TP
.B / / ? / , / @ (or gc) / b
Filter / help / settings / switch context / Daily Brief.
.TP
.B R / u / ctrl-r / f / ctrl-s
Sync & refresh now / undo / redo / focus timer / scramble mode.
.TP
.B backspace / esc / q / Q / ctrl-z
History back / close overlay / quit prompt / quit immediately / suspend.
.TP
.B g prefix
Go-to chords: gg (top), gt (today), gi (inbox), gp (projects screen), gw (workspace), gd (date), gr (review), gc (context switcher).
.SS [lists]
j/k move, G bottom, enter/l open detail, x mark done, space toggle in_progress/todo, e/E edit title or $EDITOR front-matter round-trip, d/D due or scheduled, >/< push due +/-1d, t tags, m move, c category, p0\-p4 priority, st/sn/sp/sw/ss/sc status (todo/next/in-progress/waiting/someday/cancelled), zt/zw/zm/zd snooze (za/zo/zc folds in Tree view), zs skip recurring occurrence (EXDATE + next instance), v/V visual select, J/K fractional reorder (H/L board columns), y OSC 52 yank, o open external URL, # soft-delete (with undo toast), X toggle Trash view (r restores in Trash), ctrl-g cycle group-by (status/due/project/workspace/category/tag), i urgency breakdown, B AI task breakdown, !1\-!9 shell shortcuts (MR_TASK_ID, MR_TASK_URL).
.SS Quick-Add Modal (a / A)
enter save and close, shift-enter save and open detail, ctrl-enter save and keep open, tab/up/down fuzzy autocomplete (@workspace, +project, #tag, ^category), y/s/n confirm create or accept suggestion on unknown entity, esc close.
.SS Task Detail Pane (enter / l)
j/k navigate fields, enter/e/space edit or cycle field (tui-textarea-2 on Description, ctrl-s/esc to save; Repeat sets every:/every!: recurrence with a next-5-dates preview), a add subtask, E $EDITOR round-trip, i urgency breakdown, o open external URL, esc/h close detail.
.SS Recurring edit scope (modal)
i this instance only, f this and following (splits the series; completed instances are never rewritten), j/k + enter select, esc cancel.
.SS Projects Screen (gp)
j/k move between projects grouped by workspace, enter/l drill down into project tasks (esc clears project filter).
.SS [today]
[ / ] prev/next day, T jump to today, gd jump to date, S schedule selected task at next free slot (task pane), P run planner. The task pane (default focus) keeps [lists] bindings and is bucketed into OVERDUE, DUE TODAY, SCHEDULED and UNSCHEDULED NEXT; tab focuses the timeline, where j/k move the cursor by 30-minute rows, h/l cycle overlapping blocks, a creates an event at the cursor slot (t: prefix creates a time-blocked task), enter opens the block, m moves it (hjkl in 15-minute / 1-day steps, +/- resize, enter or m save, esc cancel), +/- resize by 15 minutes, and o joins the meeting (http/https links only).
.SS [calendar]
[ / ] or N/n prev/next period, T today, gd jump to date, v cycle view (3-day, Week, Month, Year heatmap), hjkl move the cursor, a new event/task at cursor slot, enter open (Month drills into the day, Year opens Month), m move block (hjkl 15-minute / 1-day steps), +/- resize by 15 minutes, o open link / join call (http/https only), P run planner. Every create, move and resize is undoable with u. Mouse: click selects, drag moves (drag the last row to resize), wheel scrolls time.
.SH ENVIRONMENT
.TP
.B MUSTER_URL_OPENER
Command used instead of the platform launcher (open on macOS, xdg-open elsewhere) when o opens a link.
.TP
.B TZ
Time zone used to display the Today timeline and Calendar views (defaults to the system zone).
.SS [home]
[ / ] or H/L switch pages, tab widget focus, enter expand / open, e edit layout, r refresh widget, o open link, s save to read-later, a turn item into task.
.SS [feeds]
o open in browser, s save to read-later, a turn item into task, c comments, m mute, r refresh feed.
.SS [proposal]
enter accept all, x reject selected ghost block, r AI re-roll, w toggle Day/Week, esc cancel.
.SS [triage]
t todo, n next, s someday, d due, m move, # delete, right-arrow skip, esc exit.
.SS [layout_editor]
hjkl move widget, HJKL resize widget, a add widget from catalog, # remove widget, esc save & exit.
.SH FILES
.I ~/.config/muster/keys.toml
(or
.I $XDG_CONFIG_HOME/muster/keys.toml
when set).
.SH SEE ALSO
.BR muster (1)
"#
}
