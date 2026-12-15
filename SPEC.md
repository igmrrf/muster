# Muster — Product & Technical Specification

> Name: **Muster** (binary `muster`, short alias `mr`). Name and alias confirmed 2026-12-15. Note: Homebrew formula `mr` (myrepos) uses the same command name; users with it installed must alias manually.
>
> Status: Draft v1.0 — 2026-12-15
> Stack: Rust + Ratatui, SQLite, offline-first, optional Claude API.

---

## 1. Vision

Muster is the one terminal app you open when the computer starts. It boots in under 150 ms into a **Home** dashboard that answers three questions at a glance:

1. **What do I have to do today?** (tasks due/scheduled, calendar events, assigned issues/PRs/tickets)
2. **What happened while I was away?** (overnight GitHub/Linear/Jira activity, yesterday's summary)
3. **What is the world talking about?** (trending repos, top technical articles, open-source news)

From Home, every action is one keystroke or one command-palette query away: capture a task, plan the day, time-block onto the calendar, start a focus session, read an article, review the week.

### 1.1 Design principles

| # | Principle | Consequence |
|---|-----------|-------------|
| P1 | **Keyboard-first, mouse-friendly** | Every action has a key; mouse clicks/scroll work everywhere. |
| P2 | **Instant** | First paint from local cache; network never blocks the UI. |
| P3 | **Offline-first** | SQLite is the source of truth. Integrations sync in the background. |
| P4 | **Capture in < 3 seconds** | Global quick-add from Home, any view, or the shell (`mr add ...`). |
| P5 | **Beautiful, not busy** | Calm default theme, generous padding, rounded borders, subtle motion. No Taskwarrior-style dense tables by default. |
| P6 | **One model, many lenses** | Tasks, events, and external items share one timeline; views are filters, not silos. |
| P7 | **AI is optional** | Every feature works without an API key. AI improves parsing, summaries, and planning. |
| P8 | **Scriptable** | Full CLI, JSON output, and an MCP server so other agents can read/write tasks. |

### 1.2 Non-goals (v1)

- Team collaboration / shared task lists (Muster is single-user; it *reads* team tools).
- Mobile/desktop GUI clients (a web viewer may come later via `ratzilla`).
- Full email client (inbox *counts* and starred-mail-to-task only, phase 3).
- Replacing Linear/Jira as the system of record for team work.

---

## 2. Research summary

Reference apps reviewed (from `samples.md` and the Ratatui/Terminal Trove ecosystem; Reddit was not reachable from the browser tool):

| App | Take | Leave |
|-----|------|-------|
| **Taskwarrior** | Urgency score, rich filter language, UDAs, recurrence, contexts | Dense tabular UX, steep learning curve |
| **taskwarrior-tui** | Vim keys, live filter, report switching | Visual density; depends on `task` binary |
| **TUIDO** (Python) | Stats dashboard, Pomodoro, notes + snippet clipboard, weather/clock/quotes, 15+ themes, E2E-encrypted optional sync | No recurrence, calendar, or feeds |
| **Taskii** (Go) | Today / Timeline / Overdue / Upcoming views; routines with done/skip/missed history; heatmap reports; six layout presets previewed in Settings; `--simple` mode | Rigid date syntax; no tags/projects/sync |
| **Taskim** (Rust) | Month-grid main view; vim verbs (`dd`, `yy`/`p`, `u`); recurrence *preview* before confirm; `:` command mode with persisted toggles; scramble mode for screen-sharing; markdown mirror + `$EDITOR` | Deleting one recurring instance kills the series; no priorities/tags |
| **tatuin** (Rust) | Aggregates GitHub/GitLab/Todoist/Obsidian into one list; saved UI states | No calendar/home |
| **taskdog** | Auto-scheduling within daily work-hour limits, planned vs actual time, Gantt, SQLite, MCP server, soft delete + audit log | Python, no feeds |
| **cfait** (Rust) | Text-command creation, nested tasks, dependencies, duration estimates, CalDAV sync | No dashboard |
| **Planner123** | AI planning inbox that turns to-dos into *reviewable* schedule proposals; Google Calendar sync; .ics import | — |
| **mirador** | Personal dashboard: clocks, calendar, weather, tasks, notes, watchlist | Not a task manager |
| **forgetop** | GitHub/GitLab/Linear/Jira PRs + work items + CI in one queue | No personal tasks |
| **splashboard / noble** | Startup splash / HUD workspace concept | — |

**Synthesis:** No existing tool combines (a) a customizable feed dashboard, (b) a first-class personal task model with companies/projects, (c) a calendar with time-blocking, and (d) external work aggregation. That combination is Muster's reason to exist.

Useful Ratatui-ecosystem crates spotted: `tachyonfx` (effects/animation), `opaline` (token-based themes), `ratatui-image` (Sixel/Kitty images), `tui-skeleton` (loading placeholders), `ratatui-textarea`, `tui-tree-widget`, `tui-big-text`, `throbber-widgets-tui`, `ratatui-markdown`, `tui-scrollview`, `rat-widget` (date input, calendar), `taria-ratatui` (expose widget tree to agents over MCP).

---

## 3. Users & core daily flow

**Primary user:** a developer who works across a personal life, one or more companies, and several products; lives in the terminal (Ghostty, fish, nvim, lazygit); uses GitHub, Linear/Jira, Google Calendar.

### 3.1 The morning boot (the "golden path")

1. Terminal opens → `muster` autostarts (shell hook or Ghostty `command`).
2. **Home** renders instantly from cache; a thin progress bar shows background refresh.
3. A **Daily Brief** card (AI or template) summarises: today's meetings, top-3 tasks, overdue count, new assigned issues/PRs, and yesterday's completions.
4. User presses `p` → **Plan Today**: inbox items and due/overdue tasks on the left, today's calendar timeline on the right. Drag (or `>`/`<`) tasks into time slots; Muster proposes a schedule (`P`) that respects meetings and a daily work-hour cap.
5. User presses `enter` on a task → `f` starts a **focus session** (Pomodoro timer pinned to the status bar, time logged automatically).
6. Throughout the day: `a` quick-add anywhere; `mr add "..."` from any shell.
7. End of day: `R` opens **Shutdown review** → roll over unfinished tasks, write a one-line journal, generate an end-of-day summary (copyable as a standup note).

### 3.2 Weekly flow

Friday (configurable): **Weekly Review** wizard — clear inbox → review each project → check waiting-for → look at next week's calendar → pick weekly goals → generate a weekly summary.

---

## 4. Information architecture

### 4.1 Screens

| Key | Screen | Purpose |
|-----|--------|---------|
| `1` | **Home** | Customizable widget dashboard (§7). |
| `2` | **Today** | Agenda for the selected day: timeline (events + time-blocked tasks) + task list (due/scheduled/started). |
| `3` | **Inbox** | Unprocessed captures and newly imported external items; triage flow. |
| `4` | **Tasks** | All tasks with saved views/smart lists; list, board (Kanban), or tree layout. |
| `5` | **Calendar** | Day / 3-day / Week / Month / Year-heatmap views. |
| `6` | **Feeds** | Full reader for homepage feed sources; read-later queue. |
| `7` | **Review** | Daily/weekly summaries, stats, journal, history. |
| `?` | **Help** | Context-sensitive key reference (which-key style popup). |
| `:` / `ctrl-k` | **Command palette** | Fuzzy search over commands, tasks, projects, tags, feeds, settings. |
| `,` | **Settings** | Integrations, themes, layout editor, keybindings. |

Navigation: number keys switch screens; `tab`/`shift-tab` cycle panes; `h j k l` / arrows move; `g` prefix for "go to" (`gt` today, `gi` inbox, `gp` project picker, `gc` company picker); `esc` backs out; `backspace` = history back.

### 4.2 Global chrome

```
╭─ Muster ── Mon 15 Dec ─ 09:12 ──────────────────── ◉ Umbrella ─ ⟳ 2m ago ─╮
│ 1 Home  2 Today  3 Inbox(4)  4 Tasks  5 Calendar  6 Feeds  7 Review        │
├────────────────────────────────────────────────────────────────────────────┤
│                              (screen content)                              │
├────────────────────────────────────────────────────────────────────────────┤
│ ▶ 18:42 Fix webhook retry · 3 due today · next: Standup in 18m   ? help    │
╰────────────────────────────────────────────────────────────────────────────╯
```

- **Header:** date/time, active **context** (company filter, §5.3), sync status.
- **Status bar:** running focus timer, due-today count, next event countdown, transient toasts (undo, sync errors).

### 4.3 Responsive layout

| Terminal width | Behaviour |
|----------------|-----------|
| ≥ 160 cols | 3-column Home, side-by-side task list + detail pane |
| 100–159 | 2-column Home, detail pane as overlay |
| 60–99 | 1-column, tabs for widgets |
| < 60 | "Compact mode": Today list + quick-add only |

---

## 5. Domain model

### 5.1 Entities

```
Workspace (Company)  1─* Project  1─* Task  *─* Tag
                                     │ 1─* Subtask (Task with parent_id)
                                     │ *─* Task (dependencies)
                                     │ 1─* TimeEntry
                                     │ 1─* Note / Link / Attachment ref
                                     │ 0─1 Recurrence
                                     │ 0─1 ExternalRef (GitHub/Linear/Jira)
Category 1─* Task
Event (calendar) 0─* Task (time blocks)
FeedSource 1─* FeedItem
SavedView, Template, Habit, JournalEntry, Summary, AuditLog
```

### 5.2 Task fields

| Field | Type | Notes |
|-------|------|-------|
| `id` | ULID | Sortable, stable across sync. Short display id `#123` (per-db sequence). |
| `title` | text | Required. Markdown inline allowed. |
| `description` | markdown | Rendered in detail pane; edited in `$EDITOR` or built-in textarea. |
| `status` | enum | See §5.4. |
| `priority` | enum | `none`, `low`, `medium`, `high`, `urgent` (`!0`–`!4`). |
| `workspace_id` | FK | Company / Personal / product scope (§5.3). |
| `project_id` | FK? | Optional. |
| `category_id` | FK? | One category per task (e.g. Engineering, Admin, Errand, Learning, Health). |
| `tags` | M:N | Free-form, `#tag`, hierarchical `#area/sub` supported. |
| `due_at` | datetime? | Hard deadline. Date-only or date+time. |
| `scheduled_for` | date? | "Do on" date (when you plan to work on it). |
| `start_at` / `end_at` | datetime? | Time block on calendar. |
| `defer_until` | datetime? | Hidden from active views until then (snooze). |
| `estimate_min` | int? | Estimated effort. |
| `energy` | enum? | `low`/`medium`/`high` — used by planner. |
| `parent_id` | FK? | Subtasks; unlimited nesting, UI shows 3 levels by default. |
| `depends_on` | M:N | Blocks/blocked-by. Blocked tasks auto-show `blocked`. |
| `recurrence` | RRULE | RFC 5545 RRULE + mode `fixed` (by schedule) or `after_completion`. |
| `waiting_on` | text? | Person/thing for `waiting` status. |
| `external_ref` | JSON? | `{provider, id, url, synced_at, remote_status}`. |
| `urgency` | float | Computed (§5.5), cached, not user-editable. |
| `position` | float | Manual ordering within lists/columns (fractional indexing). |
| `created_at`, `updated_at`, `completed_at`, `deleted_at` | datetime | Soft delete. |

### 5.3 Workspaces ("companies") and context

- A **workspace** represents "who this work is for": `Personal`, `Umbrella`, a product name, a client, etc. Fields: `name`, `slug` (`@umbrella`), `color`, `icon` (Nerd Font glyph), `kind` (`personal|company|product|client`), optional `parent_id` (product under company), `work_hours` (e.g. Mon–Fri 09:00–18:00), linked integration accounts.
- **Context** = active workspace filter (header shows it). `gc` or `@` in palette switches. `@all` shows everything. Context persists per session and can auto-switch on schedule (e.g. weekday 9–18 → `@umbrella`, otherwise `@personal`).
- Projects belong to exactly one workspace. Tasks without a project still belong to a workspace (default: `Personal`).

### 5.4 Status workflow

```
inbox ─▶ todo ─▶ next ─▶ in_progress ─▶ done
          │        │          │    ╲
          │        └────▶ waiting   ▶ blocked (auto when deps open)
          └──────────────▶ someday
any ─▶ cancelled        done/cancelled ─▶ todo (reopen)
```

| Status | Meaning | Key |
|--------|---------|-----|
| `inbox` | Captured, not triaged | — |
| `todo` | Accepted, not started | `s t` |
| `next` | Chosen for soon (GTD "next action") | `s n` |
| `in_progress` | Actively working; only one may have a running timer | `s p` / `space` toggles |
| `waiting` | Delegated / waiting on someone (`waiting_on`) | `s w` |
| `blocked` | Derived from open dependencies; can also be set manually | `s b` |
| `someday` | Parked; hidden from default views | `s s` |
| `done` | Completed (`x` key) | `x` |
| `cancelled` | Won't do | `s c` |

Statuses are configurable per workspace (rename, hide, add custom statuses mapped to one of the base categories `open|active|waiting|closed`), so Kanban columns can mirror a company's process.

### 5.5 Urgency score

Computed on change and hourly; drives default sort in "Next up". Coefficients configurable in `config.toml`:

```
urgency = 6.0*priority_norm + 12.0*due_proximity + 4.0*is_next
        + 3.0*is_scheduled_today + 2.0*age_norm + 1.0*has_estimate
        - 5.0*is_blocked - 3.0*is_waiting + 1.5*external_assigned
        + tag_coefficients(...)          # e.g. #urgent +5
```

`due_proximity`: 1.0 if overdue, linear decay to 0 at 14 days out. The detail pane shows the urgency breakdown on `i`.

### 5.6 Other entities (brief)

- **Category:** `name`, `color`, `icon`. Seeded: Engineering, Meetings, Admin, Learning, Errand, Health, Finance, Social.
- **Tag:** `name` (unique, case-insensitive), `color`. Hierarchy by `/`.
- **TimeEntry:** `task_id`, `start`, `end`, `source` (`focus|manual|timer`), `note`.
- **Event:** mirrored calendar event: `calendar_id`, `provider_id`, `etag`, `title`, `start`, `end`, `all_day`, `location`, `meet_url`, `attendees`, `status`, `linked_task_id?`.
- **Habit:** `name`, `schedule` (RRULE), `target`, check-ins; shown as heatmap.
- **JournalEntry:** `date`, `body` (markdown), `mood?`.
- **Summary:** `kind` (`daily|weekly|standup|custom`), `period`, `body`, `generated_by` (`template|ai:<model>`).
- **SavedView:** name, query (§6.5), layout (`list|board|tree|calendar`), group-by, sort, pinned to Home?
- **Template:** task or project template with placeholder variables and relative dates (e.g. "Release checklist" → 8 subtasks, due offsets).
- **AuditLog:** every mutation (entity, field, old, new, actor `user|sync:<provider>|ai|mcp`, timestamp). Powers undo history and "what changed".

---

## 6. Task flow

### 6.1 Quick-add (capture)

Opened with `a` anywhere (floating input, autocompletes as you type). Natural syntax:

```
Review webhook PR @umbrella +payments #review !3 due:fri 5pm ~45m every:weekday
Call Ada about contract tomorrow 3pm-3:30pm @personal #calls
Write Q1 plan ^Planning sched:mon est:2h energy:high
```

| Token | Meaning | Example |
|-------|---------|---------|
| `@name` | Workspace | `@umbrella`, `@personal` |
| `+name` | Project | `+payments` |
| `#name` | Tag | `#review`, `#area/backend` |
| `^name` | Category | `^Admin` |
| `!0`–`!4` / `!!` | Priority | `!3` = high |
| `due:` | Due date/time | `due:tomorrow`, `due:2026-12-20`, `due:fri 5pm`, `due:eow` |
| bare date phrase | Due (heuristic) | `tomorrow 3pm` |
| `sched:` / `on:` | Scheduled date | `sched:mon` |
| `HH:MM-HH:MM` | Time block | `3pm-3:30pm` |
| `~` / `est:` | Estimate | `~45m`, `est:2h` |
| `every:` | Recurrence | `every:weekday`, `every:2w`, `every:month on 1` |
| `wait:` | Waiting on | `wait:ada` |
| `dep:` | Depends on | `dep:#123` |
| `defer:` | Snooze until | `defer:next mon` |
| `//` | Description follows | `Fix bug // stack trace in sentry` |

- Live preview below the input renders parsed chips (`@Umbrella` `+payments` `Fri 17:00` `~45m`) so mistakes are visible before saving.
- Unknown `@`/`+`/`#` values prompt "create new?" inline.
- Deterministic parser first (own token grammar + `interim` with `jiff_1` for date phrases); if `ai.parse = true` and the deterministic parse leaves ambiguity, an AI fallback returns structured JSON (§10).
- `shift-enter` saves and opens the detail editor; `ctrl-enter` saves and keeps the input open for rapid multi-capture.

### 6.2 Viewing and editing

- **List row:** status glyph · priority bar · title · chips (workspace color dot, project, tags) · right-aligned due (relative: "in 2h", red when overdue) · estimate · external icon (, Linear, Jira).
- **Detail pane** (`enter` or `l`): all fields as an editable form; description rendered as markdown; subtasks tree; dependencies; time entries; activity/audit timeline; external link (`o` opens in browser).
- **Inline edits** from any list (no modal): `e` title, `E` open in `$EDITOR` (markdown front-matter round-trip), `d` due, `D` scheduled, `t` tags, `m` move workspace/project, `c` category, `1`–`4` priority (when list focused, `ctrl` + number to avoid conflict with screen switching), `>`/`<` push due ±1 day, `z` snooze/defer menu.
- **Multi-select:** `v` visual mode, `V` select all in view, then any edit applies to all.
- **Undo/redo:** `u` / `ctrl-r`, unlimited within session, backed by AuditLog.
- **Reorder:** `J`/`K` move item; board view: `H`/`L` move between columns.
- **Archive/delete:** `#` soft-delete with undo toast; Trash view purges after 30 days.

### 6.3 Day view (Today screen)

```
╭ Today · Mon 15 Dec ─────────────────────╮╭ Tasks ────────────────────────────╮
│ 08:00                                   ││ OVERDUE                            │
│ 09:00 ▇▇ Standup (Meet)       @Umbrella ││ ○ !3 Renew SSL cert   @OR  -1d     │
│ 09:30 ░░ Fix webhook retry  ~45m        ││ DUE TODAY                          │
│ 10:15                                   ││ ◐ !3 Fix webhook retry  14:00      │
│ 11:00 ▇▇ 1:1 with Ada                   ││ ○ !2 Review PR #482    ⑂ GH       │
│ 12:00 ── now ────────────────────────── ││ SCHEDULED                          │
│ 13:00 ░░ Review PR #482     ~30m        ││ ○    Write Q1 plan      ~2h        │
│ ...                                     ││ UNSCHEDULED NEXT  (P to auto-plan) │
╰─────────────────────────────────────────╯╰────────────────────────────────────╯
 Capacity: 5h10m planned / 7h available · 2 meetings · focus 1h20m logged
```

- `[` / `]` previous/next day, `T` back to today, `gd` jump to date.
- `▇` = calendar events, `░` = time-blocked tasks; overlaps shown side by side.
- `>` on a task in the right pane schedules it at the next free slot; `P` runs the planner (§6.6).
- Capacity bar: estimate sum vs. free hours in the workspace's work hours.

### 6.4 Board, list, and tree layouts

- **List** (default): grouped by status, due bucket, project, workspace, category, or tag (`ctrl-g` cycles).
- **Board:** Kanban columns from the workspace's statuses; WIP limits optional (column header turns amber when exceeded).
- **Tree:** project → task → subtasks outline, collapsible (`za`/`zo`/`zc` like vim folds).

### 6.5 Filter / query language

Used in saved views, the `/` live filter, CLI, and MCP:

```
status:open @umbrella +payments #review due:<=eow -#someday
priority:>=high and (due:today or sched:today)
ext:github is:assigned updated:>-2d
text:"webhook"  est:<30m  energy:low
```

Operators: `:` equals, `:>`/`:<`/`:>=`/`:<=`, `-` negation, `and`/`or`/parentheses, relative dates (`today`, `tomorrow`, `eow`, `eom`, `-3d`, `+1w`). Built-in smart lists: **Next up**, **Today**, **Overdue**, **This week**, **Waiting**, **Someday**, **No due date**, **Quick wins** (`est:<15m`), **Low energy**, **Assigned to me (external)**, **Recently completed**.

### 6.6 Planner (auto-schedule)

`P` on Today or Calendar runs the planner for the selected day (or week with `shift-P`):

1. Collect candidates: overdue, due ≤ horizon, `next`, `scheduled_for` in range; exclude `waiting/blocked/someday/deferred`.
2. Free slots = workspace work hours − calendar events − existing blocks − buffer (default 10 min around meetings).
3. Greedy fill by urgency; respect `energy` vs. time-of-day preference (high energy mornings by default), dependencies (prereq first), daily cap (default 6h focused work), and minimum block size (25 min).
4. Output is a **proposal**, shown as ghost blocks. `enter` accepts all, `x` rejects one, `r` re-roll with AI (if enabled) which can reason about context ("group the two review tasks"). Nothing writes to Google Calendar until accepted.

### 6.7 Recurrence & rollover

- RRULE-based; next instance is created on completion (`after_completion`) or pre-generated 1 instance ahead (`fixed`).
- Model: a hidden series template plus instances linked by `series_id`. Deleting or skipping one instance records an exception (`EXDATE`) and never ends the series. Editing asks "this / this and following / all".
- Setting a recurrence shows a preview of the next 5 dates before confirming.
- **Rollover:** at day start, unfinished tasks scheduled for yesterday move to today with a `↻ rolled n×` indicator; after 3 rollovers the task is flagged in the shutdown review ("still relevant? defer / someday / delete").

### 6.8 Notifications & reminders

- macOS notifications via `notify-rust` (Linux: libnotify) for: reminders (`remind:` token or default N min before due/time-block), event start (configurable lead), focus session end, daily brief ready.
- A lightweight **background agent** (`mr daemon`, launchd plist provided) keeps reminders and sync running when the TUI is closed. The TUI and daemon share the DB (SQLite WAL mode) and talk over a Unix socket for live refresh.

---

## 7. Homepage (dashboard)

### 7.1 Layout model

- Home is a **grid of widgets** defined in `~/.config/muster/home.toml`. Each widget has `type`, `title?`, `col`, `row`, `w`, `h` (in grid units, 12-column grid), `refresh`, and type-specific options.
- Multiple **Home pages** (`[[page]]`) switchable with `ctrl-←/→`, e.g. "Work", "Personal", "News". A page can bind to a workspace context.
- **Layout editor** (`,` → Home → `e`): move (`hjkl`), resize (`HJKL`), add (`a` opens widget catalog), remove (`#`). Changes write back to `home.toml` (comments preserved via `toml_edit`).
- Each widget is focusable (`tab`); `enter` opens the item or expands the widget full-screen; `o` opens in browser; `s` saves to read-later; `a` turns an item into a task (link attached).

Example:

```toml
[[page]]
name = "Work"
context = "@umbrella"

  [[page.widget]]
  type = "brief"          # Daily Brief
  col = 0; row = 0; w = 8; h = 4

  [[page.widget]]
  type = "agenda"
  col = 8; row = 0; w = 4; h = 8

  [[page.widget]]
  type = "tasks"
  view = "Next up"
  col = 0; row = 4; w = 8; h = 6

  [[page.widget]]
  type = "github_trending"
  language = ["rust", "go", "typescript"]
  since = "daily"
  col = 0; row = 10; w = 6; h = 6

  [[page.widget]]
  type = "feed"
  sources = ["hn:top", "lobsters:hottest", "devto:top?tag=rust"]
  col = 6; row = 10; w = 6; h = 6
```

### 7.2 Widget catalog

**Productivity**

| Widget | Shows |
|--------|-------|
| `brief` | Daily Brief: greeting, meetings, top-3, overdue, new external items, yesterday's wins. AI-written or template. |
| `agenda` | Today's (or next N days') events + time blocks; countdown to next. |
| `tasks` | Any saved view (Next up, Overdue, Waiting...). |
| `inbox` | Untriaged count + latest captures; `enter` starts triage. |
| `focus` | Pomodoro/timer control + today's focus total. |
| `capacity` | Planned vs available hours, this week burndown. |
| `habits` | Habit check-ins + streak heatmap. |
| `journal` | Today's journal prompt / last entry. |
| `stats` | Completed this week, streak, time per workspace (bar/pie). |
| `countdown` | Days until named dates (launch, vacation). |

**Work integrations**

| Widget | Shows |
|--------|-------|
| `github_inbox` | Review requests, assigned issues/PRs, mentions, failing CI on my PRs. |
| `github_notifications` | Unread notifications grouped by repo. |
| `linear` | My issues by state for current cycle. |
| `jira` | My open issues (JQL configurable), sprint progress. |
| `releases` | New releases of watched repos (e.g. `ratatui/ratatui`, `tokio-rs/tokio`). |
| `repo_pulse` | Stars/issues/PR counts for my own repos with sparkline deltas. |

**News & discovery**

| Widget | Shows |
|--------|-------|
| `github_trending` | Trending repos by language/period: name, description, stars today, language dot. |
| `feed` | Any mix of sources: Hacker News (top/best/new/show/ask), Lobsters (hottest, by tag), dev.to (top, by tag), RSS/Atom URLs. Dedupes by URL across sources. |
| `oss_news` | Curated preset of RSS: This Week in Rust, GitHub Blog, Changelog News, LWN headlines, OpenSSF, Linux Foundation, project blogs (user-editable list). |
| `digest` | AI digest: top 5 items across all feeds clustered by topic with one-line why-it-matters, filtered by user interests (`interests = ["rust", "fintech", "tui", "payments"]`). |
| `arxiv` / `papers` | (Optional) arXiv cs.* RSS by category. |

**Ambient**

| Widget | Shows |
|--------|-------|
| `clock` | Big-text clock + world clocks (team time zones). |
| `weather` | Current + today (Open-Meteo, no key). |
| `system` | CPU/mem/battery sparkline (lightweight, `sysinfo`). |
| `quote` / `tip` | Muster key tip of the day or custom quotes file. |
| `command` | Output of any shell command on an interval (escape hatch; e.g. `gh pr status`, `kubectl get pods`). Rendered with `ansi-to-tui`. |
| `markdown` | Static/pinned markdown file (goals, notes). |

### 7.3 Feed engine

- Fetchers are async (Tokio), each source has its own refresh interval, ETag/Last-Modified caching, exponential backoff, and per-host rate limiting.
- Items are normalised into `FeedItem {source, id, title, url, author, score, comments, published_at, tags, summary?, read, saved}` and stored in SQLite (30-day retention, saved items kept forever).
- Home renders cached items immediately; refreshed items fade in (tachyonfx `fade_from`), new items get a dot.
- Read state syncs across widgets (reading on HN widget marks the same URL read in `digest`).
- **Feeds screen** (`6`): three-pane reader (sources → items → preview). Preview fetches the article and renders a readability-extracted markdown view in the terminal (`readability`-style extraction + `ratatui-markdown`), images via `ratatui-image` when the terminal supports Kitty/Sixel graphics (Ghostty supports Kitty graphics).
- Keys: `o` open in browser, `s` save to read-later, `a` make task ("Read: ..." with link, `#reading`), `c` open comments (HN/Lobsters thread rendered as a tree), `m` mute source/domain/keyword.

### 7.4 Data sources (v1)

> Facts in this table are verified in §17 research notes; re-verify before implementation.

| Source | Endpoint | Auth | Notes |
|--------|----------|------|-------|
| GitHub Trending | `https://github.com/trending/{lang}?since=daily\|weekly\|monthly` (HTML scrape; rows are `article.Box-row`) | none | No official API; markup can change without notice. Scraper isolated behind a trait with a snapshot test; fallback: Search API `q=created:>{date}&sort=stars&order=desc` ("new and starred", not true trending). |
| GitHub Search/REST | `https://api.github.com/...` | token (reuse `gh auth token` or keychain) | Search: 10 req/min unauthenticated, higher with token. Core REST: 60/hr unauthenticated, so always use the token. |
| GitHub releases (watched repos) | `https://github.com/{owner}/{repo}/releases.atom` | none | Atom feed, no API quota. Preferred over REST `releases/latest`. |
| Hacker News | Firebase `https://hacker-news.firebaseio.com/v0/{top,best,new,ask,show,job}stories.json`, `/item/{id}.json`; Algolia `https://hn.algolia.com/api/v1/search?tags=front_page` | none | Algolia returns a full list in one call; Firebase needs one call per item, so use it only for item detail/comments. |
| Lobsters | `https://lobste.rs/hottest.json`, `/newest.json`, `/t/{tag}.json` | none | No documented limit: poll ≥ 5 min, cache, generic User-Agent. |
| dev.to (Forem) | `https://dev.to/api/articles?top=N&tag=rust&per_page=N` | none for reads | |
| RSS/Atom | any URL (e.g. `this-week-in-rust.org/rss.xml`, `changelog.com/feed`) | none | `feed-rs` (RSS, Atom, JSON Feed); conditional GET with ETag / If-Modified-Since; OPML import/export. |
| Open-Meteo | `https://api.open-meteo.com/v1/forecast` | none | Weather widget. |

---

## 8. Calendar

### 8.1 Views

- **Day** (Today screen timeline), **3-day**, **Week** (7 columns, 30-min rows, all-day lane on top), **Month** (grid with event/task dots and counts; `enter` drills into day), **Year heatmap** (completed tasks/focus hours per day, GitHub-contribution style).
- Week view shows tasks with `start_at` as blocks and tasks with only `due_at` as flags on the day header.
- Keys: `n`/`N` next/prev period, `T` today, `v` cycle view, `a` new event/task at cursor slot, `enter` open, `m` move block (then `hjkl` to drag in 15-min steps), `+`/`-` resize, `J` join meeting (opens Meet/Zoom URL).
- Mouse: click to select, drag to move/resize blocks, scroll wheel to scroll time.

### 8.2 Google Calendar sync (two-way)

- **Auth:** OAuth 2.0 installed-app flow with PKCE and loopback redirect (`http://127.0.0.1:{random}`), opens system browser. Tokens stored in macOS Keychain via `keyring-core` + `apple-native-keyring-store`. Multiple Google accounts supported (one per workspace typical).
- **Scopes:** `calendar.events` + `calendar.calendarlist.readonly` + `calendar.app.created` (needed to create the `Muster` calendar). Each user supplies their own Personal-mode Desktop OAuth client (see research: Google Calendar OAuth).
- **Read:** incremental sync using `syncToken` per calendar; full resync on `410 Gone`. Window: −30 days to +180 days. Poll every 2 min while TUI open, every 10 min in daemon (push notifications need a public webhook, out of scope).
- **Write:**
  - Accepting a planner proposal or time-blocking a task creates an event on a user-chosen "Muster" calendar (default: create a secondary calendar named `Muster` so blocks never pollute primary), with `extendedProperties.private.muster_task_id`.
  - Moving/resizing a block PATCHes the event (using `etag` for conflict detection).
  - Completing a task optionally marks block title with ✓ (configurable).
  - Creating plain events (meetings) on any writable calendar from `a` in Calendar.
- **Conflicts:** last-writer-wins by `updated` timestamp, but if both sides changed since last sync, show a conflict toast with diff and let the user choose.
- **Also:** `.ics` import/export and read-only ICS URL subscriptions (holidays, team calendars). CalDAV in phase 3.

---

## 9. External work integrations

All providers implement one trait:

```rust
#[async_trait]
trait Provider {
    fn id(&self) -> ProviderId;
    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult>;   // items + new cursor
    async fn push(&self, change: &LocalChange) -> Result<RemoteAck>;     // status/comment/etc
    fn capabilities(&self) -> Capabilities;                              // what push supports
}
```

Imported items become tasks with `external_ref`. Rules per provider map remote fields → local (workspace, project, tags, priority). Imported tasks land in **Inbox** the first time unless an auto-accept rule matches.

### 9.1 GitHub

- **Auth:** reuse `gh auth token` if present (zero-config), else device flow / PAT in Keychain.
- **Pull:** assigned issues (`is:open assignee:@me`), PRs authored (`is:open author:@me`), review requests (`review-requested:@me`), mentions, notifications; CI status of my PRs (checks API). Via `octocrab` or REST/GraphQL.
- **Push (v1):** close/reopen issue when task done/reopened (opt-in per repo), add comment, mark notification read.
- **Mapping:** repo → workspace (glob rules: `umbrella/*` → `@umbrella`), labels → tags, milestone due date → `due_at`.

### 9.2 Linear

- **Auth:** personal API key (Keychain) or OAuth app.
- **Pull:** GraphQL `https://api.linear.app/graphql`, `viewer.assignedIssues` filtered by state type not completed/canceled; cycle info; priority → priority; team → project; labels → tags; `dueDate` → `due_at`.
- **Push:** state transitions mapped from local status (configurable map per team), comments.

### 9.3 Jira (Cloud)

- **Auth:** email + API token (Basic) stored in Keychain; OAuth 2.0 (3LO) later.
- **Pull:** JQL search (default `assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC`) using the current enhanced search endpoint (`/rest/api/3/search/jql`); sprint via Agile API.
- **Push:** transitions (`/transitions`) using status-name map, comments, worklogs from Muster time entries (opt-in).

### 9.4 Sync engine

- Per-provider worker with cursor, backoff, and rate-limit awareness (respect `Retry-After`, `X-RateLimit-*`).
- Local changes to external tasks go to an **outbox** table; replayed in order; failures surface in a **Sync** panel (`,` → Sync) with retry/discard.
- Remote deletions → local task marked `cancelled` with note, never hard-deleted.
- Offline: everything works; outbox drains when online.

---

## 10. AI features (optional)

Enabled when an Anthropic credential is configured (`ANTHROPIC_API_KEY` env or Keychain entry). Rust has no official Anthropic SDK, so Muster calls `POST https://api.anthropic.com/v1/messages` directly with `reqwest` (headers: `x-api-key`, `anthropic-version`, `content-type`).

### 10.1 Features

| Feature | Trigger | Input | Output |
|---------|---------|-------|--------|
| **NL capture fallback** | Ambiguous quick-add | Raw text, now, timezone, known workspaces/projects/tags | Structured JSON task (via `output_config.format` JSON schema) |
| **Daily Brief** | Morning, on demand (`b`) | Today's events, top tasks, overdue, new external items, yesterday's completions | ~120-word brief |
| **End-of-day / standup summary** | Shutdown review, `mr summary --standup` | Completed tasks, time entries, journal | "Yesterday / Today / Blockers" text, copy to clipboard |
| **Weekly review summary** | Weekly review | Week's data | Wins, slipped items, time by workspace, suggestions |
| **Plan assist** | `r` in planner | Proposal + constraints | Revised proposal JSON with rationale |
| **Task breakdown** | `B` on a task | Title + description | Suggested subtasks (user accepts each) |
| **Feed digest** | `digest` widget | Titles + snippets of new items, user interests | Clustered top items with one-liners |
| **Ask Muster** | Palette `?` query | Question + retrieved tasks/events (local search) | Answer with task references (e.g. "what did I do for Umbrella last week?") |

### 10.2 Model & request policy

- Default model `claude-opus-5-5` for all features; user can override per feature in config (e.g. a cheaper model for NL parsing and digests). Model IDs are config values, never hard-coded in logic.
- Use `output_config: { effort: ... }` per feature: `low` for parsing/digest, `medium` for briefs/summaries, `high` for planning. Thinking is adaptive (omit `thinking` param).
- Structured outputs (`output_config.format` with JSON schema) for parsing, planning, and breakdown; always validate parsed JSON before writing to DB.
- Always check `stop_reason` (handle `refusal`, `max_tokens`) before reading content; fall back to template output on any failure.
- Stream responses for briefs/summaries so text appears progressively.
- Prompt caching: stable system prompt + user profile first, volatile data last.
- **Privacy:** a per-workspace `ai = false` switch excludes that workspace's data from every AI request. An "AI preview" (`ctrl-p` in any AI dialog) shows exactly what will be sent. No AI call ever happens implicitly on startup unless `ai.brief_on_launch = true`.
- Cost guard: monthly token budget in config; usage tracked in DB and shown in Settings.

---

## 11. Additional features (recommended)

Prioritised; phase in §15.

1. **Focus mode / Pomodoro** — `f` on a task: full-screen big-text timer (`tui-big-text`), configurable work/break lengths, auto-logs TimeEntry, optional DND toggle via macOS Focus shortcut (`shortcuts run`).
2. **Time tracking** — manual timers, planned vs actual per task, weekly report by workspace/project/category; export CSV; optional Jira worklog push.
3. **Inbox triage flow** — one item at a time: `t` todo, `n` next, `s` someday, `d` set due, `m` move, `#` delete, `→` skip; "inbox zero" celebration.
4. **Shutdown / weekly review wizards** (§3).
5. **Templates & snippets** — project templates with relative dates; task snippets in quick-add (`/release` expands).
6. **Habits** — daily/weekly habits with streak heatmap on Home.
7. **Journal & notes** — daily journal; notes attached to tasks or standalone, stored as markdown files under `~/Documents/muster/notes` (git-friendly) with an index in SQLite. Link tasks with `[[#123]]`.
8. **Read-later** — saved feed items form a reading list; reading creates "Read: ..." tasks optionally.
9. **Global search** — `/` in palette: FTS5 over tasks, notes, journal, feed items, events.
10. **Shell integration** — `mr add`, `mr ls`, `mr done 123`, `mr today`, `mr next` (prints one line for prompt/status bars like starship, sketchybar, tmux), fish/zsh/bash completions.
11. **MCP server** — `mr mcp` exposes tools (`list_tasks`, `create_task`, `update_task`, `complete_task`, `search`, `get_today`, `get_summary`) over stdio so Claude Code and other agents can manage tasks. Mutations from MCP are tagged in AuditLog and undoable.
12. **Import/export** — Taskwarrior JSON, todo.txt, CSV, Markdown checklists, ICS; full JSON backup/restore.
13. **Sync (phase 3)** — optional encrypted sync between machines: either (a) git-backed JSON export (simple) or (b) CRDT-based sync (e.g. `automerge`) via a small self-hostable relay. Decide after v1 based on usage.
14. **Deep links** — `muster://task/01H...` URL scheme opens the TUI at an item (macOS handler, phase 3).
15. **Scramble mode** — `ctrl-s` masks task titles, company names, and event titles with placeholder text for screen-sharing and streaming.
16. **User shell shortcuts** — bind `!1`–`!9` to shell commands with the selected task as env vars (`MR_TASK_ID`, `MR_TASK_URL`), e.g. "create git branch from task".
17. **Layout presets** — pick from preset Home and Today layouts with a live preview in Settings before editing `home.toml` by hand.
18. **Plugins (phase 3)** — custom widgets as WASM components (`ratatui-wasm` approach) or external commands returning JSON.

---

## 12. Visual design & UX

### 12.1 Look

- **Default theme:** "Dusk" — dark, low-contrast background, one accent per workspace (workspace color used for dots/borders), semantic colors: overdue red, due-soon amber, done muted green, waiting blue, external items violet. Also ship: Light, Catppuccin (Mocha/Latte), Tokyo Night, Gruvbox, Rosé Pine, Nord; plus `theme = "terminal"` that uses ANSI 16 only.
- Token-based themes (`opaline`-style): `bg`, `surface`, `border`, `border_focus`, `text`, `text_muted`, `accent`, `danger`, `warn`, `ok`, `info`. User themes in `~/.config/muster/themes/*.toml`.
- Rounded borders, focused pane gets accent border + title highlight; unfocused panes dim slightly.
- Nerd Font glyphs by default with automatic ASCII fallback (`icons = "nerd" | "unicode" | "ascii"`).
- Truecolor when available (detect via `COLORTERM`), graceful 256/16 fallback.

### 12.2 Motion (subtle, skippable)

Using `tachyonfx`, all ≤ 200 ms, disabled with `animations = false` or `NO_MOTION`:

- Screen switch: 120 ms fade/slide.
- Completing a task: strike-through sweep + row collapse.
- New feed items: fade-in.
- Toasts: slide in from status bar.
- Loading: `tui-skeleton` shimmer instead of spinners for widgets.

### 12.3 Interaction details

- **Which-key popup:** pressing a prefix (`g`, `s`, `z`) shows available continuations after 300 ms.
- **Undo toasts** on every destructive action ("Task deleted · u undo").
- **Empty states** with a hint and the key to act ("No tasks today. `a` add · `P` plan from backlog").
- **Relative dates** everywhere, absolute on hover/detail.
- **Mouse:** click focus/select, double-click open, scroll, drag on calendar and board.
- **Clipboard:** `y` yank task as markdown link / standup line (OSC 52 so it works over SSH).
- **Accessibility:** no information conveyed by color alone (glyph + color), high-contrast theme, `--no-color`/`NO_COLOR` support.

### 12.4 Keybindings (defaults, fully remappable in `keys.toml`)

| Scope | Keys |
|-------|------|
| Global | `1`–`7` screens, `ctrl-k`/`:` palette, `a` quick-add, `/` filter, `?` help, `,` settings, `q` quit (or hide to daemon), `ctrl-z` suspend, `@` switch context, `u`/`ctrl-r` undo/redo, `R` review, `f` focus |
| Lists | `j/k` move, `g g`/`G` top/bottom, `enter` open, `x` done, `space` start/stop, `e/E` edit, `d/D` due/sched, `t` tags, `m` move, `z` snooze, `v` select, `J/K` reorder, `y` yank, `o` open link, `#` delete, `ctrl-g` group-by, `i` urgency info, `!1`–`!9` shell shortcuts |
| Calendar | `[`/`]` or `n/N` period, `T` today, `v` view, `m` move, `+/-` resize, `J` join call, `P` plan |
| Home | `tab` widget focus, `enter` expand, `e` edit layout, `r` refresh, `ctrl-←/→` pages |
| Feeds | `o` open, `s` save, `a` to task, `c` comments, `m` mute |

Alternate preset: `keymap = "emacs"` / `"basic"` (arrow keys + mnemonic letters).

---

## 13. Architecture

### 13.1 Crate layout (Cargo workspace)

```
muster/
├─ crates/
│  ├─ muster-core/     # domain types, query language, urgency, recurrence, planner (no I/O)
│  ├─ muster-store/    # SQLite (rusqlite), migrations, repositories, FTS5, audit log
│  ├─ muster-sync/     # provider trait, GitHub/Linear/Jira/Google adapters, outbox
│  ├─ muster-feeds/    # feed fetchers, normaliser, readability extraction
│  ├─ muster-ai/       # Claude Messages API client, prompts, schemas, budget
│  ├─ muster-tui/      # ratatui app: screens, widgets, themes, keymaps
│  ├─ muster-cli/      # clap CLI, MCP server, daemon entry points
│  └─ muster-daemon/   # background scheduler, reminders, IPC server
└─ xtask/              # release, completions, man pages
```

### 13.2 Runtime model

- **TUI loop:** Elm-style (`Model` → `Message` → `update` → `view`). Input via `crossterm` event stream; render at most 60 fps, only on state change or animation tick.
- **Async:** Tokio runtime; network/DB work in tasks; results come back as `Message`s over an mpsc channel. UI thread never awaits network.
- **DB:** single SQLite file `~/.local/share/muster/muster.db` (respect `XDG_DATA_HOME`), WAL mode, `rusqlite` with `bundled` feature, migrations via a small in-house `user_version` runner (`refinery` and `rusqlite_migration` do not support rusqlite 0.44). FTS5 for search. All writes through repository layer that also writes AuditLog in the same transaction.
- **Daemon IPC:** Unix socket `~/.local/state/muster/muster.sock`; TUI subscribes to change notifications (`data_version` pragma polling as fallback).
- **Config:** `~/.config/muster/{config.toml,home.toml,keys.toml,themes/}`; hot-reload on change (`notify` crate).
- **Secrets:** macOS Keychain via `keyring-core` + `apple-native-keyring-store`; never stored in config files or DB.
- **Logging:** `tracing` to `~/.local/state/muster/logs/` with rotation; `mr doctor` prints environment, integration status, and last errors (with secrets redacted).

### 13.3 Key dependencies (to pin at implementation time)

Latest stable on crates.io as of 2026-12-15:

| Crate | Version | Role |
|-------|---------|------|
| `ratatui` | 0.30.2 | UI |
| `crossterm` | 0.29.0 | Terminal backend |
| `tokio` | 1.54.2 | Async runtime |
| `reqwest` | 0.13.5 | HTTP (rustls) |
| `rusqlite` | 0.44.0 | SQLite (`bundled`, FTS5) |
| `jiff` | 1.1.1 | Date/time + tz (preferred over `chrono` 0.4.46 for DST handling) |
| `feed-rs` | 3.1.0 | RSS/Atom/JSON Feed |
| `octocrab` | 0.55.5 | GitHub |
| `tui-textarea-2` | 0.14.1 | Text editing (maintained fork; original `tui-textarea` 0.7.0 is stale) |

Google Calendar: call REST directly with `reqwest` + `oauth2` rather than the generated `google-calendar3` client, which is heavy.

Also planned (versions to pin at implementation time): `serde`/`serde_json`, `toml_edit`, `rrule` (behind a `Recurrence` trait), `interim`, `scraper`, `oauth2` (`default-features=false` + reqwest 0.13 adapter), `keyring-core`, `notify-rust`, `clap`, `tracing`, `ulid`, `nucleo` (fuzzy matching), `tachyonfx`, `ratatui-image` (`default-features=false`), `tui-big-text`, `tui-tree-widget`, `ansi-to-tui`, `sysinfo`, `rmcp` (MCP server, pin exact). Full verdicts: research "Rust crate due diligence".

### 13.4 Performance budgets

| Metric | Budget |
|--------|--------|
| Cold start to first paint (cached Home) | ≤ 150 ms |
| Keypress → frame | ≤ 16 ms p95 |
| Quick-add open → typing | ≤ 50 ms |
| Filter over 10k tasks | ≤ 30 ms |
| Idle CPU (TUI open, no animation) | < 1% |
| Binary size (release, stripped) | < 25 MB |
| Memory (10k tasks, 5k feed items) | < 120 MB |

### 13.5 Testing

- `muster-core`: unit + property tests (`proptest`) for parser, query language, recurrence, planner.
- `muster-store`: migration tests against fixture DBs.
- `muster-sync`/`muster-feeds`: recorded HTTP fixtures (`wiremock`); no live calls in CI.
- `muster-tui`: snapshot tests with ratatui `TestBackend` + `insta` for every screen at 3 sizes and 2 themes.
- End-to-end: scripted key sequences driving the app headlessly (e.g. "add task, schedule, complete, undo").

---

## 14. CLI surface

```
mr                         # launch TUI (Home)
mr add "<quick-add text>"  # capture; prints id
mr ls [query] [--json]     # list tasks
mr today | mr next         # one-screen agenda | single next task line
mr done <id>... | mr start <id> | mr stop
mr edit <id>               # opens $EDITOR with front-matter
mr plan [--day DATE]       # run planner, print proposal, --apply to accept
mr summary [--daily|--weekly|--standup] [--copy]
mr cal [--week]            # print agenda
mr feed [source]           # print feed headlines
mr sync [provider]         # force sync
mr import|export <format> <path>
mr mcp                     # MCP server over stdio
mr daemon [install|start|stop|status]
mr doctor
mr completions <shell>
```

All read commands support `--json`; exit codes: 0 ok, 1 user error, 2 not found, 3 sync/network error.

---

## 15. Roadmap

| Phase | Scope | Exit criteria |
|-------|-------|---------------|
| **0 — Skeleton** (week 1–2) | Workspace setup, DB + migrations, core model, TUI shell with screens/navigation/themes, quick-add parser, list view, detail pane, undo | Can capture, edit, complete, undo tasks with workspaces/projects/tags/categories |
| **1 — Daily driver** (week 3–5) | Today view, Calendar (day/week/month) local-only, smart lists + query language, board/tree layouts, recurrence, rollover, focus timer, time tracking, CLI basics, Home with productivity widgets | Replaces existing todo app for a week of real use |
| **2 — Home & feeds** (week 6–7) | Widget grid + layout editor, feed engine, GitHub trending, HN, Lobsters, dev.to, RSS, Feeds reader, read-later | Morning boot shows news in < 150 ms from cache |
| **3 — Integrations** (week 8–11) | Google Calendar two-way + time-blocking, GitHub, Linear, Jira, outbox/conflicts, daemon + notifications | Assigned work and meetings appear automatically; blocks land in Google Calendar |
| **4 — Intelligence** (week 12–13) | Planner, AI brief/summaries/NL parse/breakdown/digest/Ask, reviews wizards | Daily brief + shutdown review used daily |
| **5 — Ecosystem** (later) | MCP server, import/export, habits, journal/notes, multi-device sync, CalDAV, plugins, deep links | — |

> Scope note: the user asked for a comprehensive v1. Phases 0–4 together are "v1.0"; phases ship as internal milestones so the app is usable from week 2.

---

## 16. Acceptance criteria (v1.0)

1. From a cold start, Home renders cached content in ≤ 150 ms on an M-series Mac.
2. A task can be captured with workspace, project, tags, category, priority, due, estimate, and recurrence in one quick-add line; parsed chips preview before save.
3. Status can be changed from any list with ≤ 2 keystrokes; every change is undoable.
4. Today view shows events and time-blocked tasks on one timeline with capacity; planner produces an accept/reject proposal.
5. Google Calendar: events from ≥ 2 accounts appear within 2 min of change; moving a block in Muster updates Google within 10 s.
6. GitHub, Linear, and Jira assigned items import into Inbox with correct workspace mapping; completing them locally transitions remotely when enabled.
7. Home is fully configurable via `home.toml` and the in-app layout editor; ≥ 15 widget types available.
8. All features work with no network (cached) and with no AI key (template summaries).
9. Every screen passes snapshot tests at 80×24, 120×40, 200×60.
10. `mr` CLI supports add/list/done/today/summary with `--json`.

---

## 17. Research notes & verification status

- Reference apps: verified via Terminal Trove and `ratatui/awesome-ratatui` (2026-12-15).
- Reddit r/tui and r/CLI: not reachable from the browser tool in this session; community input should be gathered manually before finalising UX details.
- Feed endpoints (§7.4): curl-tested 2026-12-15. GitHub authenticated rate limits, and the dev.to rate limit are not verified. Reddit dropped for v1: no-auth access is blocked, new API access closed 2026-10-31, and public API access reportedly ends March 2027 (research: Reddit feed feasibility).
- Crate versions (§13.3): crates.io API, 2026-12-15.
- Taskwarrior urgency defaults (for calibrating §5.5): next 15, due 12, blocking 8, priority H/M/L 6/3.9/1.8, scheduled 5, active 4, age 2, waiting −3, blocked −5.

---

## 18. Open questions

1. ~~Name~~ — resolved: Muster, alias `mr`.
2. **Autostart method:** Ghostty `command = muster` vs. fish `config.fish` hook vs. launchd + `mr daemon` only?
3. **Notes storage:** markdown files on disk (git-friendly) vs. inside SQLite only?
4. **Sync (phase 5):** git-backed export vs. CRDT relay — decide after 4 weeks of single-machine use.
5. **Jira auth:** API token is simplest; is OAuth 3LO required by Umbrella's Atlassian admin policy?
6. **Default work hours / daily focus cap** per workspace?
7. **Licence / open source?** Affects plugin and sync design choices.
