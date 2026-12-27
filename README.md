# Muster

Muster is a terminal-first personal command centre for macOS. One binary, `muster`, opens a
keyboard-driven TUI for tasks, your calendar, summaries and curated news. It also has a set of
fast, scriptable CLI commands. Your data is a local SQLite database: everything works offline,
and every AI feature is optional (without a key you get template summaries).

```text
muster              # open the TUI (a short setup wizard runs the first time)
muster add "Review webhook PR @acme +payments #review !3 due:fri 5pm ~45m"
muster today        # one status line: overdue, due, events, next task
muster ls "due:<=eow -#someday" --json
```

`mr` is an optional short alias for `muster`. Muster sets it up only when `mr` is free, so it never
replaces `myrepos` or an alias you already have.

## Install

Prebuilt binaries are for macOS (Apple Silicon and Intel). Every method installs only `muster`,
plus its man pages (`muster(1)`, `muster-keys(5)`) and zsh, bash and fish completions.

### Homebrew

```sh
brew install igmrrf/taps/muster
muster completions zsh --install   # optional: mr alias + completions (or bash / fish)
```

### Install script

```sh
curl -fsSL https://raw.githubusercontent.com/igmrrf/muster/main/install.sh | sh
```

The script downloads the release tarball for your Mac and checks its SHA-256 checksum. If the
checksum does not match, it stops and installs nothing. It installs under `~/.local` without
`sudo`, then runs `muster completions <your shell> --install`. That step adds `alias mr=muster`
and completions to your shell rc in a marked block, but only when `mr` is free. Options:

| Option | Effect |
|--------|--------|
| `--version X.Y.Z` | Install this release instead of the latest. |
| `--prefix DIR` | Install under `DIR` (`DIR/bin/muster`, `DIR/share/...`). |
| `--no-shell` | Do not touch shell rc files. |

The same settings can come from `MUSTER_VERSION`, `MUSTER_PREFIX` and `MUSTER_NO_SHELL=1`. You
can run the script again safely: it replaces the files and writes the rc block only once. Make
sure `~/.local/bin` is on your `PATH`.

### Release tarball

Each [GitHub release](https://github.com/igmrrf/muster/releases) has
`muster-<version>-aarch64-apple-darwin.tar.gz` and `muster-<version>-x86_64-apple-darwin.tar.gz`,
each with a `.sha256` file:

```sh
shasum -a 256 -c muster-<version>-aarch64-apple-darwin.tar.gz.sha256
tar -xzf muster-<version>-aarch64-apple-darwin.tar.gz
cp muster-<version>-aarch64-apple-darwin/bin/muster ~/.local/bin/
```

The binaries are ad-hoc signed and not notarized. If you download the tarball with a browser,
macOS may quarantine it. Then run `xattr -d com.apple.quarantine ~/.local/bin/muster`. `curl` and
Homebrew downloads are not affected.

### From source

```sh
cargo install --locked --git https://github.com/igmrrf/muster muster-cli
```

This needs Rust 1.100 or later. It builds the same single `muster` binary.

## Quick start

New to Muster? [docs/getting-started.md](docs/getting-started.md) walks through install,
configuration, every integration, AI keys, the daemon and uninstalling.

1. Run `muster`. The first run shows a 4-step wizard (appearance, workspaces, shell setup, first
   task), then opens Home. Press `Esc` on any step to accept safe defaults.
2. Press `a` to capture a task. Quick-add reads `@workspace +project #tag ^category !priority
   due:... ~estimate every:...` and previews the parsed fields before you save.
3. Press `1`–`7` for Home, Today, Inbox, Tasks, Calendar, Feeds and Review, and `?` for help.
   `/` filters any list with the query language. `u` undoes any change.
4. On Today or Calendar, press `P` for a planner proposal. Accept all blocks with `Enter`.
5. From any shell: `muster add`, `muster ls`, `muster today`, `muster done 12`, and
   `muster summary --daily`. Add `--json` for scripts.

## Features

- **Tasks:** workspaces (two levels), projects, tags, categories, priorities, due and scheduled
  dates, estimates, energy, dependencies, recurrence, snooze, and List / Board / Tree layouts.
  Also urgency ranking, 11 smart lists, saved views, and unlimited undo and redo.
- **Today and Calendar:** one timeline for events and time-blocked tasks, with capacity. 3-day,
  Week, Month and Year views; mouse drag to move and resize blocks.
- **Planner:** a deterministic day or week plan that respects work hours and focus caps, with
  reasons for anything it could not place. AI re-roll is optional.
- **Focus and time:** Pomodoro focus mode, timers, time entries and a weekly time report.
- **Reviews:** Shutdown and Weekly review wizards.
- **Home:** a dashboard on a 12-column grid, set in `home.toml` or the in-app layout editor, with
  more than 15 widget types.
- **Feeds:** Hacker News, Lobsters, dev.to, GitHub releases and trending, and your own RSS, Atom or
  OPML feeds. Muster removes duplicates, ranks items by your interests, and offers mutes,
  read-later and a reader view.
- **Sync (optional):** Google Calendar (several accounts) and ICS subscriptions. GitHub, Linear and
  Jira assigned items are imported into the Inbox, and local changes can be sent back.
- **AI (optional, bring your own key):** daily brief, summaries, natural-language quick-add,
  planning, task breakdown and Ask Muster. Each workspace has privacy controls, requests are
  redacted, you can preview the exact request, and a monthly token budget applies.
- **Daemon (optional):** a background `launchd` agent for sync, feeds and reminders. It is not
  needed: the TUI does the same work while it is open.

## Configuration

| File | Purpose |
|------|---------|
| `~/.config/muster/config.toml` | UI preset, theme, icons, workspaces, work hours, notifications, integrations, AI |
| `~/.config/muster/home.toml` | Home dashboard pages and widgets |
| `~/.config/muster/keys.toml` | Keybinding overrides (see `muster-keys(5)`) |
| `~/.config/muster/feeds.toml` | Feed sources, interests and mutes |
| `~/.config/muster/themes/<name>.toml` | Optional custom colour themes |
| `~/.local/share/muster/muster.db` | Your data (SQLite) |
| `~/.local/state/muster/logs/` | Logs |

Muster follows `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` when they are set. Every
key and its default is listed in [docs/configuration.md](docs/configuration.md).

Secrets (OAuth refresh tokens, API tokens, AI keys) are stored in the macOS Keychain, never in
these files; AI keys can also come from environment variables such as `ANTHROPIC_API_KEY`.
Muster ships no OAuth client IDs: every integration uses credentials you create. See
[docs/secrets.md](docs/secrets.md). Run `muster doctor` to check your setup, and see
[docs/troubleshooting.md](docs/troubleshooting.md) when something is wrong.

## Documentation

| Topic | Document |
|-------|----------|
| Install, first run, integrations, AI, daemon, uninstall | [docs/getting-started.md](docs/getting-started.md) |
| Every config key and default, environment variables | [docs/configuration.md](docs/configuration.md) |
| Keychain items, AI key variables, revoking access | [docs/secrets.md](docs/secrets.md) |
| `muster doctor` and common problems | [docs/troubleshooting.md](docs/troubleshooting.md) |
| CLI commands, `--json`, exit codes, the `mr` alias, terminals | [docs/cli.md](docs/cli.md) |
| Keybindings and `keys.toml` | [docs/keymaps.md](docs/keymaps.md), `man muster-keys` |
| Query language (`/`, saved views, `muster ls`) | [docs/queries.md](docs/queries.md) |
| Quick-add syntax examples | [docs/quick-add-fixtures.md](docs/quick-add-fixtures.md) |
| Recurrence | [docs/recurrence.md](docs/recurrence.md) |
| Today, Calendar and local events | [docs/calendar.md](docs/calendar.md) |
| Planner | [docs/planner.md](docs/planner.md) |
| Focus mode, time tracking, notifications | [docs/focus-time-notifications.md](docs/focus-time-notifications.md) |
| Reviews | [docs/reviews.md](docs/reviews.md) |
| Home widgets | [docs/home-widgets.md](docs/home-widgets.md) |
| Feeds | [docs/feeds.md](docs/feeds.md) |
| Sync engine and conflicts | [docs/sync.md](docs/sync.md) |
| Google Calendar (OAuth client setup) and ICS | [docs/calendar-sync.md](docs/calendar-sync.md) |
| GitHub, Linear, Jira (tokens, multiple accounts) | [docs/integrations.md](docs/integrations.md) |
| AI providers, privacy, budget | [docs/ai.md](docs/ai.md) |
| Daemon and `launchd` | [docs/daemon.md](docs/daemon.md) |
| MCP server for AI agents (`muster mcp`) | [docs/mcp.md](docs/mcp.md) |
| Design decisions | [docs/adr/](docs/adr/) |
| Full specification | [SPEC.md](SPEC.md) |

## Development

```sh
cargo test --workspace                      # unit, snapshot and headless end-to-end tests
cargo xtask man && cargo xtask completions  # regenerate docs/man and docs/completions
cargo xtask perf                            # SPEC §13.4 performance budgets (see below)
cargo xtask hygiene                         # public-repo hygiene scan
cargo xtask dist --target aarch64-apple-darwin   # build a release tarball into dist/
```

`cargo xtask perf` builds a deterministic database with 10,000 tasks and 5,000 feed items, then
measures every budget in SPEC §13.4. It prints a table and exits non-zero when a budget is
missed. It runs itself in release mode. The runtime checks (cold start, idle CPU and memory) use
a `dev-fixtures` release-profile build in `target/perf`, so they never read your Keychain.
Memory is the larger of the process's lifetime peak physical footprint (`vmmap -summary`) and
its peak sampled RSS. The binary-size budget (< 25,000,000 B stripped) applies to the Apple
Silicon build; `cargo xtask dist` reports the Intel size as a warning. A smaller in-process
benchmark runs with `cargo test --release -p xtask --test perf_budgets -- --ignored`.

`cargo xtask hygiene` takes personal identity terms from your local git identity, `$USER`,
`--deny` and `MUSTER_HYGIENE_DENY` (comma-separated); none are stored in the repository. CI
passes the optional `MUSTER_HYGIENE_DENY` repository secret.

Releases are built by `.github/workflows/release.yml` on a `v*` tag. It runs `cargo xtask dist`
for both targets, publishes the tarballs and checksums, and renders the Homebrew formula from
`packaging/homebrew/muster.rb` with `cargo xtask formula`. The tap is updated only when the
`HOMEBREW_TAP_TOKEN` secret is set. A manual run builds the artifacts but never publishes.

## License

Muster is licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option.
