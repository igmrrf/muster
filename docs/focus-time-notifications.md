# Focus mode, time tracking & notifications

This page covers Focus / Pomodoro mode, task timers, manual time entries, the weekly time
report, and desktop reminders (SPEC §6.8, §11 #1–#2). Key bindings are listed in
[`keymaps.md`](keymaps.md) and `man 5 muster-keys`.

## Timers: one at a time

Muster runs **at most one timer**. Time is stored as `TimeEntry` rows in SQLite. A running
timer is the row with no end time.

- `space` on a task starts it: the status becomes `in_progress` and a timer starts
  (`source = timer`). Pressing `space` again stops it.
- Starting a timer on another task (with `space` or `f`) stops the previous timer first.
  The store enforces this, and so does a unique index in the database. A task whose `space`
  timer is stopped this way goes back to `todo`, so one `space` restarts it.
- Undo (`u`) of a `space` that ended a focus session restores that session with its timer.
- Timers live in SQLite, so they keep running when you quit, crash, or restart. The status bar
  shows a running timer as `▶ 12:34 <task>`.

## Focus mode (`f`)

Press `f` on a task to open the full-screen Focus view. If a session is already running on
another task, `f` stops it and starts a new one on this task. On the same task, `f` returns
to the running session. It shows a big-text countdown
(`tui-big-text`), a progress bar, the elapsed and planned time, and the total time on the task.

- **Work sessions** log time with `source = focus`. Muster writes one entry for each un-paused
  segment, so paused time never counts.
- **Breaks** do not log time. After `focus.long_break_every` completed work sessions, the next
  break is a long break.
- Keys: `space` pause/resume, `enter` complete, `+` extend, `s` stop early, `b` break,
  `n` start a new work session, `esc` leave the view (the session keeps running).
- When the countdown passes zero, the view shows `TIME UP` and counts the overtime. A desktop
  notification is also sent (see below).
- The session's countdown state is stored in SQLite (`focus_sessions`). If you quit with `Q`, or
  with `q` then `y`, the session keeps running. The next launch re-opens the Focus view on the
  same countdown.

### Quitting with a running timer

When a timer or focus session is running, `q` asks:

```
[y] Quit (keep timer running)
[s] Stop timer & quit
[Esc] Cancel
```

`Q` quits immediately and leaves the timer running.

### Optional macOS Focus / Do Not Disturb toggle

You can run a macOS Shortcut when a work session starts and when it ends. Muster runs
`shortcuts run <name>`. This is off by default.

```toml
[focus]
dnd_on_shortcut = "Turn On Work Focus"   # run when a work session starts
dnd_off_shortcut = "Turn Off Work Focus" # run when a work session ends, stops, or a break starts
shortcuts_command = "shortcuts"          # program run as `<program> run <name>` (default)
```

The "off" shortcut runs once on every path that ends a work session. These paths are complete,
stop, break, `[s] Stop timer & quit`, a `space` timer on another task, and undo. On quit, Muster
waits up to 5 seconds for a running shortcut to finish before it exits. Quitting with `y` or `Q`
keeps the session running, so it does not run the "off" shortcut.

## Manual time entries & planned vs actual

In the Detail pane, press `T` to list the task's time entries. In that list:

- `a` adds an entry, `e` edits one, and `#` deletes one. `u` undoes the last change. Every
  change is written to the AuditLog. An edit (here or in the Shutdown review's time step)
  changes the times and the note only: a focus or timer entry keeps its source. A new entry is
  always `manual`.
- Accepted input (local time):
  - `45m note` ends now.
  - `09:00-10:30 note` is today. A range past midnight such as `23:30-00:15` ends the next day.
  - `09:00 45m note` is today.
  - `2026-12-14 09:00-10:30 note` and `2026-12-14 09:00 45m` use the given date.
- **Planned vs actual:**
  - Task rows show `30m/~45m` (tracked / estimate) once time is tracked.
  - The Detail pane shows `Tracked: 1h30m of ~45m (+45m over)`.
  - The time-entry list shows how much time is left or how far over the estimate you are.

## Weekly report & CSV export

Open the command palette (`ctrl-k` / `:`) and choose **Time: Weekly report**. The report shows
totals for the week (local Monday 00:00 to the next Monday):

- by **workspace**
- by **workspace / project**
- by **category**

Entries that cross the week boundary count only their time inside the week. A running timer
counts up to now.

Report keys: `[`/`]` change the week, `T` returns to this week, and `e` exports a CSV file.
The palette entry **Time: Export this week as CSV** also exports.

The export is written to `$XDG_DATA_HOME/muster/exports/time-week-<monday>.csv`. The file
follows RFC 4180:

- The columns are `entry_id,task_id,task_title,workspace,project,category,start,end,minutes,source,note`.
- Lines end with CRLF.
- A field that contains a comma, a quote, or a newline is wrapped in double quotes, and quotes
  inside it are doubled.
- A field that starts with `=`, `+`, `-`, or `@` gets a leading `'`, so spreadsheet apps do not
  run it as a formula.

## Notifications & reminders

Muster posts desktop notifications through `notify-rust` (macOS Notification Center, or
libnotify on Linux) for these events:

| Event | When |
|-------|------|
| Task due (timed) | `notifications.default_lead_min` before `due_at` (default 10 min) |
| Task due (date only) | `notifications.date_only_hour` local on the due date (default 09:00) |
| Time block | `default_lead_min` before the task's `start_at` |
| Calendar event | `notifications.event_lead_min` before start (default 5 min; skips all-day and cancelled events) |
| Focus session end | When the planned end is reached (it is stored in SQLite, so it fires even after a restart) |
| Daily Brief ready | Once per day, when the background brief is generated (`ai.brief_on_launch`: at launch, never before 06:00 local) |

**Sleep / wake coalescing.** A reminder older than `notifications.missed_grace_min` when Muster
first sees it counts as *missed*, for example because the Mac was asleep or Muster was closed.
If two or more reminders are missed, Muster sends **one** summary such as "3 missed reminders"
instead of a burst of old popups. A reminder older than `notifications.max_lookback_hours` is
ignored.

Each reminder fires once. Delivered keys are stored in the `notification_log` table, so a
restart or a second Muster instance on the same database does not notify twice. If you move a
due date or a time block, the reminder fires again for the new time. While the TUI is open, it
checks for reminders every 30 s. Only the process that holds the scheduler lease checks: the
background daemon when it runs (it also pushes a `reminder_fired` event that open TUIs show as a
toast), otherwise the first open TUI. See [daemon.md](daemon.md).

```toml
[notifications]
enabled = true          # master switch
backend = "desktop"     # or "log": write to the Muster log instead of posting
default_lead_min = 10
date_only_hour = 9
event_lead_min = 5
focus_end = true
daily_brief = true
missed_grace_min = 2
max_lookback_hours = 24

[focus]
work_min = 25
short_break_min = 5
long_break_min = 15
long_break_every = 4
extend_min = 5
```

**Stray terminal output.** On macOS, posting a desktop notification can make the system print a
line such as `muster[1234] ApplePersistence=NO` to standard error. While the TUI shows its
screen, Muster sends standard error to `$XDG_STATE_HOME/muster/logs/tui-stderr.log`, so such
lines never land on the screen. Standard error goes back to the terminal when the TUI exits,
suspends (`ctrl-z`), opens `$EDITOR`, or panics, so error messages stay visible.

Automated tests use a recording mock notifier and a fake clock. They never post real
notifications or run `shortcuts`. Release and development builds honour the
`MUSTER_NOTIFIER` environment variable, which overrides `[notifications].backend`:

- `none` or `off` posts nothing. Use it for sandboxed or scripted runs.
- `log` writes each notification to the log file instead of the desktop.
- `stderr` is a fake backend that posts nothing and writes one such line to standard error
  per notification.

An unknown value logs a warning and falls back to `[notifications].backend`.
