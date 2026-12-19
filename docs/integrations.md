# Integrations

Each external provider plugs into the shared sync engine described in [`sync.md`](sync.md). That
engine owns accounts, credentials, the outbox, retries and conflicts. This page has one section per
provider.

## Google Calendar

Two-way calendar sync with time blocks, plus read-only ICS subscriptions. Full guide:
[`calendar-sync.md`](calendar-sync.md).

- **Accounts:**
  - Google: `[integrations.google.accounts.<id>]`, bound to `default_workspace`. Children inherit
    it, and `workspace_calendars` overrides the target calendar per workspace.
  - ICS: `[integrations.ics.accounts.<id>]` with `url`.
- **Sign-in:** `muster auth google [account] --client-json <path>`. You bring your own Desktop
  OAuth client (Personal mode). The flow uses PKCE and a loopback redirect on
  `127.0.0.1:{random}`, and the credential is stored in the Keychain as `google_<id>_token`. ICS
  needs no credential.
- **Pull:**
  - Google: `calendarList` first, auto-creating the `Muster` calendar. Only `primary` and `Muster`
    are enabled by default. Each calendar then pulls incrementally by `syncToken`; `410 Gone`
    resyncs it. Calendars carry `visible` / `blocks_planner` flags.
  - ICS: a conditional GET, with RRULE expansion over −30 d / +180 d.
- **Push:**
  - A task's single time block goes out as a non-recurring event: `POST`, then `PATCH` with
    `If-Match` after the 2 s debounce. Lifecycle (`done` prefix, unschedule / Trash delete,
    `cancelled` future-only, cross-account migration) follows SPEC §8.2.
  - Plain-event edits only reach Google for events you organise.
- **Conflicts:** `412` (or a newer remote `etag` while a push is pending) pauses the item until
  you choose Keep Local or Keep Remote in Settings → Sync.
- **Cadence:**
  - Google: 2 min in the TUI, 10 min in the daemon, 24 h full reconcile. Override in
    `[integrations.google]`.
  - ICS: `poll_minutes`, default 60.
- **Development:** `base_url`, `auth_url` and `token_url`, and `MUSTER_BROWSER_OPENER=fetch`, only
  work in `dev-fixtures` builds.

## GitHub

### Sign in

```console
$ muster auth github            # the only configured account, else `default`
$ muster auth github work       # a named account
$ echo "$PAT" | muster auth github work   # scripted
```

- **Default account:** reuses `gh auth token --hostname <host>` when the GitHub CLI is signed in
  (zero typing). If `gh` is missing, signed out, or GitHub rejects its token, Muster asks for a
  personal access token instead.
- **Named accounts:** always a personal access token, read from stdin with echo off on a
  terminal.
  - **Classic token** (recommended): scopes `repo` (private repos; `public_repo` is enough
    otherwise), `notifications` and `read:user`.
  - **Fine-grained token:** repository permissions *Issues* and *Pull requests* (read, plus
    write for `push_status` / comments), *Checks* (read) and *Metadata* (read). Fine-grained
    tokens **cannot use GitHub's notifications API** (there is no notifications permission), so
    with one the `github_notifications` widget stays empty and `mark_notifications_read` does
    nothing. Work items, CI badges and the other widgets still sync. For notifications, sign in
    with `gh` (default account) or a classic token.
- The token is verified with `GET /user`, then stored in the macOS Keychain (service `"muster"`,
  key `github_<account>_token`). It is never printed and never written to `config.toml`, SQLite
  or logs. `muster auth status` shows whether it is present.
- Device flow is not supported yet.

### Configure

```toml
[integrations.github.accounts.work]
label = "Work"
default_workspace = "personal"   # items no rule matches
push_status = false              # read-safe default
mark_notifications_read = false  # read-safe default
include_mentions_as_tasks = false
pulse_repos = ["acme/web", "acme/api"]   # repo_pulse widget (default: your 5 latest pushed repos)
# base_url = "https://ghe.example.com/api/v3"   # GitHub Enterprise Server REST base
# graphql_url = "https://ghe.example.com/api/graphql"   # derived from base_url when omitted

[[integrations.github.accounts.work.rules]]   # ordered, first match wins
match = "acme/*"           # repo glob (owner/name)
workspace = "acme"
category = "Reviews"
auto_accept = false        # default: new items land in Inbox
```

`base_url` is supported in release builds for GitHub Enterprise Server (`https://<host>/api/v3`);
the GraphQL endpoint is derived (`https://<host>/api/graphql`) unless `graphql_url` is set, and
`gh` is asked for a token for `<host>`.

### What syncs

| Query | Becomes |
|-------|---------|
| `is:open assignee:@me` | Assigned issues and PRs |
| `is:open is:pr author:@me` | Your open PRs |
| `is:open is:pr review-requested:@me` | Review requests |
| `is:open mentions:@me` | Only with `include_mentions_as_tasks = true` |

- Items are deduplicated by their GraphQL node id (globally unique, so `(repo, node id)`): a PR
  that is both yours and assigned to you is one task.
- New items are routed by the account's repo-glob rules and land in **Inbox** unless the
  matching rule has `auto_accept = true`. Items you triaged never return to Inbox.
- Labels become tags (additive; your own tags stay). A milestone due date becomes `due_at`.
- PRs carry a CI badge from their head commit's check runs: `✓` all passed, `✗` a check failed,
  `●` checks still running. `muster ls` shows it (`[PR ✗ acme/web#7]`) and so does the
  `github_inbox` widget.
- Incremental pulls send the stored `ETag`s (`If-None-Match`) and the notifications'
  `If-Modified-Since`; a `304 Not Modified` counts as "no changes" and costs no rate limit.
  Full reconciles (every 6 h, `muster sync --full`) list everything again.
- GitHub rate limits (`403` with `X-RateLimit-Remaining: 0`, or a secondary-limit
  `Retry-After`) pause the account like a `429` until the reset time.
- Notifications, CI check runs and repo-pulse samples are optional side data. If the token
  cannot read one of them (a plain `403`, or a `404`), Muster skips that source and keeps
  syncing the work items. The skip is logged and shown by `muster sync --status` (for example
  `skipped notifications (2m ago): HTTP 403: …`) until a later pull reads it again. Inline
  `muster sync` lists the same rows, with their age, only for accounts whose pull completed. Only a `401`
  (bad credentials, `auth expired`) or a rate limit stops the account's sync.

### Status map

| GitHub | Muster |
|--------|--------|
| open | `todo` (a remote "open" never demotes your local `next` / `in_progress` / `waiting` / `someday`) |
| closed as completed, PR merged | `done` |
| review request you answered: the PR is still open, no longer requests your review, and you submitted a review | `done` (remote status `reviewed`) |
| closed as not planned / duplicate, PR closed unmerged | `cancelled` (with a note) |

Open linked tasks that no query returns any more are looked up by node id, so on a pull Muster
learns whether the item was closed (above), reassigned to someone else (cancelled with
`Reassigned remotely` on the next full reconcile; a `waiting` task stays waiting with that note)
or deleted / no longer visible (cancelled with `Removed remotely on github`). When an item is
assigned to you again, the same task reopens; it is never duplicated.

A review request drops off `review-requested:@me` as soon as you submit your review. That is
completed work, not a reassignment: the task becomes `done` (the PR itself is untouched). If
the PR still lists you in another way (you authored it or it is assigned to you), the task stays
as it is. If the request was removed without a review from you (a pending, unsubmitted review
does not count), the task is cancelled with `Reassigned remotely`. If your review is requested
again, the same task reopens.

### Pushing back (opt-in)

Nothing is written to GitHub by default.

- `push_status = true`: marking an issue `done` closes it as completed, `cancelled` closes it as
  not planned, and moving it back from `done` / `cancelled` reopens it. **Pull requests are never
  closed, merged or reopened**, whatever their local status. The state a push sets is recorded,
  so if someone reopens an issue you closed in Muster, the next pull reopens the task. A done
  or cancelled task last seen open on GitHub (for example closed locally with
  `push_status = false`) is looked up on each full sync until its real state is recorded.
- `mark_notifications_read = true`: when a status push closes an item (issue or PR task marked
  `done` / `cancelled`), its unread notification threads are marked read. It needs
  `push_status = true`, which is what queues the push. If the token cannot use the
  notifications API (a fine-grained token), this step is skipped and logged; the status push
  itself still succeeds.
- Comments are only posted on an explicit `muster comment <id> <text>`; private notes and status
  changes never post anything.

### Notifications and widgets

Unread notifications are cached for the `github_notifications` widget and never become tasks.
The Home widgets `github_inbox`, `github_notifications` and `repo_pulse` render from the local
cache (see [home-widgets.md](home-widgets.md#work-integrations)); `repo_pulse` samples stars,
open issues and open PRs once per day on full syncs.

### Development builds

Tests and runtime checks use the `dev-fixtures` build: `base_url` points at a local fixture
server, `MUSTER_SECRET_STORE=file:<sandbox>/secrets.json` replaces the Keychain, and
`muster auth github` only runs a `gh` named by `MUSTER_GH` (a sandbox shim). Development builds
never run the `gh` on your `PATH` otherwise.

## Linear

Multi-account work sync over Linear's GraphQL API (`https://api.linear.app/graphql`) with a
personal API key. Issues assigned to you become External tasks; the Home `linear` widget shows
them by state for the current cycle.

- **Accounts:** `[integrations.linear.accounts.<id>]` with the shared account keys
  (`default_workspace`, `push_status`, ordered `rules` matched on the **team key**, e.g.
  `match = "ENG"`, and `auto_accept`, default `false`: new issues land in Inbox).
- **Sign-in:** `muster auth linear [account]` reads the key from stdin (hidden on a terminal),
  verifies it with `viewer { id name }` using `Authorization: <KEY>` (no `Bearer` prefix) and
  stores it in the Keychain as `linear_<id>_token`. Create the key in Linear under Settings >
  Account > Security & Access. It needs Read; pushing also needs Write (or "Create and update
  issues" and "Create comments"). OAuth is not supported yet.
- **Pull:**
  - Full listing (first sync, every 6 h, `muster sync linear --full`): `viewer.assignedIssues`
    that are not completed, cancelled or duplicate.
  - Incremental: `issues` with `updatedAt >= <cursor>` assigned to you, `includeArchived: true`.
    The cursor is the newest remote `updatedAt` seen, so local clock skew does not matter.
  - Both also look up this account's open linked issues by id (`includeArchived: true`), so an
    issue reassigned away is cancelled with `Reassigned remotely` (kept `waiting` if it was), a
    completed one becomes `done`, an archived or trashed open one is cancelled, and one Linear no
    longer returns at all is cancelled with `Removed remotely on linear` on the full reconcile.
  - A full listing also looks up your done / cancelled linked issues whose last recorded Linear
    state is missing or not a closed state (a close Muster never saw land remotely), and records
    their real state. Each is looked up once; afterwards the cached state is enough.
  - Tasks are keyed on the stable issue **UUID**, never the `ENG-123` identifier, so moving an
    issue to another team (`ENG-1` → `OPS-9`) updates the same task.
  - Title and description are remote-owned. Priority (`1` urgent … `4` low → `!4` … `!1`),
    `dueDate` (date-only due) and labels (→ tags, additive) are shared fields. The identifier,
    cycle, team and state are cached in SQLite (`linear_issues`) for the widget.
- **Status map:** by workflow state `type`: `triage` / `backlog` / `unstarted` → `todo`,
  `started` → `in_progress`, `completed` → `done`, `canceled` / `duplicate` → `cancelled`.
  Override per team key by state name (case-insensitive); the `"*"` table applies to every team:

  ```toml
  [integrations.linear.accounts.work]
  default_workspace = "acme"
  push_status = true

  [[integrations.linear.accounts.work.rules]]
  match = "ENG"
  workspace = "acme"

  [integrations.linear.accounts.work.status_map.ENG]
  "In Review" = "waiting"

  [integrations.linear.accounts.work.status_map."*"]
  "Blocked" = "waiting"
  ```

  Values are `todo`, `next`, `in_progress`, `waiting`, `someday`, `done` or `cancelled`; other
  keys in the account table are rejected. A remote state that did not change never clobbers your
  local `next` / `someday` / `waiting` moves, and a remote `todo`-type state never demotes them.
- **Push** (read-safe by default):
  - `push_status = false` (default): local status changes stay local.
  - `push_status = true`: a local status change is queued in the outbox and sent as
    `issueUpdate(stateId)`. The state comes from the issue's team workflow states (cached in
    SQLite, refetched on a miss): a state whose `status_map` entry matches wins, else the type
    default (`todo` → `unstarted` before `backlog` / `triage`, lowest position first). Moves
    inside the `todo` family (`todo` / `next` / `someday`) and moves to a status the current remote
    state already maps to send nothing. `waiting` has no default Linear state: without a
    `status_map` entry for it the move stays local.
  - Every successful status push records the state it left the issue in (also when nothing had
    to be sent), so if someone moves the issue back in Linear, even to the state it had before
    your push, the next pull (incremental or full) applies it: a done task reopens as `todo`.
  - Comments are sent with `commentCreate` only when you queue one explicitly with
    `muster comment <id> <text>`. The comment id is
    derived from the outbox row, so a retried push cannot post twice.
- **Rate limits:** HTTP 429 or a GraphQL `RATELIMITED` error pauses the account until
  `Retry-After` (else `X-RateLimit-Requests-Reset`), like every provider (see [`sync.md`](sync.md)).
  An `AUTHENTICATION_ERROR` marks the account's auth expired; run `muster auth linear` again.
- **Cadence:** the shared `[daemon] sync_minutes` / `tui_sync_minutes`, 6 h full reconcile;
  override in `[integrations.linear]`.
- **Development:** `base_url` (a local GraphQL fixture server; `/graphql` is appended unless
  present) only works in `dev-fixtures` builds. Release builds always talk to
  `api.linear.app`.
