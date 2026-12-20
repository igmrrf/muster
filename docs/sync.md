# Sync engine, outbox and credentials

Muster mirrors external work items (GitHub, Linear, Jira, Google Calendar) into local tasks and
pushes local changes back through one shared engine in `muster-sync` (SPEC §9, §9.4). This page
covers the parts every provider shares: account configuration, credentials, the outbox and its
retry rules, the cadences, and the places sync health shows up (status bar, Settings → Sync,
`muster sync --status`, `muster auth status`, `muster doctor`).

The provider integrations are described in [integrations.md](integrations.md). Configured
accounts of a provider this build does not include are listed as `unavailable` and nothing syncs.

## Accounts

Every provider supports several accounts in `config.toml`. Account settings are mirrored into
SQLite before every CLI write command and when a TUI starts, so a `push_status` /
`push_worklogs` change applies to the next local status change, not only after the next sync
(a TUI already open picks it up at its next sync or restart):

```toml
[sync]
full_reconcile_hours = 6   # full reconcile cadence (default 6)
debounce_secs = 2          # outbox write debounce after a local change (default 2)

[daemon]
sync_minutes = 15          # incremental pull under `muster daemon` (default 15)
tui_sync_minutes = 5       # incremental pull in the lease-holding TUI (default 5)

[integrations.github.accounts.work]
label = "Work"
default_workspace = "acme"     # items no rule matches (default: personal)
push_status = true             # push local status changes back (default false)
push_worklogs = false          # push time entries as worklogs (default false)

[[integrations.github.accounts.work.rules]]   # ordered, first match wins
match = "acme/secret-*"
workspace = "client-a"
auto_accept = true

[[integrations.github.accounts.work.rules]]
match = "acme/*"
category = "Reviews"
```

- Account ids use lowercase letters, digits, `_` and `-`; they become Keychain keys.
- `enabled = false` keeps the table but stops syncing it.
- Provider-specific keys (site, email, auth mode, `base_url`) sit in the same table.
- **Never put a token in `config.toml`.** Keys such as `token`, `api_key`, `password`, `secret`,
  `client_secret` or `*_token` are rejected with a validation error that names the Keychain key
  to use instead (the value is never echoed).

## Credentials

Tokens live in the macOS Keychain under service `"muster"`, keyed per account:
`<provider>_<account>_token` (for example `github_work_token`). Muster reads them through
`keyring-core` + `apple-native-keyring-store` and only ever handles them as `SecretString`,
whose `Debug` / `Display` print `[REDACTED]`. They are never written to `config.toml`, SQLite,
logs or `--json` output, and provider error bodies are scrubbed of the token before an error is
stored.

`muster auth status` lists each configured account with its key, whether a credential is present
(never the value) and the last auth state:

```console
$ muster auth status
Secret store: keychain - macOS Keychain available (service "muster")
  github/work  credential present (key `github_work_token`)  auth ok
  linear/home  credential missing (key `linear_home_token`)  auth missing
```

Tokens are read again at the start of every sync run (scheduled, `R`, `muster sync`) and by
an outbox drain that is about to push, so a credential stored, rotated or removed while the
daemon or a TUI runs is used by its next sync or push without a restart. After
`muster auth <provider>` re-authorises an expired account or stores a missing credential (it
stores the token, then marks the account `auth ok`), its held ops go out with the new token on
the next drain tick (within about a second). The drain never reads the secret store for an
idle account. While an account is held as `auth expired` or `auth missing` with queued ops,
the drain reads its token at most once a minute, so a token changed in the Keychain by other
means is picked up within 60 s and a Keychain prompt is never repeated every tick.
"About to push" follows the outbox order: each account sends its ops first in, first out, so
an op waiting out a retry backoff holds the ops queued behind it. While it waits, the drain
neither runs for that account nor reads its token, even if a later op is already due. An
account listed as `unavailable` (its provider is not in this build, or its config is invalid)
is never read by the drain: a token cannot fix it, only a config change and a restart of the
daemon or TUI.

Each provider's sign-in command is described with its integration: Google in
[calendar-sync.md](calendar-sync.md), GitHub, Linear and Jira in
[integrations.md](integrations.md). [secrets.md](secrets.md) lists every Keychain item and how
to remove one.
Jira (`muster auth atlassian`) also keeps the BYO OAuth app of `oauth_3lo` accounts under
`atlassian_<account>_oauth`; see [`integrations.md`](integrations.md#jira).

## How a sync runs

For each enabled account the engine:

1. **Pulls** changes since the stored cursor, or everything on a **full reconcile** (first sync,
   every `full_reconcile_hours`, or `muster sync --full`).
2. **Applies** them in one SQLite batch attributed to `sync:<provider>`:
   - new items are routed by the account's ordered rules (first match wins; a rule without a
     workspace falls back to `default_workspace`, then `personal`) and land in **Inbox** unless
     the rule has `auto_accept = true`, in which case they enter at their mapped status;
     a rule or `default_workspace` naming a workspace that Muster does not have (for example
     one that exists only as a `[workspaces.<slug>]` table in `config.toml`) also falls back to
     `personal`, and `muster sync` and `muster doctor` warn about it: create the workspace in
     Settings or with `muster init`, and keep an AI-excluded company's items out of an
     AI-enabled `personal` by creating its workspace before the first sync;
   - existing items merge field by field: **remote-owned** fields (title, remote description,
     link, remote status) are overwritten; **Muster-owned** fields (workspace, project,
     category, schedule, time block, defer, estimate, energy, dependencies, waiting-on, local
     tags) are never touched; **shared** fields (status, priority, due date, labels → tags,
     additive) take the remote value unless a local status push is still pending;
   - a remote status that did not change never clobbers local GTD moves, and triaged items
     never go back to Inbox;
   - a remote "open" (todo) state never demotes local-only moves (`next`, `someday`), and does
     not demote `in_progress` / `waiting` either, unless the remote itself moved back: when the
     state recorded at the last sync mapped to `in_progress` / `waiting` (In Progress, In Review)
     and the remote is now To Do, the **remote change wins** and the task returns to `todo`.
     A move within the todo family (Backlog → To Do) keeps a local start. The recorded state is
     the last pulled one, or the one a status push left (so `muster start` pushed to Jira or
     Linear, then moved back to To Do remotely, demotes the task on the next pull);
   - a remote status change that a pending local status push holds back is **deferred**, not
     dropped: the task keeps its last-synced remote status and the account keeps its previous
     cursor, so the next pull delivers the change again and, once the push has been sent, the
     remote state wins (for example, an issue closed remotely while `muster start` was still
     queued ends up `done`);
   - on a full reconcile the provider is also told about done / cancelled linked tasks still
     assigned to you, so a provider whose listing omits closed items (GitHub) can look up those
     last seen open and record their real remote state;
   - on a full reconcile, linked open tasks the provider no longer lists are cancelled with the
     note `Removed remotely on <provider>`; items reassigned away are cancelled with
     `Reassigned remotely` (a `waiting` task stays waiting and records it in `waiting_on`).
3. **Drains the outbox** for that account (below).

Writes made by sync never queue pushes of their own.

## The outbox

Local changes that must reach a provider go through the SQLite `sync_outbox` table, a FIFO queue
per account. Today that is a status change on a linked task whose account has
`push_status = true`, and the planner's Google Calendar time blocks. A stopped timer on a Jira
task whose account has `push_worklogs = true` queues a worklog the same way.

A status push is queued in the same undoable batch as the change, so `u` also removes it while
it is still queued (worklogs and time blocks too). Once the change went out (sent, folded into
another push by coalescing, or dropped with its coalesced run as a net no-op), `u` instead
queues a status push from what the remote now has to the status the undo restores, so the
remote follows the undo (nothing is queued when they already match). Redo queues the change
again. "What the remote now has" is the target of the newest status push sent or still queued
for that task, so repeated undos and redos each start where the previous push left the remote
(GitHub, for example, reopens an issue only for a push whose `from` is closed). When a pull
after that push was sent recorded another remote status (the item moved on remotely since),
the push starts from that pulled status instead.

- **Coalescing.** Before sending, consecutive pending status changes for the same task merge into
  one push carrying the first `from` and the last `to`. A comment, worklog or other op for that
  task in between splits the run. Comments and worklogs never coalesce. A run whose net effect is
  nothing (`todo → done → todo`) is dropped without a request.
- **Debounce.** An op waits `debounce_secs` (2 s) after the newest change it carries, so rapid
  edits become one request. `R` and `muster sync` skip the debounce.
- **FIFO.** Ops for one account are sent oldest first; an op waiting for a retry holds back the
  account's later ops.
- **One sender per account.** A drain holds a short per-account lease in SQLite and claims each
  op atomically before sending it, so two drainers on the same database (two `muster sync` runs,
  or one next to the TUI or daemon scheduler) never send an op twice or out of order; the second
  one skips that account and reports it as `busy` (`outbox draining elsewhere (pid…) until …`;
  `muster sync` still exits `0`, since the other process sends the ops). `muster sync --status`
  shows a live lease as `busy: outbox draining elsewhere`. A lease whose owner process no longer
  runs (a `muster sync` stopped with Ctrl-C or `kill -9`, a crashed daemon) is taken over at
  once and its in-flight op goes back to the queue; otherwise a lease and its in-flight op are
  recovered after 5 minutes.
- **Acknowledged state.** When a push succeeds and the provider reports the remote status it
  left (a GitHub issue closed as completed, closed as not planned, or reopened), that status is
  recorded as the task's remote status. A later remote change away from it, such as someone
  reopening an issue you closed in Muster, is then seen as a change and reopens the task.
- **Reconnect.** When a pull for the account succeeds again (a scheduled pull, `R` or
  `muster sync`), ops waiting out a **network error** backoff become due at once and go out in
  the same run, instead of after their timer. Their retry count is kept. Ops backing off from a
  `5xx` keep their schedule (a working read API says nothing about the write API), and ops held
  by a `429` rate-limit window or an auth-expired account keep waiting.

### Retry rules

| Response | What happens |
|----------|--------------|
| `2xx` | Done. |
| `429` | The account pauses until `Retry-After` (seconds or HTTP date) or `X-RateLimit-Reset` (epoch seconds); 60 s without either. Does not use up retries. |
| `5xx`, `408`, network errors | Retry with jittered backoff `5s → 30s → 2m → 10m → 30m` (±20%). After 5 automatic retries the op is `failed`. |
| `401`, `403` | `failed` at once; the account is marked **auth expired** and its other ops wait until you re-authenticate or press Retry. |
| `400`, `404`, `422` (other `4xx`) | `failed` at once (invalid transition, deleted item, bad payload). |
| `409`, `412` | The op pauses as a **conflict** until you pick Keep Local or Keep Remote. It counts as one sync error (listed as the conflict, not again as a failed op) and `muster sync` exits `3`. |

Failed ops stay until you retry or discard them. Completed ops are pruned after 7 days.

## Cadences

The background scheduler (in `muster daemon`, or in the TUI holding the scheduler lease) runs:

| Work | Daemon | TUI (lease holder) |
|------|--------|--------------------|
| Incremental pull | every 15 min | every 5 min |
| Full reconcile | every 6 h | every 6 h |
| Outbox drain | checked every second, after the 2 s debounce | same |

`muster sync` (and `R` in the TUI) runs a pull and an immediate flush now. With the daemon
running, it is delegated over the socket.

Providers can pull on their own cadence: the scheduler then ticks at the shortest one and pulls
only the accounts that are due. Google Calendar defaults to 2 min (TUI) / 10 min (daemon) with a
24 h full reconcile, and ICS subscriptions to 60 min (`poll_minutes`). Override per provider:

```toml
[integrations.google]
sync_minutes = 10          # daemon
tui_sync_minutes = 2       # lease-holding TUI
full_reconcile_hours = 24
```

Calendar providers mirror into calendars and events rather than tasks; see
[`calendar-sync.md`](calendar-sync.md).

## Where health shows up

**Status bar.** Silent while healthy. Otherwise one pill, in this order of precedence:
`🔑 <provider> auth expired`, `⚠ N sync errors` (failed ops, open conflicts, account errors),
`⏸ Rate-limited (4m)`, `↻ Syncing`. Exactly one toast fires per healthy → error transition;
background retries that stay in the error state do not toast again.

**Settings → Sync** (`,` then `l` to the Sync tab):

```
 Accounts (2)
 ● fixture/alpha  auth ok  last sync 2m ago  rate-limited 4m
 ● fixture/beta  auth expired  last sync 2m ago  HTTP 401: bad credentials
 Outbox: 2 pending, 0 in flight, 1 failed   Conflicts: 1

› conflict  #2 Review release notes  task changed remotely while a local status was pending
  pending  status  #1 Fix login redirect  attempts 2  retry in 25s  HTTP 500: boom
  failed   status  #3 Plan sprint goals  attempts 2  HTTP 401: bad credentials
```

| Key | Action |
|-----|--------|
| `j` / `k` | Select a conflict or op |
| `r` | Retry the selected op now (resets its retry budget, lifts an auth-expired block) |
| `R` | Retry all failed and waiting ops (rate-limit windows still apply) |
| `d` | Discard the selected op |
| `enter` / `esc` | Inspect the selected row (payload, attempts, next retry, last error) / close |
| `1` / `2` | Conflict: Keep Local (push again, overriding the remote) / Keep Remote (drop the local change) |

Actions persist in SQLite at once; retries then ask the scheduler owner for an immediate flush.

**`muster sync --status [--json]`** prints the same view from SQLite without network access.
**`muster doctor`** reports the secret store and each account's credential and auth health.

## Development builds

The `dev-fixtures` cargo feature (never enabled in release builds) adds:

- a `fixture` provider that speaks a tiny JSON protocol to a local server
  (`GET <base_url>/<account>/pull[?since=]`, `POST <base_url>/<account>/push`), used by tests and
  runtime checks;
- `MUSTER_SECRET_STORE=file:<path>` (a sandbox JSON file), `memory` or `keychain`. Without the
  variable, development builds use an empty in-memory store and never touch the Keychain.

```sh
cargo build -p muster-cli --features dev-fixtures
```
