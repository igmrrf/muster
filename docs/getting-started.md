# Getting started

This guide takes you from nothing to a working Muster with your calendar, work trackers and
(optionally) AI connected. Each step links to the full reference.

## 1. Requirements

- macOS on Apple Silicon or Intel. Prebuilt binaries are macOS only.
- A terminal with true colour, for example Ghostty, WezTerm, iTerm2, Alacritty, kitty or
  Terminal. See [cli.md](cli.md#terminals) for tmux and GNU screen notes.
- A [Nerd Font](https://www.nerdfonts.com) in that terminal for the default icons. Without
  one, set `icons = "unicode"` or `"ascii"` (step 3).
- Optional: the GitHub CLI (`gh`), so that `muster auth github` can reuse its sign-in.
- To build from source: Rust 1.100 or later.

## 2. Install

Pick one method. Each installs the single `muster` binary, its man pages and shell
completions.

```sh
# Homebrew
brew install igmrrf/taps/muster

# Install script: verifies the SHA-256 checksum, installs under ~/.local, no sudo
curl -fsSL https://raw.githubusercontent.com/igmrrf/muster/main/install.sh | sh

# From source
cargo install --locked --git https://github.com/igmrrf/muster muster-cli
```

The install script takes `--version X.Y.Z`, `--prefix DIR` and `--no-shell`; see the
[README](../README.md#install). With the script or a source build, make sure the binary's
directory (`~/.local/bin` or `~/.cargo/bin`) is on your `PATH`.

Check the install:

```sh
muster --version
muster doctor
```

## 3. First run

```sh
muster
```

The first run opens a 4-step wizard:

1. **Appearance:** preset, theme and icons, with a live preview.
2. **Workspaces:** add the areas of your life you want to keep apart, for example `personal`,
   your employer and each client. Set each one's kind and whether AI may see it. A `company`
   or `client` workspace has AI off by default.
3. **Shell:** optionally add the `mr` alias and completions to your shell rc (only when `mr`
   is free), and note whether you want the background daemon.
4. **First task:** type a task in quick-add syntax.

`Esc` on any step keeps safe defaults. The wizard writes `~/.config/muster/config.toml`,
`feeds.toml` and `home.toml`, and creates `~/.local/share/muster/muster.db`. To run it again,
use `muster init`. For a headless setup (dotfiles, scripts), use `muster init --defaults`.

Inside the TUI, press `?` for help, `1`–`7` to switch screens and `a` to add a task. The keys
are listed in [keymaps.md](keymaps.md).

## 4. Configure

Everything is in `~/.config/muster/config.toml`; every key is optional. Start with
[configuration.md](configuration.md), which lists each key and its default. The keys most
people change first:

```toml
[ui]
theme = "tokyo-night"       # dusk, light, terminal, catppuccin-mocha, catppuccin-latte,
                            # tokyo-night, gruvbox, rose-pine, nord
icons = "nerd"              # or "unicode" / "ascii" without a Nerd Font

[notifications]
default_lead_min = 10       # reminder before a timed due date or time block

[focus]
work_min = 25               # Pomodoro length
```

Create and edit workspaces in Settings (`,`, then the Workspaces tab), not by hand: SQLite is
the source of truth and Settings keeps `config.toml` in step. See
[configuration.md](configuration.md#workspacesslug).

## 5. Connect integrations

Every integration is optional and uses credentials that you create. Muster stores them in the
macOS Keychain, never in `config.toml` (see [secrets.md](secrets.md)). For each one: add an
account table to `config.toml`, run `muster auth …`, then `muster sync`.

| Integration | Credential you create | Sign in | Guide |
|-------------|-----------------------|---------|-------|
| Google Calendar | A Desktop app OAuth client in Google Cloud (JSON file) | `muster auth google <account> --client-json <file>` | [calendar-sync.md](calendar-sync.md#1-create-your-own-oauth-client-one-time-5-minutes) |
| ICS calendars | None (a URL) | none | [calendar-sync.md](calendar-sync.md#6-ics-subscriptions-read-only) |
| GitHub | `gh` sign-in, or a personal access token | `muster auth github [account]` | [integrations.md](integrations.md#github) |
| Linear | Personal API key | `muster auth linear <account>` | [integrations.md](integrations.md#set-up-linear) |
| Jira Cloud | Scoped or classic API token, or your own OAuth app | `muster auth jira <account>` | [integrations.md](integrations.md#set-up-jira) |

A minimal example with one account of each:

```toml
[integrations.google.accounts.personal]
default_workspace = "personal"

[integrations.ics.accounts.holidays]
url = "https://example.com/holidays.ics"
blocks_planner = false

[integrations.github.accounts.default]
default_workspace = "personal"

[integrations.linear.accounts.work]
default_workspace = "acme"

[integrations.atlassian.accounts.work]
site = "acme"                 # acme.atlassian.net
email = "you@example.com"
default_workspace = "acme"
```

```sh
muster auth google personal --client-json ~/Downloads/client_secret_example.json
muster auth github
muster auth linear work
muster auth jira work
muster auth status            # every account: credential present?
muster sync                   # first pull of every account
muster sync --status          # per-account health, outbox and conflicts
```

New items from GitHub, Linear and Jira arrive in the **Inbox** (`3`) for triage, unless a rule
sets `auto_accept = true`. Nothing is written back to a provider until you set
`push_status = true` on the account. The engine is described in [sync.md](sync.md).

A workspace named in `default_workspace` or a rule must exist in Muster. Create it in
Settings before the first sync, especially when its AI must stay off: otherwise its items land
in `personal`.

## 6. AI (optional)

Without a key, every AI feature falls back to a local template and nothing leaves your Mac.
To turn AI on, store one provider key:

```sh
muster auth ai anthropic      # or openai, gemini, xai, deepseek, openrouter
muster auth ai                # shows which provider each feature uses
```

Or use a local model with Ollama and no key. [ai.md](ai.md) covers where to get keys,
routing, the privacy guard, consent and the monthly token budget.

## 7. Background daemon and notifications

The TUI runs sync, reminders and feed refresh while it is open. To keep them running after
you close it, install the daemon as a login agent:

```sh
muster daemon install         # starts now and at every login
muster daemon status
```

Reminders and other notifications are on by default (`[notifications]`). macOS lists them
under the **Finder** app: if none appear, allow notifications for Finder in System Settings →
Notifications. See [daemon.md](daemon.md) and
[focus-time-notifications.md](focus-time-notifications.md).

## 8. Shell alias and completions

If you skipped step 3 of the wizard, or installed with Homebrew:

```sh
muster completions zsh --install    # or bash / fish
```

This adds completions and, only when `mr` is free, `alias mr=muster` in a marked block of your
shell rc. Details: [cli.md](cli.md#the-mr-alias).

## 9. Check your setup

```sh
muster doctor
```

`doctor` checks the config files, the database, the shell setup, every credential (present or
missing, never the value), AI routing, the daemon and the logs. It changes nothing. When
something is wrong, see [troubleshooting.md](troubleshooting.md).

## Update

- Homebrew: `brew upgrade muster`
- Install script: run it again (`--version X.Y.Z` pins a release)
- Source: run the `cargo install` command again with `--force`

An update replaces the program, not what is running. Restart that, or the old version goes on with
its background jobs, such as emptying the Trash:

1. Close every open Muster window.
2. If you run the daemon: `muster daemon stop`, then `muster daemon install` (or
   `muster daemon start`, if you start it by hand).
3. Open Muster again. The database migrates itself on that start.

`muster daemon status` and `muster doctor` warn while the daemon has another version than the
program. They cannot see an old window. If they say that this program is older, you have a second,
older installation: `which -a muster` lists every copy on your PATH, and `muster` runs the first one.
Update that one, and do not restart the daemon with it.

## Uninstall

1. Stop the daemon and remove its login agents: `muster daemon stop`, then
   `muster daemon uninstall`.
2. Remove the binary:
   - Homebrew: `brew uninstall muster`
   - Install script: delete `~/.local/bin/muster`, `~/.local/share/man/man1/muster.1`,
     `~/.local/share/man/man5/muster-keys.5`, `~/.local/share/zsh/site-functions/_muster`,
     `~/.local/share/bash-completion/completions/muster` and
     `~/.local/share/fish/vendor_completions.d/muster.fish` (or the same paths under your
     `--prefix`).
   - Source: `cargo uninstall muster-cli`
3. Remove the shell block between `# >>> muster shell setup >>>` and
   `# <<< muster shell setup <<<` from your shell rc file, if you added it.
4. Delete the Keychain items: in Keychain Access, search for `muster` and delete the items
   whose service is `muster`, or use `security delete-generic-password -s muster -a <key>`
   for each key that `muster auth status` and `muster auth ai` list.
5. Revoke the tokens at each provider ([secrets.md](secrets.md#revoke-access-at-the-provider)).
6. Delete your data and settings, if you do not want to keep them:

   ```sh
   rm -rf ~/.config/muster ~/.local/share/muster ~/.local/state/muster
   ```

   Use the `$XDG_*` directories instead if you set them.
