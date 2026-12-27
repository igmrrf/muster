# Configuration reference

Muster reads four TOML files and one SQLite database. Every key is optional: a key you leave out
uses the built-in default listed here. `muster doctor` checks all four files; an invalid file
names the bad key and line.

## Files and directories

| Path | Purpose | Reference |
|------|---------|-----------|
| `~/.config/muster/config.toml` | Appearance, workspaces, focus, notifications, planner, sync, integrations, AI | this page |
| `~/.config/muster/home.toml` | Home dashboard pages and widgets | [home-widgets.md](home-widgets.md) |
| `~/.config/muster/keys.toml` | Keybinding overrides | [keymaps.md](keymaps.md#customizing-keystoml), `man 5 muster-keys` |
| `~/.config/muster/feeds.toml` | Feed sources, interests, mutes and refresh intervals | [feeds.md](feeds.md) |
| `~/.config/muster/themes/<name>.toml` | Custom colour themes (optional) | [Custom themes](#custom-themes) |
| `~/.local/share/muster/muster.db` | Your data (SQLite, WAL mode) | |
| `~/.local/share/muster/exports/` | CSV exports of the weekly time report | [focus-time-notifications.md](focus-time-notifications.md) |
| `~/.local/state/muster/logs/` | Daily log files (`muster.log.<date>`), daemon and TUI stderr logs | [troubleshooting.md](troubleshooting.md) |
| `~/.local/state/muster/` | Locks (`daemon.lock`, `scheduler.lock`) and the daemon socket `muster.sock` | [daemon.md](daemon.md) |

Muster follows `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` when they are set (on
macOS too), so `config.toml` is really `$XDG_CONFIG_HOME/muster/config.toml`. `muster doctor`
prints the three directories it resolved.

The first run (`muster`, `muster init` or any subcommand) writes a short commented
`config.toml`, plus `feeds.toml` and `home.toml`. `keys.toml` is never created for you. To
start again from defaults, run `muster init --force`: it copies each file to `*.bak` first.

**Secrets never go in these files.** Tokens and API keys live in the macOS Keychain (see
[secrets.md](secrets.md)). An integration account table that contains `token`, `api_key`,
`apikey`, `password`, `secret`, `client_secret`, `access_token` or any key ending in `_token`
is rejected, and the error names the Keychain item to use instead.

`config.toml` may still hold one kind of secret: a private ICS link (`url`). Keep the file
private with `chmod 600 ~/.config/muster/config.toml`.

## When changes apply

- CLI commands read the files each time they run.
- The TUI reads them at start. Settings (`,`) writes `[ui]`, `[workspaces.*]`,
  `ai.monthly_token_budget` and `ai.always_preview` for you and applies them at once; comments
  in the file are kept.
- `muster daemon` reads them at start. Restart it after an edit (`muster daemon stop`, then
  `muster daemon start`, or `launchctl kickstart -k gui/$(id -u)/dev.muster.daemon` under
  launchd).
- `muster mcp` reads them at start. Restart the server (reconnect it in the agent's client) after
  editing `[mcp]`.
- Integration account settings (for example `push_status`) are copied into SQLite before every
  CLI write command and when a TUI starts.

## `config.toml`

### `[ui]`

| Key | Default | Values |
|-----|---------|--------|
| `preset` | `"rail"` | `rail` (calm left rail), `bento` (card grid), `cockpit` (dense grid) |
| `theme` | `"dusk"` | `dusk`, `light`, `terminal`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `gruvbox`, `rose-pine`, `nord`, or the name of a [custom theme](#custom-themes). An unknown name falls back to `dusk`. |
| `icons` | `"nerd"` | `nerd` (needs a Nerd Font), `unicode`, `ascii` |
| `animations` | `true` | Short (200 ms or less) transitions. The `NO_MOTION` environment variable also turns them off. |
| `no_color` | `false` | `true` turns colour off, like `NO_COLOR` or `--no-color`. |
| `images` | `true` | Inline article images in the Feeds reader on Kitty, Sixel or iTerm2 terminals. |

### Custom themes

Put a file at `~/.config/muster/themes/<name>.toml` and set `theme = "<name>"`. Every key is an
optional colour (`"#rrggbb"`); a key you leave out keeps the `dusk` value:

```toml
# ~/.config/muster/themes/paper.toml
bg = "#fbfaf7"
surface = "#f1efe9"
border = "#d8d4c8"
border_focus = "#5b6ee1"
text = "#2b2a27"
text_muted = "#7a776e"
accent = "#5b6ee1"
danger = "#c0392b"
warn = "#b7791f"
ok = "#2f855a"
info = "#2b6cb0"
external = "#7b5ea7"   # accent for items mirrored from GitHub, Linear and Jira
```

### `[launch]`

| Key | Default | Meaning |
|-----|---------|---------|
| `terminal_app` | unset | App that `muster launch` opens (`Ghostty`, `WezTerm`, `Alacritty`, `iTerm`, `Terminal`). Unset: `$TERM_PROGRAM`, then Terminal. |
| `terminal_args` | `[]` | Replaces the built-in arguments for that app. |
| `autostart_tui` | `false` | `muster daemon install` also installs a login agent that runs `muster launch`. |

### `[workspaces.<slug>]`

Workspaces live in SQLite. Muster writes a `[workspaces.<slug>]` table for each one, so the
file shows what is set, and Settings → Workspaces keeps the table up to date when you change a
workspace there. You can also edit the privacy keys by hand:

- `kind`, `ai` and `ai_provider` edited by hand apply to an existing workspace the next time
  Muster loads `config.toml`: at the start of every `muster` command, when the TUI starts, and
  in a running daemon before it prepares a background AI run. The change is written to SQLite
  as a normal, audited change, and cached AI summaries that included the workspace are dropped
  when its effective `ai` or `ai_provider` changes. When the file and the database already
  agree, nothing is written.
- An open TUI checks the file every 2 seconds and applies a hand edit the same way. Until it
  has, it does not send an AI request or save a Settings → Workspaces edit: it shows "Not
  sent" or "workspace not changed" instead, and you run the action again once the edit is
  applied. A request prepared before the edit is never sent. The TUI's own writes to the file
  never put older values over a hand edit: when it finds an edit it has not applied yet, it
  applies the edit first and writes the file after that.
- `ai = false` is always stored on the workspace itself, even when it is already off through
  its kind or its parent. So turning the parent on later, or changing the kind, keeps it off.
  An `ai_provider` is stored on the workspace itself too, even when its parent has the same pin.
- `ai_provider` is read only from this file: removing the key from an existing table clears the
  pin. Removing `ai` or `kind` leaves the current value in place.
- The table key matches the workspace slug without regard to case (`[workspaces.Acme]` is the
  table of `acme`). Keep one table per workspace. If two tables differ only in case
  (`[workspaces.Acme]` and `[workspaces.ACME]`), Muster keeps AI off for that workspace,
  whatever the tables say. It applies `kind` and `ai_provider` only when both tables agree,
  and warns until you merge them. Settings writes into the table that matches the slug exactly,
  or, if neither does, the first one in byte order (`ACME` before `Acme`). A new workspace is
  not created from such tables.
- A value Muster cannot use, such as an unknown `kind` or an empty `ai_provider`, is not
  applied. The command prints a `warning:` line on stderr (the TUI shows a toast), and the
  workspace keeps its current value. A `config.toml` that does not parse changes nothing: a
  command reports the error and stops, an open TUI sends no AI request and saves no workspace
  edit, and a running daemon prepares no background AI run until the file parses again.
- `parent`, `work_hours` and `color` are not read back for an existing workspace. Change them
  in Settings → Workspaces (`,`, `l` until the Workspaces tab, `enter`).
- A new workspace takes the hand-written table under its slug, so write the table first if you
  want to choose its values. Settings → Workspaces (`a`), `muster add "... @slug" --create` and
  the Quick-add create prompt all read the hand-written `kind`, `ai`, `ai_provider`, `parent`,
  Monday-to-Friday `work_hours` and `color` and leave the table as written. Without a table
  the new workspace is a top-level `company` workspace with AI off, and its table is added to
  the file. A value it cannot store (an unknown kind, a per-day `work_hours`, a `parent` that is
  not a top-level workspace) makes Settings use the next free slug (`<slug>-2`); `muster add
  --create` and Quick-add refuse to create the workspace and name the table instead.

A table alone does **not** create a workspace: an integration or rule that names a missing
workspace files its items under `personal`, and `muster doctor` warns about it.

| Key | Default | Meaning |
|-----|---------|---------|
| `kind` | `company` | `personal`, `company`, `product` or `client`. A new workspace without this key is a `company` workspace. |
| `ai` | by kind | May AI features see this workspace? Default `true` for `personal` and `product`, `false` for `company` and `client`. A child workspace inherits its parent's value. |
| `ai_provider` | unset | Pin this workspace's data to one AI provider id (for example `"ollama"`). A call through any other provider excludes the workspace, and shows its calendar blocks only as `Busy`. A child workspace inherits its parent's pin. |
| `color` | unset | Accent colour name or `"#rrggbb"` |
| `parent` | unset | Parent slug. Workspaces nest one level deep. |
| `work_hours` | by kind | `"09:00-17:30"` (Monday to Friday). The parser also reads a per-day form, `"mon 09:00-12:00 13:00-17:00, sat 10:00-14:00"`, but Settings cannot create a workspace with it (see above). Default for `company`, `product` and `client`: Monday to Friday 09:00–18:00. Default for `personal`: Monday to Friday 18:30–21:30, Saturday and Sunday 09:00–17:00. A child inherits its parent's hours. |

Example tables (written before the workspaces are created, or edited later):

```toml
[workspaces.acme]
kind = "company"
ai = false            # nothing from @acme is ever sent to an AI provider

[workspaces.client-q]
kind = "client"
ai = true
ai_provider = "ollama" # @client-q data only ever goes to the local Ollama provider

[workspaces.side-project]
kind = "product"
ai = true
work_hours = "10:00-16:00"
color = "#7aa2f7"
```

### `[focus]`

| Key | Default | Meaning |
|-----|---------|---------|
| `work_min` | `25` | Work session length (1–1440) |
| `short_break_min` | `5` | Short break |
| `long_break_min` | `15` | Long break |
| `long_break_every` | `4` | Work sessions before a long break |
| `extend_min` | `5` | Minutes that `+` adds |
| `dnd_on_shortcut` | unset | macOS Shortcut run when a work session starts |
| `dnd_off_shortcut` | unset | macOS Shortcut run when a work session ends |
| `shortcuts_command` | `"shortcuts"` | Program run as `<program> run <name>` |

See [focus-time-notifications.md](focus-time-notifications.md).

### `[notifications]`

| Key | Default | Meaning |
|-----|---------|---------|
| `enabled` | `true` | Master switch for reminders and desktop notifications |
| `backend` | `"desktop"` | `desktop` (Notification Center) or `log` (write to the Muster log only) |
| `default_lead_min` | `10` | Reminder before a timed due date or a time block |
| `date_only_hour` | `9` | Local hour (0–23) of the reminder for a date-only due |
| `event_lead_min` | `5` | Reminder before a calendar event |
| `focus_end` | `true` | Notify when a focus session reaches its planned end |
| `daily_brief` | `true` | Notify when the background Daily Brief is ready |
| `missed_grace_min` | `2` | Older reminders count as missed and are coalesced |
| `max_lookback_hours` | `24` | Reminders older than this are dropped (at least 1) |

### `[planner]`

| Key | Default | Meaning |
|-----|---------|---------|
| `default_estimate_min` | `30` | Estimate assumed for tasks without one |
| `event_buffer_min` | `10` | Padding around busy calendar events (at most 240) |
| `task_buffer_min` | `0` | Gap between task blocks (at most 240) |
| `min_block_min` | `25` | Shortest block for a normal task |
| `quick_win_min` | `15` | Shortest block for a quick win (1 to `min_block_min`) |
| `grid_min` | `5` | Start-time grid (1–60) |
| `lookahead_days` | `3` | Days past the horizon whose due tasks are still candidates |
| `energy_high` | `"08:00-12:00"` | Preferred band for high-energy tasks |
| `energy_medium` | `"12:00-15:30"` | Medium-energy band |
| `energy_low` | `"15:30-22:00"` | Low-energy band |

See [planner.md](planner.md).

### `[board]`

| Key | Default | Meaning |
|-----|---------|---------|
| `wip_limits` | `{ in_progress = 3 }` | Per-status limits for the Board layout. `0` turns a limit off. |

```toml
[board.wip_limits]
in_progress = 3
next = 8
```

### `[urgency]`

Coefficients of the urgency score that orders task lists and `muster ls`.

| Key | Default | | Key | Default |
|-----|---------|-|-----|---------|
| `priority` | `6.0` | | `is_blocking` | `5.0` |
| `due_proximity` | `12.0` | | `is_blocked` | `-5.0` |
| `is_next` | `4.0` | | `is_waiting` | `-3.0` |
| `is_scheduled_today` | `3.0` | | `external_assigned` | `1.5` |
| `age` | `2.0` | | `tag_coefficients` | `{}` |
| `has_estimate` | `1.0` | | | |

```toml
[urgency.tag_coefficients]
urgent = 4.0
someday = -2.0
```

`i` on a task shows its urgency breakdown.

### `[shell_shortcuts]`

`!1` to `!9` on a selected task run a command with `sh -c`. The command gets `MR_TASK_ID`
(the short task id) and `MR_TASK_URL` (the linked GitHub, Linear or Jira URL, or empty).

```toml
[shell_shortcuts]
"1" = "open \"$MR_TASK_URL\""
"2" = "echo \"muster done $MR_TASK_ID\" | pbcopy"
```

### `[daemon]`

| Key | Default | Meaning |
|-----|---------|---------|
| `sync_minutes` | `15` | Integration pull cadence under `muster daemon` |
| `tui_sync_minutes` | `5` | Pull cadence in the TUI that holds the scheduler |
| `reminder_poll_secs` | `30` | Reminder check interval |
| `feed_check_minutes` | `5` | How often the daemon looks for due feed sources |
| `keep_alive` | `true` | launchd restarts the daemon after a crash |

All four cadences must be greater than 0. See [daemon.md](daemon.md).

### `[mcp]`

What `muster mcp` (the MCP server for AI agents) exposes. The section is optional.

| Key | Default | Meaning |
|-----|---------|---------|
| `read_only` | `true` | `false` adds the write tools (create / update / complete tasks, timers, time entries) |
| `allowed_workspaces` | `[]` | When not empty, exactly these workspaces and their children are exposed, whatever their AI setting |
| `excluded_workspaces` | `[]` | Never exposed, with their children; wins over `allowed_workspaces` and over the default |

With both lists empty, only workspaces whose AI setting is on are exposed. Unlike other sections,
an unknown key in `[mcp]` is an error, so a misspelt list name cannot expose a workspace. See
[mcp.md](mcp.md).

### `[sync]`

| Key | Default | Meaning |
|-----|---------|---------|
| `full_reconcile_hours` | `6` | Full reconcile cadence (greater than 0) |
| `debounce_secs` | `2` | Wait after a local change before pushing it (`0` is allowed) |

### `[integrations.<provider>]`

Providers: `google`, `ics`, `github`, `linear` and `atlassian` (Jira). Each provider table can
override the pull cadence, and holds any number of accounts:

| Key | Default | Meaning |
|-----|---------|---------|
| `sync_minutes` | Google `10`, ICS `60`, others `[daemon] sync_minutes` | Pull cadence under the daemon |
| `tui_sync_minutes` | Google `2`, ICS `60`, others `[daemon] tui_sync_minutes` | Pull cadence in the TUI |
| `full_reconcile_hours` | Google and ICS `24`, others `[sync] full_reconcile_hours` | Full reconcile cadence |

#### Keys every account accepts

`[integrations.<provider>.accounts.<id>]`. The `<id>` uses lowercase letters, digits, `_` and
`-`. It becomes part of the Keychain item name (`<provider>_<id>_token`).

| Key | Default | Meaning |
|-----|---------|---------|
| `enabled` | `true` | `false` keeps the table but stops syncing it |
| `label` | the id | Name shown in Settings → Sync |
| `default_workspace` | `personal` | Workspace for items no rule matches. It must exist in Muster. |
| `push_status` | `false` | Send local status changes back to the provider |
| `push_worklogs` | `false` | Jira only: send timer entries as worklogs |
| `mark_notifications_read` | `false` | GitHub only: mark notifications read when a pushed status closes the item |
| `base_url` | provider default | GitHub Enterprise Server API base. For the other providers it only works in development builds. |
| `rules` | `[]` | Ordered routing rules (below) |

Routing rules: the first match wins.

```toml
[[integrations.github.accounts.work.rules]]
match = "acme/*"        # GitHub: owner/repo glob; Linear: team key (ENG); Jira: site/PROJECT
workspace = "acme"      # default: the account's default_workspace
project = "web"         # optional project slug in that workspace
category = "Reviews"    # optional category
auto_accept = false     # true: skip the Inbox and enter at the mapped status
```

`*` matches any run of characters, and matching ignores case.

#### Provider-specific keys

| Provider | Keys | Guide |
|----------|------|-------|
| `google` | `client_json`, `target_calendar` (`muster`), `transparency` (`opaque`), `visibility` (`default`), `done_prefix` (`true`), `include_description` (`false`), `workspace_calendars`, `calendars.<id>.{enabled,visible,blocks_planner}` | [calendar-sync.md](calendar-sync.md) |
| `ics` | `url` (required), `label`, `default_workspace`, `poll_minutes` (`60`), `visible` (`true`), `blocks_planner` (`true`) | [calendar-sync.md](calendar-sync.md#6-ics-subscriptions-read-only) |
| `github` | `include_mentions_as_tasks` (`false`), `pulse_repos`, `graphql_url` | [integrations.md](integrations.md#github) |
| `linear` | `status_map.<TEAM>."State name"` | [integrations.md](integrations.md#linear) |
| `atlassian` | `auth_mode` (`scoped_api_token`), `site`, `email`, `sites`, `cloud_id`, `jql`, `widget_jql`, `callback_url` (`http://127.0.0.1:8742/callback`), `sprint` (`true`), `status_map` | [integrations.md](integrations.md#jira) |

Google, ICS, Linear and Jira reject unknown keys in their account tables, so a typo fails
loudly.

### `[ai]`

| Key | Default | Meaning |
|-----|---------|---------|
| `enabled` | `true` | Master switch. AI still does nothing until a provider has a key. |
| `provider` | `"auto"` | `auto`, a preset (`anthropic`, `openai`, `gemini`, `xai`, `deepseek`, `openrouter`, `ollama`) or a custom id |
| `model` | unset | Global model override |
| `monthly_token_budget` | `5000000` | Weighted cloud tokens per calendar month |
| `cache_read_weight` | `0.1` | Weight of cache-read tokens in the budget (0.0–1.0) |
| `brief_on_launch` | `false` | Generate the Daily Brief in the background once a day |
| `digest_auto` | `false` | Generate the Feed digest in the background |
| `always_preview` | `false` | Show every request before it is sent |

Sub-tables:

- `[ai.providers.<id>]`: `kind`, `base_url`, `auth` (`api_key` or `none`), `api_key_env`,
  `default_model`, `count_toward_budget`, `structured_outputs`, `supports_reasoning_effort`.
- `[ai.features.<name>]` for `parse`, `brief`, `summary`, `weekly`, `plan`, `breakdown`,
  `digest` and `ask`: `enabled`, `effort` (`low`, `medium`, `high`), `provider`, `model`.
- `[ai.prices."<model>"]`: `input_per_mtok`, `output_per_mtok`, `cache_read_per_mtok`.

See [ai.md](ai.md).

## Environment variables

| Variable | Effect |
|----------|--------|
| `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` | Move the config, data and state directories |
| `NO_COLOR` | Turn colour off |
| `COLORTERM`, `TERM` | Colour depth detection (see [cli.md](cli.md#terminals)) |
| `NO_MOTION` | Turn animations off |
| `VISUAL`, `EDITOR` | Editor for `muster edit` and `E` in the TUI |
| `TZ` | Time zone for day boundaries |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, `OPENROUTER_API_KEY` | AI keys. Each one wins over the Keychain item for its provider. |
| `MUSTER_COPY_COMMAND` | Clipboard command for `muster summary --copy` |
| `MUSTER_URL_OPENER` | Command that opens links instead of macOS `open` |
| `MUSTER_WEATHER_URL` | Open-Meteo base URL for the weather widget (a self-hosted instance) |
| `RUST_LOG` | Log level, for example `RUST_LOG=debug` (default `info`) |
| `MUSTER_LAUNCH_AGENTS_DIR`, `MUSTER_LAUNCHCTL` | Redirect `muster daemon install` (for testing) |

[cli.md](cli.md#environment) lists the variables that only development builds read.

## A complete example

```toml
[ui]
preset = "rail"
theme = "tokyo-night"
icons = "nerd"

[workspaces.personal]
kind = "personal"
ai = true

# `personal` exists from the first run. Write the acme table, then create @acme in Settings.
[workspaces.acme]
kind = "company"
ai = false
work_hours = "09:00-17:30"

[notifications]
default_lead_min = 15

[focus]
work_min = 50
short_break_min = 10

[integrations.google.accounts.personal]
default_workspace = "personal"

[integrations.google.accounts.work]
default_workspace = "acme"

[integrations.github.accounts.default]
default_workspace = "personal"

[[integrations.github.accounts.default.rules]]
match = "acme/*"
workspace = "acme"

[integrations.atlassian.accounts.work]
site = "acme"
email = "you@example.com"
default_workspace = "acme"

[ai]
provider = "auto"
monthly_token_budget = 2_000_000
```

Then store the credentials (see [getting-started.md](getting-started.md#5-connect-integrations)):

```sh
muster auth google personal --client-json ~/Downloads/client_secret_personal.json
muster auth google work --client-json ~/Downloads/client_secret_work.json
muster auth github
muster auth jira work
muster auth ai anthropic
```
