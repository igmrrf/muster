# Today & Calendar

Muster's Today screen (`2`) and Calendar screen (`5`) show local calendar events and time-blocked
tasks on one timeline (SPEC §6.3, §8.1). Events can be local, mirrored from Google Calendar or
from read-only ICS subscriptions, and task time blocks sync to Google as single events; see
[`calendar-sync.md`](calendar-sync.md). Events of calendars with `visible = false` are not drawn,
but still block the planner when `blocks_planner` is set. Edits to read-only events (ICS, other
people's invites) are refused.

The TUI loads events from 400 days before to 400 days after today (this covers the Google sync
window of −30 to +180 days). When you move the Today or Calendar screen to a period outside that
window (`gd`, `[` / `]`, the mouse), it also loads the events of the viewed period plus 120 days
either side, so far-off events still show. Moving within that range loads nothing more.

All times are shown in your local time zone (the `TZ` environment variable, else the system zone),
never UTC. Days are real local days, so daylight-saving days are 23 or 25 hours long; the timeline
rows follow the wall clock.

## Today (`2`)

```
Today · Tue 15 Dec                               Tasks
allday ▇▇ Release freeze                         OVERDUE (1)
09:00  ▇▇ Standup (Meet)                         ▸ ○ !4 Renew SSL cert            -1d
09:30  ░░ Fix webhook retry ~45m                 DUE TODAY (1)
11:00  ▇▇ 1:1 check-in                             ◐ !3 Fix webhook retry       14:00
11:30  ▇▇              ▇▇ Design sync            SCHEDULED (2)
12:00▸ ── now ─────────▇▇                          ○ !3 Review PR 482           13:00
13:00  ░░ Review PR 482 ~30m                     UNSCHEDULED NEXT (1)  S schedule
 Capacity: 3h15m planned / 9h45m available · 5 meetings · focus 1h20m logged
```

- **Timeline (left):** `▇` calendar events, `░` time-blocked tasks (tasks with a start and end).
  Overlapping blocks sit side by side. The `── now ──` line marks the current time. Blocks use
  their workspace colour; events from workspaces outside the active context (`@`) are dimmed, and
  their tasks are hidden. All-day events sit in the `allday` lane. Events that cross midnight show
  on both days.
- **Task pane (right):** open tasks bucketed into **OVERDUE** (due before the day),
  **DUE TODAY**, **SCHEDULED** (scheduled for the day or time-blocked on it), and
  **UNSCHEDULED NEXT** (`next` / in-progress tasks with no schedule). It is a normal task list:
  every `[lists]` key (`x`, `e`, `d`, …) works on the selected row.
- **Capacity bar:** *planned* is the sum of estimates of DUE TODAY + SCHEDULED tasks (the block
  length when a time-blocked task has no estimate). *Available* is the free time inside the
  in-context workspaces' `work_hours` after subtracting busy (`blocks_planner`, opaque) events
  from every workspace; transparent all-day events (holidays) do not block, opaque all-day events
  block the whole day. *Meetings* counts timed events on the day; *focus* sums logged time entries.
  The planned figure turns amber when it exceeds what is available. On narrow terminals (80
  columns) the bar uses a compact form: `Cap 3h15m/9h45m · 5 mtg · 1h20m focus`.

The task pane has focus when you open Today; press `tab` to focus the timeline.

## Calendar (`5`)

`v` cycles the views:

| View | Shows |
|------|-------|
| 3-day | Three day columns with 30-minute rows. |
| Week | Monday–Sunday columns, 30-minute rows, the all-day lane on top, and `⚑n` flags in the day header for tasks that only have a due date. |
| Month | A grid with `●` event and `○` task counts per day (and the first titles when cells are tall enough). `enter` opens that day on the Today timeline; `backspace` returns. |
| Year | A contribution-style heatmap of completed tasks plus focus hours per day (`·░▒▓█`, ASCII `.-+*#`). `enter` opens the month. |

`[` / `]` (or `N` / `n`) move one period; `T` returns to today; `gd` jumps to a date.

## Time blocks

On the Calendar time grids and the focused Today timeline:

| Key | Action |
|-----|--------|
| `j` / `k` | Move the cursor by 30-minute rows (`h` / `l` change day on the Calendar; on Today they cycle overlapping blocks) |
| `a` | Create a 30-minute block at the cursor. Type a title for an event; start with `t:` to create a time-blocked task instead. A word starting with `https://` becomes the meeting link. |
| `m` | Move the block under the cursor: `j`/`k` 15 minutes, `h`/`l` one day, `+`/`-` resize, `enter` (or `m`) saves, `esc` cancels. |
| `+` / `-` | Grow or shrink the block by 15 minutes. Blocks can never be shorter than 15 minutes, so the end always stays after the start. |
| `o` | Join the meeting / open the block's link. Only `http://` and `https://` links are opened. |
| `enter` | Task blocks open the Detail pane; events show a summary. |
| `u` / `ctrl-r` | Undo / redo any create, move, or resize (each is one AuditLog batch). |

On the Today task pane, `S` schedules the selected task at the next free slot of the viewed day:
the earliest gap inside its workspace's `work_hours` that fits its estimate (30 minutes when unset;
quick wins under 25 minutes take at least 15), avoiding busy events (with a 10-minute buffer) and
other time blocks, aligned to 5 minutes and never before now. It does not apply the daily focus cap.
`P` runs the full planner and opens Proposal mode; see [planner.md](planner.md).

Moving a task block to another day also updates its scheduled date. All-day events cannot be moved
as time blocks.

### Mouse

Click a block or slot to select it; click the selected Month or Year cell again to drill in. Drag a
block to move it in 15-minute steps (across day columns too); drag its last row to resize it. The
grid holds still while you drag, so the block lands where you drop it. The
scroll wheel moves the time cursor (weeks on Month, days on Year). Task lists scroll with the wheel.

## Opening links

`o` hands the link to the platform launcher (`open` on macOS, `xdg-open` elsewhere). Set
`MUSTER_URL_OPENER` to a command to use instead, for example a script that logs the URL.
Links that are not `http`/`https`, or that contain spaces or control characters, are refused with
a warning toast.
