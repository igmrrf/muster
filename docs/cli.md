# Muster CLI

`muster` (aliased as `mr` when you opt in) is one binary: with no arguments it opens the TUI, and its
subcommands are local, scriptable commands. Every local command opens SQLite
(`$XDG_DATA_HOME/muster/muster.db`) directly on the main thread. No async runtime starts and no
network calls are made, so the commands are fast enough for shell prompts and status bars. The one
exception is `muster feed refresh`, which fetches feeds over the network (see `docs/feeds.md`).

Generated references: `muster(1)` (`docs/man/muster.1`), `muster-keys(5)`, and the shell completions
in `docs/completions/` are regenerated with `cargo xtask man && cargo xtask completions`.

## Install

Release builds are macOS only (`aarch64-apple-darwin` and `x86_64-apple-darwin`). Every channel
installs the single `muster` binary, `muster(1)`, `muster-keys(5)` and the zsh, bash and fish
completions; none installs an `mr` binary.

| Channel | Command |
|---------|---------|
| Homebrew tap | `brew install igmrrf/taps/muster` |
| Install script | `curl -fsSL https://raw.githubusercontent.com/igmrrf/muster/main/install.sh \| sh` |
| GitHub release | `muster-<version>-<target>.tar.gz` plus its `.sha256` file |
| Source | `cargo install --locked --git https://github.com/igmrrf/muster muster-cli` |

`install.sh` picks the tarball for this Mac, verifies its SHA-256 checksum (a mismatch installs
nothing), and installs under `~/.local` (`--prefix DIR` changes that; `sudo` is never used). It
then runs `muster completions <shell> --install` for your `$SHELL`, which follows the `mr` rules
below; `--no-shell` (or `MUSTER_NO_SHELL=1`) skips that step. `--version X.Y.Z` (or
`MUSTER_VERSION`) pins a release. Re-running it replaces the files and leaves the rc block as is.

Tarball layout: `bin/muster`, `share/man/man1/muster.1`, `share/man/man5/muster-keys.5`,
`share/zsh/site-functions/_muster`, `share/bash-completion/completions/muster`,
`share/fish/vendor_completions.d/muster.fish`, `README.md` and the licence files, under one
`muster-<version>-<target>/` directory. The binary is stripped and ad-hoc signed (not notarized).

## First run

| You run | What happens |
|---------|--------------|
| `muster` with no `config.toml` **and** no `muster.db` (interactive terminal) | The 4-step setup wizard runs (Appearance with live preview, Workspaces, Shell & optional setup, First task), then Home opens. |
| `muster` when `config.toml` already exists (e.g. dotfiles) | No wizard. Missing `muster.db` / `feeds.toml` / `home.toml` are created silently, then the TUI opens. |
| Any subcommand (`muster add`, `muster ls`, ...) before setup | Never blocks. It silently creates `muster.db` (with the `Personal` workspace) and default `config.toml`, `feeds.toml` and `home.toml`. It never edits shell rc files or installs `launchd` jobs. |
| Any subcommand after `config.toml` was edited by hand | Before it runs, hand-edited `kind`, `ai` and `ai_provider` keys in `[workspaces.<slug>]` are applied to the existing workspaces (see [configuration.md](configuration.md#workspacesslug)). A value that cannot be applied, such as an unknown `kind`, prints a `warning:` line on stderr and is ignored; the command still runs. |
| `muster init` (interactive) | The same wizard. Re-runs are idempotent. |
| `muster init --defaults`, or `muster init` without a TTY | Headless: writes missing files, prints a summary and copy-paste alias directives, exits `0`. |

`muster init` never drops or overwrites `muster.db` and only creates missing files. `--force` first
copies each existing `config.toml` / `feeds.toml` / `home.toml` to `*.bak`, then rewrites it. The
summary lists those files as `rewrote` (`rewritten` in `--json`), and new files as `created`. A
forced `config.toml` keeps every `[workspaces.<slug>]` table of the old file: keys that the setup
choices do not set, such as `parent`, `work_hours` and `ai_provider`, survive with their comments,
and so do tables for child workspaces. A headless `--force` (`--defaults`, or no TTY) chooses
nothing, so it also keeps the values already set for keys it would seed, such as a hand-set
`ai = false` and its comment; defaults only fill keys and tables the old file lacks. In the wizard,
the values you choose replace the old ones. `--no-shell` skips all shell setup.

In the wizard, `Esc` on any step saves safe defaults plus the choices made so far. It never touches
your shell rc or `launchd`. The daemon checkbox only records your opt-in; nothing is installed until
you run `muster daemon install` (see [daemon.md](daemon.md)).

The wizard's first task (step 4) follows the quick-add rules for unknown names, and its preview
shows exactly what `Enter` will save:

- A new `+project` is created in the workspace the task is filed under. The preview labels it
  `(new)` before you press `Enter`. New `#tags` are created too.
- An unknown `@workspace` is never created. Workspaces are added on step 2, which sets their kind
  and AI privacy. The task is filed under `@personal`, and the preview warns and suggests the
  closest match.
- An unknown `^category` is never created. The task is saved without a category, and the preview
  warns and suggests the closest match.
- Either way, onboarding still completes. The summary of an interactive `muster init` lists what
  was left out.

On an interactive `muster init` re-run against an existing `muster.db`, the untouched starter task
is not created again. The summary says `starter skipped`. `Enter` on step 4 finishes setup and
prints the summary; it does not open Home.

### The `mr` alias

Muster installs only the `muster` binary. `mr` is an optional alias, and Muster never overrides an
existing one:

- The wizard, `install.sh` and `muster completions <shell> --install` check `PATH` for an `mr` executable
  (`myrepos`, for example) and your rc file (`$ZDOTDIR/.zshrc` or `~/.zshrc`, `~/.bashrc`, or
  `$XDG_CONFIG_HOME/fish/config.fish`) for an existing `mr` alias or shell function (`mr() {`,
  `function mr`). They also read common sourced files without running your shell: `.zshenv` and
  `.zsh_aliases` (zsh), `~/.bash_aliases` and `~/.bash_profile` (bash), `~/.aliases`, and fish's
  `functions/mr.fish` and `conf.d/*.fish`. Definitions in other sourced files are not detected.
  Options before the name (`alias -g mr=…`), several aliases on one `alias` line, and a
  definition after another command on the same line (`true; mr() { … }`) are detected.
- If `mr` is free, the wizard shows the exact lines and adds them only after you explicitly toggle
  the confirmation. The lines go in a marked block, written once:

  ```sh
  # >>> muster shell setup >>>
  alias mr=muster
  command -v muster >/dev/null && source <(muster completions zsh)
  (( $+functions[compdef] )) && compdef mr=muster
  # <<< muster shell setup <<<
  ```

- If `mr` is taken, Muster leaves it alone and prints copy-paste directives instead (for example,
  `alias mst=muster`). `completions --install` still wires completions for `muster`.

## Commands

| Command | Purpose |
|---------|---------|
| `muster` | Launch the TUI (first-run wizard when nothing is set up). |
| `muster add "<text>" [--create] [--preview] [--ai]` | Capture a task with quick-add syntax and print `Added #<id> <title>`. If `+project`, `@workspace` or `^category` is unknown, it fails with exit `1` and suggests the closest match, unless you pass `--create`. A workspace created by `--create` takes the hand-written `[workspaces.<slug>]` table in `config.toml` (`kind`, `ai`, `ai_provider`, `parent`, `work_hours`, `color`); without one it is a top-level `company` workspace with AI off, and its table is added to `config.toml`. A table Muster cannot apply (for example an unknown `kind`) exits `1` and creates nothing. Unknown `#tags` are created automatically. Quick-add parser warnings (a repeated token, an `every:` phrase that did not parse, an unknown `dep:` task, a time block moved out of a DST gap) are printed as `warning:` lines after `Added …`, and as a `warnings` array in `--json`; the task is still saved. `--preview` shows the parsed fields without saving. `--ai [--provider ID] [--model ID]` parses natural language with AI (feature `parse`; see `docs/ai.md`): the reply is rewritten as quick-add syntax, printed (`Parsed with AI (...)`) and saved through the same path, so `--create` rules still apply; `--json` adds an `ai` object (`provider`, `model`, `quick_add`, `pill`). A target `@workspace` with `ai = false`, pinned to another provider, or not yet created exits `1` before anything is sent; a reply naming a workspace or project that was not offered to the model is ignored (the task stays in the checked target); so does a missing consent (confirm it once in the TUI). `--ai --preview` prints the exact redacted request and sends nothing. |
| `muster ls [query]` | List tasks by urgency. Uses the §6.5 query language (see `docs/queries.md`). Without a `status:` term, only open tasks are listed. |
| `muster today` | One status-bar line, e.g. `Today Thu 17 Dec: 1 overdue · 2 due · 1 event · next #4 Write spec !3 (due today)`. `--json` returns the full buckets (`overdue`, `due_today`, `scheduled`, `events`, `next`). |
| `muster next` | One line for the highest-urgency actionable task (open, not waiting / someday / deferred / blocked), or `No next task`. |
| `muster done <id>...` | Complete tasks (`12`, `#12` or a ULID). Every id is validated first: one unknown id exits `2` and changes nothing. Completing a recurring instance creates the next one. |
| `muster start <id>` | Set the task in progress and start its timer. Any other running timer stops automatically. |
| `muster stop` | Stop the running timer. With no timer running, it reports `stopped: false` and exits `0`. |
| `muster edit <id>` | Open the task in `$VISUAL` / `$EDITOR` as YAML front-matter plus a markdown description, and save your changes. A date-only due is shown as `due_at: YYYY-MM-DD` and a timed due as an RFC 3339 timestamp; a `due_at` you leave unchanged keeps its stored value. |
| `muster category [list]` | List categories (`^name`) with their open task counts, colour and icon. `--json` returns an array of `{id, name, color, icon, position, tasks}`. The 8 default categories are created once with a new database; one you rename or delete is not created again. |
| `muster category add <name> [--color <c>] [--icon <glyph>]` | Create a category. Names are unique ignoring case: an existing name in any case exits `1` (`category ^X already exists`). A leading `^` is ignored. `--color` takes `#rrggbb` or a named colour (`red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `gray`, `white`, ...); anything else exits `1`, as does an empty name or icon. `--json` returns `{"created": {...}}`. |
| `muster category rename <old> <new>` | Rename a category; its tasks keep it. An unknown `<old>` exits `1` with the closest match as a hint; a `<new>` taken by another category exits `1`. Changing only the case is allowed. |
| `muster category rm <name> [--yes]` | Delete a category. Its tasks are kept without a category, and the output says how many (`uncategorised` in `--json`). While tasks use it, `rm` exits `1` unless you pass `--yes`; an unused category is deleted straight away. Each task's change and the deletion are written to the audit log (actor `user`). There is no CLI undo: `category add` brings the name back, and the TUI `c` key re-assigns it. |
| `muster cal [--week]` | Agenda for today, or this week (Monday to Sunday): events, time-blocked tasks, scheduled tasks. |
| `muster summary [--daily\|--weekly\|--standup] [--ai\|--no-ai] [--provider <id>] [--model <id>] [--preview] [--copy]` | Daily, weekly (wins, slipped, time by workspace) or standup (Yesterday / Today / Blockers) summary. By default it uses AI when a provider is configured and falls back to the labelled template otherwise. `--ai` requires AI (exit `1` if none is configured). `--no-ai` is template only, with nothing sent. `--provider` / `--model` are one-shot overrides. `--preview` prints the exact redacted request and sends nothing. Consent is asked on a terminal; without one, nothing is sent and the template is printed. Refusal, timeout, network failure and the budget soft stop also print the template, with a note on stderr (exit `0`). On a terminal the reply streams. `--copy` writes an OSC 52 clipboard escape to stderr, or pipes the text to `$MUSTER_COPY_COMMAND` when set; it cannot be combined with `--preview` (exit `1`). See [docs/ai.md](ai.md). |
| `muster launch [--dry-run]` | Open `[launch] terminal_app` running `muster`. There are built-in arguments for Ghostty, WezTerm, Alacritty, iTerm and Terminal, and `terminal_args` replaces them. Without a configured app, Muster uses `$TERM_PROGRAM`, then Terminal. `--dry-run` prints the command instead of running it. |
| `muster completions <zsh\|bash\|fish> [--install]` | Print a completion script, or install it (conflict-aware, see above). |
| `muster mcp` | Serve Muster to an AI agent as a Model Context Protocol server on stdin/stdout. Started by the agent's client, not by hand. Read-only and limited to AI-enabled workspaces unless `[mcp]` says otherwise. stdout carries protocol messages only; `--json` has no effect. See `docs/mcp.md`. |
| `muster doctor` | Read-only health report: TOML configs, SQLite (WAL, schema version against the latest, missing migrations, `quick_check`), `mr` alias and completions, Keychain, environment keys and `gh`, `[mcp]` exposure, daemon (running / other version / stale socket, scheduler lease holder, LaunchAgent), log errors. |
| `muster init [--defaults] [--no-shell] [--force]` | Setup wizard or headless bootstrap (see above). |
| `muster feed [source] [--sort ranked\|newest] [--limit N] [--all]` | Print cached headlines with no network access. The merged view is ranked; a single source (`hn`, `lobsters`, `hn:top`, a feed name, ...) is newest first. Muted items are hidden unless you pass `--all`. An unknown source exits `2`. `--json` returns an array of items. |
| `muster feed refresh [source] [--due]` | Fetch sources now with conditional GET, at most 50 items each. Aggregators are polled at most every 5 minutes. A failing source is reported and keeps its cached items. Exits `3` only when every polled source failed. When `muster daemon` runs, the daemon does the refresh and the output says `(via daemon)`. |
| `muster feed sources` | List sources with their state, last fetch time and last error. |
| `muster feed sync-config` / `export-config [--dry-run]` | `feeds.toml` → SQLite, or SQLite → `feeds.toml`. Export keeps your comments and saves the old file as `feeds.toml.bak`. |
| `muster feed import <file.opml>` / `export [file]` | OPML import into `[[custom]]`, which then syncs; or OPML export to stdout or a file. Invalid OPML exits `1`. |
| `muster feed mute\|unmute <source\|domain\|keyword> <value>` | Add or remove a mute rule in SQLite. Save it with `feed export-config`. Unmuting a rule that does not exist exits `2`. |
| `muster plan [--day DATE \| --week] [--apply] [--ai]` | Run the deterministic planner (see `docs/planner.md`) and print the proposal: a table of blocks (time, task, estimate, workspace, flags such as `off-peak` or `⚠ past due`), the **Unplaced** list with reasons, and focus-cap usage. Default is today from the next 5-minute mark; `--day` takes `YYYY-MM-DD`, `today` or `tomorrow`; `--week` plans the current Monday–Sunday week day by day. `--apply` writes every block in one audited batch. With no candidates it prints `Nothing to plan` and exits `0`. An invalid or past date exits `1`. `--json` returns `mode`, `span`, `blocks` and `unplaced` (each with `id`, `ulid`, `title`, `workspace`; blocks add `start`/`end`, `start_local`/`end_local`, `duration_min` and flags; unplaced add `reason` and `reason_code`), `load`, `applied`, `written`, `outbox_enqueued` and `undo_batch_id`. `--ai [--provider ID] [--model ID] [--preview]` re-rolls the proposal with AI (feature `plan`, 90 s timeout): `ai = false` and other-provider workspaces are sent only as opaque `Busy` intervals, and the reply must pass the planner invariants. On success the AI schedule is printed (and written with `--apply`), `ai.status = "revised"` with its `rationale`; on any failure (network, refusal, schema, invariant) the deterministic proposal is printed, nothing is applied even with `--apply`, `ai.status = "fallback"` with a `reason`, exit `0`. `--ai --preview` prints the request and sends nothing. |
| `muster daemon [status]` | Show whether the background daemon runs: pid, uptime, socket, scheduler lease holder, subscribers, jobs, LaunchAgent, and a warning when the daemon has another version than the program, with what to do for an older and for a newer daemon. When it is not running, shows the lease holder (for example `tui pid 4242`) and any stale socket. Exits `0` either way. |
| `muster daemon start [--launchd]` | Run the daemon in the foreground until `SIGTERM` / `SIGINT` or `muster daemon stop`. A second `start` exits `1` ("already running"). `--launchd` is what the LaunchAgent runs: "already running" and permanent startup errors (invalid config, socket path too long) are logged and exit `0`, so launchd does not respawn the agent in a loop. See [daemon.md](daemon.md). |
| `muster daemon stop` | Ask the running daemon to shut down; waits until `muster.sock` and `daemon.lock` are gone. Exits `0` (also when no daemon runs). |
| `muster daemon install [--no-load]` / `uninstall [--no-unload]` | Write (and load with `launchctl bootstrap`) the `dev.muster.daemon` LaunchAgent, plus `dev.muster.tui` when `[launch] autostart_tui = true`; or unload and delete them. |
| `muster sync [provider] [--full] [--status]` | Pull every configured account (or only `provider` / `provider/account`; `jira` is an alias of `atlassian`) and flush the outbox immediately. Delegated to `muster daemon` over IPC when it runs, otherwise run inline. `--full` forces a full reconcile (items removed or reassigned remotely are cancelled with a note). Exit `3` when an account ends rate-limited, auth expired / missing or with a network error, an op failed or a push ended in a `409` / `412` conflict (an account whose outbox another process is draining reports `busy`, exit `0`); exit `2` for an unknown provider. See [`docs/sync.md`](sync.md). |
| `muster sync --status` | Read-only health from SQLite, no network: per account the auth state, last sync, rate-limit countdown and last error; then the outbox (pending / in flight / failed ops with attempts, next retry, last error), open conflicts and the mirrored Google / ICS calendars with their `enabled` / `visible` / `blocks_planner` / read-only flags (`calendars` in `--json`). Works with or without the daemon. |
| `muster auth status` (or bare `muster auth`) | Configured accounts with the secret-store key (`<provider>_<id>_token`), whether a credential is present (never its value) and the last auth state. ICS subscriptions show `not needed`. Sign-in is per provider: `muster auth google` and `muster auth github` (below); a provider whose integration is not available yet exits `1`. |
| `muster auth google [account] [--client-json PATH]` | Sign in to Google Calendar with your own Desktop OAuth client (Personal mode; Muster ships no client id). Opens the browser with PKCE (S256) and a loopback redirect on `127.0.0.1:{random}`, checks the `state`, exchanges the code and stores the refresh token with the client id / secret in the Keychain (`google_<account>_token`); nothing secret is printed. Without `account`: the only configured Google account, else `default`. Later sign-ins reuse the stored client. Exit `1` without a client JSON or on a denied / mismatched redirect, `3` on network errors or a 5-minute timeout. See [`docs/calendar-sync.md`](calendar-sync.md). |
| `muster auth github [account]` | Sign a GitHub account in. With no account, the only configured `[integrations.github.accounts.<id>]` is used, else `default`. The default account first reuses `gh auth token --hostname <host>` (host from the account's `base_url`, default `github.com`); otherwise, or when GitHub rejects that token, it reads a personal access token from stdin (hidden on a terminal; pipe it in for scripts). The token is verified with `GET /user` and stored in the macOS Keychain as `github_<account>_token`; it is never printed. `--json` returns `account_id`, `login`, `source` (`gh` / `pat`), `key` and `configured`. A rejected or empty token exits `1` and stores nothing. See [`docs/integrations.md`](integrations.md#github). |
| `muster auth ai` | Every AI provider (seven presets plus custom `[ai.providers.<id>]`) with its credential source (`env (VAR)`, `Keychain`, `not required`, `none`) and the resolved provider / model / effort per feature. Never prints key values. |
| `muster auth ai <provider> [--no-verify]` | Reads an API key from stdin (hidden on a terminal), verifies it with the provider's model-list endpoint (no tokens spent) and stores it in the macOS Keychain as `ai_<provider>_api_key`. Exit `1` for an unknown provider, an empty key or a rejected key (`401`/`403`; nothing stored); exit `3` when verification fails on the network (nothing stored; `--no-verify` stores without checking). `auth = "none"` providers such as `ollama` need no key. See [`docs/ai.md`](ai.md). |
| `muster comment <id> <text...>` | Queue a comment on the remote item a synced task mirrors (a GitHub issue or PR, a Linear issue, or a Jira issue, where Markdown is sent as ADF). Comments are only ever sent on this explicit action; the next `muster sync` (or the daemon) posts it. A task with no remote link exits `1`, and so does a task whose account is not configured or whose provider cannot post comments (Google Calendar, ICS): nothing is queued. An unknown id exits `2`. |
| `muster auth linear [account]` | Sign in to Linear with a personal API key read from stdin (hidden on a terminal; pipe it in for scripts: `printf %s "$KEY" \| muster auth linear work`). The key is verified with `viewer { id name }` (header `Authorization: <KEY>`, no `Bearer`) and stored only in the Keychain (`linear_<account>_token`); it is never printed or written to `config.toml` / SQLite. Without `account`: the only configured Linear account, else `default` (several configured: exit `1` with the names). Exit `1` for an empty or rejected key, `3` on network errors or a rate limit. See [`docs/integrations.md`](integrations.md#linear). |
| `muster auth atlassian [account] [--mode MODE] [--site SITE] [--email EMAIL] [--client-id ID]` (alias `muster auth jira`) | Sign in to Jira Cloud with the account's auth mode (`--mode`, `--site` and `--email` override its `config.toml` settings). `scoped_api_token` (default) and `classic_api_token` read the API token from stdin (hidden on a terminal; pipe it in for scripts), verify it (scoped tokens: `_edge/tenant_info` discovery, then `GET /rest/api/3/myself` through `api.atlassian.com/ex/jira/{cloudId}`; classic tokens: the site directly) and only then store it as `atlassian_<account>_token`. `oauth_3lo` uses your own Developer Console app: `--client-id` plus the client secret on stdin (stored as `atlassian_<account>_oauth`; later sign-ins reuse it), then the browser flow on the app's fixed loopback callback (`callback_url`, default `http://127.0.0.1:8742/callback`) and site discovery through `accessible-resources`; the rotating refresh token is stored as `atlassian_<account>_token`. Prints the discovered sites and records them in the account registry; nothing secret is printed. Exit `1` for a rejected credential, missing `--email` / `--site` / `--client-id`, empty stdin or a bad mode; `3` on network errors or a 5-minute timeout. See [`docs/integrations.md`](integrations.md#jira). |
| `muster worklog <id>` | Queue Jira worklogs for a synced task: every finished time entry of at least a minute (rounded up to the next minute) that has no remote worklog yet and is not already queued. The next `muster sync` (or the daemon) sends them; the created worklog id is stored on the entry, so an entry is never pushed twice. Needs `push_worklogs = true` on the account (timer stops then queue worklogs automatically). Exit `1` for a task that is not linked to a Jira issue or an account without `push_worklogs`. |

`muster ls` lines end with the GitHub badge of a synced item (`[PR ✗ acme/web#7]`, `[issue acme/web#1]`), and `--json` task objects carry `external` (`provider`, `account_id`, `id`, `url`, `remote_status`, `badge`).

Write commands (`add`, `done`, `start`, `stop`, `edit`, `worklog`, `plan --apply`, `comment`, and the feed commands that change SQLite) send
a best-effort `notify_changed` to a running daemon so open TUIs refresh at once. Without a daemon this
returns immediately and never changes the exit code.

`--json` and `--no-color` are global flags and work with every command.

## `--json` and exit codes

| Exit | Meaning |
|------|---------|
| `0` | OK |
| `1` | User error: malformed arguments (the usage line is printed), unknown entity, invalid query, unavailable feature, editor failure |
| `2` | Not found: unknown task id, unknown feed source, unknown mute rule |
| `3` | Sync / network error: `feed refresh` when every polled source failed |

With `--json`, a successful command prints its data on stdout: a task object (`add`, `next`), an
array (`ls`), or an object (`today`, `cal`, `summary`, `doctor`, ...). Every error prints an error
object on stdout:

```json
{ "error": { "kind": "not_found", "code": 2, "message": "task 99 not found", "hint": "run `muster ls` to see task ids" } }
```

`kind` is one of `user_error`, `not_found`, `sync_error` or `internal_error`.

When stdout is a terminal, control characters in a text, and characters that change its direction,
are written as `\u` escapes. That is the same JSON value; a pipe or a file gets them as they are.

Task objects contain `id`, `ulid`, `title`, `description`, `status`, `priority` (0-4), `workspace`,
`project`, `category`, `tags`, `due_at`, `due_has_time`, `scheduled_for`, `start_at`, `end_at`,
`estimate_min`, `waiting_on`, `urgency`, `overdue` and `completed_at`.

## `muster doctor`

Doctor never creates or modifies anything:

- It does not create directories or the database.
- It opens SQLite read-only, or with `immutable=1` when no WAL is active, so no `-wal` / `-shm` files
  appear.
- It never prints secret values. `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`,
  `XAI_API_KEY` and `DEEPSEEK_API_KEY` are reported as `set ([REDACTED])` or `not set`;
  `GH_TOKEN` and `GITHUB_TOKEN` are listed only when set. (`OPENROUTER_API_KEY` shows up in the
  `ai` group as the `openrouter` credential source.)
- It does not run `gh auth status`, which makes network calls. Instead it checks that the `gh`
  binary and its hosts file exist, without reading the file.
- Secrets: it reports the secret store (the macOS Keychain, service `"muster"`) and, for every
  configured integration account, whether its credential exists (value never printed) and the
  last auth state (`fail` when the provider answered 401/403, `warn` when the credential is
  missing).

- AI (`ai` group): every provider's credential source (env var presence only, or the Keychain
  item `ai_<id>_api_key`; values never printed), the resolved provider / model / effort per
  feature, and this month's weighted cloud tokens against `ai.monthly_token_budget` (`warn` from
  80 %). No inference or network calls.

- Integrations (`sync` group): config that parses but is not in force. A release build ignores
  Google `base_url` / `auth_url` / `token_url`; two Google accounts bind one workspace; a
  `default_workspace`, rule or `workspace_calendars` entry names a workspace the database does
  not have (items go to `personal`). `muster sync` prints the same warnings, run inline or through
  the daemon (and lists them under `warnings` with `--json`).
- MCP (`mcp` group): whether `[mcp]` is present and valid (`fail` when it does not parse, because
  `muster mcp` then refuses to start), the mode (read-only or read-write), which workspaces an
  agent sees (`warn` when none), and a `warn` for every slug in `allowed_workspaces` or
  `excluded_workspaces` that matches no workspace.
- `home.toml keys`: keys that no `[[page]]` or `[[page.widget]]` field reads (a typo such as
  `x` for `col`). They are ignored, and the TUI shows the same warning when it loads the file.

Doctor exits `1` only when a check fails, such as an invalid TOML file or a schema newer than the
binary. Warnings, such as a missing alias, still exit `0`.

## Terminals

Muster measures text by grapheme cluster (combining marks, emoji with variation selectors and
other wide characters), so rows line up in Rex, tmux and other current terminals.

GNU screen 4.00 (the version that ships with macOS), especially when nested in tmux, measures
some characters differently from Muster: after a row with Devanagari combining signs or an
emoji with a variation selector (`⚠️`), the rail border can disappear and stray fragments can
appear, and Nerd Font icons outside the Basic Multilingual Plane show as `�`. Plain `printf`
of the same text shows the same damage there, so it is a limit of that terminal, not of
Muster. Under such a `screen`, set `icons = "ascii"` in the `[ui]` section of `config.toml`,
or run Muster directly in tmux or a newer terminal.

Colours follow the environment: `NO_COLOR` (or `--no-color`) turns them off, `COLORTERM=truecolor`
(or `24bit`) selects 24-bit colour, and a `TERM` containing `256color` selects the 256-colour
palette. GNU screen 4.00 cannot show 24-bit colour, but it passes on the `COLORTERM` of the
terminal it runs in, so Muster sends 24-bit colour that screen drops, and the UI shows without
colour. Start Muster there as `COLORTERM= muster` (it then picks colours from `TERM`, which screen
shows in 16 colours), or use tmux.

Inline article images (Feeds reader) need a terminal that answers the Kitty, Sixel or iTerm2
graphics query (Rex answers Kitty). Inside tmux or GNU screen Muster does not query the terminal
and shows the `[image: …]` caption instead, as it does in terminals without a graphics protocol.
Muster does not query Terminal.app either (it has no graphics protocol). The query runs on
Muster's own screen, which is cleared before the first paint, so a terminal that prints the query
instead of answering it leaves no stray text in the shell after you quit.

Checked for v1 in Rex, tmux 3.8 and GNU screen 4.00 (nested in tmux): `shift-tab`
and `ctrl` keys, soft-wrapped description editing, colour modes, the image probe and its text
fallback, notifications posted during a session (they never write over the screen), and an
unchanged terminal mode (`stty -g`) after quitting. Terminal.app was checked for the same items,
with real key presses; there Home/End and `ctrl-a`/`ctrl-e` move the cursor in the description
editor, but shift+Home/End do nothing (Terminal.app sends no bytes for them).

## Environment

| Variable | Used by |
|----------|---------|
| `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` / `HOME` | Config, data and state roots |
| `SHELL`, `ZDOTDIR` | Shell detection and the rc file location for alias / completion setup |
| `VISUAL` / `EDITOR` | `muster edit` |
| `MUSTER_COPY_COMMAND` | `muster summary --copy` clipboard command (default: an OSC 52 escape on stderr) |
| `TERM_PROGRAM` | `muster launch` fallback terminal |
| `MUSTER_LAUNCH_AGENTS_DIR` | `muster daemon install` / `uninstall` target directory (default `~/Library/LaunchAgents`) |
| `MUSTER_LAUNCHCTL` | Program run instead of `/bin/launchctl` by `muster daemon install` / `uninstall` |
| `MUSTER_EXIT_WITH_PARENT` | `1`: `muster daemon start` shuts down cleanly as soon as the process that started it exits (meant for test harnesses, so a daemon never outlives a killed test run) |
| `TZ` | Local day boundaries for `today`, `cal` and `summary` |
| `NO_COLOR` | Turn colour off (same as `--no-color`) |
| `COLORTERM`, `TERM` | Colour depth (see [Terminals](#terminals)) |
| `NO_MOTION` | Turn TUI animations off (same as `[ui] animations = false`) |
| `MUSTER_URL_OPENER` | Command that opens links (`o` in the TUI) instead of macOS `open` |
| `MUSTER_WEATHER_URL` | Base URL of the Open-Meteo API for the Home weather widget (a self-hosted instance) |
| `RUST_LOG` | Log level of the log files (default `info`; for example `RUST_LOG=debug`) |
| `MUSTER_GH` | Development builds only: program run as `gh` by `muster auth github` (a sandbox shim). Unset, development builds never run `gh`. Release builds always run `gh` from `PATH`. |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, `OPENROUTER_API_KEY` (or a custom provider's `api_key_env`) | AI credentials; each wins over the Keychain item `ai_<provider>_api_key` (see [`docs/ai.md`](ai.md)) |
| `MUSTER_SECRET_STORE` | Development builds only (`--features dev-fixtures`): `file:<path>` (sandbox JSON file), `memory` or `keychain`. Release builds ignore it and always use the macOS Keychain. See [secrets.md](secrets.md). |
| `MUSTER_BROWSER_OPENER` | Development builds only: `print` (default there), `fetch` or `system` for the Google and Jira OAuth sign-in. Release builds always open the system browser. |
| `MUSTER_NOTIFIER` | Desktop notification backend override, honoured by release and development builds: `none` or `off` posts nothing (use it for sandboxed test runs), `log` writes notifications to the log file, `stderr` writes one line per notification to standard error. Unset uses `[notifications].backend`; an unknown value logs a warning and also uses `[notifications].backend`. |

## `muster summary --json`

| Field | Meaning |
|-------|---------|
| `period` | `daily`, `weekly` or `standup` |
| `mode` | `ai` or `template` |
| `label` | `AI · <Provider> · <model>` or `Template · <why>` |
| `fallback` | `null` (AI), or `not_requested`, `not_configured`, `ai_off`, `consent_declined`, `budget`, `refusal`, `truncated`, `timeout`, `cancelled`, `failed` |
| `fallback_detail` | Route hint or error text, or `null` |
| `provider`, `model` | Route of an AI reply (`null` for templates) |
| `from`, `to` | Activity window (RFC 3339) |
| `heading`, `sections[] {title, items[]}`, `tracked_secs` | Local data (template sections, always present) |
| `text` | The summary (AI text plus footer, or the template); what `--copy` copies |
| `footer[]` | Local-only lines for excluded workspaces (never sent) |
| `cached` | The AI reply was stored for Home |
| `usage` | `{input_tokens, output_tokens, cache_read_tokens}` or `null` |
| `copied`, `copy_via` | With `--copy`: `true`, `"OSC 52"` or the command name |

`--preview --json` prints the preview object instead (`pill`, `provider`, `model`, `url`,
`body`, `consent_required`, `budget`, `excluded`) plus `"sent": false` and `period`.
