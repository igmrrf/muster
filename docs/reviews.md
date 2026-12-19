# Shutdown & Weekly reviews

The Review screen (`7`, or `gr`) hosts two guided wizards (SPEC §3.2, §11 #4):

- **Shutdown review** (end of day): triage what is left today, deal with tasks that keep
  rolling over, check the time you logged, produce a summary of the day (copyable as a standup
  note), and look at tomorrow.
- **Weekly review**: sweep the Inbox, check waiting and parked work, look at project health
  and the week's numbers, and produce a weekly summary.

Both work offline and without an AI key. The summary steps then show the deterministic
template instead of an AI reply.

## Opening a review

| How | Result |
|-----|--------|
| `gr` | The Review screen with the picker. An open wizard is closed. |
| `grs` / `grw` | The picker's `s` / `w`, so the Shutdown / Weekly review opens directly. |
| `7` | The Review screen. An open wizard is kept, so you can jump out (to Triage, the Planner or a project) and come back to the same step. |
| Command palette (`ctrl-k`) | "Shutdown review" / "Weekly review". |

SPEC §3.2 mentions `R` for the shutdown review. `R` stays **sync / refresh now**, because the
§12.4 keymap table wins.

## Moving through a wizard

| Key | Action |
|-----|--------|
| `n` / `]` | Next step. On step 5 it finishes the review (toast "… review complete"). |
| `N` / `[` | Previous step. |
| `j` / `k` | Move the row cursor. |
| `gg` / `G` | First / last row of the step (the wizard cursor, not the task list's). |
| `esc` | Back to the picker. |
| `u` / `ctrl-r` | Undo / redo. Every change a wizard makes is one undoable batch on the session undo stack. |

Global keys keep working inside a wizard (`1`–`7`, `g…`, `?`, `ctrl-k`, `b`, `R`, `q`).

The wizard's data follows the active context (`@`). It reloads after every change (yours,
an undo, or another process writing the database), so a row disappears once it is dealt with.

## Shutdown review

| Step | Shows | Keys |
|------|-------|------|
| 1 Incomplete today | Open tasks scheduled for today or earlier, or due today or earlier (overdue included). Deferred and `someday` tasks are left out, and so are stale rolled tasks (step 2). | `x` done · `>` tomorrow · `zt` / `zw` / `zm` / `zd` defer until tomorrow / next week / next month / a date you type · `ss` someday |
| 2 Stale rolled tasks | Open tasks rolled over **3 or more** times (`rollover_count >= 3`, §6.7), not deferred and not parked in `someday`, most-rolled first, with the prompt "Still relevant? [d] Defer  [s] Someday  [#] Delete  [→] Keep". | `d` defer a week · `s` someday · `#` delete (asks first: `y` confirms, any other key cancels; the task goes to Trash) · `→` / `l` keep · `x` done · `z*` defer |
| 3 Time & focus | Today's time entries (start, end, duration, source), the total tracked today and the focus-session part of it. Below them, today's tasks with no time logged yet. | `a` log time on the row's task (`45m note`, `09:00-10:30 note`, …) · `e` / `enter` open the task's time entries to adjust or delete one |
| 4 Daily summary | A summary of **today**, the day being shut down: today's completions, what is still in progress or due, and the time tracked today (the same entries as step 3). AI when configured and the workspaces allow it, otherwise the template. | `enter` / `o` show the overlay again · `r` regenerate · `y` copy (OSC 52) |
| 5 Tomorrow | Tomorrow's meetings (cancelled ones hidden) and the open tasks due or scheduled tomorrow. | `P` open the Today screen on tomorrow with the Planner proposal |

Notes:

- `>` sets `scheduled_for` to tomorrow. If the task's due date is today or earlier, the due
  date moves to tomorrow as well: same local time for a timed due, 17:00 for a date-only due.
  The rollover job never moves a due date. Here you move it explicitly, and `u` undoes it.
- **Keep** dismisses the task for this review only. It does **not** reset `rollover_count`,
  so the task is flagged again in the next review while it keeps rolling.
- **Defer** sets `defer_until` (09:00 on the target day), the same as `zt` / `zw` / `zm` in
  lists. A deferred task drops out of steps 1 and 2 until then; its `rollover_count` is
  unchanged.

## Weekly review

| Step | Shows | Keys |
|------|-------|------|
| 1 Inbox sweep | The number of untriaged Inbox tasks. | `T` / `enter` start Triage on the Inbox screen (`7` brings you back) |
| 2 Waiting & someday | `waiting` tasks with whom they wait on and their age in days, oldest first; then **stale someday** items. | `f` follow up (schedule today, stays `waiting`) · `o` reopen (status `next`) · `c` archive (status `cancelled`) · `x` done |
| 3 Project health | Active (non-archived) projects grouped by workspace, with open / next / done counts. A project with **no open task in `next` status** is flagged "! no next action". | `enter` open the project's tasks |
| 4 Weekly stats | Tasks completed this week, the completion streak, and the time logged this week by workspace, project and category. | — |
| 5 Weekly summary | The weekly review summary: AI or template. | `enter` / `o` · `r` · `y`, as in the Shutdown review |

Definitions:

- **Week:** Monday 00:00 to next Monday 00:00 in local time. This is the window the weekly
  summary uses (ticket 23), so the stats and the summary always cover the same days.
- **Waiting age:** whole days since the task entered `waiting` (from its status history in the
  audit log). Other edits (a follow-up, a note) and an undo do not reset it. The daemon prunes
  audit rows after 90 days, so a task whose status rows are gone and that is older than that
  shows `90d+` (at least 90 days), not its age since creation.
- **Stale someday:** a `someday` task that has been `someday` for **30 days or more**, counted
  the same way: archiving it and pressing `u` keeps it on the list.
- **Streak:** consecutive local days with at least one completion. It counts back from today,
  or from yesterday when nothing is done yet today.

## Summaries, AI and privacy

The summary steps reuse the ticket 23 summary flow ([ai.md](ai.md#summaries-daily-brief-daily--standup-weekly-and-feed-digest)):

- The Shutdown review asks for the `daily` kind: completions and tracked time from today
  00:00 to now, and today's events, so it describes the same day as step 3. (The `standup`
  kind covers yesterday's work and is meant for the morning; use `muster summary --standup`
  for that.) The Weekly review asks for the `weekly` kind (this week).
- A valid cached AI reply shows at once with zero requests. Otherwise the request goes through
  the usual consent, budget and `ctrl-p` preview path and streams into the overlay. `esc`
  cancels a streaming reply, shows the template and caches nothing.
- Workspaces with `ai = false` (or pinned to another provider) are never sent. Their events
  appear only as anonymous `Busy` slots. When nothing in the context may be sent, or no AI
  provider is configured, the template is shown and nothing is sent.
- Closing the overlay keeps its text on the step. `y` copies it from there with OSC 52. The
  overlay owns the keys while a reply streams, so the step cannot be left mid-stream: `esc`
  cancels, and the step then keeps the template it shows.
- A change made after the summary was shown (completing a task, logging time, an undo, or
  another process writing) makes that text stale: the next visit to the summary step
  regenerates it (a new request, or the template) instead of showing the cached text.
- The step shows the text from the top. When it does not fit (for example at 80×24), the last
  row reads `… (enter for the full summary)`; `enter` opens the scrollable overlay. A long
  `Template · …` label drops its `(why …)` detail to stay on one row; the overlay shows it.
- The summary period uses the review's zone (`calendar.tz`, the zone of the wizard's data),
  so it describes the same day or week as the other steps. Home and `b` keep the system zone.

## Undo

Every change goes through the same task and time-entry operations as the rest of the app.
Each one is a single audited batch: complete, tomorrow, defer, someday, delete, follow up,
reopen, archive, and time-entry add, edit or delete. `u` undoes it and `ctrl-r` redoes it,
inside the wizard too. **Keep** changes nothing in the database, so there is nothing to undo.
