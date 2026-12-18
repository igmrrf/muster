# Google Calendar sync, time blocks and ICS subscriptions

Muster syncs Google Calendar both ways (SPEC §8.2). Events from your calendars appear on Today
and Calendar and keep the planner from double-booking you. Task time blocks you create, move or
resize in Muster appear as single events on a `Muster` calendar in your Google account. Read-only
ICS subscriptions (holidays, team calendars) appear next to them.

Everything here runs through the shared sync engine (see [`sync.md`](sync.md)): the outbox,
retry rules, conflicts, Settings → Sync and `muster sync --status`.

## 1. Create your own OAuth client (one time, ~5 minutes)

Muster ships no Google client id. Each user creates a **Desktop app** OAuth client in
**Personal** mode, which needs no verification and has no 7-day token expiry:

1. Sign in to Google Cloud Console as the Google account to sync.
2. Open the Personal-mode OAuth setup (`console.cloud.google.com/auth/overview/personal`) and
   create a **Desktop app** client. Download the JSON at once, because the secret is shown
   only once.
3. Enable the Google Calendar API in that project.

A second Google account needs its own Personal-mode client, created while signed in as that
account.

## 2. Configure and sign in

```toml
# config.toml
[integrations.google.accounts.work]
default_workspace = "acme"     # the workspace this account binds to (default: personal)
```

```sh
muster auth google work --client-json ~/Downloads/client_secret_example.json
```

`muster auth google [account]`:

- opens your browser on Google's consent page with PKCE (S256) and a random `state`;
- listens once on `http://127.0.0.1:{random port}` for the redirect, checks the `state`, and
  exchanges the code;
- asks for exactly three scopes: `calendar.events`, `calendar.calendarlist.readonly` and
  `calendar.app.created` (needed to create the `Muster` calendar);
- stores the refresh token, client id and client secret in the macOS Keychain under
  `google_<account>_token`. Nothing is written to `config.toml`, SQLite or logs.

Later sign-ins reuse the stored client, so `--client-json` is only needed the first time. You can
also set `client_json = "<path>"` in the account table. Without an account argument, the command
uses the only configured Google account (or `default`). If Google later rejects the refresh token
(`invalid_grant`: revoked, unused for 6 months, Testing-mode expiry), the account shows
`🔑 google auth expired` and `muster auth google <account>` fixes it.

## 3. Calendars, flags and workspaces

On the first sync Muster lists your calendars (`calendarList`) and:

- creates a secondary calendar named **`Muster`**, the default target for time blocks;
- enables only your `primary` calendar and `Muster`. Every other calendar is opt-in.

Each enabled calendar has two flags:

| Flag | Default | Meaning |
|------|---------|---------|
| `visible` | `true` | Shown on Today / Calendar (and `muster today`, `muster cal`). |
| `blocks_planner` | `true` | Counts as busy when the planner looks for free slots. |

A hidden calendar can still block the planner. That way personal appointments prevent
double-booking without cluttering a work view. Calendar and the planner read all enabled
calendars across Contexts and dim other workspaces' events.

```toml
[integrations.google.accounts.work]
default_workspace = "acme"
target_calendar = "muster"     # muster (default) | primary | <calendar id>
transparency = "opaque"        # time blocks show as Busy (default) | "transparent"
visibility = "default"         # "default" | "private"
done_prefix = true             # completed blocks become "✓ <title>"
include_description = false    # push task notes as the event description

[integrations.google.accounts.work.workspace_calendars]
client-a = "primary"           # per-workspace target override

[integrations.google.accounts.work.calendars."team@group.calendar.google.com"]
enabled = true                 # opt in
visible = false                # keep it off the timeline...
blocks_planner = true          # ...but never plan over it

[integrations.google.accounts.work.calendars.primary]
blocks_planner = false         # `primary` and `muster` work as aliases
```

**Workspace binding.** An account binds to its `default_workspace`. Child workspaces inherit
their parent's account and target calendar unless `workspace_calendars` names them. Time blocks
in a workspace with no linked account stay local-only in SQLite. Settings → Sync lists every
mirrored calendar with its flags. `muster sync --status` does too, and `--json` adds them under
`calendars`.

## 4. Pulling

- Each enabled calendar is pulled incrementally with Google's `syncToken`. The first pull (and
  every full reconcile) reads the window from 30 days back to 180 days ahead.
- `410 Gone` (an expired token) clears that calendar's events and resyncs it from the window.
- Cadences (configurable): every **2 min** while the TUI holds the scheduler, every **10 min**
  under `muster daemon`, and a **24 h** full reconcile that also slides the window forward.
  `R` and `muster sync` pull at once.

```toml
[integrations.google]
tui_sync_minutes = 2
sync_minutes = 10
full_reconcile_hours = 24
```

Other people's invites are read-only. Edits and deletes of events you do not organise (and of any
event on a read-only calendar) are refused with a message. Moving or deleting your own events
pushes a `PATCH` / `DELETE` with `If-Match`. New events created with `a` in a bound workspace go
to its writable target calendar.

## 5. Time blocks (0..1 per task)

Creating, moving or resizing a task time block (for example with `m` + `hjkl`, `+` / `-`, or by
accepting a planner proposal) queues **one** push per task. Further changes within the 2 s
debounce (`[sync] debounce_secs`) merge into it, so a burst of nudges becomes one request:

- the first push creates the event on the target calendar (`POST`);
- later pushes `PATCH` it with `If-Match: <etag>`.

The event is a single, non-recurring event. For a recurring task only the current open instance
is pushed; Muster never sends an `RRULE`. Its payload:

- `summary` = the task title;
- empty `description`;
- `reminders.useDefault = false`, so Google does not notify you a second time;
- `extendedProperties.private` = `muster_task_id` and `muster_workspace`;
- the configured `transparency` and `visibility`.

**Field authority.** Time and deletion sync both ways. The title only goes Muster → Google, so
renaming the event in Google does not rename the task.

| Local change | Google |
|--------------|--------|
| `done` | Event kept as history with the `✓ ` prefix |
| Reopen | Prefix removed |
| Unschedule, or move to Trash | Event deleted |
| Restore from Trash while scheduled | Event created again |
| `cancelled` | Future event (ends after now) deleted; a past block stays as history |
| Move to a workspace on another account | Future block deleted on the old account and created on the new one; past blocks stay |

| Remote change | Muster |
|---------------|--------|
| Event moved or resized | Task block moves with it |
| Event deleted | Task unscheduled (it is never deleted or cancelled) |
| Event renamed | Ignored |

**Conflicts.** A `412 Precondition Failed` on push pauses that item in the outbox, and so does a
pull that sees a newer `etag` while a local push is still pending. Settings → Sync then shows a
conflict row:

- `1` **Keep Local** pushes again without `If-Match`, which overrides Google.
- `2` **Keep Remote** drops the local push. The calendar is re-read and Google's time is applied.

## 6. ICS subscriptions (read-only)

```toml
[integrations.ics.accounts.holidays]
url = "https://example.com/holidays.ics"   # http(s):// or webcal://
label = "Public holidays"
default_workspace = "personal"
poll_minutes = 60        # default 60
visible = true
blocks_planner = false   # default true
```

Each subscription:

- is fetched with a conditional GET on its own cadence (`If-None-Match`; `304` keeps the events);
- is parsed for VEVENT `UID`, `DTSTART`, `DTEND` / `DURATION`, `SUMMARY`, `LOCATION`, `STATUS`,
  `TRANSP`, `RRULE`, `EXDATE` and `RECURRENCE-ID`, with `TZID` time zones;
- is expanded over the same −30 d / +180 d window.

All-day events (`VALUE=DATE` here, `start.date` from Google) are date-only. They are stored at UTC
midnight and shown on their own civil day in every time zone: in the Calendar, Today, the Home
agenda, the proposal view, `muster cal` and `muster today`, with the same rule the planner uses.

Recurrences go through Muster's date-level RRULE adapter. A sub-day rule (`FREQ=HOURLY`, `BYHOUR`)
keeps only its first instance. A UTC-form `EXDATE` or `RECURRENCE-ID` names the occurrence on its
civil day in the series' `DTSTART` zone. An event with a malformed or out-of-range `DTSTART`,
`DTEND` or `DURATION` (a span over 3,660 days, a year outside 1000–9000) is skipped and logged;
the rest of the feed still syncs. An unterminated nested component (`BEGIN:VALARM` without
`END:VALARM`) ends at `END:VEVENT`. ICS events are read-only, and no credential is needed. A private
ICS link contains a secret: Muster never prints the URL in errors or `--json` output, but it does
sit in `config.toml`, so keep that file private.

`.ics` file import / export and CalDAV are not part of v1.

## Development builds

With the `dev-fixtures` feature (never in release builds):

- the account keys `base_url`, `auth_url` and `token_url` point the provider at a local fixture
  server. Release builds ignore them and always talk to Google;
- `MUSTER_BROWSER_OPENER=fetch` replaces the browser with a fake that follows the consent redirect
  to the loopback listener. `print` (the default in these builds) only prints the URL, and
  `system` uses macOS `open`.
