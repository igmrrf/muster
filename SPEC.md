# Muster — Product & Technical Specification

> Name: **Muster** (binary `muster`, short alias `mr`). Name and alias confirmed 2026-12-15. Packages install only the `muster` binary (avoiding clash with Homebrew's `myrepos`); `install.sh` and `muster init` auto-configure `alias mr=muster` only when `mr` is unassigned (`command -v mr` and shell aliases clear), otherwise notifying the user with manual alias directives.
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

1. Terminal opens → user launches `muster` (`mr`) manually (or via optional `[launch]` config that opens a configured terminal app by macOS app name and runs `mr`).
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

Navigation: number keys (`1`–`7`) switch screens globally; `tab`/`shift-tab` cycle panes; `h j k l` / arrows move; `g` prefix for "go to" (`gg` top, `gt` today, `gi` inbox, `gp` project picker, `gw` workspace picker, `gd` jump to date, `gr` review); `esc` backs out; `backspace` = history back.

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
Event (calendar) 0─1 Task (time block)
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
| `category_id` | FK? | At most one category per task — how the work is carried out (e.g. Technical, Research, Reviews, Meetings, Admin). |
| `tags` | M:N | Free-form domain/topic labels about the task (`#onboarding`, `#auth`, `#kyb`, `#area/sub`). |
| `due_at` | datetime? | Hard deadline. Date-only or date+time. |
| `scheduled_for` | date? | "Do on" date (when you plan to work on it). |
| `start_at` / `end_at` | datetime? | Time block on calendar. |
| `defer_until` | datetime? | Hidden from active views until then (snooze). |
| `estimate_min` | int? | Estimated effort. |
| `energy` | enum? | `low`/`medium`/`high` — used by planner. |
| `parent_id` | FK? | Subtasks; unlimited nesting, UI shows 3 levels by default. |
| `depends_on` | M:N | Blocks/blocked-by. Open dependencies derive a read-only `blocked` state (not a stored status). |
| `series_id` | FK? | Links recurring instances to a hidden series template (RFC 5545 RRULE + `fixed` or `after_completion` mode + `EXDATE` exceptions; §6.7). |
| `rollover_count` | int | Number of days a non-recurring `scheduled_for` task has rolled forward (§6.7). |
| `waiting_on` | text? | Person/thing for `waiting` status (covers human/external blockers). |
| `external_ref` | JSON? | `{provider, id, url, synced_at, remote_status}`. |
| `urgency` | float | Computed (§5.5), cached, not user-editable. |
| `position` | float | Manual ordering within lists/columns (fractional indexing). |
| `created_at`, `updated_at`, `completed_at`, `deleted_at` | datetime | Soft delete; Trash auto-purges after 30 days (hard-deleting dependent rows; use `cancelled` to keep history/time entries). A subtask is not a dependent row: it is purged only after its own 30 days in Trash, and becomes a top-level task when its parent is purged first. |

### 5.3 Workspaces ("companies") and context

- A **workspace** represents "who this work is for": `Personal`, `Umbrella`, a product/service (`api-service`), a client, etc. Fields: `name`, `slug` (`@umbrella`, `@umbrella/api-service`), `color`, `icon` (Nerd Font glyph), `kind` (`personal|company|product|client`), optional `parent_id` (capped at **2 levels**: top-level workspace → child workspace, no grandchildren), `work_hours` (e.g. Mon–Fri 09:00–18:00), `ai` privacy flag (defaults to `false` for `company`/`client`, `true` for `personal` and top-level `product`), linked integration accounts.
- **Inheritance:** a child workspace inherits `work_hours` and `ai` privacy settings from its parent unless explicitly overridden (so a `product` child under a `company` inherits `ai = false` by default).
- **Context** = active workspace filter (header shows it). `gc` or `@` in palette switches; `@all` shows everything. Selecting a parent context (e.g. `@umbrella`) rolls up tasks from its child workspaces (`@umbrella/api-service`), while selecting a child filters to that child only. Context persists per session and can auto-switch on schedule (e.g. weekday 9–18 → `@umbrella`, otherwise `@personal`).
- **Workspace vs Project:** an ongoing product, service, or client with its own integrations or context filter is a child **Workspace**; a finite or named initiative inside one workspace is a **Project** (`+kyb-v2`). Tasks without a project still belong to a workspace (default: `Personal`).

### 5.4 Status workflow

v1 ships with a **fixed set of 8 stored statuses** across all workspaces (per-workspace custom statuses are deferred; external providers map their remote states onto Muster's fixed statuses).

```
inbox ─▶ todo ─▶ next ─▶ in_progress ─▶ done
          │        │          │
          │        └────▶ waiting
          └──────────────▶ someday
any ─▶ cancelled        done/cancelled ─▶ todo (reopen)
```

| Status | Stored? | Meaning | Key |
|--------|---------|---------|-----|
| `inbox` | yes | Captured, not triaged | — |
| `todo` | yes | Accepted, not started | `s t` |
| `next` | yes | Chosen for soon (GTD "next action") | `s n` |
| `in_progress` | yes | Actively working; only one may have a running timer | `s p` / `space` toggles |
| `waiting` | yes | Delegated or blocked on someone/something external (`waiting_on`) | `s w` |
| `someday` | yes | Parked; hidden from default views | `s s` |
| `done` | yes | Completed (`x` key) | `x` |
| `cancelled` | yes | Won't do (keeps task history and logged time) | `s c` |
| `blocked` | **derived** | Read-only badge/filter computed from open `depends_on` tasks; never stored manually | — |

### 5.5 Urgency score

Computed on change and hourly; drives default sort in "Next up". Coefficients configurable in `config.toml`:

```
urgency = 6.0*priority_norm + 12.0*due_proximity + 4.0*is_next
        + 3.0*is_scheduled_today + 2.0*age_norm + 1.0*has_estimate
        + 5.0*is_blocking - 5.0*is_blocked - 3.0*is_waiting
        + 1.5*external_assigned + tag_coefficients(...)  # e.g. #urgent +5
```

`due_proximity`: 1.0 if overdue, linear decay to 0 at 14 days out. The detail pane shows the urgency breakdown on `i`.

### 5.6 Other entities (brief)

- **Category:** `name`, `color`, `icon` (user-editable list; 0..1 per task — how the work is carried out). Seeded: `Technical`, `Research`, `Reviews`, `Meetings`, `Admin`, `Errand`, `Health`, `Finance`.
- **Tag:** `name` (unique, case-insensitive), `color`. Domain/topic info about the task (e.g. `onboarding`, `auth`, `kyb`, `wallet`, `withdrawal`, `notifications`). Hierarchy by `/`.
- **TimeEntry:** `task_id`, `start`, `end`, `source` (`focus|manual|timer`), `note`.
- **Event:** mirrored calendar event: `calendar_id`, `provider_id`, `etag`, `title`, `start`, `end`, `all_day`, `location`, `meet_url`, `attendees`, `status`, `linked_task_id?`.
- **Habit:** `name`, `schedule` (RRULE), `target`, check-ins; shown as heatmap.
- **JournalEntry:** `date`, `body` (markdown), `mood?`.
- **Summary:** `kind` (`daily|weekly|standup|custom`), `period`, `body`, `generated_by` (`template|ai:<model>`).
- **SavedView:** name, query (§6.5), layout (`list|board|tree|calendar`), group-by, sort, pinned to Home?
- **Template:** task or project template with placeholder variables and relative dates (e.g. "Release checklist" → 8 subtasks, due offsets).
- **AuditLog:** every mutation (entity, field, old, new, actor `user|sync:<provider>|ai|mcp`, timestamp), except what the clean-up removes or releases (Trash, a subtask's link to a purged parent) and cached values (urgency). Retained for **90 days** with automatic background pruning; powers in-session undo history and "what changed".

---

## 6. Task flow

### 6.1 Quick-add (capture)

Opened with `a` anywhere (floating input, autocompletes as you type) or from any shell via `mr add "<text>"`. Natural syntax:

```
Review webhook PR @umbrella +payments #review !3 due:fri 5pm ~45m every:weekday
Call Ada about contract tomorrow 3pm-3:30pm @personal #calls
Write Q1 plan ^Admin sched:mon est:2h energy:high
```

#### v1 Token Grammar

| Token | Meaning | Syntax & Examples | Cardinality |
|-------|---------|-------------------|-------------|
| `@name` | Workspace (supports 2-level `@parent/child`) | `@umbrella`, `@umbrella/api-service`, `@personal` | Single (last-wins + warning) |
| `+name` | Project (scoped to resolved workspace) | `+payments`, `+"Q1 Plan"` | Single (last-wins + warning) |
| `#name` | Tag (must contain ≥1 letter; supports `#area/sub`) | `#review`, `#area/backend` | Multi (accumulate + dedupe) |
| `^name` | Category | `^Admin`, `^"Deep Work"` | Single (last-wins + warning) |
| `!0`–`!4` / `!`–`!!!!` / `!word` | Priority (`0`=none, `1`=low, `2`=med, `3`=high, `4`=urgent) | `!3`, `!!`, `!high`, default `0` | Single (last-wins + warning) |
| `due:` | Due date/time (date-only sets `due_has_time = false`; explicit time sets `due_has_time = true`) | `due:tomorrow`, `due:2026-12-20`, `due:fri 5pm`, `due:eod`, `due:eow`, `due:+3d` | Single (last-wins + warning) |
| bare date phrase | Conservative heuristic: unambiguous date at start/end of title (or adjacent to time range) | `tomorrow`, `fri 5pm` → `due_at`; paired with time range → `scheduled_for` (no `due_at`) | Single |
| `sched:` / `on:` | Scheduled date | `sched:mon`, `on:thu` | Single (last-wins + warning) |
| `HH:MM-HH:MM` / `3pm-3:30pm` | Time block (on paired date, `sched:` date, or today; fills `estimate_min` if `~`/`est:` omitted) | `3pm-3:30pm`, `14:00-16:00` | Single |
| `~` / `est:` | Estimate | `~45m`, `~1h30m`, `est:2h` | Single (last-wins + warning) |
| `every:` / `every!:` | Recurrence (`every:` = `fixed`, `every!:` = `after_completion`) | `every:weekday`, `every:2w`, `every!:3d`, `every:mon,wed,fri`, `every:month on 1`, `every:month on 1st mon` | Single (last-wins + warning) |
| `energy:` | Energy level (`low`, `med`, `high`) | `energy:high` | Single (last-wins + warning) |
| `wait:` | Waiting on (also sets status → `waiting`) | `wait:ada`, `wait:"Ada Lovelace"` | Single (last-wins + warning) |
| `dep:` | Depends on local task ID(s) | `dep:12`, `dep:#123`, `dep:12,15` | Multi (accumulate + dedupe) |
| `defer:` | Snooze / defer until | `defer:next mon`, `defer:+3d` | Single (last-wins + warning) |
| `//` | Description boundary (everything after ` //` is verbatim; no tokens parsed inside) | `Fix bug // ping @ada about #482` | Terminates parsing |

*Deferred post-v1:* `/snippet` expansion (Phase 5).

#### Lexing, Collisions & Quoting

- **Token boundaries:** All sigils (`@`, `+`, `#`, `^`, `!`, `~`) and `//` require start-of-input or preceding whitespace, so URLs (`https://sentry.io`), emails (`ops@umbrella.example`), and `C++` stay literal in the title.
- **Numeric `#`:** `#` followed solely by digits (`#482`, `#12`) is always literal title text (PR/issue number), never a tag.
- **Escaping & quoting:** A leading backslash (`\@ada`, `\#general`, `\!1`) forces any token literal into the title. Identifier tokens (`@`, `+`, `#`, `^`, `wait:`) match `[A-Za-z0-9_/-]+` case-insensitively and accept double quotes for spaces (`+"Q1 Plan"`, `wait:"Ada Lovelace"`).
- **Greedy date/recurrence values:** `due:`, `sched:`/`on:`, `defer:`, and `every:`/`every!:` greedily consume contiguous date/recurrence words immediately following the colon and stop at the next sigil/prefix token, `//`, or non-date word.
- **Title normalization:** Interior whitespace left after token extraction collapses to single spaces and trims; an empty resulting title is rejected with a validation error.

#### Date Aliases, Bare Dates & Recurrence

- **Muster alias layer (before `interim` with `jiff_1`):** `tod`/`today`, `tom`/`tmr`/`tomorrow`, `eod` (workspace work-hours end, default `17:00`), `eow` (Friday of current week, or next Friday if already Fri after EOD/weekend), `eom` (last day of month), `noon` (`12:00`), `in <N><m|h|d|w>` / `in <N> days|weeks|hours`, and `+<N><d|w>`.
- **Date-only vs timed `due:`:** Date-only `due:` stores `due_has_time = false` (overdue starting `00:00` the next day); explicit time stores `due_has_time = true` (overdue once `now > due_at`).
- **Conservative bare dates:** Only unambiguous date phrases (`today`, `tomorrow`, `tom`, `mon`–`sun`, `next <day>`, `in N d/w`, `15 dec`, `YYYY-MM-DD`) at the start/end of the remaining title or adjacent to a time range are extracted; bare years (`2025`) and ambiguous month words (`may`, `march` without a day) are ignored. Ignored if `due:` is already set.
- **v1 `every:` / `every!:` vocabulary:** `day`/`daily`, `weekday`/`weekdays`, `week`/`weekly`, `month`/`monthly`, `year`/`yearly`, `<N><d|w|m|y>`, single or comma-separated weekdays (`mon,wed,fri`), and `month on <D|last|<ord> <weekday>>`. Unrecognised phrases set an ambiguity warning rather than failing silently.

#### Defaults, Unknown Entities & AI Fallback

- **Defaults:** Omitted `@workspace` inherits the active single-workspace Context (falling back to `default_workspace`, default `Personal`, when Context is "All" or in CLI). Omitted status defaults to `inbox`, except `wait:` → `waiting` and `sched:`/`on:`/time-block → `todo`.
- **Unknown entities:**
  - `#tag`: auto-creates on save (`+new` badge in TUI preview; auto-created in `mr add`).
  - `+project`: TUI prompts inline to create under the resolved workspace; CLI fails with closest-match suggestion unless `--create` is passed.
  - `@workspace` and `^category`: never silently auto-created — TUI flags with fuzzy-match suggestions and explicit confirm-to-create; CLI fails with closest-match suggestion unless `--create` is passed.
- **Live preview & AI fallback:** Live preview below the input renders parsed chips (`@Umbrella` `+payments` `Fri 17:00` `~45m`) and any warnings before saving. Deterministic parser always runs first; when `ai.parse = true`, AI fallback is **explicit** (`ctrl-a` "Parse with AI" in TUI, populating preview chips for review before save; `mr add --ai` in CLI) — never silent on Enter. Disabled with a privacy indicator whenever the active Context or parsed `@workspace` has `ai = false`.
- **Save actions (TUI):** `enter` saves and closes; `shift-enter` saves and opens the detail editor; `ctrl-enter` saves and keeps the input open for rapid multi-capture.
- **Test fixtures:** 34 canonical input/output test cases live in [`docs/quick-add-fixtures.md`](docs/quick-add-fixtures.md).

### 6.2 Viewing and editing

- **List row:** status glyph · priority bar · title · chips (workspace color dot, project, tags) · right-aligned due (relative: "in 2h", red when overdue) · estimate · external icon (, Linear, Jira).
- **Detail pane** (`enter` or `l`): all fields as an editable form; description rendered as markdown; subtasks tree; dependencies; time entries; activity/audit timeline; external link (`o` opens in browser).
- **Inline edits** from any list (no modal): `e` title, `E` open in `$EDITOR` (markdown front-matter round-trip), `d` due, `D` scheduled, `t` tags, `m` move workspace/project, `c` category, `p0`–`p4` priority prefix, `s` status prefix (`st` todo, `sn` next, `sp` in-progress, `sw` waiting, `ss` someday), `>`/`<` push due ±1 day, `z` snooze/defer prefix (`zt` tomorrow, `zw` next week, `zm` next month, `zd` custom date).
- **Multi-select:** `v` visual mode, `V` select all in view, then any edit applies to all.
- **Undo/redo:** `u` / `ctrl-r`, unlimited within session, backed by AuditLog. Undoing the creation of a task keeps subtasks that were added to it in another window, as top-level tasks.
- **Reorder:** `J`/`K` move item; board view: `H`/`L` move between columns.
- **Archive/delete:** `#` soft-delete with undo toast; Trash view purges after 30 days, each task by its own deletion date (subtasks of a purged task stay, as top-level tasks).

### 6.3 Day view (Today screen)

```
╭ Today · Mon 15 Dec ─────────────────────╮╭ Tasks ────────────────────────────╮
│ 08:00                                   ││ OVERDUE                            │
│ 09:00 ▇▇ Standup (Meet)       @Umbrella ││ ○ !3 Renew SSL cert   @UM  -1d     │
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
- `S` on a task in the right pane schedules it at the next free slot (`>`/`<` remain push due ±1 day); `P` runs the planner (§6.6).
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

`P` on Today or Calendar runs the deterministic planner in `muster-core` for the current view (Day on Today, current period on Calendar); inside the Proposal bar, `w` toggles Day ↔ Week.

1. **Scope & workspace hours:**
   - Candidate tasks are filtered to the active **Context** (parent workspace rolls up its children; `@all` includes all workspaces).
   - Each task is only placed inside *its own workspace's* `work_hours` (inherited from parent if unset). Calendar events with `blocks_planner = true` across **all** workspaces subtract from free time so personal appointments still prevent double-booking.
   - **Default `work_hours` and daily focus caps** (all configurable per workspace in `config.toml`):
     - `company` / `client` / `product`: Mon–Fri `09:00–18:00`, daily focus cap **`6h`**.
     - `personal`: Mon–Fri `18:30–21:30` (`2h` cap) and Sat–Sun `09:00–17:00` (`4h` cap).
   - The **daily focus cap** limits total task time-blocks (existing + proposed) per workspace per day; calendar events shrink available wall-clock slots naturally rather than counting against the focus cap.
2. **Candidate selection:**
   - **Include:** `in_progress` (if not already time-blocked), overdue (`due_at < today`), due within lookahead (`due_at <= horizon_end + 3d`), `scheduled_for` in range, and `next`.
   - **Exclude:** `inbox`, `waiting`, `someday`, `done`, `cancelled`, deferred (`defer_until > target_day`), tasks already time-blocked (`start_at` set), and derived-`blocked` tasks whose open prerequisites are not already time-blocked earlier or present in the candidate pool.
   - **Missing `estimate_min`:** use configurable `planner.default_estimate_min = 30` (marked `~30m?` in the proposal).
3. **Free slots, buffers & sizing:**
   - `free_slots = workspace.work_hours − blocks_planner events (padded by event_buffer_min = 10 before & after) − existing time blocks`. `task_buffer_min = 0` between consecutive task blocks (configurable).
   - **Alignment & `now` cutoff:** proposed start times align to a **5-minute grid**; when planning Today, free slots start at `ceil_to_5m(now)` (never in the past).
   - **All-day events:** `transparent` (Free: holidays) do not block; `opaque` (Busy: OOO) block the whole day.
   - **No splitting (`0..1` time block per task):** never split a task across multiple blocks. Minimum slot size is `min_block_min = 25`, **except** tasks with `estimate_min < 25` (quick wins) may pack into `15–24m` gaps (floored to `15m`). Oversized tasks that exceed every free slot remain unplaced with a breakdown hint.
4. **Placement order (task-first greedy):**
   - **Dependencies (`depends_on`):** eligible prerequisites inherit `effective_urgency = max(own_urgency, max_dependent_urgency)` and are placed topologically before dependents, with `dependent.start_at >= max(prereq.end_at) + task_buffer_min`. If a prerequisite cannot be placed, its dependents are cascade-skipped (`blocked by <prereq>`).
   - **Soft energy bands** (configurable in `config.toml`): `high` `08:00–12:00`, `medium` `12:00–15:30`, `low` `15:30–22:00`. Iterating in descending effective urgency, pick the earliest fitting slot in the task's matching band (or any band if `energy` is unset); if the preferred band is full, fall back to the earliest fitting slot in any band and flag it `off-peak`.
   - **Timed deadlines (`due_has_time = true`):** prefer slots finishing `<= due_at` (matching energy band first, then any band before `due_at`); if none fit beforehand, place in the earliest available slot with a `⚠ past due` warning.
5. **Overflow, Week mode & `S`:**
   - **Day mode:** stops when the daily focus cap is hit or no candidate fits; unplaced candidates appear in a compact **Unplaced (N)** drawer with one-line reasons (`cap reached`, `no free slot`, `needs 2h; max slot 1h10m — press B`, `blocked by <title>`). Accepting never auto-mutates or defers unplaced tasks.
   - **Week mode (`w`):** plans day-by-day forward from the first non-past day of the week; unplaced tasks spill to the next day, while tasks with an explicit future `scheduled_for` are never pulled earlier than that date.
   - **`S` (schedule next slot on Today):** immediate single-task placement into the earliest free slot today (respecting `work_hours`, buffers, existing blocks, and `now` cutoff, bypassing the daily focus cap; undoable with `u`).
6. **Proposal mode & AI re-roll (`r`):**
   - Shown as ghost blocks: `enter` accepts all, `x` rejects selected ghost block, `r` re-rolls with AI (if enabled), `w` toggles Day ↔ Week, `esc` cancels. Nothing writes to Google Calendar until accepted.
   - Any AI re-roll must pass `muster-core`'s deterministic validator (free slots, `work_hours`, buffers, dependencies, cap, no splitting) or fall back to the deterministic proposal with an error toast. Workspaces with `ai = false` are excluded from the AI prompt (their deterministic blocks remain pinned as busy); `x`-rejected tasks stay excluded on re-roll.

### 6.7 Recurrence & rollover

- RRULE-based; **at most 1 open instance** exists per series at a time (next instance is generated on completion or skip, anchored to the RRULE schedule for `fixed` or completion date for `after_completion`, preventing pile-ups while away).
- Model: a hidden series template plus materialised instances linked by `series_id`. Deleting or skipping one instance records an exception (`EXDATE`) and never ends the series. Editing asks **"this instance"** or **"this and following"** (splits the series); past completed instances are never retroactively rewritten.
- Setting a recurrence shows a preview of the next 5 dates before confirming.
- **Rollover:** at day start, unfinished **non-recurring** tasks with `scheduled_for < today` move to today with a `↻ rolled n×` indicator (`rollover_count`); hard `due_at` deadlines are never mutated. After 3 rollovers the task is flagged in the shutdown review ("still relevant? defer / someday / delete").

### 6.8 Notifications & reminders

- macOS notifications via `notify-rust` (Linux: libnotify) for: reminders (`notifications.default_lead_min` before a timed due or a time block, and `notifications.date_only_hour` on a date-only due; v1 has no per-task `remind:` token by design, so neither the §6.1 grammar nor the §5.2 Task fields carry one), event start (configurable lead), focus session end (persisted in SQLite so it fires even after the TUI closes), daily brief ready. On macOS sleep/wake, missed overdue reminders coalesce into a single summary notification instead of firing a burst of stale popups.
- An **optional** lightweight **background daemon** (`mr daemon`, `launchd` LaunchAgent plist via `mr daemon install`, single-instance lockfile) keeps four jobs running when the TUI is closed: (1) integration sync & write-outbox flush (slower daemon cadence, e.g. 10 min vs 2 min while TUI is open), (2) reminders & macOS notifications, (3) background feed refresh (e.g. every 30 min), and (4) housekeeping (midnight rollover, hourly urgency recompute, 30-day Trash purge, 90-day AuditLog prune) plus scheduled AI Daily Brief *only* when `ai.brief_on_launch = true`.
- Without the daemon, the TUI works standalone and runs these jobs in-process while open. A **single-scheduler lease** prevents duplicate polling and notifications: the daemon takes priority when running; otherwise the first open TUI holds the lease while open, and another open TUI takes over if it exits.

---

## 7. Homepage (dashboard)

### 7.1 Layout model

- Home is a **grid of widgets** defined in `~/.config/muster/home.toml`. Each widget has `type`, `title?`, `col`, `row`, `w`, `h` (in grid units, 12-column grid), `refresh`, and type-specific options.
- Multiple **Home pages** (`[[page]]`) switchable with `[` / `]` (or `H` / `L` aliases — avoiding macOS `ctrl-←/→` Spaces shortcuts), e.g. "Work", "Personal", "News". A page can bind to a workspace context.
- **Layout editor** (`,` → Home → `e`): move (`hjkl`), resize (`HJKL`), add (`a` opens widget catalog), remove (`#`). Changes write back to `home.toml` (comments preserved via `toml_edit`).
- Each widget is focusable (`tab`); `enter` opens the item or expands the widget full-screen; `o` opens in browser; `s` saves to read-later; `a` turns an item into a task (link attached).

Default 2-page layout (`Home` + `News`):

```toml
[[page]]
name = "Home"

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
  language = []           # empty = all languages; e.g. ["rust", "go", "typescript"]
  since = "daily"
  col = 0; row = 10; w = 6; h = 6

  [[page.widget]]
  type = "feed"
  sources = ["hn:top", "lobsters:hottest", "devto:top"]
  col = 6; row = 10; w = 6; h = 6

[[page]]
name = "News"

  [[page.widget]]
  type = "digest"         # shown when AI is configured; collapsed/hidden otherwise
  col = 0; row = 0; w = 12; h = 4

  [[page.widget]]
  type = "feed"
  sources = ["hn:top", "lobsters:hottest", "devto:top"]
  col = 0; row = 4; w = 6; h = 8

  [[page.widget]]
  type = "oss_news"
  col = 6; row = 4; w = 6; h = 8

  [[page.widget]]
  type = "github_trending"
  language = []
  since = "daily"
  col = 0; row = 12; w = 12; h = 6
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
| `oss_news` | Curated public unauthenticated RSS preset (6 feeds by default, user-editable in `feeds.toml`): This Week in Rust, The Rust Blog, GitHub Blog, Changelog News, LWN Headlines, OpenSSF Blog. |
| `digest` | AI digest: top 5 items across all feeds clustered by topic with one-line why-it-matters, filtered by user interests (default `interests = ["ai", "tui"]`). |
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

### 7.3 Feed engine & curation

- **Default open-source news preset** (100% public, unauthenticated, editable/removable in `~/.config/muster/feeds.toml`):
  - **Aggregators:** Hacker News (`hn:top` via Algolia `front_page`), Lobsters (`lobsters:hottest`), GitHub Trending (`since = "daily"`, all languages by default), and dev.to (`devto:top`, general).
  - **`oss_news` RSS bundle (6 verified public feeds):**
    - `https://this-week-in-rust.org/rss.xml` (This Week in Rust)
    - `https://blog.rust-lang.org/feed.xml` (The Rust Blog)
    - `https://github.blog/feed/` (GitHub Blog)
    - `https://changelog.com/news/feed` (Changelog News)
    - `https://lwn.net/headlines/rss` (LWN Headlines)
    - `https://openssf.org/feed/` (OpenSSF Blog)
  - **Watched GitHub releases (`releases` widget):** empty by default (generic examples such as `ratatui/ratatui` commented out in `feeds.toml`).
  - **`arxiv`:** disabled by default (opt-in preset).
- **Config source of truth & SQLite sync/restore:**
  - `~/.config/muster/feeds.toml` is the **source of truth** for feed configuration: enabled presets, custom RSS/Atom sources, watched GitHub release repos, `interests`, per-source refresh overrides, and `[[mute]]` rules.
  - **Config → SQLite (on request / reload):** Initial bootstrap and explicit sync actions (`mr config sync` / `mr feed sync-config` or TUI reload) reconcile SQLite mirror tables (`feed_sources`, `feed_mutes`, feed settings) to match `feeds.toml`.
  - **SQLite → Config (restorable on request):** Interactive TUI edits (e.g. `m` mute, toggling/adding a feed) apply immediately in SQLite and can be written back / restored to `feeds.toml` on demand (`mr config export` / `mr feed export-config`, or TUI save-config action, using format-preserving `toml_edit` / atomic write with backup).
  - OPML import (`mr feed import <file.opml>`) and export (`mr feed export`) operate on `feeds.toml` (and sync to SQLite).
- **Interests & relevance ranking:**
  - Default `interests = ["ai", "tui"]` in `feeds.toml` (editable/clearable).
  - **Matching:** Case-insensitive **whole-word / token-boundary** match on `title` (Unicode word boundaries with punctuation-token handling for e.g. `c++`, `c#`, `.net`, `node.js`, preventing `"ai"` from matching `"rails"`, `"email"`, `"main"`, or `"daily"`), plus exact case-insensitive match on item `tags`.
  - **Boost + badge, never hide:** Matching items receive a visual highlight badge and a soft ranking boost in merged `feed` views, and act as the curation lens for the AI `digest` widget. Non-muted items are never hidden by `interests`.
  - **Merged `feed` default sort (`Ranked`):** `recency_decay(age, half_life = 24h)` + `interest_boost (+0.35 if ≥1 interest matches)` + `multi_source_boost (+0.25 if seen on ≥2 sources)` + minor normalized source-popularity tiebreaker. Single-source views in the Feeds screen (`6`) default to **newest / source order** (still showing the interest badge), with a sort toggle between `Ranked` and `Newest`.
- **Cross-source URL deduplication:**
  - Canonicalize URLs by lowercasing host, stripping `www.`, normalizing `http`→`https`, dropping trailing `/` and `#fragments`, and stripping only an **explicit tracking-parameter denylist** (`utm_*`, `ref`, `source`, `fbclid`, `gclid`, `mc_cid`, `mc_eid`, `igshid`, `si`) — preserving meaningful query params (e.g. YouTube `?v=`, HN `?id=`).
  - Self-posts (e.g. Ask HN, Lobsters text posts) use their own discussion URL as canonical URL so they never collide; GitHub repo URLs (`github.com/owner/repo`) canonicalize identically across GitHub Trending, HN, and Lobsters so overlapping entries merge cleanly. No fuzzy title deduplication in v1.
  - Items are stored as a single canonical `FeedItem {id, canonical_url, title, author, published_at, tags, summary?, read, saved}` with child `feed_item_sources` rows (`source_id`, `external_id`, `score`, `comments_count`, `discussion_url`, `fetched_at`). Merged views show one row with combined source badges (e.g. `HN 412 · Lobsters 45`), union of tags, and unified read/saved state across all widgets; `c` opens the discussion thread (or a picker if multiple discussion sources exist).
- **Muting & filtering (`m` key):**
  - Three rule types: **`source`** (also pauses background fetches for that source), **`domain`** (matches host + subdomains), and **`keyword`** (case-insensitive whole-word/phrase match on `title` + `tags`).
  - Pressing `m` opens a compact picker pre-populated with the item's source, domain, and an editable keyword input.
  - Muted items are non-destructively hidden from Home widgets, Feeds list, and AI `digest` (unmuting restores them within retention). Explicitly **saved** (`s`) items are exempt from mute hiding.
- **Refresh intervals, fetch caps, retention & readability cache (all configurable):**
  - Fetchers are async (Tokio), using ETag / `If-Modified-Since` conditional GETs, exponential backoff, and per-host rate limiting.
  - **TUI-open defaults:** aggregators (`hn`, `lobsters`, `devto`) **15 min** (hard floor 5 min); RSS/Atom blogs & GitHub `releases.atom` **60 min**; GitHub Trending **60 min** (`daily`) / **6 hours** (`weekly`/`monthly`).
  - **Daemon-only (TUI closed):** **30 min** minimum floor (or `2×` the TUI interval, whichever is longer).
  - **Per-poll cap:** max **50 items** ingested per source per fetch.
  - **Retention:** **30 days** for unsaved items (pruned in daily housekeeping; retaining read items for 30 days prevents re-polled items from reappearing as unread); **saved** (`s`) items kept **forever**.
  - **Article readability cache:** lazy-fetched on open in the Feeds preview pane (never pre-fetched in background), cached in SQLite for **7 days** (or **forever** if the item is saved, enabling offline reading).
- Home renders cached items immediately; refreshed items fade in (tachyonfx `fade_from`), new items get a dot.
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
- Keys: `[`/`]` or `n`/`N` prev/next period, `T` today, `v` cycle view, `a` new event/task at cursor slot, `enter` open, `m` move block (then `hjkl` to drag in 15-min steps), `+`/`-` resize, `o` open link / join meeting (opens Meet/Zoom URL), `P` plan.
- Mouse: click to select, drag to move/resize blocks, scroll wheel to scroll time.

### 8.2 Google Calendar sync (two-way)

- **Auth:** OAuth 2.0 installed-app flow with PKCE and loopback redirect (`http://127.0.0.1:{random}`), opens system browser. Tokens stored in macOS Keychain via `keyring-core` + `apple-native-keyring-store`. Multiple Google accounts supported (one per workspace typical).
- **Scopes:** `calendar.events` + `calendar.calendarlist.readonly` + `calendar.app.created` (needed to create the `Muster` calendar). Each user supplies their own Personal-mode Desktop OAuth client (see research: Google Calendar OAuth).
- **Account & workspace mapping:** each Google account binds to a workspace; child workspaces inherit their parent's account and target calendar unless overridden. Workspaces with no linked account keep time blocks local-only in SQLite. On account connect, Muster auto-enables only `primary` and `Muster`; other calendars in `calendarList` are opt-in. Each enabled calendar has independent `visible` (shown on Calendar) and `blocks_planner` (counts as busy for free-slot computation) flags. Across Contexts, Calendar and the Planner read all enabled calendars (dimming non-active workspaces' events) so personal appointments still prevent double-booking.
- **Read & timing (all configurable in `config.toml`):** incremental sync using `syncToken` per calendar (`410 Gone` clears and full-resyncs that calendar); initial sync window −30 days to +180 days; daily safety reconcile (default `24h`). Read poll defaults: every **2 min** while TUI is open, **10 min** in `mr daemon` when closed, plus immediate on `R` / `mr sync` (push webhooks out of scope).
- **Write (time blocks — 0..1 per task):**
  - Accepting a planner proposal or time-blocking a task writes a single event to an auto-created secondary **`Muster`** calendar per account by default, with per-workspace override to `primary` or any writable calendar, configurable `transparency` (default `opaque`/Busy), and configurable `visibility` (default `"default"`, option `"private"`).
  - Payload: `summary` = task title (with optional `✓ ` on completion); `description` empty by default (opt-in to include notes/link); `extendedProperties.private` stores `muster_task_id` and `muster_workspace`; `reminders.useDefault = false` with no overrides by default (configurable, avoids double-notifying alongside Muster).
  - Recurring tasks push **only the current materialised open instance** as a single non-recurring event (never push an `RRULE` to Google Calendar).
  - Local writes flush immediately via the outbox with a configurable per-event **debounce** (default **2 s**) so rapid `hjkl` nudges/resizes coalesce into one PATCH (using `If-Match: <etag>`).
  - **Field authority:** time (`start_at`/`end_at`) and deletion sync two-way; title syncs **Muster → Google only** (remote title/description edits do not overwrite the local task).
  - **Lifecycle:** `done` keeps the event as history and prefixes `✓ ` (configurable, default on); reopening strips `✓ `; unscheduling or Trash (`deleted_at`) deletes the event (restoring from Trash while scheduled recreates it); `cancelled` deletes future events (`end_at > now`) and leaves past blocks untouched; deleting the event remotely unschedules the local task without deleting or cancelling it; moving a scheduled task to a workspace on a different account/calendar migrates future blocks only (delete old + create new via outbox).
- **Plain events:** create on any writable calendar (`a`); edit/delete only events where the user is the organizer (other people's invites are read-only).
- **Conflicts:** single-sided changes since last sync apply cleanly. True two-sided conflicts (`412 Precondition Failed` on push, or pull sees a newer `etag` while a local outbox mutation is pending) pause that item in the outbox, surface a conflict toast + Sync panel diff, and require the user to choose **Keep local** or **Keep remote**.
- **Also:** read-only ICS URL subscriptions (holidays, team calendars; configurable poll interval, default `60m`) in v1. `.ics` file import/export and CalDAV are deferred to Phase 5.

---

## 9. External work integrations

All external work providers implement one internal `Provider` trait (`muster-sync`):

```rust
#[async_trait]
trait Provider {
    fn id(&self) -> ProviderId;
    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult>;   // items + new cursor
    async fn push(&self, change: &LocalChange) -> Result<RemoteAck>;     // status/comment/worklog
    fn capabilities(&self) -> Capabilities;                              // what push supports
}
```

**Multi-account support:** Every provider supports multiple configured accounts in `config.toml` (`[integrations.github.accounts.<id>]`, `[integrations.linear.accounts.<id>]`, `[integrations.atlassian.accounts.<id>]`). Credentials live in macOS Keychain under service `"muster"` keyed per account (`github_<id>_token`, `linear_<id>_token`, `atlassian_<id>_token` / `atlassian_<id>_oauth`).

**System of record per field (External items):**
- **Remote-owned** (overwritten on pull; read-only in Muster): `title`, remote description/body (Muster stores separate private local `notes` alongside), and `external_ref` (`provider`, `account_id`, `id`, `key`, `url`, `synced_at`, `remote_status`, sprint/cycle, PR CI check status).
- **Muster-owned** (never overwritten by remote pulls once set): `workspace_id`, `project_id`, `category_id`, `scheduled_for`, time block (`start_at`/`end_at`), `defer_until`, `estimate_min`, `energy`, `depends_on`, `waiting_on`, local subtasks, and local tags.
- **Shared** (remote updates on pull unless a pending outbox push or explicit local override exists): `status` (via provider status map; unmapped local GTD moves `todo` ↔ `next` ↔ `someday` remain local-only and are not clobbered while remote state is unchanged), `priority`, `due_at` (milestone/`dueDate`), and synced remote labels → tags (additive; local tags preserved).

**Push-back safety defaults:**
- **Read-safe by default:** `push_status = false`, `push_worklogs = false`, and `mark_notifications_read = false` per account/rule until explicitly opted in.
- **Comments:** explicit user action only (`Post comment to <provider>`); private local notes never auto-push.
- **PR safety:** marking a PR or PR review request `done` locally **never** closes or merges the remote PR.
- **Out of scope for v1 push:** creating new remote issues from Muster, editing remote title/description, or deleting remote issues.

**Workspace mapping & Inbox auto-accept:**
- Each account defines ordered, first-match routing rules (GitHub repo glob e.g. `acme/*`, Linear team key, Jira `site` + project key) mapping to `workspace` (falling back to the account's `default_workspace` → `Personal`), optional `project`, optional `category` (e.g. `Reviews` for PR review requests), and `auto_accept` (default `false`).
- When `auto_accept = false`, newly discovered External items land in **Inbox** (preserving `external_ref.remote_status`) until triaged. When `auto_accept = true`, they enter directly at their mapped local status (`todo`/`in_progress`/`waiting`). Once triaged out of Inbox, later pulls never yank an item back into Inbox.

**Remote completion, deletion & reassignment away:**
- **Completed / merged remotely** → mark local task `done` (preserving local notes and time entries).
- **Cancelled / duplicate / `not_planned` remotely** → mark local task `cancelled` with an audit note.
- **Hard-deleted / 404 remotely** (detected on full reconcile) → mark local task `cancelled` with note `"Removed remotely on <provider>"` (never hard-delete).
- **Reassigned away from you** (detected on full reconcile) → mark local task `cancelled` with note `"Reassigned remotely"` (unless already `waiting`, in which case keep `waiting` and update `waiting_on`). If reassigned back later, reopen the existing task by `external_ref` ID rather than duplicating.

### 9.1 GitHub

- **Auth:** multi-account (`muster auth github [account]`); reuses `gh auth token` when available (zero-config for default account), else device flow / PAT stored in Keychain (`github_<account_id>_token`).
- **Pull:** assigned issues (`is:open assignee:@me`), authored open PRs (`is:open author:@me`), and review requests (`review-requested:@me`) become deduplicated External items (keyed by repo + node ID), with PR badge and CI check status (`✓`/`✗`/`●`). Uses conditional `ETag`/`If-Modified-Since` requests. Raw GitHub notifications and `@mentions` stay in a lightweight Notifications list/widget rather than auto-spawning tasks unless `include_mentions_as_tasks = true`.
- **Status map & push:** `open` ↔ `todo` (does not clobber local `next`/`in_progress`/`waiting`/`someday`), `closed (completed)` ↔ `done`, `closed (not_planned)` → `cancelled`. When `push_status = true`, `done` closes issues and reopening from `done` reopens them (PRs never closed). Explicit comment push; opt-in mark-notification-read.
- **Mapping:** ordered repo glob rules (`acme/*` → `@acme`), labels → tags, milestone due date → `due_at`.

### 9.2 Linear

- **Auth:** multi-account personal API key in Keychain (`linear_<account_id>_token`, header `Authorization: <KEY>` without `Bearer`) via `muster auth linear [account]`. OAuth deferred.
- **Pull:** GraphQL `https://api.linear.app/graphql` (`viewer.assignedIssues` + delta `updatedAt >= cursor` with `includeArchived: true` + periodic full reconcile); keyed on stable issue UUID (not `ENG-123`); cycle info, priority (`0..4`), `dueDate` → `due_at`, labels → tags.
- **Status map & push:** default mapping by Linear state `type` (`triage`/`backlog`/`unstarted` → `todo`, `started` → `in_progress`, `completed` → `done`, `canceled` → `cancelled`) with optional per-team `status_map` overrides (e.g. `"In Review"` → `waiting`). Push via `issueUpdate(stateId)` (when `push_status = true`) and explicit `commentCreate`.

### 9.3 Atlassian / Jira (Cloud)

- **Shared multi-account / multi-product registry:** Configured under `[integrations.atlassian.accounts.<id>]` with an `AtlassianAccount` + `AtlassianSite` (`cloud_id`, `site_url`) registry so multiple Jira Cloud orgs with heterogeneous security policies coexist cleanly and future Confluence Cloud integration reuses the same credentials and site metadata.
- **Pluggable per-account auth (`muster auth atlassian [account]`, alias `muster auth jira`):**
  1. **`scoped_api_token` (default):** HTTP Basic Auth (`email:token`) routed through `https://api.atlassian.com/ex/jira/{cloudId}` (and `ex/confluence/{cloudId}` later). Auto-discovers `cloud_id` via `GET https://<site>.atlassian.net/_edge/tenant_info` (cached, with explicit `cloud_id` config override). 1–365d expiry + 90d inactivity revocation; least privilege for Jira REST v3.
  2. **`oauth_3lo` (first-class opt-in):** BYO Atlassian Developer Console app (`client_id` + `client_secret` in Keychain — Atlassian ECO-283 PKCE remains unresolved), fixed configurable loopback Callback URL (e.g. `http://127.0.0.1:8742/callback`), `offline_access` rotating refresh tokens (90d inactivity, 10m leeway, persisted atomically under `flock` / `scheduler.lock`), and automatic multi-site + unified Jira/Agile/Confluence discovery via `GET https://api.atlassian.com/oauth/token/accessible-resources`.
  3. **`classic_api_token` (explicit fallback):** HTTP Basic Auth directly against `https://<site>.atlassian.net` for orgs blocking 3LO apps when an endpoint (e.g. Jira Software Agile) lacks scoped-token support.
  - Service accounts are excluded (org-admin-only, non-human identity).
- **Pull:** enhanced JQL search (`GET`/`POST /rest/api/3/search/jql`, bounded JQL default `assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC`, `nextPageToken` pagination, explicit `fields`, 5-minute overlapping `updated` cursor + `reconcileIssues` for recently pushed IDs + periodic full reconcile); sprint via Agile API when scopes allow.
- **Status map & push:** default mapping by `statusCategory` (`new` → `todo`, `indeterminate` → `in_progress`, `done` → `done`) with optional per-site/project status-name overrides. When `push_status = true`, fetch `GET /transitions` and match the configured target status (or `statusCategory`); if no valid transition exists, fail the outbox op cleanly listing available transitions. Explicit ADF comments (`POST …/comment`). When `push_worklogs = true`, push `TimeEntry` worklogs on timer stop (minimum 60s rounded up to nearest minute) or explicit action, storing `remote_worklog_id` on `TimeEntry` for idempotency (fail without retry if site time tracking is disabled).

### 9.4 Sync engine, outbox & error surfaces

- **Configurable cadences:** Incremental pull defaults to **5m** while TUI is open and **15m** in the background daemon; full reconcile defaults to **6h** (plus on-demand `mr sync --full` / `R`); outbox write debounce defaults to **2s** after local mutation (matching Google Calendar) plus immediate flush on `R` / `mr sync` and reconnect.
- **SQLite `sync_outbox`:** Per-account FIFO queue (`id`, `provider`, `account_id`, `task_id`, `op_kind`, `payload_json`, `status`, `attempts`, `next_retry_at`, `last_error`, `created_at`). Coalesces consecutive pending status-change ops for the same task before sending; never coalesces comments or worklogs. Offline-safe: drains when online.
- **Retry & backoff policy:** Honor `Retry-After` / `X-RateLimit-Reset` on `429`; exponential backoff with jitter (`5s → 30s → 2m → 10m → 30m`, max 5 auto-retries) on transient `5xx`/network errors; **immediate stop → `failed`** (no retry) on `401`/`403` (auth expired/revoked — prompt `muster auth`), `404` (deleted), or `400`/`422` (invalid transition/payload).
- **Sync & error UI surfaces:**
  - **Status bar:** silent when healthy; shows a compact pill only when non-idle (`↻ Syncing`, `⚠ N sync errors`, `⏸ Rate-limited (4m)`, `🔑 <provider> auth expired`).
  - **Toasts:** single non-blocking toast on healthy → error transition (no spam on background retries).
  - **Settings → Sync panel (`,` → Sync, plus `mr sync --status`):** unified view across external providers and Google Calendar showing per-account last sync, rate-limit countdowns, auth health, calendar `etag` 412 conflicts (Keep Local / Keep Remote), and failed/pending outbox ops with **Retry (`r`)**, **Retry All (`R`)**, **Discard (`d`)**, and **Inspect (`enter`)**.

---

## 10. AI features (optional)

Muster is **provider-agnostic** across AI backends via three hand-rolled `reqwest` + `serde` wire adapters behind an internal `AiProvider` trait in `muster-ai` (see ADR-0008):
- **`anthropic`**: Anthropic Messages API (`POST /v1/messages`, `x-api-key`, `anthropic-version`, SSE `content_block_delta`).
- **`openai_compat`**: OpenAI Chat Completions API (`POST /chat/completions`, `Authorization: Bearer ...` or unauthenticated `auth = "none"`, SSE `data: {...}`), covering built-in presets for `openai`, `xai`, `deepseek`, `openrouter`, `ollama`, and arbitrary user-defined `[ai.providers.<id>]` endpoints (LM Studio, vLLM, LiteLLM, etc.).
- **`gemini`**: Google Generative Language REST API (`POST /v1beta/models/{model}:generateContent` and `:streamGenerateContent?alt=sse`, `x-goog-api-key`).

**Provider selection & credentials:**
- Default `ai.provider = "auto"` resolves in deterministic priority order across configured cloud credentials (env var or macOS Keychain): `anthropic` → `openai` → `gemini` → `xai` → `deepseek` → `openrouter`. Local `ollama` is **never** auto-probed unless explicitly selected. Setting `ai.provider = "<id>"` locks a specific provider.
- Credential precedence for every provider is **env var > macOS Keychain** (`service = "muster"`, `account = "ai_<id>_api_key"`). Built-in env vars: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, `OPENROUTER_API_KEY` (custom providers may declare `api_key_env` or `auth = "none"` for local unauthenticated servers). Configure or inspect via `muster auth ai [provider] [--no-verify]`.
- When no provider is configured/credentialed, AI is silently inactive: template outputs render without error banners and AI-only actions prompt to configure a key in Settings or `muster auth ai`.

### 10.1 Features & defaults

Once a provider is configured, all 8 **on-demand** features are enabled by default (`ai.enabled = true`); all **automatic/background** AI triggers (`ai.brief_on_launch = false`, `ai.digest_auto = false`) are **off** by default so Muster never spends tokens without an explicit user trigger or opt-in.

| Feature | Config key | Trigger | Effort | Mode | Input | Output |
|---------|------------|---------|--------|------|-------|--------|
| **NL capture fallback** | `parse` | Explicit `ctrl-a` in quick-add / `mr add --ai` | `low` | JSON schema | Raw text, now, timezone, known `ai = true` workspaces/projects/tags | Structured JSON task |
| **Daily Brief** | `brief` | On demand (`b`), or morning/launch if `brief_on_launch = true` | `medium` | SSE stream | Today's events, top tasks, overdue, new external items, yesterday's completions | ~120-word brief |
| **End-of-day / standup summary** | `summary` | Shutdown review, `mr summary --standup` | `medium` | SSE stream | Completed tasks, time entries | "Yesterday / Today / Blockers" text, copy to clipboard |
| **Weekly review summary** | `weekly` | Weekly review, `mr summary --weekly` | `medium` | SSE stream | Week's data | Wins, slipped items, time by workspace, suggestions |
| **Plan assist** | `plan` | `r` in planner, `mr plan --ai` | `high` | JSON schema | Proposal + constraints (`ai = false` / other-provider blocks pinned as opaque `"Busy"`) | Revised proposal JSON with rationale (validated by `muster-core`) |
| **Task breakdown** | `breakdown` | `B` on a task | `medium` | JSON schema | Title + description | Suggested subtasks (user accepts each) |
| **Feed digest** | `digest` | `r` on `digest` widget (or auto if `digest_auto = true`) | `low` | SSE stream | Titles + snippets of new items, user interests | Clustered top items with one-liners |
| **Ask Muster** | `ask` | Palette `?` query (TUI-only in v1) | `medium` | SSE stream | Question + locally retrieved `ai = true` tasks/events | Answer with task references (e.g. "what did I do for Personal last week?") |

### 10.2 Model, request, privacy & budget policy

- **Model, per-feature routing & effort:** Each built-in cloud preset ships a config-overridable default model (`anthropic`: `claude-opus-5-5`, plus current flagship defaults for `openai`, `gemini`, `xai`, `deepseek`, `openrouter`; model IDs are never hard-coded in logic). Local `ollama` requires an explicit `model` (showing an actionable setup hint if unset). Users can override globally (`ai.provider`, `ai.model`), per feature (`[ai.features.<name>]` `provider`, `model`, `effort`, `enabled`), or one-shot via CLI `--provider <id>` / `--model <id>`. Logical `effort` (`low`/`medium`/`high`) maps per adapter:
  - `anthropic`: `output_config: { effort: ... }` with adaptive thinking (omit `thinking` param).
  - `gemini`: `generationConfig.thinkingConfig` mapped from `low`/`medium`/`high`.
  - `openai_compat`: `reasoning_effort` sent **only** when the preset/provider declares `supports_reasoning_effort = true` (omitted by default on DeepSeek non-reasoner, Ollama, and generic compat endpoints so unknown fields never trigger HTTP 400).
- **Structured outputs & validation:** For `parse`, `plan`, and `breakdown`, each adapter uses its native schema mode first (`anthropic` `output_config.format`, `gemini` `responseMimeType = "application/json"` + `responseSchema`, `openai_compat` `response_format` `json_schema` for OpenAI/xAI/OpenRouter and `json_object` for DeepSeek/Ollama/generic — overridable via `structured_outputs` per provider). Prompts include a compact schema cue, adapters strip accidental markdown code fences before `serde_json` parsing, and all outputs are strictly validated against Rust types (and `muster-core` planner invariants for `plan`) before any DB mutation.
- **Streaming, timeouts, retries & fallback:**
  - Stream SSE chunks progressively for `brief`, `summary`, `weekly`, `digest`, `ask`; non-streaming JSON for `parse`, `plan`, `breakdown`. Pressing `esc` cancels any in-flight request immediately across all adapters.
  - Connect timeout `10s`; request/stream-idle timeout `60s` (`90s` for `high`-effort `plan`). Single jittered retry on `429` / `529` / `5xx` (honouring `retry-after`); never retry `400`/`401`/`403`.
  - Normalize provider termination reasons (`stop_reason` / `finish_reason` / `finishReason`) into a single `FinishReason` (`Stop | MaxTokens | Refusal | Other`). On any refusal, truncation, schema/validator error, or network failure, fall back to deterministic template output (for `brief`/`summary`/`weekly`/`plan`) or show a non-destructive error toast (for `parse`/`breakdown`/`ask`/`digest`) without mutating tasks.
- **Prompt caching & local output caching:**
  - Order prompts with stable system prompt + user profile first, volatile data last (leveraging Anthropic cache breakpoints, OpenAI/DeepSeek/xAI automatic prefix caching, and Gemini implicit context caching).
  - Persist generated `Summary` rows (`brief`, `summary`, `weekly`) and the latest `digest` in SQLite keyed by `(kind, period, sorted_included_workspace_ids)` so Home renders in ≤150 ms from cache, flipping a workspace to `ai = false` (or changing its `ai_provider` pin) immediately invalidates cached outputs that included it, and `r` regenerates. Keep **Ask Muster** (`?`) Q&A history ephemeral in memory (not persisted to SQLite in v1).
- **Privacy, workspace pinning & data minimisation:**
  - **Workspace defaults:** `company` and `client` workspaces default to `ai = false` (inherited by child workspaces); `personal` and top-level `product` workspaces default to `ai = true`. `ai = false` is **strictly enforced regardless of provider** (never silently bypassed even for local `ollama`). Configurable per workspace in `config.toml` or Settings.
  - **Optional per-workspace provider pin (`ai_provider`):** `[workspaces.<slug>]` may set `ai_provider = "<id>"` (inherited by child workspaces), e.g. `ai = true, ai_provider = "ollama"` on a `company` workspace so its data may only ever be sent to local Ollama. Under mixed `@all` context, any workspace pinned to a different provider than the active call's provider is excluded and `"Busy"`-masked just like `ai = false`.
  - **Field stripping:** Even for `ai = true` workspaces, never send credentials, `AuditLog`, local file paths, or calendar attendee email addresses (send attendee count only).
  - **`ai = false` exclusion & opaque masking:** Completely omit `ai = false` (and non-matching `ai_provider`) tasks, projects, notes, and titles from every AI payload. In `plan` and `brief`, represent their `blocks_planner = true` calendar events/blocks solely as anonymous `"Busy"` intervals (start/end only, no title/workspace/location).
  - **All-excluded & mixed `@all` contexts:** When the active Context resolves to zero eligible workspaces for the active provider, `brief`/`summary`/`weekly` render the deterministic template (`Template · AI off for @acme`), `plan` (`r`) keeps the deterministic proposal with a toast, and `breakdown`/`ask`/`ctrl-a` decline cleanly with an inline notice pointing to Settings. Under mixed `@all`, AI runs only on eligible workspaces, and `brief`/`summary` append a client-side local-only footer for excluded workspaces (never sent to the provider).
- **Consent & payload preview:**
  - **First-use consent:** On the first AI invocation, whenever a workspace is flipped from `ai = false` to `ai = true`, and whenever switching to a newly used external provider, show a one-time consent dialog naming the active provider, what leaves the machine, and which workspaces are included/excluded.
  - **Steady state & `ctrl-p`:** Explicit triggers run directly with a compact scope pill including the active provider (e.g. `AI · Anthropic · Personal · 1 workspace excluded`). Pressing `ctrl-p` in any AI dialog (or setting `ai.always_preview = true`) opens the exact redacted prompt/JSON payload preview before sending.
- **Monthly budget guard & `ai_usage`:**
  - Track `provider`, `model`, `feature`, `input_tokens`, `output_tokens`, and normalized `cache_read_tokens` (`0` if unreported) per request in SQLite (`ai_usage`).
  - Enforce a single global monthly budget across cloud providers (`ai.monthly_token_budget = 5_000_000`, weighting `cache_read_tokens` by `ai.cache_read_weight = 0.1`). Local `auth = "none"` providers (e.g. `ollama`) default to `count_toward_budget = false` so local usage is logged for visibility without exhausting the cloud budget.
  - Settings (`,`) displays per-provider monthly token breakdown and an informational estimated USD total derived from a static, config-overridable price table (`$0 (local)` for Ollama, `—` for unknown custom models; no network price fetches). `muster doctor` reports detected provider credentials (`env` / `Keychain` / `none`) and resolved provider/model per feature without making inference calls.
  - Show a warning banner at **80%**. At **100%**, enforce a **soft stop**: automatic/background calls pause, and on-demand calls fall back to template (or decline for AI-only features) with an inline prompt offering **"Allow once"** or **"Raise budget in Settings"**.
- **Config schema (`config.toml`):**
  ```toml
  [ai]
  enabled = true
  provider = "auto"                # "auto" | "anthropic" | "openai" | "gemini" | "xai" | "deepseek" | "openrouter" | "ollama" | "<custom>"
  # model = "claude-opus-5-5"      # optional global override; omitted uses active provider's default_model
  monthly_token_budget = 5_000_000
  cache_read_weight = 0.1
  brief_on_launch = false
  digest_auto = false
  always_preview = false

  [ai.providers.ollama]            # optional override or custom OpenAI-compatible endpoint
  kind = "openai_compat"
  base_url = "http://localhost:11434/v1"
  auth = "none"
  default_model = "qwen2.5:14b"
  count_toward_budget = false
  structured_outputs = "json_object"
  supports_reasoning_effort = false

  [ai.features.parse]
  enabled = true
  effort = "low"
  # provider = "ollama"            # optional per-feature provider override
  # model = "qwen2.5:14b"          # optional per-feature model override
  ```
  (Per-feature sections `[ai.features.<name>]` exist for `parse`, `brief`, `summary`, `weekly`, `plan`, `breakdown`, `digest`, `ask`; workspace privacy lives on `[workspaces.<slug>]` as `ai = true | false` plus optional `ai_provider = "<id>"`.)

---

## 11. Additional features (recommended)

Prioritised; phase in §15.

1. **Focus mode / Pomodoro** — `f` on a task: full-screen big-text timer (`tui-big-text`), configurable work/break lengths, auto-logs TimeEntry, optional DND toggle via macOS Focus shortcut (`shortcuts run`).
2. **Time tracking** — manual timers, planned vs actual per task, weekly report by workspace/project/category; export CSV; optional Jira worklog push.
3. **Inbox triage flow** — default Inbox screen (`3`) uses standard List bindings; `T` (or `enter` from the Home `inbox` widget) enters one-at-a-time **Triage mode**: `t` todo, `n` next, `s` someday, `d` set due, `m` move, `#` delete, `→` skip, `esc` exit; "inbox zero" celebration.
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

### 12.1 Look & UI presets

- **Configurable UI presets (`ui.preset = "rail" | "bento" | "cockpit"`, default `"rail"`):** switchable in `~/.config/muster/config.toml` and Settings (`,`). All three presets share the same screens, keybindings, widgets, and data model, differing in chrome, borders, chip styling, density, and motion:
  - **`rail` *(default — borderless, calm)*:** No outer widget boxes; a persistent left navigation & workspace-colour rail (`26` cols at `≥160`, `22` cols at `100–159`, collapsing to a `5`-col icon strip at `60–99`). Sections separated by thin horizontal/vertical rules; task detail renders as a shaded panel. **2-line task rows** (line 1: status glyph + title + due date; line 2: metadata) so titles are never truncated for chips; tinted rounded pills for workspaces and interest badges; priority encoded as a left bar of increasing thickness (`▏▎▍▌`) so it reads without colour; calendar-style tinted blocks on Today.
  - **`bento` *(rounded cards, balanced)*:** Rounded card borders (`╭─╮`) with 1-col gaps; focused card uses accent border + title highlight, unfocused panes dim slightly; top tab bar + bottom status bar (§4.2). **1-line task rows** using coloured quick-add sigils (`@workspace`, `+project`, `#tag`, `!3`, provider icon + ref, `✦` interest badge), dropping chips first on narrow widths to preserve ≥24-col titles; 3/2/1-col Home layout with widget tabs at `80×24`.
  - **`cockpit` *(high-density, shared-wall grid)*:** Shared-wall square grid (`┌─┐┬┴├┤┼`) with reversed tile labels, powerline-style header segments, and 2-row bottom key-hint + vim-style `NORMAL` status line. **Real multi-column task tables** (`ID`, `ST`, `PRI`, `TITLE`, `WS`, `PROJ`, `TAGS`, `DUE`, `EST`, `EXT`, `URG`) that drop columns in priority order as width narrows; solid reversed short-code blocks for workspaces/interests and reversed cell for urgent priority; big block-digit KPIs on Home (plus Capacity and Waiting/blocked tiles at `200×60`) and a horizontal Today timeline.
- **Default theme:** `"dusk"` — dark, low-contrast background, one accent per workspace (used for rail keys, pills, dots, and borders), semantic colors: overdue red, due-soon amber, done muted green, waiting blue, external items violet. Also ship: `light`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `gruvbox`, `rose-pine`, `nord`; plus **`theme = "terminal"`** which inherits the terminal emulator's ANSI 16 palette.
- **Token-based themes (`opaline`-style):** `bg`, `surface`, `border`, `border_focus`, `text`, `text_muted`, `accent`, `danger`, `warn`, `ok`, `info`. User themes in `~/.config/muster/themes/*.toml`.
- **Status glyphs & accessibility:** Every one of the 8 stored statuses plus derived `blocked` has a distinct geometric shape so no state relies on colour alone. Nerd Font / Unicode glyphs by default with automatic ASCII fallback (`icons = "nerd" | "unicode" | "ascii"`).
- **Color fallback:** Truecolor when available (detect via `COLORTERM`), graceful 256/16 fallback, plus `NO_COLOR` / `--no-color`.
- **Snapshot testing:** `insta` UI snapshot baselines cover `80×24`, `120×40`, and `200×60` × Dark (`dusk`) / Light on the default `rail` preset, plus preset smoke snapshots for `bento` and `cockpit`.

### 12.2 Motion (subtle, preset-tuned, skippable)

Using `tachyonfx`, all ≤ 200 ms, disabled globally with `animations = false` or `NO_MOTION`:

- **`rail` *(default — calm)*:** 180 ms screen cross-fade; 180 ms strike-through sweep on completion (no row collapse); fading pill toast; subtle feed fade-in.
- **`bento` *(balanced)*:** 120 ms fade + 3-col slide on screen switch; 140 ms strike-through sweep + 60 ms row collapse; toast slides in from right of status bar; `tui-skeleton` shimmer for loading widgets.
- **`cockpit` *(minimal/instant)*:** Instant screen switch with 80 ms flash on active tab; 90 ms green row flash on completion; instant status-line toast.

### 12.3 Interaction details

- **Which-key popup:** pressing a prefix (`g`, `p`, `s`, `z`, `!`) shows available continuations after 300 ms.
- **Undo toasts** on every destructive action ("Task deleted · u undo").
- **Empty states** with a hint and the key to act ("No tasks today. `a` add · `P` plan from backlog").
- **Relative dates** everywhere, absolute on hover/detail.
- **Mouse:** click focus/select, double-click open, scroll, drag on calendar and board.
- **Clipboard:** `y` yank task as markdown link / standup line (OSC 52 so it works over SSH).
- **Accessibility:** no information conveyed by color alone (glyph + color), high-contrast theme, `--no-color`/`NO_COLOR` support.

### 12.4 Keybindings (defaults, fully remappable in `keys.toml`)

**Dispatch precedence:** **Modal/Overlay** (Quick-add, Proposal, Visual, Triage, Layout editor) → **Focused Pane** → **Screen** → **Global**. Arrow keys always work alongside `h j k l`.

| Scope | Keys |
|-------|------|
| **Global** | `1`–`7` screens, `tab`/`shift-tab` cycle panes, `ctrl-k`/`:` command palette, `a` context-aware add, `A` bare quick-add, `/` filter, `?` help, `,` settings, `@` switch context, `b` Daily Brief, `R` sync/refresh now, `u`/`ctrl-r` undo/redo, `f` focus timer, `ctrl-s` scramble mode, `backspace` history back, `esc` back out / close overlay, `q` quit prompt (timer-aware), `Q` quit immediately, `ctrl-z` suspend, `g` go-to prefix (`gg` top, `gt` today, `gi` inbox, `gp` project, `gw` workspace, `gd` date, `gr` review) |
| **Lists** *(Tasks, Inbox list, Today task pane)* | `j/k` move, `G` bottom, `enter`/`l` open detail, `x` mark done, `space` start/stop, `e/E` edit title / `$EDITOR`, `d/D` due / scheduled, `>`/`<` push due ±1d, `t` tags, `m` move, `c` category, `p` priority prefix (`p0`–`p4`), `s` status prefix (`st` todo, `sn` next, `sp` in-progress, `sw` waiting, `ss` someday), `z` snooze/fold prefix (`zt` tomorrow, `zw` next week, `zm` next month, `zd` custom date; Tree view also adds `za`/`zo`/`zc` folds), `v`/`V` visual select / select all, `J/K` reorder (`H/L` board columns), `y` yank, `o` open external URL, `#` delete, `ctrl-g` group-by, `i` urgency info, `B` AI task breakdown, `!1`–`!9` shell shortcuts |
| **Today** *(additions)* | `[`/`]` prev/next day, `T` jump to today, `S` schedule selected task at next free slot (task pane), `P` run planner |
| **Calendar** | `[`/`]` or `n/N` prev/next period, `T` today, `v` cycle view, `a` new event/task at cursor slot, `enter` open, `m` move block, `+/-` resize, `o` open link / join call, `P` run planner |
| **Home** | `[`/`]` or `H`/`L` switch pages, `tab` widget focus, `enter` expand / open, `e` edit layout, `r` refresh widget, `o` open link, `s` save to read-later, `a` turn item into task |
| **Feeds** | `o` open in browser, `s` save to read-later, `a` turn item into task, `c` comments, `m` mute, `r` refresh feed |
| **Proposal mode** *(modal)* | `enter` accept all, `x` reject selected ghost block, `r` AI re-roll, `w` toggle Day ↔ Week, `esc` cancel |
| **Inbox triage** *(modal, `T` on Inbox)* | `t` todo, `n` next, `s` someday, `d` due, `m` move, `#` delete, `→` skip, `esc` exit |
| **Layout editor** *(modal, `e` on Home)* | `hjkl` move widget, `HJKL` resize widget, `a` add widget from catalog, `#` remove widget, `esc` save & exit |

- **Presets:** v1 ships **Vim-default + arrow keys + full `keys.toml` remapping**; built-in `emacs` / `basic` presets are deferred to post-v1.
- **`keys.toml`:** scoped tables (`[global]`, `[lists]`, `[today]`, `[calendar]`, `[home]`, `[feeds]`, `[proposal]`, `[triage]`, `[layout_editor]`); bind to `""` to unbind. Validated on startup — same-scope collisions surface a toast warning and fall back to the default binding for the conflicting key.
- **Docs & man pages:** ship generated man pages (`muster(1)`, `muster-keys(5)`) and living user docs (`docs/keymaps.md` + feature docs) updated incrementally as features are built.

### 12.5 First-run onboarding (`muster` / `muster init`)

- **Trigger & dotfiles friendliness:** First-run onboarding launches automatically on `muster` (TUI) **only when both** `~/.config/muster/config.toml` and `~/.local/share/muster/muster.db` are absent. Users who pre-populate `config.toml` (e.g. via dotfiles) skip the wizard and bootstrap SQLite + defaults silently on first launch.
- **Unified entry points & non-blocking CLI:**
  - Interactive `muster` (first run) and interactive `muster init` share the **same TUI wizard** (so presets and themes are live-previewed in the user's real terminal).
  - `muster init --defaults` (or any non-TTY invocation) runs headlessly, writes missing config/DB files, prints a concise summary (plus copy-paste shell alias directives unless `--no-shell`), and exits `0`.
  - First-run CLI subcommands (`muster add`, `muster ls`, `muster today`, etc.) **never block** on a wizard: they silently bootstrap `muster.db` (`Personal` workspace) and default `config.toml`/`feeds.toml` without modifying shell rc files or installing `launchd`.
  - Re-running `muster init` is strictly **non-destructive and idempotent**: it never drops or overwrites `muster.db`, creates only missing config/setup pieces, and backs up existing TOML files to `*.bak` only when `--force` is explicitly passed.
- **4-step TUI wizard (fast, local-first, ~30 s):**
  1. **Appearance:** Live-preview picker for UI preset (`rail` default / `bento` / `cockpit`), theme (`dusk` default / `light` / `terminal` / built-ins), and an icon-rendering sample line so users without a Nerd Font can switch `icons` (`nerd` / `unicode` / `ascii`) immediately.
  2. **Workspaces:** Pre-creates `Personal` (`kind = "personal"`, `ai = true`) and lets the user optionally add 1+ workspaces (`company` / `product` / `client` with name, kind, colour, and automatic `ai` privacy defaults).
  3. **Shell & Optional Setup:**
     - **Shell alias & completions:** Detects the active shell (`zsh`/`bash`/`fish`), checks `command -v mr` and existing rc aliases, previews the exact lines to add, and asks explicit confirmation (`--no-shell` skips). Never mutates rc files silently; if `mr` is taken, prints copy-paste directives only.
     - **Passive environment detection:** Detects already-configured local signals (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, authenticated `gh` CLI) and notes them as ready without blocking on OAuth/token flows. Full integration auth is deferred to Settings (`,`) and `muster auth <provider>`.
     - **Background daemon:** Opt-in checkbox for `mr daemon install` (unchecked by default; TUI works standalone).
  4. **First Task:** Embeds the **real quick-add input** with live parsed token chips below it, pre-filled with a starter task (`"Learn Muster shortcuts @personal #muster today"`). Pressing `Enter` creates the task and enters Home; typing edits/replaces it with the user's own task; `Esc`/`Tab` skips task creation and enters Home.
- **Skip (`Esc`) & landing:** Pressing `Esc` ("Skip setup") on any step immediately persists safe defaults plus any choices already made (`config.toml`, `feeds.toml`, 2-page `Home` + `News` layout, `muster.db` with `Personal`), does **not** edit shell rc or install `launchd`, and enters Home without showing the wizard again. On first entry to Home, Muster fires a non-blocking background refresh of the default public feeds (subtle loading state on News; silent offline fallback with `"Offline — press R to refresh when connected"`).

---

## 13. Architecture

### 13.1 Crate layout (Cargo workspace)

Muster ships as a **single binary** (`muster`, symlinked/aliased as `mr`) from `muster-cli`. `muster-daemon` is a **library crate** so the TUI (in-process fallback) and `mr daemon` run the exact same scheduler engine. The MCP server (`muster-mcp`) is hand-rolled rather than built on `rmcp` (ADR-0009).

```
muster/
├─ crates/
│  ├─ muster-core/     # domain types, query language, urgency, recurrence trait, planner (pure sync, zero I/O)
│  ├─ muster-store/    # SQLite (rusqlite, pure sync, no tokio), migrations, repositories, FTS5, audit log
│  ├─ muster-sync/     # provider trait, GitHub/Linear/Jira/Google adapters, outbox (async)
│  ├─ muster-feeds/    # feed fetchers, normaliser, readability extraction (async)
│  ├─ muster-ai/       # multi-provider AI wire adapters (Anthropic, OpenAI-compat, Gemini), prompts, schemas, budget (async)
│  ├─ muster-daemon/   # shared background scheduler engine, reminders, NDJSON IPC server/client, flock lease (lib)
│  ├─ muster-mcp/      # stdio MCP server for AI agents: protocol, tools, workspace visibility (pure sync, no tokio)
│  ├─ muster-tui/      # ratatui app: screens, widgets, themes, keymaps
│  └─ muster-cli/      # single binary (muster / mr): clap CLI, TUI launcher, `mr daemon` entry point
└─ xtask/              # release, completions, man pages, local perf harness
```

**Strict layering rules:**
- `muster-core` has zero I/O dependencies (no `tokio`, `rusqlite`, `reqwest`, or filesystem access).
- `muster-store` is pure sync (`rusqlite` only, no `tokio`).
- `muster-mcp` depends on `muster-core` and `muster-store` only: sync, no `tokio`, no network.
- `muster-sync`, `muster-feeds`, and `muster-ai` depend on `muster-core` (async I/O via `tokio` + `reqwest`).
- Error handling: library crates expose typed errors via `thiserror`; binary/TUI entry points (`muster-cli`, `muster-tui`) use `anyhow`. All API tokens and credentials are wrapped in a `SecretString` newtype whose `Debug`/`Display` always formats as `[REDACTED]`.

### 13.2 Runtime model

- **TUI loop:** Elm-style (`Model` → `Message` → `update` → `view`). Input via `crossterm` event stream; render at most 60 fps, only on state change or animation tick.
- **Async:** Tokio runtime; network/DB work in tasks; results come back as `Message`s over an mpsc channel. UI thread never awaits network.
- **DB:** single SQLite file `~/.local/share/muster/muster.db` (respect `XDG_DATA_HOME`), WAL mode (`PRAGMA journal_mode=WAL; busy_timeout=5000; foreign_keys=ON; synchronous=NORMAL;`), `rusqlite` with `bundled` feature, migrations via an in-house ~50-line `PRAGMA user_version` runner (`refinery` and `rusqlite_migration` do not support `rusqlite 0.44`; see ADR-0005). FTS5 for search. All writes go through the repository layer, which writes `AuditLog` in the same transaction. In async processes (TUI and daemon), DB operations run off the UI/async threads via a dedicated writer/worker thread or `spawn_blocking`; local CLI read/write commands (`mr add/ls/done/today`) open SQLite directly on the main thread with **no Tokio runtime startup**.
- **Lifecycle & instances:** multiple concurrent TUI instances are allowed (sharing SQLite WAL); only `mr daemon` enforces a single instance (via `flock(2)` on `~/.local/state/muster/daemon.lock`). `q` opens a quit confirmation prompt (if a focus timer is running, offers `[y] Quit (keep timer running)`, `[s] Stop timer & quit`, `[Esc] Cancel`); `Q` quits immediately (leaving any running focus timer alive in SQLite and leaving the daemon running); `ctrl-z` suspends to the shell.
- **Daemon IPC & CLI coordination:** `mr daemon` is optional (managed via `launchd` at login) and listens on Unix domain socket `~/.local/state/muster/muster.sock` (mode `0600`) using **newline-delimited JSON (NDJSON)** for request/response commands (`ping`, `notify_changed`, `sync`, `refresh`, `status`, `stop`) and server-push subscription events (`db_changed`, `sync_status`, `reminder_fired`). A single-scheduler lease backed by `flock(2)` on `~/.local/state/muster/scheduler.lock` ensures only one process (daemon preferred, otherwise first open TUI) runs background sync, feed refresh, reminders, and housekeeping (ADR-0004, ADR-0007). When `mr daemon` starts while a TUI holds the lease, the daemon binds `muster.sock` and the TUI yields `scheduler.lock` on its next tick. Open TUIs subscribe to `muster.sock` for live updates (falling back to `PRAGMA data_version` polling every ~2 s when no daemon is running) and forward manual `R`/`r` refresh requests to the daemon when connected. Normal CLI read/write commands (`mr add`, `mr ls`, `mr done`, `mr today`) access SQLite directly and send a best-effort non-blocking `notify_changed` ping to `muster.sock` for instant TUI refresh; `mr sync` delegates over IPC when the daemon is running or runs inline otherwise. On `SIGTERM`/`SIGINT`, the daemon flushes in-flight transactions and cleans up its socket and lockfile.
- **Launch config (`[launch]` in `config.toml`):** TUI launch is manual only by default (`autostart_tui = false`). Users can configure `terminal_app` (macOS app name, e.g. `"Ghostty"`, `"WezTerm"`, `"Alacritty"`, `"iTerm"`, `"Terminal"`) and optional `terminal_args` (built-in defaults per known terminal); `mr launch` opens that terminal app running `mr`, and setting `autostart_tui = true` installs a login LaunchAgent via `mr daemon install`.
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

Also planned (versions to pin at implementation time): `serde`/`serde_json`, `thiserror`, `anyhow`, `toml_edit`, `rrule` (behind a `Recurrence` trait; ADR-0006), `interim`, `scraper`, `oauth2` (`default-features=false` + reqwest 0.13 adapter), `keyring-core`, `notify-rust`, `clap`, `tracing`, `ulid`, `nucleo` (fuzzy matching), `tachyonfx`, `ratatui-image` (`default-features=false`), `tui-big-text`, `tui-tree-widget`, `ansi-to-tui`, `sysinfo`. (`rmcp` was measured and rejected for the MCP server; ADR-0009.) Full verdicts: research "Rust crate due diligence".

### 13.4 Performance budgets

| Metric | Budget |
|--------|--------|
| Cold start to first paint (cached Home) | ≤ 150 ms |
| Keypress → frame | ≤ 16 ms p95 |
| Quick-add open → typing | ≤ 50 ms |
| Filter over 10k tasks | ≤ 30 ms |
| Idle CPU (TUI open, no animation) | < 1% |
| Binary size (release, stripped) | < 25 MB (< 25,000,000 B; Apple Silicon build) |
| Memory (10k tasks, 5k feed items) | < 120 MB |

The binary-size budget applies to the Apple Silicon (`aarch64-apple-darwin`) build, where these budgets are measured; `cargo xtask dist` and `cargo xtask perf` fail when it is missed. The Intel (`x86_64-apple-darwin`) build is larger; its stripped size is reported as a warning and is not gated.

### 13.5 Testing & performance validation

- `muster-core`: unit + property tests (`proptest`) for quick-add parser, query language, recurrence, and planner.
- `muster-store`: in-memory and temp-file migration tests (fresh schema + step-by-step upgrade against fixture DBs).
- `muster-sync` / `muster-feeds` / `muster-ai`: `wiremock` with recorded JSON/XML fixtures checked into `tests/fixtures/`; zero live network calls in CI.
- `muster-tui`: snapshot tests with ratatui `TestBackend` + `insta` for every screen at **3 sizes** (`80×24`, `120×40`, `200×60`) across **2 themes** (default Dark + default Light).
- End-to-end: scripted key sequences driving the Elm `Model`/`update` loop headlessly against a temp SQLite DB (e.g. "add task, schedule, complete, undo").
- Performance validation (§13.4 budgets): opt-in local benchmark harness (`xtask perf` / `#[ignore]` integration test) against a seeded 10k-task + 5k-feed-item DB on Apple Silicon (not gating flaky CI runners on wall-clock latency), plus a release binary-size check (< 25 MB on the Apple Silicon build; the Intel size is reported, not gated).

### 13.6 Licence, distribution & packaging

- **Visibility & licence:** Open source (public GitHub repository) from v1, dual-licensed under **`MIT OR Apache-2.0`** (`LICENSE-MIT` + `LICENSE-APACHE` in repo root; `license = "MIT OR Apache-2.0"` in workspace `Cargo.toml`).
- **v1.0 release targets:** Prebuilt release binaries for **macOS only** (`aarch64-apple-darwin` primary, `x86_64-apple-darwin` secondary). Linux prebuilt binaries are deferred until Linux keyring (`secret-service`) and `systemd` service backends ship.
- **Distribution channels (v1.0):**
  1. **Personal Homebrew tap** (`brew install <owner>/taps/muster`, formula at the root of `<owner>/homebrew-taps`) — primary macOS install path (`muster` is not in `homebrew-core`).
  2. **GitHub Releases** — SHA-256 checksummed macOS tarballs bundling the `muster` binary, generated man pages (`muster(1)`, `muster-keys(5)`), and shell completions (`zsh`, `bash`, `fish`).
  3. **Source install** — `cargo install --git <repo-url>`. `crates.io` publishing is deferred post-v1 (note: `muster` and `muster-cli` are already taken on `crates.io`; `muster-tui` is available if published later).
- **Release automation & signing:** Automated GitHub Actions release workflow builds macOS tarballs, generates SHA-256 checksums, and auto-updates the Homebrew tap formula. v1.0 uses **ad-hoc signing** only; Apple Developer ID codesigning and notarization are deferred unless standalone tarball downloads require it later.
- **`mr` alias & `myrepos` clash policy:**
  - Package distributions (Homebrew formula, release tarballs, `cargo install`) install **only the `muster` binary** so there is never a `PATH` or Homebrew conflict with `myrepos`.
  - Both `install.sh` and `muster init` (re-runnable via `muster completions <shell> --install`) check `command -v mr` (catching `myrepos` and any `PATH` binary) and the user's shell rc / alias definitions:
    - **If `mr` is free:** auto-configure `alias mr=muster` in the user's shell rc (`~/.zshrc`, `~/.bashrc`, or Fish config) and wire completions for both `muster` and `mr`.
    - **If `mr` is already taken** (existing alias or `myrepos` / binary in `PATH`): leave it untouched, notify the user of the conflict, and print copy-paste directives for configuring an alias (e.g. overriding `mr` or choosing an alternative such as `alias mst=muster`).
- **OAuth credentials policy:** Zero embedded or shared OAuth client IDs in the binary for v1. Every OAuth integration (including Google Calendar Personal-mode Desktop client JSON) uses user-supplied credentials stored in local config / macOS Keychain.
- **Public repo hygiene:** Zero personal workspace names, company names, personal calendars, or private URLs in committed code, default config templates, or test fixtures (use generic fictional examples such as `acme`, `client-a`, `sideproj`, `personal`). Default news presets ship only public, unauthenticated RSS/Atom/API sources.

---

## 14. CLI surface

```
mr                         # launch TUI (Home)
mr launch                  # open configured terminal app running mr
mr add "<quick-add text>" [--ai] [--provider <id>] [--model <id>] [--preview]  # capture; prints id
mr ls [query] [--json]     # list tasks
mr today | mr next         # one-screen agenda | single next task line
mr done <id>... | mr start <id> | mr stop
mr edit <id>               # opens $EDITOR with front-matter
mr plan [--day DATE | --week] [--apply] [--json] [--ai] [--provider <id>] [--model <id>] [--preview]  # run deterministic planner (optional --ai)
mr summary [--daily|--weekly|--standup] [--ai|--no-ai] [--provider <id>] [--model <id>] [--preview] [--copy] [--json]
mr cal [--week]            # print agenda
mr feed [source]           # print feed headlines
mr sync [provider] [--full] [--status]  # force sync / full reconcile / inspect sync & outbox health
mr comment <id> <text...>  # queue a comment on the GitHub / Linear / Jira item a synced task mirrors (sent by the next sync; refused for providers that cannot comment)
mr worklog <id>            # queue Jira worklogs for a synced task's finished time entries (needs push_worklogs = true)
mr import|export <format> <path>
mr mcp                     # MCP server over stdio
mr daemon [install|start|stop|status]
mr auth [google|github [account]|linear [account]|atlassian [account]|jira [account]|ai [provider] [--no-verify]|status]  # configure or inspect integration & AI credentials
mr doctor                  # read-only health check (TOML configs, SQLite WAL/migrations, mr alias/completions, daemon, Keychain, provider auth)
mr init [--defaults] [--no-shell] [--force]  # first-run TUI wizard (or headless --defaults) + conflict-aware `mr` alias setup
mr completions <shell> [--install]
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
11. Generated man pages (`muster(1)`, `muster-keys(5)`) and user documentation (`docs/keymaps.md` and feature docs) are kept up to date with every shipped feature.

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
2. ~~Autostart method~~ — resolved: manual TUI launch by default (configurable `[launch]` terminal app by macOS app name + `mr launch`); optional `launchd`-managed `mr daemon`.
3. **Notes storage:** markdown files on disk (git-friendly) vs. inside SQLite only?
4. **Sync (phase 5):** git-backed export vs. CRDT relay — decide after 4 weeks of single-machine use.
5. **Jira auth:** API token is simplest; is OAuth 3LO required by an employer's Atlassian admin policy?
6. ~~Default work hours / daily focus cap per workspace?~~ — resolved: `company`/`client`/`product` Mon–Fri 09:00–18:00 (`6h` cap); `personal` Mon–Fri 18:30–21:30 (`2h`) + Sat–Sun 09:00–17:00 (`4h`), configurable per workspace.
7. ~~Licence / open source?~~ — resolved: open source on GitHub, dual `MIT OR Apache-2.0`; macOS-only v1.0 prebuilt binaries via Homebrew tap + GitHub Releases + `cargo install --git`; `muster`-only package binary with conflict-aware `mr` auto-alias in `install.sh`/`muster init`; zero embedded OAuth client IDs.
