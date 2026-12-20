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

Muster syncs only accounts that have a table in `config.toml` (see [Configure](#configure); an
empty `[integrations.github.accounts.default]` is enough). Sign the account in:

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
  - **Classic token** (recommended): create it at <https://github.com/settings/tokens/new>
    (Settings → Developer settings → Personal access tokens → Tokens (classic)) with the
    scopes `repo` (private repos; `public_repo` is enough otherwise), `notifications` and
    `read:user`. Pick an expiry you are happy to renew; when it expires the account shows
    `auth expired` and you run `muster auth github <account>` again.
  - **Fine-grained token** (<https://github.com/settings/personal-access-tokens/new>): choose
    the resource owner and repositories, then the repository permissions *Issues* and *Pull requests* (read, plus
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

### Set up Linear

1. In Linear, open **Settings → Account → Security & Access**, and under **Personal API keys**
   create a key. Give it **Read** access, plus **Write** (or "Create and update issues" and
   "Create comments") if you want `push_status` or `muster comment`. Copy the key.
2. Add the account to `config.toml`:

   ```toml
   [integrations.linear.accounts.work]
   default_workspace = "acme"     # must exist in Muster
   ```

3. Store the key and run the first sync:

   ```sh
   muster auth linear work        # paste the key, then Enter
   muster sync linear/work
   ```

Each Linear workspace you use is one account: add `[integrations.linear.accounts.<other>]` and
run `muster auth linear <other>` with a key from that workspace.

### Reference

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

## Jira

Jira Cloud issues assigned to you become tasks, with status pushes, explicit ADF comments and
worklogs from your timers (SPEC §9.3). Accounts live under `[integrations.atlassian.accounts.<id>]`;
several accounts with different auth modes coexist, each with its own sites.

### Set up Jira

Pick one auth mode per account. Start with a scoped API token unless your organisation blocks
API tokens.

**Scoped API token** (`auth_mode = "scoped_api_token"`, the default):

1. Open <https://id.atlassian.com/manage-profile/security/api-tokens> and choose **Create API
   token with scopes**. Name it, set an expiry (at most one year), and choose the app **Jira**.
2. Select the scopes `read:jira-work`, `write:jira-work` and `read:jira-user`, plus
   `read:sprint:jira-software` for the Home widget's sprint progress. Copy the token.
3. Add the account:

   ```toml
   [integrations.atlassian.accounts.work]
   site = "acme"                 # acme.atlassian.net
   email = "you@example.com"     # the email of your Atlassian account
   default_workspace = "acme"
   ```

4. Store the token and sync:

   ```sh
   muster auth jira work         # paste the token, then Enter
   muster sync jira/work
   ```

**Classic API token** (`auth_mode = "classic_api_token"`): for sites where scoped tokens do
not work. Choose **Create API token** (without scopes) on the same page. It carries all your
Jira permissions. The config is the same, plus `auth_mode = "classic_api_token"`.

**OAuth 2.0 (3LO) app** (`auth_mode = "oauth_3lo"`): for organisations that block API tokens,
or to reach every site your account can see with one sign-in.

1. Open <https://developer.atlassian.com/console/myapps/> and choose **Create → OAuth 2.0
   integration**.
2. Under **Permissions**, add **Jira API** and select the scopes `read:jira-work`,
   `write:jira-work` and `read:jira-user`. Muster also requests `read:sprint:jira-software` and
   `read:issue:jira-software`, so add those Jira Software scopes too.
3. Under **Authorization**, set the callback URL to `http://127.0.0.1:8742/callback` (or your
   own loopback URL with a fixed port, set as `callback_url` in the account table).
4. Under **Settings**, copy the **Client ID** and the **Secret**.
5. Add the account and sign in. The secret is read from stdin, then your browser opens:

   ```toml
   [integrations.atlassian.accounts.cloud]
   auth_mode = "oauth_3lo"
   # sites = ["acme"]            # optional: only these of the discovered sites
   ```

   ```sh
   muster auth jira cloud --client-id <CLIENT_ID>   # paste the secret, then Enter
   muster sync jira/cloud
   ```

**Several Jira accounts.** Give each one its own table and id, with any mix of modes. Each id
gets its own Keychain item (`atlassian_<id>_token`), and rules route each site and project to
a workspace:

```toml
[integrations.atlassian.accounts.work]       # scoped token on your employer's site
site = "acme"
email = "you@example.com"
default_workspace = "acme"

[integrations.atlassian.accounts.client]     # classic token on a client's site
auth_mode = "classic_api_token"
site = "client-a"
email = "you@example.com"
default_workspace = "client-a"

[[integrations.atlassian.accounts.client.rules]]
match = "client-a/OPS"
workspace = "client-a"
project = "ops"
```

```sh
muster auth jira work
muster auth jira client
muster auth status            # both items present?
```

`muster sync jira` syncs every Jira account; `muster sync jira/client` syncs one.
`muster auth jira` also takes `--mode`, `--site` and `--email`, which override the account's
config for that sign-in.

### Reference

```toml
[integrations.atlassian.accounts.work]
auth_mode = "scoped_api_token"   # default; or "oauth_3lo" / "classic_api_token"
site = "acme"                    # acme.atlassian.net (required by the API-token modes)
email = "me@example.com"         # API-token modes
# cloud_id = "..."               # skips `_edge/tenant_info` discovery
jql = "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC"
widget_jql = "assignee = currentUser() AND statusCategory != Done ORDER BY priority DESC"
default_workspace = "acme"
push_status = true               # transitions (default false)
push_worklogs = true             # worklogs on timer stop (default false)
# sprint = false                 # skip the sprint-progress lookup for the Home widget (default true)

[integrations.atlassian.accounts.work.status_map]   # remote status name -> local status
"In Review" = "waiting"          # every project
"ENG:Blocked" = "waiting"        # project ENG
"acme/OPS:Parked" = "someday"    # site acme, project OPS

[[integrations.atlassian.accounts.work.rules]]      # routing scope is `<site>/<PROJECT>`
match = "acme/ENG"
workspace = "acme"
auto_accept = true

[integrations.atlassian.accounts.cloud]
auth_mode = "oauth_3lo"
callback_url = "http://127.0.0.1:8742/callback"     # must match the app's Callback URL
sites = ["acme", "beta"]         # optional filter of the discovered sites
```

- **Auth modes** (`muster auth atlassian [account]`, alias `muster auth jira`; see
  [`cli.md`](cli.md)):
  - `scoped_api_token` (default): HTTP Basic `email:token` through
    `https://api.atlassian.com/ex/jira/{cloudId}`. The cloud id comes from
    `GET https://<site>.atlassian.net/_edge/tenant_info` once and is cached in the registry;
    `cloud_id` in the config overrides it. Scopes: `read:jira-work`, `write:jira-work`,
    `read:jira-user` (plus `read:sprint:jira-software` for sprint progress). Tokens expire after
    1-365 days: a `401` marks the account **auth expired** until you sign in again.
  - `oauth_3lo`: your own Atlassian Developer Console app. Its `client_id` and `client_secret`
    are stored as `atlassian_<id>_oauth` (the secret is required: Atlassian offers no PKCE).
    The sign-in listens on the app's fixed loopback callback, requests `offline_access`, and
    discovers every Jira site through `GET /oauth/token/accessible-resources` (re-checked on
    each full reconcile; `sites` filters them). Refresh tokens rotate: Muster refreshes the
    access token 10 minutes before it expires while holding an exclusive `flock` on
    `$XDG_STATE_HOME/muster/atlassian-<id>.lock`, re-reads the stored token under the lock and
    writes the new one before releasing it, so the TUI, the daemon and `muster sync` refreshing
    at once never lose a token.
  - `classic_api_token`: HTTP Basic `email:token` directly against `https://<site>.atlassian.net`,
    for orgs that block 3LO apps or endpoints without scoped-token support.
- **Registry:** each sync records the account (`atlassian_accounts`: auth mode, email, your
  accountId, verification time) and its sites (`atlassian_sites`: cloud id, URL, products,
  scopes, your Jira time zone, the Sprint field), so a later Confluence integration can reuse
  accounts, sites and credentials.
- **Pull:** `POST /rest/api/3/search/jql` with the bounded `jql`, explicit `fields` and
  `nextPageToken` pagination (100 per page, at most 50 pages). Incremental pulls ask for
  `updated >= "<newest seen - 5 min>"` in your Jira time zone (minute precision) for the `jql`
  filter **or** any issue linked to an open task, so transitions to Done arrive at once; issues
  Muster pushed to in the last hour go into `reconcileIssues` for read-after-write consistency.
  The full reconcile (every 6 h, or `muster sync --full`) lists the `jql` again and looks up
  linked tasks it no longer returns by id: done remotely → `done`; gone or no longer visible →
  `cancelled` with `Removed remotely on atlassian`; reassigned → per SPEC §9.
- **Status map:** `statusCategory` `new` → `todo`, `indeterminate` → `in_progress`, `done` →
  `done`; `status_map` overrides by status name, most specific key first
  (`site/PROJECT:Status`, `PROJECT:Status`, `Status`). Shared-field merge rules from
  [`sync.md`](sync.md) apply: unchanged remote statuses never clobber local GTD moves.
- **Status push** (`push_status = true`): Muster reads the issue's status, then
  `GET …/transitions` and posts the transition into the configured status name (from
  `status_map`) or, failing that, into the target status category (`todo` / `next` / `someday` →
  `new`, `in_progress` / `waiting` → `indeterminate`, `done` / `cancelled` → `done`). An issue
  already there is a no-op. Without a matching transition the op fails at once with a message
  listing the available transitions (`Archive -> Archived, …`). The status the issue is in
  afterwards (the transition's target, or the current status on a no-op) is recorded. If someone
  then moves the issue back to its earlier status, such as reopening an issue you closed in
  Muster, the next pull sees the change and applies it under the merge rules above.
- **Comments:** explicit only, sent as Atlassian Document Format (paragraphs, line breaks,
  bullet lists, fenced code, inline code, bold, emphasis and links).
- **Worklogs** (`push_worklogs = true`; Jira only, other providers never queue worklogs):
  stopping a timer on a Jira task (timer stop, focus end, or starting another timer) queues one
  worklog when the entry lasted at least 60 s, rounded up to the next minute;
  `muster worklog <id>` queues a task's earlier entries. Sent with `notifyUsers=false` and
  `adjustEstimate=auto`; the created worklog id is stored in `time_entries.remote_worklog_id`,
  so an entry is never sent twice (re-syncs and duplicate ops are acknowledged without a
  request). The worklog comment reads `Logged with Muster (muster entry <id>)`. If Muster stops
  after Jira created the worklog but before the id was stored, the retried op first lists the
  issue's worklogs from the entry's start, finds the one carrying that entry, and stores its
  id instead of posting a second worklog. `400` / `403` (time tracking disabled, no "Work on issues" permission) fail the op
  at once, never retried, without expiring the account's auth. `u` after a timer stop also
  removes its queued worklog.
- **Errors:** `401` → auth expired; `403` on a push → the op fails (permission), not the
  account; `429` honours `Retry-After` / `X-RateLimit-Reset` (ISO 8601) and `RateLimit-Reason`;
  `5xx` / network errors back off per [`sync.md`](sync.md). Error bodies are scrubbed of tokens.
- **Tasks and queries:** Jira tasks carry the `[JR]` badge in task lists. They are stored under
  the provider id `atlassian`; `ext:jira` and `ext:atlassian` both find them.
- **Home widget:** `jira` shows the open issues from `widget_jql` and sprint progress from a
  cache each sync refreshes (see [`home-widgets.md`](home-widgets.md)).
- **Development:** `base_url` (API gateway), `site_base_url` (replaces `https://<site>` for
  site-direct calls and `tenant_info`), `auth_url` and `token_url`, and
  `MUSTER_BROWSER_OPENER=fetch`, only work in `dev-fixtures` builds.
