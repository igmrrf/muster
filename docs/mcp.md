# MCP server (`muster mcp`)

`muster mcp` lets an AI agent (Claude Code, Codex, an editor assistant, ...) read your Muster
tasks, calendar and time tracking, and, if you allow it, change tasks and time entries. It speaks
the Model Context Protocol (MCP) over stdin/stdout. The agent's client
starts the process; you never run it by hand except to test it.

By default the server is **read-only** and exposes **only workspaces whose AI setting is on**. A
`company` or `client` workspace has AI off unless you turned it on, so its tasks and events are not
shown to an agent until you say so.

## Connect a client

Point the client at the `muster` binary with the single argument `mcp`. Most clients take a JSON
entry of this shape:

```json
{
  "mcpServers": {
    "muster": { "command": "muster", "args": ["mcp"] }
  }
}
```

With Claude Code: `claude mcp add muster -- muster mcp`.

Use the full path of the binary (`command -v muster`) when the client does not inherit your shell's
`PATH`. The `mr` alias is a shell alias and does not work as a `command`.

The server needs no daemon and no network. It reads `config.toml` and opens the SQLite database
like `muster ls` does. It serves until the client closes stdin, and exits `0`.

## What an agent can do

Read tools (always available):

| Tool | Arguments | Returns |
|------|-----------|---------|
| `list_tasks` | `query` (the [query language](queries.md)), `sort` (`urgency`, `due`, `priority`, `position`, `completed`), `limit` (1-200, default 50) | Matching tasks. Without a `status:` term only open tasks are listed. `total` counts every match, `truncated` says whether `limit` cut the list. |
| `get_task` | `id` | One task with its description, dependencies, subtasks and tracked time. |
| `get_today` | - | Overdue, due today, scheduled today, events, tasks finished today, the suggested next task, the running timer. |
| `get_calendar` | `from` (`YYYY-MM-DD`, `today`, `tomorrow`), `days` (1-31, default 1) | Events, task time blocks and scheduled tasks per day. |
| `search` | `query`, `kinds` (`task`, `event`, `feed`), `limit` per kind (1-50, default 10) | Full-text hits in task titles and descriptions, event titles and locations, and cached feed items. Every word must match; the last letters of a word may be missing. Tasks and events with the most matches in the title come first. |
| `get_summary` | `period` (`daily`, `weekly`, `standup`) | Finished, in-progress, due, overdue and waiting tasks, events and tracked time. Computed locally; no AI provider is called. |
| `list_workspaces` | - | The exposed workspaces with their projects and open task counts. |
| `propose_plan` | `day` (`YYYY-MM-DD`, `today`, `tomorrow`), `week` (boolean) | The [planner](planner.md)'s proposed time blocks. **Nothing is written.** You apply a plan yourself in the TUI or with `muster plan --apply`. |

Write tools (only with `read_only = false`):

| Tool | Arguments | Effect |
|------|-----------|--------|
| `create_task` | `text` | Creates a task from [quick-add text](quick-add-fixtures.md), for example `Review webhook PR @personal +payments #review !3 due:fri 5pm ~45m`. Unknown `#tags` are created. An unknown `@workspace`, `+project` or `^category` is refused; the agent cannot create those. |
| `update_task` | `id`, and any of `title`, `description`, `status`, `priority` (0-4), `due`, `scheduled`, `tags`, `project`, `category` | Changes only the fields given. `due` and `scheduled` take quick-add dates (`2026-12-20`, `fri 5pm`, `+3d`); `null` clears `due`, `scheduled`, `project` or `category`. `tags` replaces all tags. A task cannot be moved to another workspace. |
| `complete_task` | `id` | Marks the task done. A recurring task gets its next occurrence. |
| `start_timer` | `id` | Sets the task in progress and starts its timer. Any other running timer stops. |
| `stop_timer` | - | Stops the running timer. With none running it answers `stopped: false`. |
| `log_time` | `id`, `minutes` (1-1440), `note` | Adds a finished time entry of that length ending now. |

A task `id` is the number shown as `#12` (`12`, `"12"` or `"#12"`) or the task's ULID.

Titles, tags, `wait:` values and time entry notes are stored as one line: line breaks and repeated
spaces become one space (a tag with a space in it is refused), and control characters are removed.
A description keeps its text as given.

There is no tool that deletes or archives anything, applies a plan, or touches workspaces,
projects, categories, events, feeds, integrations or settings.

Resources (read with `resources/read`, JSON text):

| URI | Content |
|-----|---------|
| `muster://today` | Same as `get_today`. |
| `muster://focus/current` | The running timer and focus session, if any. |
| `muster://workspaces` | Same as `list_workspaces`. |

Every tool answers with one text item holding a JSON document. Times are RFC 3339 in UTC; `date`
fields are days in your local time zone.

## `[mcp]` in `config.toml`

| Key | Default | Meaning |
|-----|---------|---------|
| `read_only` | `true` | `true`: only the read tools and `propose_plan` exist. `false`: the six write tools are added. |
| `allowed_workspaces` | `[]` | When not empty, exactly these workspaces (by slug) and their children are exposed, whatever their AI setting. |
| `excluded_workspaces` | `[]` | These workspaces and their children are never exposed. Wins over `allowed_workspaces` and over the default. |

```toml
[mcp]
read_only = false                  # let agents create and change tasks and time entries
allowed_workspaces = ["personal"]  # and only in this workspace
```

The section is optional. An unknown key or a wrong value type in `[mcp]` is an error: `muster mcp`
refuses to start (exit `1`, message on stderr) and `muster doctor` reports the section as failed. A
misspelt `excluded_workspaces` therefore cannot expose a workspace by accident.

The server reads `config.toml` when it starts. After editing `[mcp]`, restart the server (most
clients have a reconnect command, or restart the client). A workspace's AI setting changed in the
TUI applies to the next request.

`muster doctor` shows, in its `mcp` group, whether the section is valid, the mode, which workspaces
are exposed, and every slug in either list that matches no workspace.

## Which workspaces an agent sees

1. A workspace in `excluded_workspaces`, or a child of one, is hidden. Always.
2. Otherwise, if `allowed_workspaces` is not empty: a workspace is exposed when it or its parent is
   in the list, even if its AI setting is off. Listing a workspace is your explicit consent.
3. Otherwise a workspace is exposed when its effective AI setting is on (`ai` in
   `[workspaces.<slug>]`, or the default of its kind: on for `personal` and `product`, off
   for `company` and `client`; a child inherits its parent's setting when it has none).

A hidden workspace does not exist as far as the agent can tell:

- Its tasks, events, projects, time entries and running timer appear in no tool result and no
  resource, including `search`, `get_summary` and `propose_plan`.
- When a calendar is shared by two accounts, Muster shows each of its events once. A copy in a hidden
  workspace does not count for that: the agent still gets the copy in the exposed workspace.
- The order of `search` hits does not depend on hidden text.
- A task id that belongs to it gets the same answer as an id that does not exist
  (`task not found`), from every tool.
- `create_task` with its `@slug` gets the same answer as an unknown workspace. When your default
  workspace is hidden, text without an `@workspace` is refused too.
- The planner used by `propose_plan` sees only exposed workspaces. Meetings in a hidden workspace
  do not block time in the proposal, so the proposal cannot reveal when they are. Check a proposal
  against your real calendar before you act on it; `muster plan` plans with everything.

Things to know:

- Task numbers are one sequence across all workspaces, so gaps in the numbers an agent sees tell it
  that other tasks exist somewhere. Nothing else about them is shown.
- A dependency on a task in a hidden workspace does not show: the task is not reported as blocked
  by it, and `urgency` is scored from the visible tasks only. It can differ from the score in the
  TUI. The dependency itself is kept when an agent edits the task.
- Only one timer runs at a time. `start_timer` stops a timer running on a hidden task, as
  `muster start` would, and does not mention it.
- Feed items belong to no workspace. `search` returns cached headlines in every configuration.
- Task and feed titles are data. An agent that treats text it reads there as instructions can be
  misled by it; with `read_only = false` keep `allowed_workspaces` narrow.

## Audit and undo

Every write is one audit batch with the actor `mcp`:

- In the TUI, a change an agent makes while the TUI is open joins that session's undo stack. `u`
  reverses it (`Undid: agent change (MCP)`), newest first, like your own changes.
- Only changes made while that TUI is open join its stack. Changes made earlier stay in the
  audit log (`audit_log.actor = 'mcp'`) but are not on any undo stack.
- Status changes and time entries on tasks linked to an integration are pushed under the same
  rules as changes made in the TUI or CLI (see [sync.md](sync.md)).

After each write the server tells a running `muster daemon`, so an open TUI shows the change within
about a second. Without a daemon the write still succeeds and TUIs pick it up at their next poll
(about 2 s).

## Protocol details

- JSON-RPC 2.0, one message per line (newline-delimited), UTF-8. Protocol revisions `2025-11-25`,
  `2025-06-18`, `2025-03-26` and `2024-11-05`; another requested revision is answered with the
  newest one.
- Methods: `initialize`, `ping`, `tools/list`, `tools/call`, `resources/list`, `resources/read`,
  and the `notifications/initialized` notification. Requests are answered in order, one at a
  time. Notifications are never answered.
- stdout carries protocol messages only. Diagnostics go to stderr: one start line and storage
  errors.
- Errors:

  | Code | When |
  |------|------|
  | `-32700` | The line is not JSON (or not UTF-8). |
  | `-32600` | The JSON is not a request, is a batch, or the line is longer than 1 MiB (it is discarded without being stored). |
  | `-32601` | Unknown method. |
  | `-32602` | Wrong or missing parameters, an unknown argument, an unknown tool name, or a write tool on a read-only server. |
  | `-32002` | Unknown resource URI. |
  | `-32603` | Internal error. |

  A call that is well formed but cannot be carried out (task not found, invalid query, unknown
  project, ...) is a normal result with `isError: true` and the reason as text.
- In read-only mode the write tools are not listed, calling one gets the same error as a misspelt
  tool name, and the database connection itself refuses writes.
- SIGTERM, SIGINT and SIGHUP end the server with exit `0` after the request in progress has been
  answered; a response line is never cut short.

Try it by hand:

```sh
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sh","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_today","arguments":{}}}' \
  | muster mcp
```
