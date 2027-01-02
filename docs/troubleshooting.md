# Troubleshooting

## Start with `muster doctor`

```sh
muster doctor          # human-readable report
muster doctor --json   # the same checks as JSON
```

Doctor is read-only: it creates no files, never prints a secret, and makes no network calls.
It checks:

| Group | What it checks |
|-------|----------------|
| `paths` | The config, data and state directories in use |
| `config` | `config.toml`, `feeds.toml`, `home.toml` and `keys.toml` parse and validate; unused `home.toml` keys |
| `database` | WAL mode, schema version against the binary, migrations that are still missing (the next command that opens the database applies them), `quick_check` |
| `shell` | The `mr` alias and completions in your shell rc |
| `secrets`, `accounts` | The secret store, and for each integration account whether its credential exists and its last auth state |
| `sync` | Settings that parse but do not apply, such as a workspace that does not exist |
| `ai` | Each provider's credential source, routing per feature, this month's budget |
| `env` | Whether AI key variables are set (never their values) and whether `gh` is installed and signed in |
| `daemon` | Running or not, its version against the program (older or newer), stale socket, scheduler lease holder, LaunchAgent |
| `logs` | Error lines in the latest log file |

Doctor exits `1` only when a check fails (for example an invalid TOML file or a database
newer than the binary). Warnings exit `0`.

## Logs

- `~/.local/state/muster/logs/muster.log.<date>`: one file per day.
- `~/.local/state/muster/logs/daemon.out.log` and `daemon.err.log`: output of the launchd
  agent.
- `~/.local/state/muster/logs/tui-stderr.log`: standard error while the TUI is on screen.

For more detail, set `RUST_LOG=debug` for one run, for example `RUST_LOG=debug muster sync`.

## Installation

| Symptom | Fix |
|---------|-----|
| `muster: command not found` after the install script | Add `~/.local/bin` (or `<prefix>/bin`) to your `PATH`. |
| macOS says the app "cannot be opened" or is damaged | You downloaded the tarball with a browser. Run `xattr -d com.apple.quarantine ~/.local/bin/muster`. |
| `man muster` finds nothing | Add `~/.local/share/man` to `MANPATH`. |
| `checksum mismatch … nothing was installed` | The download was damaged or incomplete. Run the script again. |
| The installer did not add `mr` | `mr` is already taken (for example by `myrepos`). Muster prints alternative alias lines instead; see [cli.md](cli.md#the-mr-alias). |

## Configuration errors

Muster refuses to start with an invalid `config.toml` and names the key:

```text
error: configuration error: …/config.toml: invalid value for `integrations.github.accounts.x.token`: credentials are never stored in config.toml; remove `token` and store it in the macOS Keychain (service "muster", key `github_x_token`)
  hint: run `muster doctor` for details
```

Fix the key and run `muster doctor` again. Key names and allowed values are in
[configuration.md](configuration.md). Common causes:

- A token or password in an account table. Remove it and use `muster auth …`
  ([secrets.md](secrets.md)).
- An account id with capitals or spaces. Ids use lowercase letters, digits, `_` and `-`.
- A typo in a Google, ICS, Linear or Jira account key. Those tables reject unknown keys.
- A cadence of `0`.

To start again from defaults, run `muster init --force`. It backs up each file to `*.bak` first
and never touches the database.

## Integrations

| Symptom | Cause and fix |
|---------|---------------|
| `muster auth status` shows `credential missing` | Run the sign-in command for that account (`muster auth <provider> <account>`). |
| Status bar shows `🔑 <provider> auth expired` | The provider rejected the credential (`401` / `403`): it expired, was revoked, or lost a permission. Run `muster auth <provider> <account>` again. Queued changes go out on the next sync. |
| Synced items land in `@personal` | The workspace named in `default_workspace` or a rule does not exist. Create it in Settings → Workspaces. `muster doctor` lists each case. |
| `muster sync` exits `3` | An account ended rate-limited, auth expired or missing, or with a network error, or a push failed or conflicted. `muster sync --status` shows which one and why. |
| A change was not sent | `push_status` is `false` by default. Set it to `true` on the account. Failed or conflicting pushes wait in Settings → Sync, where `r` retries, `d` discards, and `1` / `2` resolve a conflict. |
| `outbox draining elsewhere` / `busy` | Another Muster process (the daemon or a TUI) is sending this account's changes. Nothing to do. |

### Google Calendar

| Symptom | Cause and fix |
|---------|---------------|
| `no OAuth client for this Google account` | First sign-in for this account: pass `--client-json <file>` ([calendar-sync.md](calendar-sync.md#1-create-your-own-oauth-client-one-time-5-minutes)). |
| The browser does not open, or you are on SSH | Sign-in opens the default browser on the Mac that runs Muster and waits 5 minutes. Run it in a local terminal. |
| Google shows `client_user_mismatch` | A Personal-mode client only works for the account that created it. Sign in with that account, or create a client for the other account. |
| Google shows `access_denied` or "app not verified" | The client's project is External in Testing mode and your address is not a test user. Add it under Audience → Test users, or use Personal mode. |
| Sign-in is needed again every 7 days | Testing-mode tokens expire after 7 days. Create a Personal-mode client instead. |
| `invalid_grant` / `google auth expired` | The refresh token was revoked, unused for 6 months, or expired. Run `muster auth google <account>`. |
| A calendar is missing | Only `primary` and `Muster` are enabled by default. Set `enabled = true` for it under `calendars` ([calendar-sync.md](calendar-sync.md#3-calendars-flags-and-workspaces)). |
| Time blocks do not reach Google | The task's workspace is not bound to a Google account (`default_workspace` or `workspace_calendars`). Unbound blocks stay local. |

### GitHub

| Symptom | Cause and fix |
|---------|---------------|
| The notifications widget stays empty | Fine-grained tokens cannot read notifications. Use `gh` (default account) or a classic token with `notifications`. |
| `skipped notifications … HTTP 403` in `muster sync --status` | Same cause. Work items still sync. |
| `gh` is installed but Muster asks for a token | Only the account named `default` reuses `gh`, and only when `gh auth token` works for that host. |

### Linear

| Symptom | Cause and fix |
|---------|---------------|
| `several Linear accounts are configured` | Name the account: `muster auth linear <account>`. |
| Status changes are not pushed | The key needs Write access (or "Create and update issues"), and `push_status = true`. A move to `waiting` needs a `status_map` entry. |

### Jira

| Symptom | Cause and fix |
|---------|---------------|
| `` `scoped_api_token` needs `site` `` or `needs the account email` | API-token modes need `site` and `email` in the account table, or `--site` / `--email`. |
| `401` soon after setup | Scoped tokens only work through `api.atlassian.com`, which Muster uses automatically; check that the token has the scopes in [integrations.md](integrations.md#set-up-jira). API tokens also expire (at most one year). |
| OAuth sign-in fails with a redirect error | The callback URL in the Developer Console must equal `callback_url` (default `http://127.0.0.1:8742/callback`). If port 8742 is busy, pick another port in both places. |
| A status push fails with a list of transitions | The workflow has no transition to the target status. Map the status name with `status_map`. |
| Worklogs are not sent | Set `push_worklogs = true`; the entry must last at least 60 s, and time tracking must be on in Jira. |

## AI

| Message | Fix |
|---------|-----|
| `inactive: no AI provider configured` | Store a key with `muster auth ai <provider>` or set its environment variable. |
| `no model configured for ollama` | Set `[ai.providers.ollama] default_model`. |
| `Template · AI off for @…` | Every workspace in the active context has AI off. Switch context (`@`) or turn AI on for a workspace in Settings. |
| `Template · consent declined, nothing sent` | Consent is asked once per provider. In a script there is no prompt: confirm once in the TUI or in an interactive terminal. |
| `Template · monthly AI budget reached` | Raise `ai.monthly_token_budget`, or press `o` (allow once) in the TUI. |
| A rejected key on `muster auth ai` | The provider answered `401` / `403`: nothing was stored. Check the key. On a network error, add `--no-verify`. |

## Daemon

| Symptom | Fix |
|---------|-----|
| `muster daemon is already running` | One daemon per user. `muster daemon status` shows its pid. |
| `stale socket` in `muster daemon status` | The daemon was killed. The next `muster daemon start` (or login) replaces the socket. |
| Socket path too long | Your `XDG_STATE_HOME` is too deep for the 103-byte macOS socket limit. Use a shorter path. |
| The daemon stopped and did not come back | A clean stop is not restarted. Run `launchctl kickstart gui/$(id -u)/dev.muster.daemon` or `muster daemon install`. |
| Config changes have no effect | The daemon reads the config at start. Restart it. |

Details: [daemon.md](daemon.md).

## Notifications

- Check `[notifications] enabled = true` and `backend = "desktop"`.
- macOS lists Muster's notifications under the **Finder** app. Allow notifications for Finder
  in System Settings → Notifications, and check that Focus / Do Not Disturb is off.
- Only one process sends reminders: the daemon, or the first open TUI. With neither running,
  nothing is sent.

## Display

| Symptom | Fix |
|---------|-----|
| Boxes or question marks instead of icons | Install a Nerd Font in your terminal, or set `[ui] icons = "unicode"` (or `"ascii"`). |
| No colours, or wrong colours | Check `NO_COLOR` and `COLORTERM`. Under GNU screen, see [cli.md](cli.md#terminals). |
| Misaligned borders under GNU screen | Use tmux or a current terminal, or `icons = "ascii"`. |
| Stray text after quitting | Report it with your terminal name; set `[ui] images = false` to rule out the image probe. |

## Keychain

- **macOS asks whether `muster` may use a Keychain item:** this happens after an upgrade,
  because the new binary has a new signature. Choose **Always Allow**.
- **Reset one credential:** run its `muster auth …` command again, or delete the item
  (`security delete-generic-password -s muster -a <key>`). See [secrets.md](secrets.md).
