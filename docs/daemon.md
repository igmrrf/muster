# Background daemon

`muster daemon` is optional. Without it, the TUI runs background jobs itself while it is open. Run
the daemon when you want reminders, feed refresh and housekeeping to continue after you close the
TUI.

## Quick start

```sh
muster daemon install     # write and load the LaunchAgent: the daemon starts now and at login
muster daemon status      # running?, pid, socket, scheduler lease holder, jobs
muster daemon stop        # clean shutdown (the LaunchAgent does not restart a clean exit)
muster daemon uninstall   # unload and delete the LaunchAgent(s)
```

To run it by hand instead, use `muster daemon start`. It runs in the foreground until `Ctrl-C`,
`SIGTERM` or `muster daemon stop`.

## What runs where

Four jobs run in exactly one process at a time: the holder of the scheduler lease.

| Job | Daemon cadence | TUI cadence (no daemon) |
|-----|----------------|-------------------------|
| 1. Integration sync and outbox flush | pull every `[daemon] sync_minutes` (15), full reconcile every `[sync] full_reconcile_hours` (6), outbox drain checked every tick after the `[sync] debounce_secs` (2) write debounce | pull every `[daemon] tui_sync_minutes` (5), same reconcile and drain |
| 2. Reminders and desktop notifications (missed ones coalesce) | every `reminder_poll_secs` (30 s) | every 30 s, plus at once when a focus countdown ends |
| 3. Feed refresh | each source at 2 × its TUI interval, at least `[refresh] daemon_floor_minutes` (30) | the TUI feed worker: first visit to Home / Feeds, then due sources every 5 min while those screens are open, each at its `feeds.toml` interval (15 min aggregators, 60 min RSS) |
| 4. Housekeeping | midnight rollover, hourly urgency recompute, daily prune | same |

The focus-end notification is the exception to "one process": the TUI that runs the focus
session checks for it as soon as its countdown ends, even when it does not hold the lease (a
second TUI, or any TUI while the daemon runs). The `notification_log` claim keeps it to one
delivery, whichever process gets there first.

Job 1 runs the sync engine (see [`docs/sync.md`](sync.md)) for every account configured under
`[integrations.<provider>.accounts.<id>]`. With none configured it reports
`no integrations configured` in `muster daemon status` and `muster sync`. `muster sync` and a
TUI's `R` are forwarded over IPC as a manual sync (immediate outbox flush); the reply carries the
per-account report.

The daily prune removes:

- Trash items deleted more than 30 days ago, with their notes, time entries, tags and links
- AuditLog rows older than 90 days
- unsaved feed items not seen for `[refresh] retention_days` (30)
- expired readability-cache text of unsaved items (it is written with a `readability_cache_days` TTL, default 7)
- scheduler run-log rows older than 7 days

Each task is judged on its own: a subtask is removed only when it has itself been in the Trash for
more than 30 days. When its parent is removed before that, the subtask stays where it is, in the
lists or in the Trash, and becomes a top-level task with all its data and its own subtasks. Until
then, restoring the parent shows the subtask under it again. The prune does not touch the subtask's
change date, adds nothing to its history and sends nothing to GitHub, Linear, Jira or a calendar.

Saved feed items are never pruned.

Every scheduled run is claimed in the `scheduler_runs` SQLite table before it starts. A job
therefore runs once per window, even when the lease moves between processes. To see what ran,
where and when:

```sh
sqlite3 ~/.local/share/muster/muster.db \
  "SELECT job, holder, started_at, outcome, detail FROM scheduler_runs ORDER BY id DESC LIMIT 20;"
```

## Single instance and the scheduler lease

Both locks are `flock(2)` advisory locks in `$XDG_STATE_HOME/muster/` (default
`~/.local/state/muster/`). The kernel releases a lock as soon as its holder exits, even after a
crash or `kill -9`, so there is never a stale lock to clean up. While a lock is held, the file
contains its holder, for example `daemon pid 4242` or `tui pid 5150`.

- **`daemon.lock`**: only one daemon can run. A second `muster daemon start` exits `1` with
  `muster daemon is already running (daemon pid 4242)`. Under launchd (`muster daemon start
  --launchd`, see [launchd](#launchd)) the same case logs that line and exits `0`.
- **`scheduler.lock`**: the lease. The daemon has priority. Otherwise the first open TUI takes it,
  and another TUI takes over when that one exits.
  - When the daemon starts while a TUI holds the lease, the daemon binds the socket and waits. The
    TUI sees the socket and yields the lease on its next tick (within about a second). The daemon
    then takes the lease. No job runs in both processes.
  - When the daemon stops, an open TUI takes the lease back within about 2 seconds.
  - A scheduled feed refresh the TUI started before handing the lease over is recorded as a
    `running` `feeds` row in `scheduler_runs`; the daemon's feed job waits for it to finish
    (checking again every 15 s, ignoring rows older than 10 minutes), so no source is fetched
    twice at the handoff.

`muster daemon status` shows the current holder (`held by daemon pid 4242`, or with no daemon,
`held by tui pid 5150`). Each job line's `runs` counts the job's rows in the `scheduler_runs` log
from every holder (reminders a TUI fired before the daemon started count too), so it agrees with
`last`, the newest row. The JSON status also has `runs_here`, the runs of the daemon process
itself.

After an update the old daemon runs on until you restart it. `muster daemon status` and
`muster doctor` then warn and name the two commands. When the daemon is the newer one, they say that
this program is older: leave the daemon as it is and update the program. That happens with two
installations, for example Homebrew and `cargo install`; `which -a muster` lists every copy on your
PATH, and `muster` runs the first one. In the JSON status, `version` is the version of the daemon and
`program_version` that of the program you called.

## Socket IPC

The daemon listens on `$XDG_STATE_HOME/muster/muster.sock` (mode `0600`, owner only, inside a
directory the daemon sets to `0700` before binding). It uses
newline-delimited JSON (NDJSON): one JSON object per line. To look at it by hand:

```sh
printf '{"id":1,"cmd":"status"}\n' | nc -U ~/.local/state/muster/muster.sock
```

| Request | Effect | Response `data` |
|---------|--------|-----------------|
| `{"cmd":"ping"}` | Liveness check | `{"pong":true,"pid":…,"version":…}` |
| `{"cmd":"notify_changed","source":"cli"}` | Fan `db_changed` out to all subscribers | `{"delivered":N}` |
| `{"cmd":"sync","provider":null,"full":false}` | Run job 1 now (pull + immediate outbox flush) | `{"integrations":1,"message":"fixture/alpha: ok, ...","ok":true,"report":{"accounts":[...]}}` |
| `{"cmd":"refresh","source":"hn","due":false}` | Refresh feeds now (all, or one source) | per-source report, `polled`, `failed`, `pruned` |
| `{"cmd":"status"}` | Daemon, lease, socket, jobs | see `muster daemon status --json` |
| `{"cmd":"stop"}` | Clean shutdown | `{"stopping":true,"pid":…}` |
| `{"cmd":"subscribe"}` | Receive push events on this connection | `{"subscribed":true}` |

Every request may carry an `"id"`, which the response echoes:

```json
{"type":"response","id":1,"ok":true,"cmd":"ping","data":{"pong":true,"pid":4242,"version":"0.1.0"}}
{"type":"response","ok":false,"error":{"code":"malformed","message":"invalid request: ..."}}
```

Error codes:

- `malformed`: not valid JSON, or an unknown command.
- `line_too_long`: the line is over 64 KiB.
- `busy`: more than 64 clients are connected.
- `not_found`: unknown feed source.
- `network`, `user`, `internal`: other failures.

A bad line never stops the server, and clients may disconnect at any time.

Subscribers receive push events:

| Event | When |
|-------|------|
| `{"type":"event","event":"db_changed","data":{"source":"cli"}}` | A CLI or TUI write sent `notify_changed`; a job changed data (`source` is the job name); or the daemon's 2-second `PRAGMA data_version` check saw an external write (`"external"`) |
| `{"type":"event","event":"sync_status","data":{…}}` | Job 1 ran: `state` (`ok` / `error` / `idle`), `trigger` (`scheduled` / `drain` / `manual`), `message` and the per-account `report` (never secrets) |
| `{"type":"event","event":"reminder_fired","data":{"kind":…,"title":…,"body":…}}` | The daemon posted a notification |

## How TUIs and the CLI use it

- **TUI**: subscribes to the socket and reloads on `db_changed`. Two TUIs stay within about a second
  of each other. The header shows `⟳ daemon` while connected and `⟳ local` otherwise.
  - Without a daemon, every TUI polls `PRAGMA data_version` every 2 seconds, so other TUIs catch up
    within about 2 to 3 seconds.
  - Only the lease holder runs the scheduled feed refresh. Other TUIs re-read the news cache when
    the database changes.
  - With a daemon connected, `R` and the feed `r` keys ask the daemon to refresh feeds instead of
    fetching in the TUI. Opening an article (readability), comments and inline images always fetch
    locally.
  - The feed worker also prunes after a refresh (unsaved items past retention, expired readability
    rows). This is the same idempotent SQL as the daily prune, so running both never deletes more.
  - Local edits send `notify_changed`, so other TUIs refresh at once.
- **CLI write commands** (`add`, `done`, `start`, `stop`, `edit`, feed changes) send a best-effort
  `notify_changed` with a 200 ms timeout. Without a daemon, this returns at once and is never an
  error. Local commands still open SQLite directly and start no async runtime.
- **`muster sync`** and **`muster feed refresh`** are delegated to the daemon when it runs.
  `feed refresh` keeps its exit codes: `2` for an unknown source, `3` when every polled source
  failed.

## Shutdown and crashes

On `SIGTERM`, `SIGINT` or a `stop` request (or, with `MUSTER_EXIT_WITH_PARENT=1`, when the process that started it exits; test harnesses use this), the daemon shuts down in this order:

1. It stops accepting connections and removes `muster.sock`.
2. It lets in-flight requests and the current job finish.
3. It closes SQLite, which checkpoints the WAL.
4. It releases `scheduler.lock`.
5. It unlinks and releases `daemon.lock`.

If the daemon is killed (`kill -9`) or crashes, the socket file stays behind:

- `muster daemon status` and `muster doctor` report it as a stale socket.
- The next `muster daemon start` detects that nobody is listening, replaces the socket, and starts
  normally.

A socket path must fit in 103 bytes, the macOS `sockaddr_un` limit. If your `XDG_STATE_HOME` is
too deep, `muster daemon start` exits `1` with a clear message instead of failing later.

## launchd

`muster daemon install` writes `~/Library/LaunchAgents/dev.muster.daemon.plist` and loads it with
`launchctl bootstrap gui/<uid>` (after a `bootout` of any older copy). The agent:

- runs `muster daemon start --launchd` at login (`RunAtLoad`) as a background process;
- restarts after a crash (`KeepAlive` / `SuccessfulExit = false`, controlled by `[daemon]
  keep_alive`), at most once every 30 s (`ThrottleInterval`), but stays stopped after
  `muster daemon stop`;
- logs stdout and stderr to `$XDG_STATE_HOME/muster/logs/daemon.{out,err}.log`;
- receives your `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` values, if set, because
  launchd does not inherit your shell environment.

With `[launch] autostart_tui = true`, `install` also writes `dev.muster.tui.plist`, which runs
`muster launch` at login (GUI sessions only) to open your terminal with Muster. If you later set it
back to `false`, the next `install` removes that agent.

`--launchd` changes only the exit code of a start that cannot succeed. launchd restarts the agent
after any non-zero exit, so these cases log to `daemon.err.log` and exit `0` instead of looping:

| Case | `muster daemon start` | `muster daemon start --launchd` |
|------|-----------------------|---------------------------------|
| Another daemon holds `daemon.lock` | exit `1`, "already running" | logs "already running", exit `0` |
| Permanent startup error: invalid config, socket path too long, no home directory | exit `1` | logs the error, exit `0` (fix it, then run `muster daemon install` again) |
| Other startup error, e.g. the database cannot be opened | exit `1` | exit `1`: launchd retries after 30 s |
| Clean stop (`muster daemon stop`, `SIGTERM`, `SIGINT`) | exit `0` | exit `0` |

**Trade-off of the "already running" exit `0`.** If you start a daemon by hand
(`muster daemon start`) and the LaunchAgent then loads (at login or `muster daemon install`), the
agent exits `0` because the manual daemon holds `daemon.lock`. With `SuccessfulExit = false`,
launchd does not restart an agent that exited `0`, so when you later stop the manual daemon
(`muster daemon stop`) no daemon is left running until the next login. Start the agent again
with:

```sh
launchctl kickstart gui/$(id -u)/dev.muster.daemon
```

(or run `muster daemon install` again). TUIs keep working meanwhile: one of them takes the
scheduler lease.

`--no-load` writes the files without calling `launchctl`. For testing, you can redirect both side
effects:

- `MUSTER_LAUNCH_AGENTS_DIR`: a different directory instead of `~/Library/LaunchAgents`.
- `MUSTER_LAUNCHCTL`: a different program instead of `/bin/launchctl`.

## Configuration

```toml
[daemon]
sync_minutes = 15         # job 1 incremental pull cadence under the daemon
tui_sync_minutes = 5      # job 1 incremental pull cadence in the lease-holding TUI
reminder_poll_secs = 30   # job 2 poll interval
feed_check_minutes = 5    # how often job 3 looks for due sources
keep_alive = true         # launchd restarts the daemon after a crash
```

Feed intervals and retention live in `feeds.toml` `[refresh]`. Reminder settings live in
`[notifications]`.
