# Muster — Future Features & Implementation Plans

> Status: Living backlog / pre-SPEC design notes (created 2026-12-19)
> Purpose: Capture post-v1.0 features that turn Muster into a sole daily terminal command center, with concrete implementation plans ready to promote into [`SPEC.md`](../SPEC.md).

## Guiding Invariants (Apply to Every Feature Below)

Every feature promoted from this document into `SPEC.md` must preserve Muster's core architecture:

1. **Instant & offline-first:** First paint renders from local SQLite/disk cache in ≤ 150 ms; network or subprocess calls (`rex`, providers, AI) never block the TUI event loop.
2. **Audited & undoable:** Every persistent write goes through `muster-store` as a single `AuditLog` batch (with the right `AuditActor`: `user`, `ai`, `mcp`, `sync:<provider>`) and sends `notify_changed` to `muster daemon` when connected.
3. **Privacy & secret hygiene:** `ai = false` and `ai_provider` workspace pins are enforced across every new data type (notes, meeting notes, bookmarks, MCP). Secrets live only in macOS Keychain / env vars — **never** in `config.toml`, SQLite, logs, or `rex --env` (Rex persists `--env` metadata on terminal blocks).
4. **Terminal-first & Rex-native:** Spawning shells, editors, diffs, and coding agents integrates natively with **Rex** (`$REX_BLOCK`, `rex window new`, `rex split`, `rex new`), with graceful fallback to `$EDITOR` / `ctrl-z` suspend when running outside Rex. Narrow viewports (`< 60` cols) remain first-class for remote access via the **Rex mobile app**.
5. **Public repo hygiene:** Zero personal workspace names, domains, or private URLs in code, defaults, or tests.

---

## Priority Overview

| # | Feature | Tier | Primary Crates | Target Migrations |
|---|---------|------|----------------|-------------------|
| F1 | Meeting Notes, Auto-Join (`J`) & ICS Link Extraction | **Tier 1 (Next)** | `muster-sync`, `muster-core`, `muster-store`, `muster-tui`, `muster-cli` | `0017_notes_journal.sql` |
| F2 | Daily Notes, Standalone Notes & Journal | **Tier 1 (Next)** | `muster-core`, `muster-store`, `muster-tui`, `muster-cli` | `0017_notes_journal.sql` |
| F3 | Rex Workspace/Task Launcher & Rex Mobile Ergonomics | **Tier 1 (Next)** | `muster-core`, `muster-tui`, `muster-cli` | `0018_workspace_repo_bookmarks.sql` |
| F4 | Context-Scoped Bookmarks, Runbooks & Quick-Add Snippets | **Tier 1 (Next)** | `muster-core`, `muster-store`, `muster-tui`, `muster-cli` | `0018_workspace_repo_bookmarks.sql` |
| F5 | Upgraded `Ask Muster` (`?`) — Multi-Turn & Action Proposals | **Tier 1 (Next)** | `muster-ai`, `muster-store`, `muster-tui`, `muster-cli` | `0019_ai_conversations.sql` |
| F6 | MCP Server (`muster mcp`) & Rex Agent Activity Widget | **Tier 1 (Next)** | `muster-mcp` (new), `muster-cli`, `muster-tui`, `muster-daemon` | — |
| F7 | Interactive Structured-JSON Custom Widgets | **Tier 2** | `muster-core`, `muster-tui` | — |
| F8 | In-TUI Remote Actions for GitHub, Linear & Jira | **Tier 2** | `muster-sync`, `muster-store`, `muster-tui` | `0020_external_comments.sql` |
| F9 | Triage-Only Comms Inbox (Email + Slack/Discord) | **Tier 2** | `muster-sync`, `muster-store`, `muster-tui`, `muster-cli` | `0021_comms_triage.sql` |
| F10 | Habits & Routines | **Tier 3** | `muster-core`, `muster-store`, `muster-tui`, `muster-cli` | `0022_habits_templates.sql` |
| F11 | Project Templates & Import/Export (`muster import\|export`) | **Tier 3** | `muster-core`, `muster-store`, `muster-cli`, `muster-tui` | `0022_habits_templates.sql` |
| F12 | Multi-Device Sync & Offline Capture Bridge | **Tier 3** | `muster-sync`, `muster-daemon`, `muster-cli` | `0023_snapshot_sync.sql` |

---

## Tier 1 — Flagship Features (Core "Sole Terminal App" Wave)

### F1. Meeting Notes, Auto-Join (`J`) & ICS Link Extraction

**Goal:** Never fumble for a meeting link or a blank scratchpad again. Press one key from any screen to join an imminent meeting, automatically open its structured meeting note, and turn `- [ ]` action items straight into Muster tasks.

#### User Experience
- **Global Quick-Join (`J`):** From any screen, `J` finds the active or next meeting starting within `[meetings] join_window_minutes` (default `15`, configurable) with a valid `meet_url`.
  - If one matches: opens `meet_url` via `opener` and (when `[meetings] open_note_on_join = true`) opens or creates its meeting note.
  - If multiple overlap: opens a compact picker ordered by start time.
  - If none is imminent: opens a quick toast naming the next meeting and its countdown.
- **Optional Auto-Join Prompt / Action:** When `muster daemon` (or the lease-holding TUI) fires the pre-meeting reminder (`lead_minutes`, e.g. 2 min before start), show an actionable status-bar banner (`Join "Design Sync" in 2m? [J] Join + Note · [o] Join only · [esc] Dismiss`). Optional opt-in `[meetings] auto_open_url = false` (default off so meetings never hijack focus unexpectedly; can be restricted by calendar or attendee response `accepted`).
- **Meeting Notes (`N` on any Event in Today, Calendar, or Agenda widget):**
  - Creates (or reopens) a Markdown file at `<notes_dir>/meetings/YYYY-MM-DD-<event-slug>.md` with YAML front-matter (`event_id`, `calendar_id`, `workspace`, `date`, `attendees`, `meet_url`).
  - **Smart prefill:** Pulls event title, time, attendee names (stripped of emails when sent to AI), linked task (if any), and an optional *"Carry-over from previous occurrence"* section listing open tasks tagged/linked from the most recent prior meeting with the same title or recurring series.
  - **Action-item sync on save:** Any Markdown checkbox `- [ ] <quick-add text>` under `## Action Items` (or tagged `#action`) is offered in a confirmation toast/overlay (or auto-imported when configured) to create Muster tasks in the event's workspace, rewriting the line to `- [ ] <title> [[#42]]` so re-saves never duplicate tasks.

#### Implementation Plan
1. **ICS conference URL extraction (`crates/muster-sync/src/ics.rs`):**
   - Currently `ics.rs` sets `meet_url: None`. Add a pure `extract_meet_url(location: Option<&str>, description: Option<&str>, x_conference: Option<&str>) -> Option<String>` helper matching `https://` URLs for Google Meet, Zoom, Microsoft Teams, Webex, Whereby, Around, Jitsi, and Linear/Slack huddles (validated through the same URL allowlist as `muster-tui/src/opener.rs`).
   - Add unit tests covering ICS `LOCATION`, `DESCRIPTION`, folded lines, and `javascript:`/`file:` rejection.
2. **Config (`crates/muster-core/src/config.rs`):**
   - Add `[meetings]` section: `join_window_minutes = 15`, `open_note_on_join = true`, `auto_open_url = false`, `auto_open_lead_minutes = 1`, `extract_action_items = "prompt" | "auto" | "off"`.
3. **Store & linkage (`crates/muster-store`, shared with F2):**
   - Add `event_id TEXT REFERENCES events(id) ON DELETE SET NULL` and `series_key TEXT` (normalized event title + calendar) on the `notes` table in `0017_notes_journal.sql` so finding the previous occurrence's note is an indexed lookup.
4. **TUI & CLI (`crates/muster-tui`, `crates/muster-cli`):**
   - Bind global `J` in `keymap.rs` (remappable in `keys.toml`) and `N` on Today/Calendar/Agenda selections.
   - Add `muster join [--dry-run]` (opens next imminent meeting URL; prints link/event JSON with `--json`) and `muster note meeting [event-id]`.
   - When opening a meeting note inside Rex (`$REX_BLOCK` set), optionally open `$EDITOR` in a Rex split (`rex split -b "$REX_BLOCK" --split=right -- $EDITOR <path>`) so the meeting agenda & tasks stay visible beside the note.

#### Verification
- Unit tests for ICS URL extraction and action-item checkbox parsing/idempotent `[[#id]]` rewriting.
- TUI snapshot tests for imminent meeting status pill, multi-meeting picker, and `J` empty-state toast.

---

### F2. Daily Notes, Standalone Notes & Journal

**Goal:** Replace external Markdown note apps for daily work, meeting notes, and end-of-day journaling while keeping notes plain git-friendly Markdown files indexed by SQLite FTS5.

#### Data Model & Storage Strategy
- **Hybrid disk + SQLite design** (resolves `SPEC.md` §18 #3):
  - **Source of truth on disk:** Plain UTF-8 Markdown files under `[notes] dir` (default `~/Documents/muster/notes` or `$XDG_DATA_HOME/muster/notes`):
    - `daily/YYYY-MM-DD.md` — daily note / journal
    - `meetings/YYYY-MM-DD-<slug>.md` — meeting notes (F1)
    - `notes/<workspace>/<slug>.md` — standalone workspace/project notes
  - **SQLite index (`0017_notes_journal.sql`):**
    - `notes (id, kind, path, title, workspace_id, project_id, event_id, series_key, mood, content_hash, body_cache, created_at, updated_at, deleted_at)`
    - `note_links (note_id, target_kind CHECK ('task'|'note'|'event'), target_id)` — extracted from `[[#123]]`, `[[note-slug]]`
    - `notes_fts` (FTS5 virtual table over `title`, `body_cache`) wired into global palette search (`/words` in `crates/muster-store/src/query.rs`).
  - **File watcher:** `muster daemon` (and the lease-holding TUI) watches `[notes] dir` with `notify` (already in `Cargo.toml`), re-indexing changed files by `content_hash` so edits made in `nvim`, Obsidian, or over Rex mobile appear immediately in Muster search and backlinks.

#### User Experience
- **New Notes access without crowding tabs:** Either screen `8` (`Notes`) or palette/go-to chords (`gn` Notes list, `gj` Today's Daily Note) — decide when promoting to `SPEC.md` whether to keep 7 top-level screens or add `8 Notes`.
- **Two editing paths:**
  1. **Full editing (`e`):** Opens file in `$EDITOR` (or a Rex split beside Muster when inside Rex).
  2. **Quick append / inline edit (`a` / `i`):** Uses `tui-textarea-2` inside a modal or pane — critical for fast one-line captures and for **Rex mobile** where spawning full `nvim` on a phone keyboard is cumbersome.
- **Shutdown & Weekly Review integration (`crates/muster-tui/src/review/`):**
  - Add a **Daily Journal** step (or inline card on Step 4) in `ShutdownReview` writing to `daily/YYYY-MM-DD.md` (with optional mood tag from `JournalEntry.mood` already in `entities.rs`).
  - Surface the week's daily journal highlights inside `WeeklyReview` and feed them (privacy-checked by workspace!) into AI `summary` / `weekly` prompts.
- **Home widgets:** `daily_note` (today's journal excerpt + quick-append `a`) and `notes` (recent/pinned notes for current Context).
- **Backlinks in Task Detail:** Show a `Referenced by` list of notes containing `[[#<short_id>]]`.

#### CLI Surface
- `muster note today [text...]` — append line to today's daily note (or print/open if no text)
- `muster note new "<title>" [--workspace @ws] [--project +proj]`
- `muster note ls [query] [--json]`
- `muster note open <slug|date>`

#### Implementation Plan
1. **Core (`crates/muster-core`):** Finalize `Note`, `NoteKind` (`Daily`, `Meeting`, `Standalone`), `NoteLink`, and reuse existing `NoteId` / `JournalEntry` in `entities.rs`; add `[notes]` config schema + path expansion.
2. **Store (`crates/muster-store`):** Migration `0017_notes_journal.sql`, `NotesRepo`, `[[#id]]` / `[[slug]]` link parser, `notes_fts` integration in `global_search()`, and bidirectional front-matter serializer/parser.
3. **Watcher (`crates/muster-daemon`):** Debounced `notify` watcher on `[notes] dir` re-indexing dirty files and emitting `db_changed`.
4. **TUI & CLI:** Notes browser + preview pane + quick-append modal, Task detail backlinks, Shutdown review journal step, Home widgets, and CLI subcommands.

---

### F3. Rex Workspace/Task Launcher & Rex Mobile Ergonomics

**Goal:** Turn Muster from a passive tracker into an active Rex control plane. Press one key on a task, project, or PR to jump into its codebase in Rex with the timer running — and make Muster genuinely comfortable to drive from the **Rex mobile app**.

#### How Rex Integration Works (Verified Against Installed `rex` CLI)
Muster detects Rex via `$REX_BLOCK` (and optionally `rex whoami --json` when outside a Rex pane).

- **Configuration (`config.toml`):**
  ```toml
  [rex]
  enabled = "auto"                # "auto" (when REX_BLOCK set) | "always" | "never"
  default_target = "tab"          # "tab" | "split" | "session"
  split_direction = "right"       # "right" | "below" | "left" | "above"
  split_ratio = 50
  rename_session = false          # optional `rex session rename <slug>` on focus
  worktree_dir = "../.worktrees"  # optional git worktree root

  [workspaces.acme]
  workdir = "~/src/acme"          # inherited by projects unless overridden
  rex_session = "acme"            # optional dedicated Rex session label

  [workspaces.acme.projects.api]
  workdir = "~/src/acme/api"
  launch_cmd = ["nvim"]           # optional command after `--`
  ```
- **Task "Work On This" (`W`):**
  1. Resolves `workdir` (Project override → Workspace `workdir` → prompt/fallback).
  2. Starts the task timer and sets status to `in_progress` (single audited batch).
  3. Optionally creates or checks out a git branch / `git worktree` (e.g. `feat/<short-id>-<slug>` or PR head branch for GitHub PR tasks).
  4. Spawns or focuses in Rex (non-blocking background worker):
     - **Tab mode:** `rex window new [-s <session>] <label> --cwd <dir> --env MR_TASK_ID=<id> --env MR_TASK_ULID=<ulid> --env MR_WORKSPACE=<slug> --keep-open --json [-- <cmd>...]`
     - **Split mode:** `rex split -b "$REX_BLOCK" --split=<dir> --ratio=<pct> --cwd <dir> --label <label> --env MR_TASK_ID=<id> --keep-open --json [-- <cmd>...]`
     - **Session mode:** `rex new <label> --cwd <dir> --window <tab> --env ... --json [-- <cmd>...]`
     - **Reuse existing:** Track spawned `(task_id -> rex_block_id / window_id)` in memory (or verify liveness with `rex block ls --json`) so pressing `W` again focuses the existing pane/tab instead of spawning duplicates.
  5. **Security rule:** Only pass non-secret task metadata via `--env` (`MR_TASK_ID`, `MR_TASK_ULID`, `MR_TASK_TITLE`, `MR_WORKSPACE`, `MR_PROJECT`, `MR_TASK_URL`). Never pass API keys or tokens via `rex --env`.
- **Rex-Aware Editor & Diffs:**
  - When `$REX_BLOCK` is present and `[rex] editor_in_split = true`, pressing `e` (edit task/note) or `D` (PR diff) opens `$EDITOR` / `delta` in a sibling Rex split (`rex split --wait`) instead of blanking the whole Muster TUI.
- **Rex Mobile / Narrow-Viewport Ergonomics (`< 60` cols):**
  - Because Rex mobile lets you connect directly to your live Mac Rex session from your phone:
    - Audit and upgrade Muster's `< 60` col compact mode (`SPEC.md` §4.3) so it isn't read-only/Today-only: support switching compact views (`Today`, `Inbox Triage`, `Quick-Add`, `Daily Note`, `Ask Muster`) with single-key navigation and clean wrapping (no truncated action labels).
    - Ensure every common edit (title, due date, workspace, status, description/note append, meeting note bullet) can be done with built-in Ratatui inputs (`tui-textarea-2`) without forcing `$EDITOR` on a phone screen.
    - Keep mouse/tap targets generous (clickable tabs, list rows, confirmation pills) since Rex mobile forwards taps as mouse events.
    - Add a `50×30` (mobile portrait) snapshot test suite alongside `80×24` / `120×40` / `200×60`.

#### Implementation Plan
1. **Core (`crates/muster-core`):** Add `[rex]` config and optional `workdir`, `repo`, `rex_session`, `launch_cmd` fields on `WorkspaceConfig` and `Project` (`0018_workspace_repo_bookmarks.sql`).
2. **Rex adapter (`crates/muster-tui/src/rex.rs` + shared helper in `muster-cli`):** Typed wrapper around `rex` CLI (`whoami`, `ls`, `window new`, `split`, `new`, `block ls`, `session inspect`), completely mockable via `MUSTER_REX_BIN` for tests.
3. **TUI & CLI:** Bind `W` on task lists/detail/Today/Home widgets, add `muster work <id> [--split|--tab|--session] [--worktree]`, and upgrade `< 60` col compact mode + `50×30` insta snapshots.

---

### F4. Context-Scoped Bookmarks, Runbooks & Quick-Add Snippets

**Goal:** Eliminate browser bookmark hunts, Notion link tabs, and repetitive shell/task typing by making workspaces carry their own links, runbooks, and snippets directly in the `ctrl-k` palette.

#### User Experience
- **Config (`~/.config/muster/bookmarks.toml` or inline in `config.toml`):**
  ```toml
  [[bookmark]]
  title = "Staging Grafana"
  url = "https://grafana.staging.example.com"
  workspace = "acme"          # optional; omitted = global
  tags = ["ops", "metrics"]

  [[runbook]]
  title = "Tail API staging logs"
  command = "kubectl logs -n staging -l app=api -f"
  workspace = "acme"
  target = "rex_split"        # "rex_split" | "rex_tab" | "copy" | "inline"

  [[snippet]]
  trigger = "/release"        # expands in quick-add (`a`)
  expansion = "Cut release #ops ^Technical !3 ~45m"
  workspace = "acme"
  ```
- **Command Palette (`ctrl-k`):**
  - Fuzzy-searches bookmarks and runbooks alongside commands and tasks, automatically boosting items matching the active workspace Context (`@acme`).
  - Prefix filters: `>` commands, `/` FTS5 search, `?` Ask Muster, `@` workspaces, `b ` bookmarks/runbooks.
  - `enter` on a bookmark opens URL; `enter` on a runbook executes it in a Rex split/tab (or suspends/copies if outside Rex); `y` yanks URL or command via OSC 52.
- **Quick-Add `/snippet` Expansion (`crates/muster-core/src/quick_add/`):**
  - Typing `/release` in quick-add shows a live autocomplete popup and expands its tokens into the parsed chip preview (completes `SPEC.md` §6.1 deferred item).
- **Home `bookmarks` Widget:** Displays pinned links & runbooks for the active page's Context with 1-keystroke launch.

#### Implementation Plan
1. **Core (`crates/muster-core`):** Define `BookmarksConfig` (`bookmarks.toml` with `toml_edit` preservation) + `Snippet` expansion pass in `quick_add::lexer` / parser.
2. **Store (`crates/muster-store`):** Optional SQLite frecency table (`bookmark_usage`) in `0018_workspace_repo_bookmarks.sql` so frequently used links/runbooks rank first in `ctrl-k`.
3. **TUI & CLI:** Wire into `nucleo` command palette, add `bookmarks` Home widget, and add `muster open <query>` / `muster run <query>` CLI commands.

---

### F5. Upgraded `Ask Muster` (`?`) — Multi-Turn & Proposal-Based Actions

**Goal:** Evolve `Ask Muster` (`?` in palette) from single-turn read-only Q&A into a safe, multi-turn command assistant that can search your entire local knowledge base and propose reviewable, undoable actions.

#### User Experience
- **Multi-turn drawer / overlay:** Opening `?` keeps conversation history in the current session (with `n` to start a fresh thread, optional persisted recent threads in SQLite under `0019_ai_conversations.sql`, automatically invalidated if workspace AI privacy changes).
- **Expanded local retrieval (`crates/muster-ai/src/features/gather.rs`):**
  - Retrieve across `ai = true` (and provider-matching) **tasks, events, notes, daily journal, meeting notes, bookmarks, and synced external items** via FTS5 + recency/relevance ranking.
  - Strictly continue masking `ai = false` events as anonymous `Busy` and omitting `ai = false` tasks/notes/bookmarks entirely.
- **Proposal-Based Actions (Zero Silent Mutations):**
  - When a user asks for a change (e.g., *"?defer all low-priority @personal tasks to next week"*, *"?summarize my meeting note with Alex and create follow-up tasks"*, *"?break down #42 and fit it into tomorrow afternoon"*):
    - The model returns an answer **plus** an optional structured `actions: Vec<ProposedAction>` payload (`CreateTask`, `UpdateTask`, `DeferTask`, `CompleteTask`, `CreateTimeBlock`, `CreateNote`, `AppendDailyNote`).
    - Every proposed action is validated deterministically against `muster-core` invariants and workspace privacy before display.
    - Muster renders a **Proposal Diff Overlay** (reusing the Planner's accept/reject UX): toggle individual actions (`space`), inspect payload (`ctrl-p`), accept all (`enter`) as **one audited `AuditActor::Ai` undo batch**, or reject (`esc`).
- **CLI access:** Add `muster ask "<question>" [--apply] [--provider <id>] [--model <id>] [--preview] [--json]` (currently TUI-only in v1).

#### Implementation Plan
1. **AI crate (`crates/muster-ai`):**
   - Extend `features/ask.rs` with `AskSession` (message history + token budget tracking) and a two-mode structured/streaming protocol (or tool-call schema across all 3 wire adapters: `anthropic`, `openai_compat`, `gemini`).
   - Add `ProposedAction` enum + strict validator in `muster-core` / `muster-ai` (rejecting mutations targeting `ai = false` workspaces or invalid dates/IDs).
   - Expand `gather.rs` to query `notes_fts` and `events` once F2 lands.
2. **Store (`crates/muster-store`):** Migration `0019_ai_conversations.sql` (`ai_threads`, `ai_messages` with `included_workspace_ids` for instant invalidation on privacy toggle).
3. **TUI & CLI:** Upgrade `view/ai_interactive.rs` with scrollable multi-turn transcript + selectable action proposal checklist; wire `muster ask` in `muster-cli`.

---

### F6. MCP Server (`muster mcp`) & Rex Agent Activity Widget

**Goal:** Let external AI coding agents (Claude Code, Codex, Antigravity, etc.) read and update your Muster state safely, and give you a Home dashboard tile that monitors running agents/sessions in Rex.

#### Part A: `muster mcp` (Stdio MCP Server)
> **Status:** Part A is implemented, without the notes tools and the `muster://notes/today`
> resource (they wait for the notes feature). `propose_plan` only proposes and is available in
> read-only mode. The transport is hand-rolled (ADR 0009). User documentation: [mcp.md](mcp.md).
> Part B is not started.

- **Transport:** `muster mcp` speaks MCP over stdio (JSON-RPC 2.0) using `rmcp` (or a thin hand-rolled JSON-RPC stdio handler if keeping binary size under the 25 MB budget in `SPEC.md` §13.4 favors zero heavy proc-macro bloat — benchmark binary delta first).
- **Tools exposed:**
  - *Read:* `list_tasks` (accepts Muster query syntax), `get_task`, `get_today`, `get_calendar`, `search` (FTS5 over tasks/events/notes/feeds), `get_summary`, `read_note`, `list_workspaces`.
  - *Write (opt-in / configurable):* `create_task` (supports quick-add grammar), `update_task`, `complete_task`, `start_timer`, `stop_timer`, `log_time`, `append_daily_note`, `create_note`, `propose_plan`.
- **Resources exposed:** `muster://today`, `muster://focus/current`, `muster://notes/today`, `muster://workspaces`.
- **Safety & Auditability:**
  - Every write records `AuditActor::Mcp` (already implemented in `crates/muster-core/src/entities.rs#L490`!) so the user can press `u` in the TUI to undo agent edits and filter agent changes in the audit log.
  - Sends `notify_changed` to `muster daemon` after every mutation so any open Muster TUI updates within < 1 s.
  - `[mcp]` config section supports `read_only = false`, `allowed_workspaces = [...]`, and `excluded_workspaces = [...]` (defaults to respecting workspace privacy/sensitivity).

#### Part B: Home `rex_sessions` / `agents` Widget
- **What it shows:** Live list of active Rex sessions/windows (from `rex ls --json` / `rex session inspect --json` in a background worker) matched against Muster workspaces/tasks (via `MR_TASK_ID` env or session label).
- **Highlights:** Shows session/tab name, linked Muster task (if any), and status indicators (running / idle / waiting for input via Rex program status or `rex events --json`).
- **Actions:** `enter` switches Rex focus directly to that session/window/block; `c` peeks last N lines via `rex capture -b <block> --trim`.

#### Implementation Plan
1. **New crate `crates/muster-mcp`:** Pure protocol + tool handlers delegating directly to `muster-store` and `muster-core` (same synchronous DB access pattern as `muster-cli`).
2. **CLI (`crates/muster-cli`):** Wire `Commands::Mcp` in `app.rs`; add `muster doctor` check for MCP config.
3. **Home widget (`crates/muster-tui/src/home/`):** Add `rex_sessions` widget to widget catalog & background worker; degrade cleanly when Rex isn't running.

---

## Tier 2 — Active Control Plane & Collaboration

### F7. Interactive Structured-JSON Custom Widgets

**Goal:** Let Muster absorb arbitrary personal monitors (deploys, Docker/k8s, Sentry, local servers, media controls, finance/metrics) without bloating core Rust integrations.

#### Implementation Plan
1. **Schema (`crates/muster-core/src/config.rs`):** Extend `type = "command"` widget in `home.toml` with `format = "ansi" | "json"` (default `"ansi"` for full backward compatibility).
2. **JSON contract:**
   ```json
   {
     "subtitle": "3 running · 1 degraded",
     "rows": [
       {
         "label": "api-prod",
         "badge": "healthy",
         "tone": "ok",
         "detail": "v1.42.0 · 99.98%",
         "actions": [
           { "key": "l", "label": "Logs", "target": "rex_split", "cmd": "kubectl logs -f deploy/api" },
           { "key": "o", "label": "Open", "url": "https://dashboard.example.com" }
         ]
       }
     ]
   }
   ```
3. **TUI (`crates/muster-tui/src/home/`):** When a JSON command widget is focused, `j`/`k` navigate rows, footer shows the selected row's action keys, and pressing a bound action key opens a URL, runs a background command (refreshing the widget on exit), or spawns a Rex split/tab.

---

### F8. In-TUI Remote Actions for GitHub, Linear & Jira

**Goal:** Read threads, reply, file issues, and inspect PRs without bouncing to the browser.

#### Implementation Plan
1. **Store (`0020_external_comments.sql`):** Add `external_comments (id, task_id, provider, remote_id, author, body, created_at, updated_at)` and `github_pr_checks (task_id, name, status, conclusion, details_url)`.
2. **Sync (`crates/muster-sync`):**
   - Pull comments & PR check-run details lazily on task detail open (cached in SQLite, never blocking list sync) plus incremental refresh on `r`.
   - Extend outbox op types with `CreateRemoteIssue { provider, account_id, target_scope, task_id }` and `PrReview { verdict, body }`.
3. **TUI (`crates/muster-tui`):**
   - Render cached comments tab inside Task Detail; bind `c` to open an in-TUI comment composer (reusing `tui-textarea-2` and existing outbox comment push currently exposed only via `muster comment`).
   - Add **"Push to GitHub / Linear / Jira"** action in Task Detail / palette for local tasks.
   - On GitHub PR tasks: show individual failing CI checks; bind `D` to view PR diff via `gh pr diff | delta` in a Rex split, and `V` for quick review/checkout actions.

---

### F9. Triage-Only Comms Inbox (Email + Slack/Discord Mentions)

**Goal:** Eliminate alt-tabbing to Gmail/Slack during focus blocks by pulling only *actionable* communications into a triage queue — without turning Muster into a full mail/chat client.

#### Implementation Plan
1. **Store (`0021_comms_triage.sql`):** Add `comms_items (id, provider, account_id, external_id, thread_id, workspace_id, sender, subject, snippet, url, received_at, state CHECK ('unread'|'triaged'|'archived'), linked_task_id)`.
2. **Providers (`crates/muster-sync`):**
   - **Email:** Start with JMAP (Fastmail/Stalwart) + Gmail API (reusing the Google OAuth PKCE flow from `crates/muster-sync/src/google/oauth.rs` with `gmail.modify` opt-in) or IMAP read-only for starred/unread-primary only.
   - **Slack:** User token (Keychain) polling saved items, unread DMs, and `@mentions` via conversations/search endpoints.
   - **Strict triage actions only (via outbox):**
     - `a` — Convert to Muster task (pre-fills title, snippet, deep link `o`, workspace from account rules) and optionally archive/mark read.
     - `e` — Mark read / archive remotely.
     - `r` — Quick one-line reply (explicit user confirm, queued to outbox).
     - `o` — Open full thread in native app / browser.
3. **TUI:** Optional `comms` Home widget + filter tab inside Inbox (`3`) so comms never pollute the task table unless converted via `a`.

---

## Tier 3 — Personal OS Completeness

### F10. Habits & Routines

**Goal:** Track daily/weekly personal rituals with streaks and heatmaps without cluttering the task list.

#### Implementation Plan
1. **Core & Store (`0022_habits_templates.sql`):** Reuse existing `Habit` / `HabitId` in `crates/muster-core/src/entities.rs`; add `habits` and `habit_checkins (habit_id, date, count, status CHECK ('done'|'skipped'), note)` tables + `HabitsRepo`.
2. **TUI & CLI:**
   - Home `habits` widget with today's checkboxes (`space` toggles check-in, `s` skips) and a 12-week contribution heatmap.
   - Surface daily habits as a compact strip in Today (`2`) and weekly consistency stats in Weekly Review (`7`).
   - CLI: `muster habit ls`, `muster habit check <name>`, `muster habit stats --json`.

---

### F11. Project Templates & Import/Export (`muster import|export`)

**Goal:** Instant repeatable project checklists and lossless portability/backups.

#### Implementation Plan
1. **Templates (`0022_habits_templates.sql`):**
   - Reuse existing `Template` / `TemplateId` in `entities.rs`; store reusable project/task trees with relative offsets (`+0d`, `+3d`, `-2d` relative to an anchor date) and `{{variable}}` placeholders.
   - `muster template apply <name> --var name=v2.0 --anchor 2027-02-01` and palette trigger `"Apply template"`.
2. **Import / Export (`crates/muster-cli/src/portability.rs`):**
   - Implement `muster export <json|csv|markdown|ics|todotxt> [path]` (full lossless JSON backup including tasks, projects, workspaces, notes metadata, time entries, habits).
   - Implement `muster import <json|taskwarrior|todotxt|markdown|ics> <path> [--dry-run]` with idempotent deduplication and single-batch undo/rollback on error.

---

### F12. Multi-Device Sync & Offline Capture Bridge

**Goal:** Ensure Muster works cleanly across multiple machines and captures quick thoughts even when offline from Rex mobile.

> Note: Interactive remote access from phone is already well served by running Muster inside **Rex** and connecting with the **Rex mobile app** (see F3 mobile ergonomics). This feature covers multi-Mac sync and zero-connectivity capture.

#### Implementation Plan
1. **Git-backed snapshot sync (`muster sync repo`):**
   - Deterministic, diff-friendly JSONL + Markdown export (`tasks.jsonl`, `workspaces.toml`, `notes/**/*.md`) inside a user-configured git repo (`[sync.git] repo = "~/Documents/muster-sync"`).
   - Last-write-wins field merge keyed by ULID + `updated_at` (reusing conflict-resolution primitives from `crates/muster-sync/src/merge.rs`), committed and pushed/pulled on daemon schedule or `R`.
2. **Drop-in Inbox Capture (`muster daemon`):**
   - Watch an optional `[capture] inbox_drop_dir` (e.g. an iCloud Drive / Syncthing folder where an Apple Shortcut drops `.txt`/`.md` quick-add lines from iPhone/Watch).
   - Daemon parses each file through the quick-add grammar, inserts the task into Inbox, archives/removes the drop file, and emits `db_changed`.

---

## Known Bugs & UX Fixes (Observed 2026-12-21)

Issues seen in daily use. Fix these before or alongside Tier 1 work.

| # | Area | Type | Issue | Expected |
|---|------|------|-------|----------|
| B1 | Notifications | Bug | The notifications view has no refresh. | A refresh key (e.g. `R`) re-pulls notifications, and the view updates on daemon `db_changed`. |
| B2 | Calendar / keymap hints | UX bug | Keymap helpers show at both the top and the bottom of the Calendar screen. Two hint bars make keys hard to track. | One keymap hint bar per screen, in a consistent position. |
| B3 | Calendar | Bug | Entering a day other than today opens the Today tab. | Entering a day opens that day's view for the selected date. |
| B4 | Notifications | Verify | Notifications may not show accurately. | Audit sources, unread counts, ordering, dedup and timestamps against the provider. Add tests for any gaps. |
| B5 | Terminal access | Feature / UX | Terminal access is not a resizable pane. | Terminal opens as a pane with two sizes: full screen or small (split). Toggle between them with one key. Use Rex panes when running inside Rex. |
| B6 (Fixed) | Search (help, panes, Home) | Feature / UX | The help overlay has no search. Long panes cannot be searched in place. `/` is today the query filter on task lists only, and global search lives only in the palette (`ctrl-k` then `/words`). | `/` searches the help overlay. Any pane that can hold more than 10 items (help, feeds, sources, widget lists, settings lists, palette results) takes `/` for in-pane incremental search, with `n` / `N` to jump between matches and `esc` to clear. Home gets a general search entry that opens global FTS search over tasks, events and feed items. Keep the task-list query filter as is. |

### QA Walkthrough Findings (2026-12-21)

A full pass over every screen, theme and keymap, run on release build `f9b4659` in a sandbox (`XDG_*` dirs, seeded data, tmux at 120×40, 80×24 and 50×30). Each finding below was reproduced in the running app. Findings that confirm or extend B1–B5 say so.

#### High severity

| # | Area | Issue | Expected |
|---|------|-------|----------|
| B7 (Fixed) | Tasks list | With more tasks than fit, `G` or `j` past the last visible row moves the selection but never scrolls. `x`, `d` and `#` then act on a hidden task. | The list scrolls to keep the selected row visible. |
| B8 (Fixed) | Palette `/words` search | Search returns `No results.` whenever a match includes a feed item with no summary, which hides matching tasks too. `snippet(feed_items_fts, 1, …)` returns NULL and `row.get::<String>` fails the whole query (`query.rs:479`). | Results shown. Read the snippet with `COALESCE` or as an `Option`. |
| B9 (Fixed) | Compact mode (< 60 cols, Rex mobile) | The header always says `Muster · Today`. Today, Calendar and Review all show every task, including done, inbox and someday ones, unsorted. `v` only shows a toast, `j`/`k` don't move, and some of `1`–`7` and `,` do nothing. | Each screen has its own compact view and header (Guiding Invariant 4). |
| B10 (Fixed) | Home layout | The live Home reflows widgets into 2 columns and ignores the saved grid that the layout editor and Settings preview show. A newly added widget renders in a different column from the one its toast and `home.toml` say. | Home renders the saved grid. |
| B11 (Fixed) | Task Detail | The pane doesn't scroll: at 80×24, Subtasks, Dependencies and Activity can't be reached, and Activity is cut off at 120×40. Activity shows raw JSON (`__create__ -> {"id":…`). A time-blocked task doesn't show its block time. Wrapped description lines lose their indent. | The pane scrolls with the focused field. Activity is human-readable. Block time is shown. |
| B12 (Fixed) | Group-by (`ctrl-g`) | Grouped by due date, a task due tomorrow is listed under DUE TODAY (probably a UTC vs local date mix-up; `/due:today` filters correctly). Due groups sort alphabetically (DUE TODAY, LATER, NO DUE DATE, OVERDUE, THIS WEEK). Status groups also sort alphabetically, so DONE comes first. | Chronological due buckets and workflow status order. |
| B13 (Fixed) | Project filter | `gp`, open a project, then `3`: Inbox says `(12)` but lists only that project's tasks, with no filter indicator. `backspace` bounces between Projects and the filtered list forever. | Inbox is never project-filtered. History walks back to the unfiltered Tasks view. |
| B14 (Fixed) | Wrong-target actions | After `a` adds a subtask in Detail, the selection jumps to the new off-screen subtask, so the next key edits it. Opening a timeline block then `esc` puts focus back on the task pane, so the next `m` moves the wrong task. | Selection and focus return to where the user was. |
| B15 (Fixed) | Recurring tasks | Changing the project of a recurring instance skips the instance / this-and-following prompt. Repeat `every:weekday` displays as `every:every weekday`. | The scope prompt asks for project too, as `keymaps.md` says. The repeat label shows `every:weekday`. |
| B16 (Fixed) | Undo in Detail | `u` and `ctrl-r` do nothing while the Detail pane is open. | Global undo / redo work in Detail. |

#### Confirms and extends B1–B5

| # | Area | Issue | Expected |
|---|------|-------|----------|
| B17 (Fixed) | Notifications (B1, B4) | `r` on a GitHub, Linear or Jira widget shows `Refreshing widget...` but only reloads local SQLite (`home/mod.rs:428`). There is no notifications view or palette entry; GitHub notifications exist only as an opt-in Home widget. The `N missed reminders` toast counts reminders whose time passed before the task existed, and no view lists the reminders that fired. `muster daemon status` reports the reminders job as `runs 0 last never` after reminders fired. Accuracy against GitHub was not checked (no account in the sandbox). | `r` pulls from the provider. A notifications view with refresh. The missed count skips reminders older than the task. Job stats are recorded. |
| B18 (Fixed) | Hint bars (B2) | Calendar shows three hint rows (period line, selection line, global footer). `m move` and `+/- resize` appear twice and still show on Month and Year, where they do nothing. The layout editor shows its hints twice, and Cockpit Home has three hint rows. The Proposal footer drops `j/k` and `r` while a toast shows. The Focus footer offers `b break` during a break and never lists `n`. | One hint line per screen, showing only the keys that work in the current view. |
| B19 (Fixed) | Calendar → Today (B3) | `enter` on a Month day opens Today on that date, as the docs intend. But pressing `2` afterwards still shows that date, and the screen keeps saying "Today" and "DUE TODAY". | `2` returns to the real today. Labels name the viewed date when it isn't today. |
| B20 (Fixed) | Terminal (B5) | `ctrl-z` silently does nothing when Muster wasn't started from a job-control shell. There is no shell pane and no Rex split. The `!` popup lists `!1`–`!9` even when none are configured. | See B5. Show a message when suspend isn't possible. List only configured shortcuts. |

#### Medium / UX

| # | Area | Issue | Expected |
|---|------|-------|----------|
| B21 (Fixed) | Text prompts | `ctrl-u` doesn't clear input in the palette, workspace rename, time entries or date prompts. Prefilled prompts append to the old value: a rename became "Side GigSide Hustle", and `d` on a task with a due date gives "Invalid date". An invalid work-hours value closes the prompt and loses the input, and the next keys typed fire global shortcuts. The Quick-add input doesn't scroll past about 72 characters. | `ctrl-u` clears. Typing replaces a prefilled value. Validation errors keep the prompt open. Inputs scroll. |
| B22 (Fixed) | Help overlay | `j` scrolls 100+ lines past the end into blank space, and `G` does nothing. Only global keys show (plus Home's own on Home): Settings and Feeds keys are missing. Keys are sorted by character, not grouped. Help and the status bar ignore `keys.toml` remaps (`Esc/? to close`, `? help`). | Bounded scrolling. Per-screen sections. Hints show the bound keys. Search: see B6. |
| B23 (Fixed) | `keys.toml` warnings | Only the last startup warning toast is drawn (`overlays.rs:728` draws `toasts.last()`), so an unknown-action warning is lost when a key warning follows. | Every startup warning is visible. |
| B24 (Fixed) | Toasts | Long messages are cut off with `…` (the no-AI-provider message, the CSV export path). Toasts draw over the status-bar separator. The undo toast says `Undid: … - u undo` rather than offering redo. | Toasts wrap or truncate cleanly, stay inside their area, and hint `ctrl-r redo` after an undo. |
| B25 (Fixed) | Time tracking | Weeks or rows with 0m draw full-width bars. Short focus sessions each log a separate `0m` row. Totals round differently (Today 45m, Weekly report 46m). The Stats widget says "No time tracked" while the report shows 1 entry. The time-entry prompt hides the list while open. | Bars match their values. Sub-minute segments are merged or dropped. Totals agree everywhere. |
| B26 (Fixed) | Today, other days | Viewing another day still shows "DUE TODAY". After `<` / `>` the cursor jumps to the next row. The `── now ──` line is missing at 120×40 when a block covers the current time, and overdraws the block at 80 cols (`░░  ow ─`). | Date-aware labels. The cursor stays on the changed task. The now line always draws cleanly. |
| B27 (Fixed) | Calendar rendering | The Month grid has a doubled left border (`││`) and the weekday header is one column off. `P` from Calendar shows a text list, not the `▒` ghost blocks the docs describe. Overlapping proposal blocks on Today draw on top of each other. Any link whose host contains "meet" is labelled `(Meet)`. | Aligned grid. Ghost blocks as documented. Overlaps laid out. Detect Google Meet by exact host. |
| B28 (Fixed) | Tasks list content | Done tasks are mixed in with open ones (the title says `Tasks (24)`, the status bar `18 open`). Rows never show the category. Projects count snoozed tasks that the drill-down hides (+web 0/5, 4 listed). Due and Scheduled use different date formats in Detail. Detail marks the focused field with bold only and remembers it across close / reopen. | Hide done by default (as `muster ls` does). Show the category. Counts match. One date format. A clear focus marker that resets on open. |
| B29 (Fixed) | Quick-add | `p0`–`p4` are not priority syntax, including in the onboarding first-task step, and there is no syntax hint (`!`–`!!!!` work). `^Hobby` renders as `[^ Hobby]`. After `s` accepts a fuzzy suggestion, a second `enter` is needed to save. The `/` filter error popup is too short to show the list of valid values. | Accept `p0`–`p4` or show a syntax hint. Clean chips. `s` saves. The error popup fits its text. |
| B30 (Fixed) | Review and Triage | The summary overlay pops up on its own at Shutdown step 4 and Weekly step 5 and swallows `n`. Triage counts an item skipped and then processed twice ("12 processed, 1 skipped"). | `n` still advances. Each item is counted once. |
| B31 (Fixed) | Feeds | `enter` with the Preview pane focused does nothing, though the `enter read` hint shows. At 120 cols, item metadata is cut off, hiding the age and the `saved` badge. Narrow mode says `1 items`. | `enter` works or the hint hides. Age and saved stay visible. Singular `1 item`. |
| B32 (Fixed) | Home widgets | Daily Brief "Top 3" silently shows 2, 1 or 0 items depending on layout, and the Daily driver preset shows an empty `Top 3:`. Agenda says "Nothing else scheduled today" above a block that is running now. Brief "New ext." counts feed-to-task captures and its label is cryptic. In the layout editor the selected widget is hard to see, and the catalog lists the digest widget as `(AI ticket)`, which is internal planning wording. | An overflow marker. A correct agenda message. A clear label. A visible selection. User-facing catalog text. |
| B33 (Fixed) | Settings | The workspace delete confirmation doesn't name the workspace or its task count. Onboarding says sign-in is available from Settings, but the Sync tab only points to `config.toml`. At 80×24 the Home layout tab cuts off the "Minimal" description and the preview widgets render empty. The Cockpit preset has no Settings entry in its top bar, and `ctrl-b` silently does nothing there. | Named confirmation. Sign-in from Settings, or fix the onboarding text. Layout fits 80×24. Cockpit exposes Settings. |
| B34 (Fixed) | Themes and icons | Workspace dot colours stay the same in every theme, at 1.1–2.2:1 contrast on some backgrounds. The catppuccin-latte success green is 2.5:1. ASCII icon mode still prints `▪`, `…` and `█▇▅`. The palette's selected row is shown in bold only under the `terminal` theme. | Theme-aware colours at 3:1 or better. Pure ASCII in ascii mode. A visible selection highlight. |
| B35 (Fixed) | CLI output | `muster daemon status` prints job times as raw UTC (`…14:34:19.027719Z`). `muster summary --daily` lists an overdue task under "Due / scheduled today". `muster ls 'due<2026-12-25'` is silently treated as free text. | Local time. An overdue group. A hint pointing to `due:<…`. |
| B36 (Fixed) | Docs drift | The palette entry is `Refresh Local Store`, while the docs describe `R` as "Sync / refresh now". At 80 cols the capacity bar keeps its full form instead of the `Cap 3h15m/9h45m · …` form the docs describe. The onboarding live preview shows a fixed date (`Mon 15 Dec`). | Labels, docs and previews agree with the app. |
| B37 (Fixed) | Test hygiene | Sandboxed runs of the release build posted a real "4 missed reminders" notification to the macOS Notification Center (release builds ignore `MUSTER_NOTIFIER`). | A config or env switch that turns desktop notifications off for test runs. |

#### Found During the Follow-Up Fixes (2026-12-22)

B6 to B37 were first marked fixed in v0.1.1. Fifteen of them were only partly fixed; a follow-up round finished them.
These smaller issues were found during that round and while fixing them. The rows without (Fixed) are open.

| Area | Issue | Expected |
|------|-------|----------|
| Time entries, remapped undo (Fixed) | The list matches its own letters before the bound undo key. With `undo = "alt-d"` the toast says `alt-d undo`, but `alt-d` deletes another entry. A prefix key such as `gz` does nothing there. `u` still undoes. | The bound undo key undoes in this list. Fix this one first: following the hint removes data. |
| Toasts, remapped undo (Fixed) | A toast that ends in a task title ending in ` - u undo` shows altered text. The stored title is unchanged. | Titles are shown as stored. |
| Headers, remapped keys (Fixed) | Long key names are cut off in the Bento and Cockpit headers and navigation bar at 80 columns, and in Today's empty-timeline hint. | Labels shorten or wrap cleanly. |
| Cockpit hint (Fixed) | It shows `1-7 screens` even when one of those keys is unbound, and `alt-a-alt-f screens` after a remap. | The hint lists the bound keys readably. |
| Labels outside the TUI (Fixed) | The daemon notification `press b in Muster`, the CLI planner's `press B` and the `home.toml` header comment ignore `keys.toml`. | They name the bound key or no key. |
| ASCII icon mode (Fixed) | A toast created in unicode mode keeps its `↻` after a live switch to ASCII until it expires. | Pure ASCII once ascii is picked. |
| Settings at 80×24 (Fixed) | The invalid work-hours toast covers the Settings input. | The input stays visible. |
| Terminal pane (Fixed) | At Full size, `ctrl-t` opens a Rex window that Muster doesn't record, so the next `ctrl-y` says no pane is open. | The window is tracked. |
| Notifications (Fixed) | The footer says `R sync & refresh` even with no GitHub account. The scroll position isn't re-clamped when the window grows. | The hint shows only when sync is available. The view follows the resize. |
| Hint line (Fixed) | On busy screens the merged hint line drops `quit`, and at 80 columns the palette key. | The essential keys always show. |
| Settings, AI tab (Fixed) | `/` opens the global Filter. | `/` searches the tab or does nothing. |
| Time entries, redo | After an undo in the time-entries list the toast says `ctrl-r redo`, but `ctrl-r` does nothing until the list is closed. | The redo key works in the list. |
| Settings, work hours | The prompt reads `Work hours Mon-Fri HH:MM-HH:MM`, but a value typed in that form (`Mon-Fri 09:00-17:00`) is rejected. Only `09:00-17:00` is accepted. | The prompt shows the accepted form, or the value may start with `Mon-Fri`. |
| ASCII icon mode, scramble | With scramble mode on, a `Focus started` toast keeps its `•` characters after a live switch to ASCII until it expires. | Pure ASCII once ascii is picked. |
| Scramble mode, toasts | The toasts for a new subtask or calendar event, and for undoing them, show the real title. So does a toast raised before scramble mode was turned on. | Titles are masked in toasts too. |
| Proposal mode, hints | The hint line shows `? help` and, with room, `q quit`, the palette key and the screen keys, but Proposal mode ignores them. | The hint line shows only keys that work, or the keys work. |
| Proposal mode, bento at 60 columns | With a running timer the status is cut to `▶ …`. | The status says something useful or is left out. |
| Cockpit status row | A long timer title is cut without an ellipsis and hides the open and inbox counts. | The title is shortened and the counts stay visible. |

Not verified in that round: GitHub notifications against a real account, nerd icons, and the AI budget-reached dialog.

#### Found While Building the MCP Server (2026-12-27)

These smaller issues are open.

| Area | Issue | Expected |
|------|-------|----------|
| Task updates | `update_task` can revert an edit made to the same task at the same moment. The CLI and the TUI share this. | Only the changed fields are written, or the conflict is reported. |
| MCP `start_timer` | It stops a timer running on a task in a hidden workspace without saying so. | The answer says that another timer was stopped, without naming the hidden task. |
| MCP `search` | Equally matching events are listed oldest first, and the answer does not say when the list was cut. | The most relevant events come first, and a cut list is marked. |
| MCP `update_task` status | An unknown `status` returns a tool error, while the docs say `-32602`. | The docs and the server agree. |
| Undo of agent changes | When more than 200 audited changes land between two TUI refreshes, the oldest agent changes cannot be undone with `u`. | Every agent change made while the TUI is open can be undone. |
| Daemon test | `ipc_sync_delegates_to_the_engine_and_pushes_the_outbox` sometimes fails under load, also without the MCP server. | The test passes reliably. |

---

## Promotion Checklist (Moving a Feature Into `SPEC.md`)

Before moving any feature `F1`–`F12` into `SPEC.md` and opening an implementation ticket:

- [ ] Confirm screen/keymap bindings do not collide with [`docs/keymaps.md`](keymaps.md) (`1`–`7`, `g*`, `p*`, `s*`, `z*`, `!1`–`!9`, `J`, `W`, `N`).
- [ ] Verify SQLite migration numbering against the latest file in `crates/muster-store/migrations/` (currently `0016_ai_summaries.sql`).
- [ ] Confirm privacy rules (`ai = false`, `ai_provider` pinning, secret redaction) and `AuditActor` tagging.
- [ ] Check release binary size budget (`< 25 MB` stripped per `SPEC.md` §13.4) before adding any new crate dependency.
- [ ] Add snapshot coverage (`80×24`, `120×40`, `200×60`, plus `50×30` for Rex mobile compact views) and update `docs/cli.md`, `docs/keymaps.md`, and `cargo xtask man && cargo xtask completions`.
