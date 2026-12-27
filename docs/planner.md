# Planner (auto-schedule)

Muster's planner turns your open tasks into a **proposal**: time blocks placed in the free time of
your work day. It is deterministic. The same tasks, events, settings and clock always produce the
same proposal. It runs in `muster-core` with no I/O, so the TUI, `S` and `muster plan` all share
it (SPEC §6.6).

Nothing is written until you accept. Accepting writes every block in **one** SQLite batch, so a
single `u` (undo) removes the whole proposal.

## Where to use it

| Entry point | What it does |
|-------------|--------------|
| `P` on Today | Plans the viewed day and opens Proposal mode. |
| `P` on Calendar | Plans the current period: the 3 visible days in the 3-day view, otherwise the Monday–Sunday week of the cursor. |
| `S` on Today (task pane) | Places the selected task in the earliest free slot of the viewed day at once (undo with `u`). |
| `muster plan` | Prints the proposal for today; `--day DATE`, `--week`, `--apply`, `--json`. See [cli.md](cli.md). |

## Proposal mode

```
 Proposal · Day · Mon 14 Dec                     Unplaced (1)
09:00 ▇▇ 09:00-09:30 Standup                     ○ #5 Rewrite ledger
09:30 ▒▒ 09:40-10:25 Fix webhook retry 45m high    needs 4h; max slot 2h50m — press B to break down
10:00 ▒▒ 10:25-10:50 Review PR #482 25m high
11:00 ▇▇ 11:00-11:30 1:1 with lead                Selected #1 Fix webhook retry
12:00 ▒▒ 12:00-13:30 Write Q1 roadmap draft …      Mon 14 09:40-10:25 · 45m high
 PROPOSAL  Day · 4 blocks · 3h10m  j/k select · enter accept · x reject · w week · r AI · esc cancel
```

- `▒` ghost blocks are the proposal, `▇` calendar events, `░` existing time blocks.
- Flags after a ghost block: its length (`~30m?` when the estimate was missing), its energy band,
  `off-peak` (placed outside its preferred band) and `⚠ past due` (a timed deadline could not be
  met).
- The **Unplaced (N)** drawer lists every candidate that did not fit, with a one-line reason, and
  the focus-cap usage per workspace (`@acme 3h10m / 6h`).

| Key | Action |
|-----|--------|
| `j` / `k` | Select the next / previous ghost block. |
| `x` | Reject the selected ghost block and re-plan the freed time (a task that hit the cap can take it). The task stays out of this proposal, also after `w`. After a validated AI re-roll, `x` only removes the block and keeps the AI layout. |
| `w` | Toggle Day ↔ Week. Week plans Monday–Sunday day by day, starting today. |
| `enter` | Accept: write all ghost blocks in one undoable batch. |
| `r` | AI re-roll: the reply must pass `validate_proposal`; any failure keeps the deterministic proposal with an error toast. See [ai.md](ai.md#planner-re-roll-plan). |
| `esc` | Cancel. Nothing is written. |

When there is nothing to plan, `P` shows **Nothing to plan** and does not open the mode. A past day
cannot be planned.

## Rules

### 1. Scope and work hours

- Candidates come from the active context. A parent workspace includes its children; `@all`
  includes everything. `muster plan` always uses `@all`.
- A task is only placed inside **its own workspace's** `work_hours`. A child workspace inherits its
  parent's hours unless it sets its own.
- Defaults (change them per workspace in Settings → Workspaces):

  | Workspace kind | Work hours | Daily focus cap |
  |----------------|------------|-----------------|
  | `company`, `client`, `product` | Mon–Fri 09:00–18:00 | 6h |
  | `personal` | Mon–Fri 18:30–21:30 | 2h |
  | `personal` | Sat–Sun 09:00–17:00 | 4h |

- The **daily focus cap** limits task time blocks per workspace per day: existing blocks (by start
  date) plus proposed ones. Calendar events do not count against the cap; they only take time away.

### 2. Candidates

Included, if the task is `todo`, `next` or `in_progress` and has no time block yet:

- `in_progress` or `next` tasks,
- overdue tasks and tasks due on or before the last planned day + 3 days,
- tasks scheduled (`scheduled_for`) on or before the last planned day.

Never included: `inbox`, `waiting`, `someday`, `done`, `cancelled`, deleted tasks, tasks already
time-blocked, tasks deferred past the last planned day, tasks rejected with `x`, and tasks blocked by
an open prerequisite that is neither time-blocked nor itself a candidate (for example a `waiting`
prerequisite). Such blocked tasks are left out silently; they do not appear in the drawer.

A task without an estimate is planned at `default_estimate_min` (30 minutes) and shown as `~30m?`.

### 3. Free time, buffers and sizing

- Free time = work hours − busy calendar events − existing time blocks.
- Busy events are events with `blocks_planner = true` from **any** workspace, so a personal
  appointment also blocks your work day. Each one is padded by `event_buffer_min` (10 minutes)
  before and after. Cancelled and `transparent` (free) events never block. An `opaque` all-day event
  (for example OOO) blocks the whole day.
- Consecutive task blocks keep `task_buffer_min` (0 minutes) between them.
- Block starts align to a 5-minute grid. Today is planned from the next 5-minute mark after now.
- A task is **never split**: it gets one block of its full estimate, or none. Quick wins (estimate
  under `min_block_min` = 25 minutes) take at least 15 minutes and may use gaps of 15–24 minutes.

### 4. Order and placement

1. Tasks are placed in order of **effective urgency**, highest first. A prerequisite inherits the
   urgency of its most urgent dependent, and is always placed before its dependents. A dependent
   starts no earlier than its prerequisites' end (+ task buffer). Ties: own urgency, then task id.
2. **Energy bands** (soft): `high` 08:00–12:00, `medium` 12:00–15:30, `low` 15:30–22:00. The block
   goes in the earliest slot that **starts** inside the task's band. A task without an energy level
   takes the earliest slot of the day. If its band has no room, it takes the earliest slot anywhere
   and is flagged `off-peak`.
3. **Timed deadlines** (`due_at` with a time): the block must end by the deadline. Order of
   preference: its band before the deadline, then any slot before the deadline, then the earliest
   slot at all, flagged `⚠ past due`.

### 5. Overflow, Week mode and `S`

- Day mode places what fits. Everything else lands in **Unplaced (N)** with one reason:

  | Reason | When |
  |--------|------|
  | `needs 2h; max slot 1h10m` | The task is longer than the largest usable free slot of the day (gaps shorter than `quick_win_min` do not count). It wins over `cap reached` while the cap still has room, because it would not fit even then. In Proposal mode the reason ends with the key bound to AI breakdown (`— press B to break down` by default); `muster plan` prints the reason without a key. |
  | `cap reached: @personal 2h limit` | Placing it would exceed the workspace's daily focus cap. A cap that is already used up always wins. |
  | `no free slot` | It would fit an empty day, but the free time is used up (or the day has no free time at all). |
  | `blocked by <title>` | A prerequisite in the proposal could not be placed (cascade skip), or the tasks depend on each other in a cycle. |

  Accepting never changes unplaced tasks.
- **Week mode** plans one day at a time from today. Unplaced tasks spill to the next day. A task
  with a future `scheduled_for` is never placed before that date.
- **`S`** places one task in the earliest free slot of the viewed day. It keeps work hours, event
  buffers, existing blocks and the `now` cutoff, starts no earlier than the end (plus
  `task_buffer_min`) of any time-blocked open prerequisite, ignores energy bands and **bypasses the
  daily focus cap**. When an open prerequisite has no block yet, it still places the task and the
  result toast says so (`Scheduled #5 … - needs #3 first - u undo`). Without a slot it shows the reason. Undo with `u`.

## Accepting, undo and Google Calendar

`enter` (or `muster plan --apply`) sets `start_at`, `end_at` and `scheduled_for` on every proposed
task in one audited SQLite transaction. If any task changed meanwhile (completed, deleted or
already scheduled), the whole write is rolled back and nothing changes.

When a task's workspace (or its parent) has an enabled, writable Google calendar, each block also
queues a `sync_outbox` row (`provider = google`, `operation = upsert_time_block`) for the sync
engine. With no linked Google calendar, nothing is queued. The queue rows are part of the same
batch, so `u` removes them together with the blocks.

## Configuration (`config.toml`)

```toml
[planner]
default_estimate_min = 30   # estimate for tasks without one (shown as ~30m?)
event_buffer_min = 10       # padding before and after blocks_planner events
task_buffer_min = 0         # gap between consecutive task blocks
min_block_min = 25          # minimum block for normal tasks
quick_win_min = 15          # floor for quick wins (estimate < min_block_min)
grid_min = 5                # start-time alignment
lookahead_days = 3          # due within the last planned day + N days are candidates
energy_high = "08:00-12:00"
energy_medium = "12:00-15:30"
energy_low = "15:30-22:00"
```

Invalid values (a zero grid, a band whose start is not before its end) are reported by
`muster doctor` and at startup with the `planner.<field>` path.

## Validator (`validate_proposal`)

`muster_core::validate_proposal(input, span, blocks)` checks any schedule against the same rules and
returns every violation as a typed `ProposalViolation`:

| Violation | Meaning |
|-----------|---------|
| `OccupiedSlot` | Overlaps a busy event, an existing block or another proposed block. |
| `Buffer` | Inside the event buffer or the task buffer. |
| `OutsideWorkHours` | Not fully inside the task's workspace work hours. |
| `CapExceeded` | Existing + proposed blocks exceed the workspace's daily focus cap. |
| `DependencyOrder` | Starts before a prerequisite ends, or the prerequisite is not scheduled. |
| `Split` / `WrongDuration` / `BelowMinBlock` | More than one block per task, a partial block, or a block under the minimum. |
| `OffGrid`, `BeforeNow`, `OutsideSpan`, `TooEarly` | Not on the 5-minute grid, in the past, outside the planned days, or before `scheduled_for` / `defer_until`. |
| `UnknownTask`, `NotPlannable` | Missing task, excluded status, or already time-blocked. |

Planner output always passes the validator (checked by property tests). AI re-rolls
must pass it too, or Muster falls back to the deterministic proposal.

## How the worked examples are read

The five worked example days in the planner rules are golden tests
(`crates/muster-core/tests/planner_golden.rs`). Where the examples leave room, these readings are
used, chosen to match SPEC §6.6:

1. **Energy band fit means the block starts inside the band.** Example 5 places a `high` task at
   10:10–13:10 and a `medium` task at 13:10–16:10 without `off-peak`, so a block may run past its
   band's end. Example 1 starts the `medium` task at 12:00, where its band begins.
2. **The breakdown hint compares with the day's free slots before this plan's own placements.** In
   Example 2 the changelog (30m) shows `no free slot` although only 10-minute gaps remain, because a
   30-minute slot existed before other tasks took it. The payout refactor (2h > 1h10m) gets the
   breakdown hint. The hint also wins over `cap reached` while the cap has room left; once the cap
   is used up, `cap reached` wins. Gaps shorter than `quick_win_min` (15m) are unusable and never
   count as the max slot, so a day with only such gaps, or no free time at all (Example 5 Monday,
   OOO), reports `no free slot`.
3. **Urgency order is the cached task urgency** (SPEC §5.5). The fixtures inject urgencies that
   follow each example's listed order. Ties fall back to task id.
4. **Blocked tasks with an unplannable prerequisite are excluded, not unplaced** (Example 3 `T3`).
5. **Unstated clocks:** Example 4 uses `now = 08:30`; Example 5 uses Monday 08:00 and is tested over
   both the 3 listed days and the full Monday–Sunday week (same result).
6. **Quick-win floor:** a quick win's block is `max(estimate, 15)` minutes (Example 2: a 15-minute
   task in a 20-minute gap).
7. **Cap accounting:** existing blocks count by their start date, for every task that is not
   deleted or cancelled (done tasks keep their block).
8. **Transparent timed events** do not block either, matching all-day `transparent` events and the
   Today capacity bar.

## Limits

- `muster plan --apply` has no CLI undo; the batch id is printed in `--json` (`undo_batch_id`), and
  the TUI undo stack only covers its own session.
- Undoing an accepted proposal removes still-queued Google outbox rows. Once the sync engine has
  pushed a block, undo does not delete the remote event.
