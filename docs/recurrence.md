# Recurring tasks & daily rollover

Muster repeats tasks with RFC 5545 recurrence rules (RRULEs) and rolls unfinished planned work forward each morning (SPEC §6.7, ADR-0003, ADR-0006).

## Creating a recurring task

Add `every:` (fixed schedule) or `every!:` (after completion) to a Quick-add capture:

```
Pay rent every:month on last
Stretch every!:3d
Team sync due:mon 10am every:mon
```

| Phrase | Rule |
|--------|------|
| `day` / `daily` | every day |
| `weekday` / `weekdays` | Monday to Friday |
| `week` / `weekly`, `month` / `monthly`, `year` / `yearly` | every week / month / year from the first date |
| `3d`, `2w`, `6m`, `1y`, `2 weeks` | every N days / weeks / months / years |
| `mon`, `mon,wed,fri` | on those weekdays |
| `month on 15`, `month on last` | on that day of the month (months without day 31 are skipped, as RFC 5545 specifies) / on the last day |
| `month on 1st mon`, `month on last fri` | on the nth weekday of the month |

As you type, the Quick-add preview shows the next 5 dates. If the capture has no `due:` or `sched:` date, the first matching date on or after today becomes a date-only due date.

To set, change or clear a rule on an existing task, open the task detail (`enter`), move to **Repeat**, and press `enter`. The editor accepts `every:…`, `every!:…`, a bare phrase (`month on last`), or a raw RRULE (`FREQ=WEEKLY;BYDAY=TU`). It shows a live preview of the next 5 dates. Leave the field blank (or type `none`) to stop repeating. The detail pane's **Next 5** line lists the dates after the current instance; for an overdue fixed (`every!:`) instance it starts after today, because completing it today skips the missed dates.

Raw rules follow RFC 5545 for `BYDAY`. A day number (an ordinal such as `1MO` or `-1FR`) only means something in monthly and yearly rules; in daily and weekly rules it is ignored, so `FREQ=WEEKLY;BYDAY=1MO` repeats every Monday, and the editor describes it as `weekly on Mon`. In a monthly or yearly rule, numbered and plain days can be mixed: `FREQ=MONTHLY;BYDAY=1MO,TU` repeats on the first Monday and on every Tuesday of each month (`monthly on the 1st Mon and every Tue`). The same rules apply to events read from calendar feeds.

## How instances are generated

- A recurring task is a hidden **series** (rule, mode, `EXDATE` exceptions, template) plus **one open instance** at a time. A database constraint enforces that limit, so instances never pile up while you are away.
- **`every:` (fixed):** completing an instance creates the next one at the first scheduled date after both the instance's date and today. If you finish a daily task 5 days late, you get one instance for tomorrow, not 5 missed ones.
- **`every!:` (after completion):** the next date is counted from the day you complete it. For example, `every!:3d` completed on the 7th comes back on the 10th.
- **Skip (`zs`):** cancels the current instance, records its date as an `EXDATE`, and creates the next instance (today's or a later occurrence). The series stays active.
- **Delete (`#`):** trashes the instance, records an `EXDATE`, and creates the next instance. Deleting never ends a series.
- **Cancel (`sc`):** cancels the instance and ends the series.
- Wall-clock times are preserved in your local IANA timezone across DST changes. A `9am` deadline stays at 09:00 local before and after the clocks change. Dates are computed on the civil calendar, so a DST transition never moves an occurrence to another day.

## Editing an instance: "this instance" vs "this and following"

Editing a field of an open recurring instance (title, dates, priority, project, estimate, …) opens a prompt:

- **This instance** (`i`): only this instance changes. Later instances still use the series template.
- **This and following** (`f`): the series splits at this occurrence. The original series is ended, and completed instances keep pointing at it unchanged. A new series, whose template is your edited task, continues from this date.

Changing the rule in **Repeat** always applies to this and following. Only an open task's rule can be changed: on a completed, cancelled or trashed instance, **Repeat** is refused with a warning, because that instance is history and changing the rule from it would end the live series. Submitting the current rule unchanged does nothing and says `Repeat unchanged`.

## Daily rollover

At day start (when Muster launches, and again at local midnight while it runs), unfinished non-recurring tasks whose scheduled date (`scheduled_for`) is before today move to today:

- `rollover_count` increments, and rows and the detail pane show a `↻ rolled n×` badge (`>> rolled nx` with `icons = "ascii"`).
- Hard due dates (`due_at`) are never changed. Recurring instances never roll over because they follow their own schedule.
- Rollover is idempotent: running it again on the same day changes nothing. The TUI records the day only after the job succeeded; a failed run (for example a locked database) is retried a minute later.
- After 3 rollovers the badge turns into a warning, and the task is flagged for the Shutdown review ("still relevant? defer / someday / delete").

You can undo recurrence changes (complete, skip, delete, split, set rule) with `u`. Rollover moves are also recorded in the audit log, which shows in each task's Activity timeline.
