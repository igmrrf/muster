# Muster Keymaps

Muster ships with Vim-style default keybindings alongside arrow keys (`h j k l` and `← ↓ ↑ →`). Every binding is remappable in `~/.config/muster/keys.toml` (or `$XDG_CONFIG_HOME/muster/keys.toml`).

## Dispatch Precedence

```
Modal / Overlay  →  Focused Pane  →  Screen  →  Global
```

Pressing a prefix key (`g`, `p`, `s`, `z`, `!`) displays a which-key continuation popup after 300 ms.

## Default Keybindings

### Global (`[global]`)

| Key | Action |
|-----|--------|
| `1`–`7` | Switch screens (Home, Today, Inbox, Tasks, Calendar, Feeds, Review) |
| `tab` / `shift-tab` | Cycle focused panes |
| `ctrl-b` | Collapse / expand left navigation rail (`rail` preset) |
| `ctrl-k` / `:` | Open command palette (`nucleo` fuzzy search); type `/words` for global FTS5 search over tasks, events, and feed items, or `?question` then `enter` for Ask Muster |
| `a` | Context-aware quick-add |
| `A` | Bare quick-add |
| `/` | Live filter using the query language ([`queries.md`](queries.md)); malformed queries show an inline error |
| `?` | Help overlay |
| `,` | Settings |
| `@` / `gc` | Switch workspace context |
| `b` | Daily Brief: jump to the Home brief and open the Brief overlay (cached AI brief, a new streamed one, or the template) |
| `R` | Sync / refresh now: reloads the store, syncs integrations with an immediate outbox flush (via `muster daemon` when it runs) and asks a connected daemon to refresh feeds |
| `u` / `ctrl-r` | Undo / redo |
| `f` | Focus mode: start a Pomodoro on the selected task (auto-stops any other timer or session), or return to the running session when it is on that task |
| `ctrl-s` | Scramble (privacy) mode |
| `backspace` | Navigate history back |
| `esc` | Back out / close overlay |
| `q` | Quit prompt (timer-aware: `y` keep timer running & quit, `s` stop timer & quit, `esc` cancel) |
| `Q` | Quit immediately (any running timer keeps running in SQLite; next launch re-attaches) |
| `ctrl-z` | Suspend to shell |
| `gg` / `gt` / `gi` / `gp` / `gw` / `gd` / `gr` / `gc` | Go-to: top / today / inbox / projects / workspace / date / review / context |
| `gv` | Go to saved views / smart lists (palette pre-filtered to `View:`) |
| `gr` then `s` / `w` | Review picker; `grs` opens the Shutdown review, `grw` the Weekly review (see [reviews.md](reviews.md)) |

### The hint line

Every screen has one hint line at the bottom. It shows the screen's keys first, then the
global ones, and leaves out whole hints (never part of one) when the terminal is narrow.
`help` and `quit` stay on the line down to 60 columns; from 80 columns the command palette key
does too. Proposal mode, block move mode and the Home layout editor read their own keys, so
there those come first.

In the `rail` and `bento` presets the line shares its row with the status text (running timer,
open and inbox counts, sync state). When both do not fit, those keys and the screen's own mode
keys get their room first. Then the timer title is shortened, the counts are left out if that is
not enough, and the other hints use what is left.

The `cockpit` preset names the screen keys as a range (`1-7 screens`); with one of them unbound
or after a remap it lists what is bound (`1-5 7`, `1 2 4-7`, `alt-a..alt-g`), and it leaves the
hint out when the keys form more than two runs.

The `bento` and `cockpit` navigation bars show each screen's key next to its name. No entry is
cut when the bar is too narrow: key names longer than one character are left out first, then
the entries move closer together and Settings reads `Set`, then the other keys are left out.
Right of the entries `cockpit` shows the workspace, sync state and clock as far as they fit.

### Notifications and the terminal pane

| Key | Action |
|-----|--------|
| `j` / `k` | Notifications (command palette: "Notifications"): scroll |
| `R` | Notifications: reload fired reminders; with a GitHub account configured it also syncs GitHub notifications, and only then the footer says `sync & refresh`. A single key bound to `refresh` works too and is the one the footer shows |
| `ctrl-t` | Open a terminal pane: a split below Muster, or a new Rex window / tmux window at Full size (a full-screen subshell outside Rex and tmux) |
| `ctrl-y` | Toggle the pane size between split and full. In Rex this acts on the pane `ctrl-t` opened, including a window opened at Full size: that window is moved below Muster as a split |

### In-pane search and the command palette

Long panes and overlays take `/` for incremental in-pane search: the help overlay, Feeds
sources and items, the Home layout editor lists, the Settings Appearance / Workspaces /
Home layout / Sync lists, the Notifications modal and the time-entry list (`T`). Type to jump
to the first match, `enter` keeps the query, `n` / `N` jump to the next / previous match and
`esc` clears the search (a second `esc` then closes the overlay). The query and its matches
belong to the list they were typed on: switching Settings tab, entering or leaving the
workspace field editor, or switching Feeds source clears it, and a list refresh re-runs it
against the new rows. The Settings AI tab is a status panel with single-key actions, not a
list, so it has no `/` search: `/` (and a remapped `filter` key) does nothing there. On task
lists `/` stays the query-language filter.

The command palette (`ctrl-k` / `:`) is a text input: the typed query **is** its in-pane
filter, so it has no separate `/` search and no `n` / `N` (those letters are typed into the
query). A leading `/` switches it to global FTS5 search over tasks, events and feed items.
Move between results with `down` / `up` or `ctrl-n` / `ctrl-p`; `ctrl-u` clears the query,
`enter` runs the selected result and `esc` closes. A query wider than the palette scrolls to
keep its end visible.

### Lists (`[lists]`) — Tasks, Inbox list, Today task pane

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Move selection |
| `G` | Jump to bottom |
| `enter` / `l` | Open task detail |
| `x` | Mark done |
| `space` | Start / stop: toggles `in_progress` / `todo` and the task timer (starting auto-stops any other running timer) |
| `e` / `E` | Edit title inline / open in `$EDITOR` (front-matter + markdown round-trip) |
| `d` / `D` | Set due date / scheduled date |
| `>` / `<` | Push due date ±1 day |
| `t` | Edit tags (auto-creates new tags) |
| `m` | Move workspace / project (`@ws +project`; an unknown workspace or project is refused with a warning, nothing moves) |
| `c` | Set category: a known name (any case) is assigned, blank clears. An unknown name asks `Create category 'X'?`: `y` / `enter` creates it and assigns it (one undoable change), `s` uses the suggested close match, `n` / `esc` cancels and nothing is created. Works on a visual selection too |
| `p0`–`p4` | Set priority (none to urgent) |
| `st` / `sn` / `sp` / `sw` / `ss` / `sc` | Set status: todo / next / in-progress / waiting / someday / cancelled |
| `zt` / `zw` / `zm` / `zd` | Snooze: tomorrow / next week / next month / custom date |
| `zs` | Skip recurring occurrence (records an `EXDATE`, creates the next instance; see [recurrence](recurrence.md)) |
| `za` / `zo` / `zc` | Toggle / open / close folds (Tree view) |
| `v` / `V` | Visual select / select all |
| `J` / `K` (`H` / `L`) | Reorder items in List layout (Board: move the card to the previous / next status column, undoable) |
| `w` | Cycle Tasks layout: List → Board → Tree |
| `y` | Yank task (OSC 52 clipboard) |
| `o` | Open external URL |
| `#` | Soft-delete task (with undo toast; on a recurring instance also records an `EXDATE` and creates the next instance) |
| `X` / `r` | Toggle Trash view / restore selected task(s) from Trash |
| `ctrl-g` | Cycle group-by (none, status, due bucket, project, workspace, category, tag) |
| `i` | Show urgency score breakdown |
| `B` | AI task breakdown: suggested subtasks in a checklist (declined with a notice when the task's workspace has `ai = false`, is pinned to another AI provider, or is outside the active context) |
| `!1`–`!9` | Run configured shell shortcuts (`MR_TASK_ID`, `MR_TASK_URL`) |

### Tasks Layouts (`w` on Tasks)

**Board** — Kanban columns `INBOX`, `TODO`, `NEXT`, `IN PROGRESS`, `WAITING`, `DONE` (someday / cancelled are hidden). Optional WIP limits come from `[board] wip_limits` in `config.toml` (default `in_progress = 3`); an exceeded column header turns amber and shows `WIP!`.

| Key | Action |
|-----|--------|
| `h` / `l` (or `←` / `→`) | Focus previous / next column |
| `j` / `k` | Move within the column |
| `H` / `L` | Move the card (or visual selection) to the previous / next status column — persisted and undoable with `u` |
| `enter` | Open task detail |
| mouse | Click a card to select it; drag it onto another column to change its status (best-effort) |

**Tree** — project → task → subtask outline; three levels are expanded by default and deeper levels start folded (`[+N]`).

| Key | Action |
|-----|--------|
| `za` | Toggle the fold under the cursor (on a leaf: its parent) |
| `zo` | Open the fold under the cursor |
| `zc` | Close the fold under the cursor (on a leaf: its parent, cursor jumps to it) |

### Saved Views & Smart Lists (command palette)

`gv` (or `ctrl-k` then `View:`) lists the 11 built-in smart lists — **Next up**, **Today**, **Overdue**, **This week**, **Waiting**, **Someday**, **No due date**, **Quick wins**, **Low energy**, **Assigned to me (external)**, **Recently completed** — plus your saved views. Palette actions: `View: Save current filter as view...` (captures the active view, the `/` filter, and the layout), `View: Edit active view query...`, `View: Rename active view...`, `View: Delete active view` (custom views only; undo with `u`), and `Layout: List / Board / Tree`. `esc` on the Tasks list clears the `/` filter first, then the active view.

### Quick-Add Modal (`a` context-aware / `A` bare)

| Key | Action |
|-----|--------|
| `enter` | Save task and close modal |
| `shift-enter` | Save task and open Detail pane |
| `ctrl-enter` | Save task and keep modal open for rapid multi-capture |
| `tab` / `↑` / `↓` | Fuzzy autocomplete (`@workspace`, `+project`, `#tag`, `^category`) |
| `y` / `s` / `n` | Confirm create / accept fuzzy suggestion / cancel on unknown entity prompt |
| `ctrl-a` | Parse with AI: rewrites the input as quick-add syntax so the chips show the result; nothing is saved until `enter`. Declined with nothing sent when the target workspace is not eligible for the AI provider (`ai = false`, pinned to another provider, outside the context, or not yet created); the border shows `AI off for @slug` / `@slug pinned to <id>` when AI is configured. Plain `enter` never calls AI |
| `esc` | Close modal |

### Task Detail Pane (`enter` / `l` from list)

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Navigate editable fields (Title, Status, Priority, Workspace, Project, Category, Due, Scheduled, Estimate, Tags, Repeat, Description, Subtasks, Dependencies, Activity) |
| `enter` *(on Repeat)* | Set / change / clear the recurrence (`every:…`, `every!:…`, raw `FREQ=…`, blank clears) with a live next-5-dates preview |
| `enter` / `e` / `space` | Edit or cycle focused field (enters `tui-textarea-2` on Description) |
| `enter` *(on Category)* | Same prompt as `c`: an unknown name asks to create it |
| `enter` *(on Project)* | Project name in the task's workspace (prefilled with the current one). Blank clears the project and keeps the workspace. An unknown name asks `Create project 'X' in @ws?` (`y` / `enter` creates it with a slug like quick-add `+project`, `s` uses the suggestion, `n` / `esc` cancels). `@ws +project` moves the task to that workspace first; an unknown workspace is refused and nothing is created |
| `enter` *(on Workspace)* | Move prompt, as `m`: a bare name is a workspace; an unknown workspace or project is refused |
| `ctrl-s` / `esc` *(while editing description)* | Save description to SQLite and exit editor |
| `←` `→` `↑` `↓` / `home` / `end` *(while editing description)* | Move the cursor. Long lines soft-wrap at word boundaries to the pane width: `↑` / `↓` move by wrapped row, `home` / `end` go to the start / end of the paragraph. Wrapping is display-only: the saved text keeps your line breaks and adds none |
| `a` | Create subtask under this task |
| `E` | Open task in `$EDITOR` (front-matter + markdown round-trip) |
| `i` | Show urgency breakdown modal |
| `o` | Open external URL in browser |
| `T` | Time entries for this task (planned vs actual, manual add / edit / delete) |
| `f` | Start a focus session on this task (auto-stops any other timer or session; returns to the session if it is already on this task) |
| `B` | AI task breakdown (same checklist as `B` in lists) |
| `esc` / `h` | Close detail pane and return focus to list |

### Recurring Edit Scope (modal)

Editing a field of an open recurring instance (title, dates, priority, project, …) asks where the change applies:

| Key | Action |
|-----|--------|
| `i` / `1` | This instance only (override; the series template is unchanged) |
| `f` / `2` | This and following (splits the series here; completed instances are never rewritten) |
| `j` / `k`, `enter` | Select and confirm |
| `esc` | Cancel the edit |

### Focus Mode (`f`, full screen)

A big-text countdown for the active Pomodoro. Work sessions log `TimeEntry` rows with
`source = focus` (one per un-paused segment, so paused time is never counted). The session is
stored in SQLite and survives quitting, crashes and restarts.

| Key | Action |
|-----|--------|
| `space` / `p` | Pause / resume |
| `enter` / `c` | Complete the session (logs worked time); on the "complete" view, start the next break or work session |
| `+` / `=` | Extend by `focus.extend_min` (default 5 min) |
| `s` | Stop the session early (logs worked time) and leave Focus mode |
| `b` | Start a break (long break after every `focus.long_break_every` work sessions) |
| `n` | Start another work session on the same task |
| `esc` / `f` | Leave Focus mode; the session keeps running (status bar shows the countdown) |
| `q` / `Q` | Timer-aware quit prompt / quit immediately |

### Time Entries (`T` in the Detail pane)

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Move selection |
| `a` | Log time: `45m note`, `09:00-10:30 note`, `09:00 45m`, or `2026-12-14 09:00-10:30 note` |
| `e` / `enter` | Edit the selected entry (same formats) |
| `#` / `d` | Delete the selected entry |
| `u` | Undo the last change |
| `esc` / `q` | Close |

The key bound to `undo` in `keys.toml` undoes here too and is read before the list's own
letters: with `undo = "alt-d"`, `alt-d` undoes and `d` still deletes; a two-key binding such
as `gz` works as well. `u` keeps working. The list reads its letters without `ctrl` or `alt`.

### Weekly Time Report (command palette: "Time: Weekly report")

| Key | Action |
|-----|--------|
| `[` / `]` (or `h` / `l`) | Previous / next week |
| `T` | Jump to the current week |
| `e` | Export the shown week as CSV to `$XDG_DATA_HOME/muster/exports/time-week-<monday>.csv` |
| `esc` / `q` | Close |

The palette also offers "Time: Export this week as CSV".

### Projects Screen (`gp`)

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Move between projects (grouped by workspace with progress bars) |
| `enter` / `l` | Drill down into Tasks filtered to selected project (`esc` clears filter) |

### Review Screen (`7` / `gr`, fixed keys)

`gr` shows the picker (an open wizard closes); `7` returns to an open wizard. The palette has
"Shutdown review" and "Weekly review". `R` stays sync / refresh (SPEC §3.2 mentions `R` for the
shutdown review, but the §12.4 keymap wins). Global keys (`u`, `ctrl-r`, `1`–`7`, `g…`, `?`,
`ctrl-k`, `q`) keep working inside a wizard. Details: [reviews.md](reviews.md).

| Where | Key | Action |
|-------|-----|--------|
| Picker | `s` / `w` | Start the Shutdown / Weekly review (so `grs` / `grw` open them directly) |
| Picker | `j` / `k`, `enter` | Move, start the selected review |
| Wizard | `n` / `]`, `N` / `[` | Next / previous step (`n` on step 5 finishes) |
| Wizard | `j` / `k` | Move the row cursor |
| Wizard | `gg` / `G` | First / last row of the step (the wizard cursor) |
| Wizard | `esc` | Back to the picker |
| Shutdown 1 Incomplete today | `x` / `>` / `zt` `zw` `zm` `zd` / `ss` | Done / tomorrow (scheduled; a due date on or before today moves too) / defer / someday |
| Shutdown 2 Stale rolled | `d` / `s` / `#` / `→` (`l`) | Defer a week / someday / delete (`y` confirms, other keys cancel) / keep for this review (`rollover_count` unchanged); `x` and `z*` work too |
| Shutdown 3 Time & focus | `a` / `e` (`enter`) | Log time on the row's task / open its time entries to adjust or delete |
| Shutdown 4, Weekly 5 Summary | `enter` (`o`) / `r` / `y` | Show the summary overlay again (cache, no request) / regenerate / copy (OSC 52) |
| Shutdown 5 Tomorrow | `P` | Today screen on tomorrow with the Planner proposal |
| Weekly 1 Inbox | `T` (`enter`) | Triage on the Inbox screen (`7` comes back) |
| Weekly 2 Waiting & someday | `f` / `o` / `c` / `x` | Follow up (schedule today) / reopen (`next`) / archive (`cancelled`) / done |
| Weekly 3 Project health | `enter` | Open the project's tasks |

Every task or time-entry change is one undoable batch: `u` / `ctrl-r` inside the wizard.

### Today (`[today]`)

The Today screen (`2`) has two panes: the **task pane** (right, focused by default — it keeps all
`[lists]` bindings and is bucketed into OVERDUE / DUE TODAY / SCHEDULED / UNSCHEDULED NEXT) and the
**timeline** (left; `tab` to focus). Keys marked *timeline* act on the block under the timeline
cursor. See [calendar.md](calendar.md) for details.

| Key | Action |
|-----|--------|
| `[` / `]` | Previous / next day |
| `T` | Jump to today |
| `gd` | Jump to date (`YYYY-MM-DD`, `today`, `tomorrow`, `+3d`, …) |
| `S` | Schedule selected task at the next free slot today (task pane; work hours, buffers, `now`, after a time-blocked prerequisite; warns when an open prerequisite has no block; bypasses the focus cap; undo with `u`) |
| `P` | Run the deterministic planner for the viewed day and open Proposal mode (see [planner.md](planner.md)) |
| `j` / `k` (`↓` / `↑`) | *timeline* — move the cursor by 30-minute rows |
| `h` / `l` (`←` / `→`) | *timeline* — cycle between overlapping blocks under the cursor |
| `a` | *timeline* — new event at the cursor slot (`t:` prefix creates a time-blocked task) |
| `enter` | *timeline* — open block (task → Detail, event → summary toast) |
| `m` | *timeline* — move block (then `hjkl`: 15-minute / 1-day steps, `+`/`-` resize, `enter` or `m` save, `esc` cancel) |
| `+` / `-` | *timeline* — grow / shrink block by 15 minutes (never below 15 minutes) |
| `o` | *timeline* — join meeting / open link (`http`/`https` only) |

### Calendar (`[calendar]`)

| Key | Action |
|-----|--------|
| `[` / `]` or `N` / `n` | Previous / next period (3 days, week, month, or year) |
| `T` | Jump to today |
| `gd` | Jump to date |
| `v` | Cycle view: 3-day → Week → Month → Year → 3-day |
| `j` / `k`, `h` / `l` | Move the cursor (30-min rows / days on time grids, weeks / days on Month, days / weeks on Year) |
| `a` | New event or task at cursor slot (`t:` prefix = task; an `https://` word becomes the meeting link) |
| `enter` | Open selected block; on Month drill into that day (Today timeline); on Year open Month |
| `c` | 3-day / Week: select the next block among overlapping blocks under the cursor (the footer shows `c next 1/2`); Today's timeline uses `h` / `l` for this. In Month / Year it only shows a hint |
| `m` | Move time block (`hjkl` in 15-min / 1-day steps, `enter` save, `esc` cancel) |
| `+` / `-` | Resize time block by 15 minutes |
| `o` | Open link / join call (`http`/`https` only) |
| `P` | Run the deterministic planner for the current period (3-day view: those 3 days; other views: the week) |
| `u` / `ctrl-r` | Undo / redo the last create, move, resize, or accepted proposal |

**Mouse** (Today and Calendar): click selects a block or slot (clicking the selected Month/Year
cell drills in), drag a block to move it in 15-minute steps (drag its last row to resize), and the
scroll wheel moves the time cursor (weeks / days on Month / Year). Task lists scroll with the wheel.
Mouse events on Today and Calendar go to the timeline handler; on every other screen the Tasks Board
click / drag and the list wheel scroll apply.

`T` is context-scoped: on Today / Calendar it jumps to today, on the Inbox list it starts Triage, in
the Detail pane it opens time entries, and in the Weekly Time Report it selects the current week.
`n` / `N` change the Calendar period and mean "next" only inside Triage. On the Today task pane the
`[lists]` bindings (`m`, `o`, `space`, `H`/`L`, `zs`) win; the `[today]` timeline keys apply only
after `tab` focuses the timeline.

### Home (`[home]`)

| Key | Action |
|-----|--------|
| `[` / `]` or `H` / `L` | Switch Home pages |
| `tab` / `shift-tab` | Focus next / previous widget (reading order) |
| `enter` | Open the widget target (inbox: Triage, tasks: its view, agenda / capacity: Today, focus: start or open the session, stats: weekly time report), otherwise expand the widget |
| `esc` | Collapse an expanded widget |
| `e` | Enter layout editor (`tab` selects the next widget inside the editor) |
| `r` | Refresh focused widget (news widgets refresh the feeds) |
| `j` / `k` | Select a row in a focused news widget |
| `enter` | On a news widget: open the selected item in the Feeds reader |
| `o` | Open item link in browser (news widgets) |
| `s` | Save item to read-later (news widgets) |
| `a` | Turn item into a task (`Read: <title>` on news widgets; quick-add on the local widgets) |

Widgets, options, and the 80×24 behaviour per preset: see [`docs/home-widgets.md`](home-widgets.md).

### Settings (`,`, fixed keys)

| Key | Action |
|-----|--------|
| `h` / `l` or `[` / `]` | Switch tab: Appearance, Workspaces, Home layout, Sync, AI |
| `j` / `k` | Move the selection |
| `enter` / `space` | Appearance: cycle preset / theme / icons / animations (live, saved to `config.toml`) or scramble |
| `a` / `r` / `#` | Workspaces: add / rename / delete (`y` confirms) |
| `enter` | Workspaces: edit fields (kind, parent, work hours, AI); `esc` back to the list |
| `enter` then `y` | Home layout: apply the previewed preset (backs up `home.toml.bak`) |
| `e` | Home layout: open the Layout Editor on Home |
| `j` / `k` | Sync: move through conflicts, then pending / failed outbox ops |
| `r` | Sync: retry the selected op now (resets its retry budget, lifts an expired-auth block) |
| `R` | Sync: retry all failed and waiting ops (rate-limit windows still apply) |
| `d` | Sync: discard the selected op (never sent) |
| `enter` / `esc` | Sync: inspect the selected row (payload, attempts, next retry, last error) / close |
| `1` / `2` | Sync: resolve the selected conflict with Keep Local (re-push, overriding the remote) / Keep Remote (drop the local change) |
| `t` | AI: send a test request through the consent / preview / budget path (streams a one-line reply) |
| `+` / `-` | AI: raise / lower `ai.monthly_token_budget` by 1M weighted tokens (saved to `config.toml`) |
| `p` | AI: toggle `ai.always_preview` (saved to `config.toml`) |
| `r` | AI: re-read credentials, routing and this month's usage |

The status bar stays silent while sync is healthy and shows one compact pill otherwise:
`↻ Syncing`, `⚠ N sync errors`, `⏸ Rate-limited (4m)` or `🔑 <provider> auth expired` (ASCII
icons: `~`, `!`, `||`, `*`). Exactly one toast fires per healthy → error transition. See
[`docs/sync.md`](sync.md).

### AI dialog (modal, fixed keys)

Opened by an AI action (`t` in Settings → AI, `ctrl-a` in Quick-add, `r` in Proposal mode, `B`,
Ask Muster). Its title is the scope pill,
`AI · <Provider> · <Scope> · N workspaces excluded`. See [`docs/ai.md`](ai.md).

| Key | Action |
|-----|--------|
| `y` / `enter` | Consent: allow and send (asked on first use, for a new external provider, or when a workspace newly allows AI) |
| `ctrl-p` | Before sending (consent or budget prompt): show the exact redacted request |
| `j` / `k`, `space` / `PageDown`, `PageUp`, `g` | Preview: scroll |
| `enter` | Preview: back to the prompt, or send (with `ai.always_preview = true`) |
| `o` | Budget reached (100 %): Allow once |
| `s` | Budget reached: open Settings → AI to raise the budget (nothing is sent) |
| `esc` | Cancel before sending; cancel a streaming reply at once; close when done |

### Summary overlay (Brief `b`; modal, fixed keys)

The overlay streams an AI summary, or shows a cached one or the labelled template (see
[`docs/ai.md`](ai.md)). The AI dialog above handles consent, budget and `ctrl-p` first.

| Key | Action |
|-----|--------|
| `esc` | Cancel a streaming reply (the template is shown, nothing is cached); otherwise close |
| `q` / `enter` | Close (`q` also cancels a stream) |
| `y` | Copy the summary and footer (OSC 52) |
| `r` | Regenerate (skip the cache) |
| `j` / `k` | Scroll |

On Home, `r` on a focused `brief` or `digest` widget regenerates it.

### Feeds (`[feeds]`)

Three panes: **sources** (All sources, Read later, then every `feeds.toml` source) →
**items** (deduplicated rows with combined source badges such as `HN 412 · Lobsters 45`, `✦`
interest badges and an unread `●`) → **preview** (readability view of the article). Below 90
content columns the focused pane fills the screen under a one-line source strip.

| Key | Action |
|-----|--------|
| `h` / `l`, `←` / `→`, `tab` / `shift-tab` | Move between panes |
| `j` / `k` | Move the selection (scroll in the preview; `space` / `PageDown` page) |
| `G` | Last item |
| `enter` | Load the article (fetched only on open, cached 7 days; forever when saved) |
| `esc` | Close comments / back to the items |
| `o` | Open article in browser |
| `s` | Save to / remove from read-later (exempt from mutes and retention) |
| `a` | Turn item into a task (`Read: <title>`, link, `#reading`) |
| `c` | Open the HN / Lobsters comment tree (picker when both exist) |
| `m` | Mute picker: source / domain / editable keyword; `enter` mutes now, then `y` saves to `feeds.toml` |
| `r` | Refresh feed (the selected source, or all) |
| `t` | Toggle `Ranked` / `Newest` (default `Newest` for one source, `Ranked` merged) |

`R` (global) refreshes every feed from Home or Feeds.

### Breakdown checklist (modal via `B`, fixed keys)

| Key | Action |
|-----|--------|
| `j` / `k` (`↓` / `↑`) | Move |
| `space` / `x` | Tick / untick the selected subtask (nothing is ticked at first) |
| `a` | Tick all / none |
| `enter` | Create the ticked subtasks in one transaction (one `u` removes them all) |
| `esc` / `q` | Discard (nothing created) |

### Ask Muster (modal via `?question` in the palette, fixed keys)

Answers stream into the modal from AI-enabled workspaces only. The Q&A history is kept in memory
and dropped when the modal closes (never written to SQLite). See [`docs/ai.md`](ai.md).

| Key | Action |
|-----|--------|
| typing, `backspace`, `ctrl-u` | Edit the next question |
| `enter` | Ask (input not empty); with an empty input, jump to the selected `#id` (closes the modal) |
| `tab` / `shift-tab` | Select the next / previous `#id` referenced by the last answer |
| `esc` | Cancel a streaming answer (AI dialog), or close and forget the history |

### Proposal Mode (`[proposal]`, modal)

`P` on Today or Calendar opens Proposal mode: ghost blocks (`▒`) on the timeline next to events
(`▇`) and existing blocks (`░`), plus the **Unplaced (N)** drawer with one-line reasons and the
focus-cap usage. Nothing is written until `enter`. See [planner.md](planner.md).

| Key | Action |
|-----|--------|
| `j` / `k` (`↓` / `↑`) | Select the next / previous ghost block (fixed keys) |
| `enter` | Accept all proposed blocks: one SQLite batch, so a single `u` removes them all |
| `x` | Reject selected ghost block and re-plan the freed time (after a validated AI re-roll it only removes the block); the task stays out when you toggle with `w` |
| `r` | AI re-roll: the reply must pass the planner invariants; otherwise the deterministic proposal stays (error toast). Nothing is written until `enter` |
| `w` | Toggle Day ↔ Week (week = Monday–Sunday, planned day by day from today) |
| `esc` | Cancel proposal (writes nothing) |

### Inbox Triage (`[triage]`, modal via `T` on Inbox)

The Inbox screen (`3`) uses the standard list bindings; `T` (`[triage] enter`) starts one-at-a-time Triage mode. With the Detail pane focused, `T` keeps its Detail meaning (time entries), so Triage starts only from the list pane. Every action is persisted immediately and can be undone with `u` (the restored item becomes the current card again). When the inbox is empty an "Inbox zero" celebration is shown.

| Key | Action |
|-----|--------|
| `T` | Enter Triage mode (Inbox screen) |
| `t` | Move to `todo` |
| `n` | Move to `next` |
| `s` | Move to `someday` |
| `d` | Set due date |
| `m` | Move workspace / project (`@ws +project`; an unknown workspace or project is refused with a warning, nothing moves) |
| `#` | Delete |
| `→` | Skip item |
| `u` | Undo last action |
| `esc` | Exit triage |

### Layout Editor (`[layout_editor]`, modal via `e` on Home)

| Key | Action |
|-----|--------|
| `h` / `j` / `k` / `l` | Move widget |
| `H` / `J` / `K` / `L` | Resize widget |
| `a` | Add widget from catalog |
| `#` | Remove widget |
| `esc` | Save and exit |

### Onboarding Wizard (`muster` first run / `muster init`, fixed keys)

Shown by `muster` only when neither `config.toml` nor `muster.db` exists, and by interactive `muster init`. These keys are fixed (the wizard runs before `keys.toml` exists).

| Key | Action |
|-----|--------|
| `enter` | Next step (step 2: add the typed workspace; step 4: create the task and open Home, or finish with a summary under `muster init`) |
| `shift-tab` | Previous step |
| `esc` / `ctrl-c` | Skip setup: save safe defaults plus choices so far; never edits shell rc files or `launchd` |
| `j` / `k` (`up` / `down`) | Step 1: select Preset / Theme / Icons row; step 3: select alias or daemon row |
| `h` / `l` (`left` / `right`, `space`) | Step 1: change the selected value (live preview updates) |
| `left` / `right` | Step 2: workspace kind (`company` / `product` / `client`, automatic `ai` default) |
| `space` | Step 3: toggle the explicit "add alias + completions" confirmation (only when `mr` is free and `--no-shell` is absent) or the daemon opt-in |
| type / `backspace` / `ctrl-u` | Step 2: workspace name; step 4: quick-add text (first character replaces the starter) |
| `tab` | Step 4: skip task creation and finish |

## Customizing (`keys.toml`)

```toml
[global]
quick_add = "n"
scramble = "" # empty string unbinds the action

[lists]
mark_done = "x"
cycle_layout = "w"

[triage]
enter = "T"
```

Same-scope collisions are validated on startup; conflicting keys emit a warning toast and fall back to their default bindings. See `man 5 muster-keys` for the man-page reference.

Put the file at `~/.config/muster/keys.toml` (or `$XDG_CONFIG_HOME/muster/keys.toml`). Each table
is a scope, and each entry maps an action name to a key:

- a single key: `"x"`, `"X"`, `"?"`, `"space"`, `"enter"`, `"esc"`, `"tab"`, `"shift-tab"`,
  `"backspace"`, `"up"`, `"down"`, `"left"`, `"right"`;
- a modifier: `"ctrl-k"`, `"alt-x"`;
- a two-key sequence that starts with `g`, `p`, `s`, `z` or `!`: `"gt"`, `"zs"`;
- `""` to unbind the action.

An override replaces the action's default key and its aliases. An unknown action name is
ignored and an unparsable key keeps the default; both show a startup warning, and `muster doctor` reports a
`keys.toml` that is not valid TOML. Restart the TUI to apply changes. Screens and modals
marked "fixed keys" above cannot be rebound.

### Action names

These are every rebindable action, with its default key.

#### `[global]`

| Action | Default | Description |
|--------|---------|-------------|
| `screen_home` | `1` | Switch to Home |
| `screen_today` | `2` | Switch to Today |
| `screen_inbox` | `3` | Switch to Inbox |
| `screen_tasks` | `4` | Switch to Tasks |
| `screen_calendar` | `5` | Switch to Calendar |
| `screen_feeds` | `6` | Switch to Feeds |
| `screen_review` | `7` | Switch to Review |
| `settings` | `,` | Open Settings |
| `cycle_pane_next` | `tab` | Cycle focused pane |
| `cycle_pane_prev` | `shift-tab` | Cycle focused pane backward |
| `toggle_rail` | `ctrl-b` | Toggle left rail |
| `command_palette` | `ctrl-k` / `:` | Open command palette |
| `quick_add` | `a` | Context-aware quick-add |
| `quick_add_bare` | `A` | Bare quick-add |
| `filter` | `/` | Filter current view |
| `help` | `?` | Toggle help overlay |
| `switch_context` | `@` / `gc` | Switch workspace context |
| `daily_brief` | `b` | Open Daily Brief |
| `refresh` | `R` | Sync / refresh now |
| `undo` | `u` | Undo last change |
| `redo` | `ctrl-r` | Redo last change |
| `focus_timer` | `f` | Toggle focus timer |
| `scramble` | `ctrl-s` | Toggle scramble privacy mode |
| `history_back` | `backspace` | Navigate history back |
| `back` | `esc` | Back out / close overlay |
| `quit_prompt` | `q` | Quit confirmation prompt |
| `quit_immediate` | `Q` | Quit immediately |
| `suspend` | `ctrl-z` | Suspend to shell |
| `go_top` | `gg` | Jump to top |
| `go_today` | `gt` | Go to Today |
| `go_inbox` | `gi` | Go to Inbox |
| `go_project` | `gp` | Project picker |
| `go_workspace` | `gw` | Workspace picker |
| `go_date` | `gd` | Jump to date |
| `go_review` | `gr` | Review picker (then s shutdown, w weekly) |
| `go_views` | `gv` | Go to saved views / smart lists |

#### `[lists]`

| Action | Default | Description |
|--------|---------|-------------|
| `move_down` | `j` / `down` | Move selection down |
| `move_up` | `k` / `up` | Move selection up |
| `move_left` | `h` / `left` | Move left |
| `move_bottom` | `G` | Jump to bottom |
| `open_detail` | `enter` / `l` / `right` | Open task detail |
| `mark_done` | `x` | Mark task done |
| `toggle_timer` | `space` | Start / stop task timer |
| `edit_inline` | `e` | Edit title inline |
| `edit_external` | `E` | Edit in $EDITOR |
| `set_due` | `d` | Set due date |
| `set_scheduled` | `D` | Set scheduled date |
| `push_due_forward` | `>` | Push due +1 day |
| `push_due_back` | `<` | Push due -1 day |
| `edit_tags` | `t` | Edit tags |
| `move_task` | `m` | Move workspace / project |
| `set_category` | `c` | Set category |
| `priority_0` | `p0` | Priority: none |
| `priority_1` | `p1` | Priority: low |
| `priority_2` | `p2` | Priority: medium |
| `priority_3` | `p3` | Priority: high |
| `priority_4` | `p4` | Priority: urgent |
| `status_todo` | `st` | Status: todo |
| `status_next` | `sn` | Status: next |
| `status_in_progress` | `sp` | Status: in-progress |
| `status_waiting` | `sw` | Status: waiting |
| `status_someday` | `ss` | Status: someday |
| `status_cancelled` | `sc` | Status: cancelled |
| `snooze_tomorrow` | `zt` | Snooze until tomorrow |
| `snooze_next_week` | `zw` | Snooze until next week |
| `snooze_next_month` | `zm` | Snooze until next month |
| `snooze_custom` | `zd` | Snooze until custom date |
| `skip_occurrence` | `zs` | Skip recurring occurrence |
| `fold_toggle` | `za` | Toggle fold (Tree view) |
| `fold_open` | `zo` | Open fold (Tree view) |
| `fold_close` | `zc` | Close fold (Tree view) |
| `visual_select` | `v` | Visual select |
| `visual_select_all` | `V` | Select all |
| `reorder_down` | `J` | Reorder item down |
| `reorder_up` | `K` | Reorder item up |
| `board_left` | `H` | Move board column left |
| `board_right` | `L` | Move board column right |
| `cycle_layout` | `w` | Cycle Tasks layout (List / Board / Tree) |
| `yank` | `y` | Yank task (OSC 52) |
| `open_url` | `o` | Open external URL |
| `delete` | `#` | Delete task |
| `toggle_trash` | `X` | Toggle Trash view |
| `group_by` | `ctrl-g` | Group-by selector |
| `urgency_info` | `i` | Urgency breakdown |
| `ai_breakdown` | `B` | AI task breakdown |
| `shell_1` | `!1` | Run shell shortcut 1 |
| `shell_2` | `!2` | Run shell shortcut 2 |
| `shell_3` | `!3` | Run shell shortcut 3 |
| `shell_4` | `!4` | Run shell shortcut 4 |
| `shell_5` | `!5` | Run shell shortcut 5 |
| `shell_6` | `!6` | Run shell shortcut 6 |
| `shell_7` | `!7` | Run shell shortcut 7 |
| `shell_8` | `!8` | Run shell shortcut 8 |
| `shell_9` | `!9` | Run shell shortcut 9 |

#### `[today]`

| Action | Default | Description |
|--------|---------|-------------|
| `prev_day` | `[` | Previous day |
| `next_day` | `]` | Next day |
| `jump_today` | `T` | Jump to today |
| `schedule_slot` | `S` | Schedule at next free slot |
| `run_planner` | `P` | Run planner |
| `open_block` | `enter` | Open block at cursor (timeline) |
| `move_block` | `m` | Move time block (timeline) |
| `resize_grow` | `+` | Grow time block 15m |
| `resize_shrink` | `-` | Shrink time block 15m |
| `open_url` | `o` | Join meeting / open link (timeline) |

#### `[calendar]`

| Action | Default | Description |
|--------|---------|-------------|
| `prev_period` | `[` / `N` | Previous period |
| `next_period` | `]` / `n` | Next period |
| `jump_today` | `T` | Jump to today |
| `cycle_view` | `v` | Cycle calendar view |
| `new_item` | `a` | New event/task at cursor |
| `open` | `enter` | Open selected event / block |
| `move_block` | `m` | Move time block |
| `resize_grow` | `+` | Grow time block |
| `resize_shrink` | `-` | Shrink time block |
| `cycle_overlap` | `c` | Select next overlapping block (3-day / Week) |
| `open_url` | `o` | Open link / join call |
| `run_planner` | `P` | Run planner |

#### `[home]`

| Action | Default | Description |
|--------|---------|-------------|
| `prev_page` | `[` / `H` | Previous Home page |
| `next_page` | `]` / `L` | Next Home page |
| `expand` | `enter` | Expand widget / open item |
| `edit_layout` | `e` | Edit Home layout |
| `refresh_widget` | `r` | Refresh focused widget |
| `open_url` | `o` | Open item link |
| `save_read_later` | `s` | Save to read-later |
| `item_to_task` | `a` | Turn item into task |

#### `[feeds]`

| Action | Default | Description |
|--------|---------|-------------|
| `open_url` | `o` | Open article in browser |
| `save_read_later` | `s` | Save to read-later |
| `item_to_task` | `a` | Turn item into task |
| `comments` | `c` | Open comments |
| `mute` | `m` | Mute source / domain / keyword |
| `refresh_feed` | `r` | Refresh feed |
| `toggle_sort` | `t` | Toggle Ranked / Newest sort |

#### `[proposal]`

| Action | Default | Description |
|--------|---------|-------------|
| `accept_all` | `enter` | Accept all proposed blocks |
| `reject_selected` | `x` | Reject selected ghost block |
| `reroll` | `r` | AI re-roll proposal |
| `toggle_span` | `w` | Toggle Day / Week |
| `cancel` | `esc` | Cancel proposal |

#### `[triage]`

| Action | Default | Description |
|--------|---------|-------------|
| `triage_todo` | `t` | Move to todo |
| `triage_next` | `n` | Move to next |
| `triage_someday` | `s` | Move to someday |
| `set_due` | `d` | Set due date |
| `move_task` | `m` | Move workspace / project |
| `delete` | `#` | Delete item |
| `skip` | `right` | Skip item |
| `exit` | `esc` | Exit triage |
| `enter` | `T` | Enter Triage mode (Inbox screen) |

#### `[layout_editor]`

| Action | Default | Description |
|--------|---------|-------------|
| `move_left` | `h` / `left` | Move widget left |
| `move_down` | `j` / `down` | Move widget down |
| `move_up` | `k` / `up` | Move widget up |
| `move_right` | `l` / `right` | Move widget right |
| `resize_left` | `H` | Shrink widget width |
| `resize_down` | `J` | Grow widget height |
| `resize_up` | `K` | Shrink widget height |
| `resize_right` | `L` | Grow widget width |
| `add_widget` | `a` | Add widget from catalog |
| `remove_widget` | `#` | Remove widget |
| `save_exit` | `esc` | Save & exit layout editor |

