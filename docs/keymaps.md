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
| `ctrl-k` / `:` | Open command palette (`nucleo` fuzzy search) |
| `a` | Context-aware quick-add |
| `A` | Bare quick-add |
| `/` | Filter current view |
| `?` | Help overlay |
| `,` | Settings |
| `@` / `gc` | Switch workspace context |
| `b` | Daily Brief |
| `R` | Sync / refresh now |
| `u` / `ctrl-r` | Undo / redo |
| `f` | Focus timer |
| `ctrl-s` | Scramble (privacy) mode |
| `backspace` | Navigate history back |
| `esc` | Back out / close overlay |
| `q` | Quit prompt (timer-aware) |
| `Q` | Quit immediately |
| `ctrl-z` | Suspend to shell |
| `gg` / `gt` / `gi` / `gp` / `gw` / `gd` / `gr` / `gc` | Go-to: top / today / inbox / projects / workspace / date / review / context |

### Lists (`[lists]`) — Tasks, Inbox list, Today task pane

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Move selection |
| `G` | Jump to bottom |
| `enter` / `l` | Open task detail |
| `x` | Mark done |
| `space` | Toggle `in_progress` / `todo` |
| `e` / `E` | Edit title inline / open in `$EDITOR` (front-matter + markdown round-trip) |
| `d` / `D` | Set due date / scheduled date |
| `>` / `<` | Push due date ±1 day |
| `t` | Edit tags (auto-creates new tags) |
| `m` | Move workspace / project |
| `c` | Set category |
| `p0`–`p4` | Set priority (none to urgent) |
| `st` / `sn` / `sp` / `sw` / `ss` / `sc` | Set status: todo / next / in-progress / waiting / someday / cancelled |
| `zt` / `zw` / `zm` / `zd` | Snooze: tomorrow / next week / next month / custom date |
| `zs` | Skip recurring occurrence (records an `EXDATE`, creates the next instance; see [recurrence](recurrence.md)) |
| `za` / `zo` / `zc` | Toggle / open / close folds (Tree view) |
| `v` / `V` | Visual select / select all |
| `J` / `K` (`H` / `L`) | Reorder items (move across board columns) |
| `y` | Yank task (OSC 52 clipboard) |
| `o` | Open external URL |
| `#` | Soft-delete task (with undo toast; on a recurring instance also records an `EXDATE` and creates the next instance) |
| `X` / `r` | Toggle Trash view / restore selected task(s) from Trash |
| `ctrl-g` | Cycle group-by (none, status, due bucket, project, workspace, category, tag) |
| `i` | Show urgency score breakdown |
| `B` | AI task breakdown |
| `!1`–`!9` | Run configured shell shortcuts (`MR_TASK_ID`, `MR_TASK_URL`) |

### Quick-Add Modal (`a` context-aware / `A` bare)

| Key | Action |
|-----|--------|
| `enter` | Save task and close modal |
| `shift-enter` | Save task and open Detail pane |
| `ctrl-enter` | Save task and keep modal open for rapid multi-capture |
| `tab` / `↑` / `↓` | Fuzzy autocomplete (`@workspace`, `+project`, `#tag`, `^category`) |
| `y` / `s` / `n` | Confirm create / accept fuzzy suggestion / cancel on unknown entity prompt |
| `esc` | Close modal |

### Task Detail Pane (`enter` / `l` from list)

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Navigate editable fields (Title, Status, Priority, Workspace, Project, Category, Due, Scheduled, Estimate, Tags, Repeat, Description, Subtasks, Dependencies, Activity) |
| `enter` *(on Repeat)* | Set / change / clear the recurrence (`every:…`, `every!:…`, raw `FREQ=…`, blank clears) with a live next-5-dates preview |
| `enter` / `e` / `space` | Edit or cycle focused field (enters `tui-textarea-2` on Description) |
| `ctrl-s` / `esc` *(while editing description)* | Save description to SQLite and exit editor |
| `a` | Create subtask under this task |
| `E` | Open task in `$EDITOR` (front-matter + markdown round-trip) |
| `i` | Show urgency breakdown modal |
| `o` | Open external URL in browser |
| `esc` / `h` | Close detail pane and return focus to list |

### Recurring Edit Scope (modal)

Editing a field of an open recurring instance (title, dates, priority, project, …) asks where the change applies:

| Key | Action |
|-----|--------|
| `i` / `1` | This instance only (override; the series template is unchanged) |
| `f` / `2` | This and following (splits the series here; completed instances are never rewritten) |
| `j` / `k`, `enter` | Select and confirm |
| `esc` | Cancel the edit |

### Projects Screen (`gp`)

| Key | Action |
|-----|--------|
| `j` / `k` (or `↓` / `↑`) | Move between projects (grouped by workspace with progress bars) |
| `enter` / `l` | Drill down into Tasks filtered to selected project (`esc` clears filter) |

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
| `S` | Schedule selected task at the next free slot (task pane; undo with `u`) |
| `P` | Run deterministic planner (arrives with the planner, ticket 21) |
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
| `m` | Move time block (`hjkl` in 15-min / 1-day steps, `enter` save, `esc` cancel) |
| `+` / `-` | Resize time block by 15 minutes |
| `o` | Open link / join call (`http`/`https` only) |
| `P` | Run deterministic planner |
| `u` / `ctrl-r` | Undo / redo the last create, move, or resize |

**Mouse** (Today and Calendar): click selects a block or slot (clicking the selected Month/Year
cell drills in), drag a block to move it in 15-minute steps (drag its last row to resize), and the
scroll wheel moves the time cursor (weeks / days on Month / Year). Task lists scroll with the wheel.

### Home (`[home]`)

| Key | Action |
|-----|--------|
| `[` / `]` or `H` / `L` | Switch Home pages |
| `tab` | Focus next widget |
| `enter` | Expand widget / open item |
| `e` | Enter layout editor |
| `r` | Refresh focused widget |
| `o` | Open item link in browser |
| `s` | Save item to read-later |
| `a` | Turn item into a task |

### Feeds (`[feeds]`)

| Key | Action |
|-----|--------|
| `o` | Open article in browser |
| `s` | Save to read-later |
| `a` | Turn item into a task |
| `c` | Open comments thread |
| `m` | Mute source / domain / keyword |
| `r` | Refresh feed |

### Proposal Mode (`[proposal]`, modal)

| Key | Action |
|-----|--------|
| `enter` | Accept all proposed blocks |
| `x` | Reject selected ghost block |
| `r` | AI re-roll proposal |
| `w` | Toggle Day ↔ Week |
| `esc` | Cancel proposal |

### Inbox Triage (`[triage]`, modal via `T` on Inbox)

| Key | Action |
|-----|--------|
| `t` | Move to `todo` |
| `n` | Move to `next` |
| `s` | Move to `someday` |
| `d` | Set due date |
| `m` | Move workspace / project |
| `#` | Delete |
| `→` | Skip item |
| `esc` | Exit triage |

### Layout Editor (`[layout_editor]`, modal via `e` on Home)

| Key | Action |
|-----|--------|
| `h` / `j` / `k` / `l` | Move widget |
| `H` / `J` / `K` / `L` | Resize widget |
| `a` | Add widget from catalog |
| `#` | Remove widget |
| `esc` | Save and exit |

## Customizing (`keys.toml`)

```toml
[global]
quick_add = "n"
scramble = "" # empty string unbinds the action

[lists]
mark_done = "x"
```

Same-scope collisions are validated on startup; conflicting keys emit a warning toast and fall back to their default bindings. See `man 5 muster-keys` for the man-page reference.
