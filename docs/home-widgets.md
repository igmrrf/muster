# Home dashboard and widgets

Home (`1`) is a grid of widgets defined in `~/.config/muster/home.toml` (or
`$XDG_CONFIG_HOME/muster/home.toml`). It can have several pages. Each widget sits on a
12-column grid. Widgets read only local data (the SQLite store and your config files).
Weather and shell commands run in a background worker, so the screen never waits on the
network.

## Layout file

```toml
# Comments and unknown keys are kept when the Layout Editor saves.
[[page]]
name = "Work"
context = "acme"        # optional: switching to this page sets the @acme context

  [[page.widget]]
  type = "brief"
  col = 0                 # 0..11
  row = 0                 # grid rows grow downward
  w = 8                   # 1..12 columns (col + w <= 12)
  h = 4                   # grid rows
  # title = "Morning"     # optional tile title
  # refresh = 60          # optional refresh interval in seconds (async widgets)

  [[page.widget]]
  type = "tasks"
  view = "Next up"        # any saved view or smart list
  col = 0
  row = 4
  w = 8
  h = 6
```

- If `home.toml` is missing, Home shows the default 2-page layout (`Home` + `News`). The
  first Layout Editor save writes the file.
- If `home.toml` is invalid, Home shows the default layout with a warning. Muster still
  starts, and the editor never overwrites the broken file. `muster doctor` reports the error.
- If a widget has an unknown `type`, its tile shows "unknown widget". Other tiles are not
  affected.
- A key that no page or widget field reads (a typo such as `x` for `col`) is ignored, so that
  widget falls back to its defaults. Muster shows a warning toast at startup (naming the key when there is one), and
  `muster doctor` lists every such key. The key stays in the file.

## Responsive layout

| Width | Layout |
|-------|--------|
| `>= 160` cols | The 12-column grid exactly as configured. Rows stretch to fill the height. |
| `100..159` | 2-column reflow. Widgets with `w >= 10` span both columns. |
| `60..99` | 1 column. `bento` shows widget tabs. `cockpit` shows big KPI tiles (open, inbox, due today, focus) above the tabs. `rail` shows the focused widget, with every other widget collapsed to a one-line summary between thin rules. |

## Keys

| Key | Action |
|-----|--------|
| `[` / `]` or `H` / `L` | Previous / next page |
| `tab` / `shift-tab` | Focus next / previous widget (reading order) |
| `enter` | Open the widget's target (see below), or expand it to fill Home |
| `esc` | Collapse an expanded widget |
| `e` | Layout Editor |
| `r` | Refresh the focused widget now |
| `a` | Quick-add a task |
| `b` | Jump to the Daily Brief (expanded) from any screen |

`enter` targets:

| Widget | `enter` does |
|--------|--------------|
| `inbox` | Opens Inbox and starts Triage |
| `tasks` | Opens Tasks with the widget's view applied |
| `agenda`, `capacity` | Opens Today |
| `focus` | Opens the running session, or starts one on the top Next up task |
| `stats` | Opens the weekly time report |
| any other widget | Expands the widget (press `enter` or `esc` again to collapse) |

## Widget catalog

### Productivity

| Type | Shows | Options |
|------|-------|---------|
| `brief` | Daily Brief. Shows the cached AI brief for today (with the provider / model / time, and one `@ws not sent` line per excluded workspace) when one is valid for the current context. Otherwise shows the template: greeting, meetings and the next one, top 3 tasks by urgency, overdue / due today, new external items (last 24 h), yesterday's wins. `r` regenerates (see [docs/ai.md](ai.md)); `b` opens the Brief overlay. | — |
| `agenda` | Events and time-blocked tasks, with a countdown to the next item | `days` (default 1) |
| `tasks` | Any saved view or smart list | `view` (default `Next up`) |
| `inbox` | Untriaged count and the latest captures | — |
| `focus` | The running Pomodoro and today's focus total | — |
| `capacity` | Today's planned vs free hours, the week's totals, and a burndown sparkline (Mon..Sun) | — |
| `stats` | Tasks completed this week / today, the completion streak, and time per workspace this week | — |
| `countdown` | Days until named dates | `dates = { launch = "2027-03-01" }` |

### Ambient

| Type | Shows | Options |
|------|-------|---------|
| `clock` | Big local clock and world clocks | `timezones = ["Asia/Tokyo"]` |
| `weather` | Current conditions and today's range (Open-Meteo, no API key) | `latitude`, `longitude`, `location`, `units = "fahrenheit"` |
| `system` | CPU, memory, and battery, with a CPU sparkline | `refresh` (default 2 s) |
| `quote` | Quote of the day from your own file. Without a file it shows the key tip. | `path` (one quote per line, or blank-line separated) |
| `tip` | Muster key tip of the day | — |
| `command` | Output of a shell command on an interval. ANSI colours are kept. | `command`, `refresh` (default 60 s), `timeout` (default 10 s) |
| `markdown` | A pinned markdown file (headings, bullets, task boxes, quotes) | `path` (`~/` is expanded) |

Notes:

- **Weather** makes no network call until `latitude` and `longitude` are set. Until then the
  tile explains how to turn it on. Results are cached for 30 minutes, in memory and in
  `$XDG_STATE_HOME/muster/weather-cache.json`. When offline, the tile shows the last cached
  report, or "Offline". `MUSTER_WEATHER_URL` points the client at a self-hosted Open-Meteo.
- **Command** runs `sh -c <command>` in a background thread. A command that runs past its
  timeout is killed. Non-zero exits, timeouts, and spawn errors appear inside the tile.
  Commands run only while their page is visible on Home.
- A **missing file** for `markdown` or `quote` shows an inline message in the tile.

### News

The news widgets render from the local feed cache (SQLite) the moment Home opens; they never wait
for the network. The first visit to Home (or Feeds) starts a background refresh of the sources that
are due; while Home or Feeds stays open, due sources are re-checked every 5 minutes. Items that
arrive fade in (tachyonfx `fade_from`, off with `animations = false` or `NO_MOTION`).

| Widget | Shows | Order |
|--------|-------|-------|
| `feed` | Merged aggregators (`sources = ["hn:top", "lobsters:hottest", "devto:top"]`; empty = every configured aggregator). One row per canonical URL with combined source badges (`HN 412 · Lobsters 45`) | Ranked |
| `oss_news` | The `[[oss_news]]` RSS bundle | Newest |
| `github_trending` | `[github_trending]` (`language = ["rust"]` narrows it) | Newest |
| `releases` | `releases = ["owner/repo"]` | Newest |
| `arxiv` | `arxiv_enabled = true` categories | Newest |
| `digest` | Feed digest. Shows the cached AI digest (top 5 unread items clustered by topic, with one line each on why it matters) when one exists. Otherwise shows the template: the top 5 unread, unmuted items, interest matches first, grouped by interest or source, labelled `Template · r for an AI digest`. `r` generates. | - |

`sources` accepts source keys (`hn:top`), providers (`hn`), feed names, or feed URLs.

- Each row: an unread `●` (green for items new in the last refresh), the title, then badges,
  interest matches (`✦ ai`), the domain and the age. Read items lose the dot.
- With a news widget focused, `j` / `k` select a row; `o` opens it, `s` saves it for later, `a`
  creates `Read: <title>` (`#reading`), `enter` opens it in the Feeds reader (`6`), and `r` / `R`
  refresh the feeds.
- Offline, the cached rows stay and the tile shows `Offline — press R to refresh when connected`
  (never an error banner). One failing source never blanks the others.
- A widget whose sources are not configured explains what to add to `feeds.toml`.

### Work integrations

The GitHub widgets render from the SQLite cache that GitHub sync fills (see
[integrations.md](integrations.md#github)); they never call the network themselves. Without a
configured GitHub account they explain how to connect one.

| Widget | Shows |
|--------|-------|
| `github_inbox` | Open items waiting on you: review requests, assigned issues / PRs, your PRs with failing CI, and mentions (when `include_mentions_as_tasks = true`). Each row: why (`review`, `assigned`, `CI`, `mention`), `owner/repo#n`, the badge (`PR ✓` / `PR ✗` / `PR ●` / `issue`) and the title. The header counts each group. |
| `github_notifications` | Unread GitHub notifications grouped by repo, with the reason (`mention`, `review requested`, `CI`, ...). Notifications never become tasks. |
| `repo_pulse` | Per repo: stars, open issues and open PRs with deltas over the last 14 days and a star sparkline. Repos come from `pulse_repos`, else your five most recently pushed repositories; one sample per day, taken on full syncs. |

With `icons = "ascii"` the badges become `PR ok` / `PR x` / `PR *` and the sparkline uses `_ . - =`.

### Linear

`linear` shows the Linear issues assigned to you, grouped by workflow state (in progress first,
then todo, backlog and triage), for the cycle that is running now. It renders from the local
Linear cache in SQLite, which `muster sync` / the daemon fill; it never calls the network.

- The first line names the running cycles (`ENG Cycle 12 · 5 issues · 7d left`). When none of
  your open issues is in a running cycle (teams without cycles), it lists every open issue with
  `No active cycle`.
- Each row: the priority bar, the identifier (`ENG-101`), the title and the due date (red when
  overdue, `today` when due today). Rows that do not fit end in `+N more`.
- Not connected: the tile explains `muster auth linear` and the
  `[integrations.linear.accounts.<id>]` table (see [`integrations.md`](integrations.md#linear)).
- Only issues of enabled, configured accounts are shown: cached rows of an account you disabled
  or removed are hidden.

### Jira

| Widget | Shows |
|--------|-------|
| `jira` | My open Jira issues (key, status, summary) from each Atlassian account's `widget_jql` (default: the account's `jql`), plus the active sprint's progress bar (`done` / `in progress` / `to do` of my issues in `sprint in openSprints()`) and its end date. `sources = ["work"]` limits it to some account ids (default: every account). |

The `jira` widget renders from a cache in SQLite that every Jira sync refreshes (see
[`integrations.md`](integrations.md#jira)), so it never waits for the network and keeps its last
rows offline. The footer shows the site and when the cache was last synced. Before the first sync
it explains how to sign in (`muster auth jira`, then `muster sync`). Narrow tiles drop the status
column; the ASCII icon set draws the sprint bar with `#`, `+` and `.`.

## Layout Editor (`e`)

The editor works on the current page. It is a modal: other keys are ignored while it is open.

| Key | Action |
|-----|--------|
| `h` `j` `k` `l` | Move the selected widget one grid cell |
| `H` `J` `K` `L` | Shrink width / grow height / shrink height / grow width |
| `tab` / `shift-tab` | Select the next / previous widget |
| `a` | Widget catalog (`j`/`k`, `enter` adds at the first free slot, `esc` cancels) |
| `#` | Remove the selected widget |
| `esc` | Save to `home.toml` and exit |

Widgets cannot overlap or leave the 12-column grid. A blocked move shows a message in the
footer instead. If the page has no free slot for the widget's default size, `a` adds nothing
and the footer says so; remove or shrink a widget first.

Saving uses `toml_edit`. Only the changed `col`/`row`/`w`/`h` values and the added or removed
`[[page.widget]]` tables are touched. Comments, key order, and unknown keys are kept. The file
is written atomically (temp file + rename). The file keeps its permissions, and a symlinked
file is written through to its target, so the link survives. If `home.toml` changed on disk
while you were editing, the save is refused.

## Settings (`,`)

`h`/`l` (or `[`/`]`) switch tabs.

- **Appearance:** `j`/`k` select a row, `enter`/`space` cycle it. UI preset (`rail` / `bento`
  / `cockpit`), theme, icons, and animations switch live. They are written to the `[ui]`
  table of `config.toml` with `toml_edit`, so comments are kept. Scramble lasts for the
  session only. If a write fails, Muster shows an error message and keeps the live change.
- **Workspaces:** `a` adds a workspace (the slug comes from the name), `r` renames it, and
  `#` deletes it (confirm with `y`). A workspace that still has tasks or child workspaces
  cannot be deleted. `enter` edits fields: kind (cycle), parent (cycle top-level workspaces;
  max 2 levels), work hours (`HH:MM-HH:MM` for Mon–Fri; empty means inherit), and AI
  (inherit / on / off). Changes go to SQLite as one undoable batch each (`u`). The cursor
  stays on the workspace you are editing, even when a rename or new parent moves it in the
  list.

  Workspaces live in SQLite. Every change, including `u` undo and redo, is also mirrored to
  `config.toml` with `toml_edit`. This is the same `[workspaces.<slug>]` shape that
  `muster init` writes, and comments and other keys (`ai_provider`, `color`) are kept. In the
  other direction, `kind`, `ai` and `ai_provider` edited by hand in the file are applied to
  the workspace when the TUI starts and within 2 seconds while it runs (see
  [configuration.md](configuration.md#workspacesslug)), and Settings then shows them. An edit
  in Settings made before a hand edit is applied is refused, so it cannot write the old value
  back to the file:

  ```toml
  [workspaces.side-gig]
  kind = "product"          # personal | company | product | client
  ai = true                 # removed when set to inherit
  parent = "personal"       # parent slug; removed for top-level workspaces
  work_hours = "10:00-16:00" # Mon-Fri; removed when set to inherit
  ```

  The table key is the slug, which a rename does not change. Deleting a workspace removes its
  whole table. Muster keeps a copy of the table exactly as you had it, including keys it does
  not manage such as an `ai_provider` pin, comments, key order and its place in the file. The
  copy is stored in `$XDG_STATE_HOME/muster/workspace-config-trash.toml`, which holds the 64
  most recent deletes. When `u` brings the workspace back, the table is restored from that
  copy unchanged. Undo does not survive a restart, so the TUI clears this file when it starts.

  A hand-written table can name only a top-level workspace as its `parent`, because workspaces
  nest one level deep. If it names a child workspace, Settings creates the new workspace under
  the next free slug (`<slug>-2`) instead.

  Creating a workspace whose slug already has a hand-written table (one with no row in SQLite
  yet) takes the new workspace's kind, AI setting, parent, work hours and color from that
  table, so an `ai = false` stays off and the table is left as written. If the table holds a
  value Settings cannot store without rewriting it, such as an unknown kind or a per-day
  `work_hours`, the new workspace gets the next free slug (`client-r-2`) and your table is not
  touched.

  If `config.toml` is not valid TOML, the change is refused with an error message, so
  SQLite and `config.toml` never disagree. If the file cannot be written after SQLite changed,
  Muster shows an error message and retries the missed changes on the next data reload.
- **Home layout:** `j`/`k` preview a preset (Default, Daily driver, Ambient, Minimal). The
  preview is drawn with the real widgets. `enter` then `y` replaces every page with the
  preset. The old file is copied to `home.toml.bak` first, and top-of-file comments are kept.
  `e` opens the Layout Editor on Home.
