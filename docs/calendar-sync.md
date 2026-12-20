# Google Calendar sync, time blocks and ICS subscriptions

Muster syncs Google Calendar both ways (SPEC §8.2). Events from your calendars appear on Today
and Calendar and keep the planner from double-booking you. Task time blocks you create, move or
resize in Muster appear as single events on a `Muster` calendar in your Google account. Read-only
ICS subscriptions (holidays, team calendars) appear next to them.

Everything here runs through the shared sync engine (see [`sync.md`](sync.md)): the outbox,
retry rules, conflicts, Settings → Sync and `muster sync --status`.

## 1. Create your own OAuth client (one time, ~5 minutes)

Muster ships no Google client id. You create your own **Desktop app** OAuth client in Google
Cloud, download its JSON file, and give that file to `muster auth google` once. Nothing is
published and nobody else can use your client.

### Recommended: Personal mode

Google's **Personal** audience lets only the Google account that created the client sign in.
It needs no app verification, shows no "unverified app" warning, and its refresh tokens do not
expire after 7 days.

1. Sign in to <https://console.cloud.google.com> as the Google account you want to sync.
2. Open <https://console.cloud.google.com/auth/overview/personal>. Follow the steps to create
   an OAuth client and choose the application type **Desktop app**. Google creates (or reuses)
   a project for it.
3. Download the client JSON (`client_secret_<…>.json`) at once: Google shows the client
   secret only when the client is created.
4. In the same project, open **APIs & Services → Library**, search for **Google Calendar API**
   and click **Enable**.

A second Google account needs its own client: sign out, sign in as that account and repeat
the steps. Personal mode cannot be shared between accounts (the other account gets
`client_user_mismatch`).

### Fallback: a regular project

Use this when Personal mode is not offered, for example when a Google Workspace admin
blocks it.

1. Create a project at <https://console.cloud.google.com/projectcreate>.
2. Enable the **Google Calendar API** (APIs & Services → Library).
3. Open **Google Auth Platform** (APIs & Services → OAuth consent screen) and set up the app:
   - **Internal** audience if your account belongs to a Google Workspace organisation. Only
     members of that organisation can sign in, and tokens do not expire.
   - Otherwise **External**, publishing status **Testing**, and add your own address under
     **Test users**. Google expires Testing-mode refresh tokens after 7 days, so you then run
     `muster auth google <account>` again every week.
4. Under **Data access**, add the scopes `…/auth/calendar.events`,
   `…/auth/calendar.calendarlist.readonly` and `…/auth/calendar.app.created`. Muster asks for
   these three scopes when you sign in.
5. Under **Clients**, create a client of type **Desktop app** and download its JSON.

You do not need to enter a redirect URI: Desktop app clients accept the loopback address
(`http://127.0.0.1:<port>`) that Muster listens on.

## 2. Configure and sign in

```toml
# config.toml
[integrations.google.accounts.work]
default_workspace = "acme"     # the workspace this account binds to (default: personal)
```

```sh
muster auth google work --client-json ~/Downloads/client_secret_example.json
muster sync google/work      # first pull: creates the `Muster` calendar and lists your calendars
```

Run the sign-in on the Mac itself: it opens your default browser and waits up to 5 minutes for
Google to redirect back to Muster. It does not print the URL, so it cannot run over SSH. After
the sign-in Muster keeps a copy of the client id and secret in the Keychain, so you can delete
the downloaded JSON file, unless the account table sets `client_json`. A later
`muster auth google` reads that path before the Keychain copy and fails when the file is gone,
so keep the file or remove the `client_json` key first.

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

The flags are set in `config.toml` only (example below). Settings → Sync and
`muster sync --status` show them read-only. `muster sync` uses a changed flag at once; a running
TUI or `muster daemon` uses it after a restart.

A calendar that two signed-in accounts can both see (a shared team calendar, or one account's
primary calendar shared with the other) is mirrored once per account, but Today, Calendar,
`muster today`, `muster cal` and search show each of its events once. A visible copy wins over
a hidden one.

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
in a workspace with no linked account stay local-only in SQLite. A workspace binds to one
account only: when two Google accounts name the same workspace (as `default_workspace`, or
both without one, which means `personal`, or in `workspace_calendars`), the account that synced
first keeps it, and `muster doctor` and `muster sync` warn about it. A workspace named in
`config.toml` must exist in Muster (create it in Settings or with `muster init`); an unknown
slug falls back to `personal`, with the same warning. Settings → Sync lists every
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
event on a read-only calendar) are refused with a message. When such an event (or an ICS event) is selected,
the Calendar footer shows `read-only` in place of the `m move` and `+/- resize` hints, and `m`,
`+` and `-` show `Read-only: this event cannot be moved or resized` without entering Move mode.
Moving or deleting your own events
pushes a `PATCH` / `DELETE` with `If-Match`. New events created with `a` in a bound workspace go
to its writable target calendar. There is no per-event calendar picker in v1: to send a
workspace's new events and time blocks to another calendar of the same account, set
`target_calendar`, or name the workspace in `workspace_calendars`.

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
| Event deleted | Task unscheduled (it is never deleted or cancelled). This includes an event that a full listing (after `410 Gone`, or the daily reconcile) no longer returns, inside the listed window. With a local change still waiting to push, it is a conflict instead (below) |
| Event renamed | Ignored |

**Conflicts.** A `412 Precondition Failed` on push pauses that item in the outbox, and so does a
pull that sees a newer `etag` while a local push is still pending. Settings → Sync then shows a
conflict row:

- `1` **Keep Local** pushes again without `If-Match`, which overrides Google. If the event was
  deleted in Google, it is created again at the local time.
- `2` **Keep Remote** drops the local push. The calendar is re-read and Google's time is applied;
  for an event deleted in Google, the task is unscheduled.

Keep Remote applies Google's time only. The task keeps its own title, and Google keeps the old
one until the next local change to the block.

**Undo and redo.** Undoing (or redoing) a block change that was already pushed queues the push
again at once, so the event follows on the next outbox tick, without waiting for a pull.

**Blocks Muster has not pushed yet.** Every pull (the first sync, `muster sync --full`, and the
regular pulls) also looks for future time blocks in the account's workspaces that have no event
yet and no push waiting, and queues a push for each. Blocks you created before the account's
first sync are therefore sent on that sync. This also means that discarding (`d` in
Settings → Sync) a failed push for such a block does not stop it for good: the next pull queues
it again, as it does for an already linked block whose time differs from Google's. To stop a push
that keeps failing, fix its cause (the account's sign-in or the target calendar), or unschedule
the block.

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
shows only its `DTSTART` instance, when that falls inside the window. Expansion starts near the sync window, so a series that began
years ago costs no more than a new one, and every series of a busy feed is expanded in full.
`BYDAY` that mixes ordinal and plain days (`FREQ=MONTHLY;BYDAY=1MO,TU`: the first Monday and
every Tuesday) expands as RFC 5545 defines it, with `BYSETPOS` and `COUNT` applied to the whole
set. In a daily or weekly rule, where RFC 5545 does not allow ordinals, the ordinal is dropped
(`FREQ=WEEKLY;BYDAY=1MO,TU` means every Monday and Tuesday). A valid rule that never matches
(such as the 31st of February, April, June, September and November) shows only its `DTSTART`
instance, and only when that falls inside the sync window. It also costs the `rrule` library a
long scan (about 20 ms). After 10 such scans in one feed, the feed's later rules that could
also never match (any `BY*` part other than plain weekdays, such as `BYMONTHDAY`, `BYSETPOS` or
`BYDAY=-1FR`) are not expanded either: each shows only its `DTSTART` instance when that falls
inside the window, so such a series that began before the window does not appear at all. A
warning is logged. Simple rules (`FREQ`, `INTERVAL`, `COUNT`, `UNTIL`, `WKST`, plain
`BYDAY=MO,WE`) always expand. Only rules that produce no date at all count toward the limit;
a rule with no date in the window, or one ended by `COUNT` or `UNTIL`, does not. The limit
counts scans, not time, so the result does not depend on machine load. A UTC-form `EXDATE` or `RECURRENCE-ID` names the occurrence on its
civil day in the series' `DTSTART` zone. An event with a malformed or out-of-range `DTSTART`,
`DTEND` or `DURATION` (a span over 3,660 days, a year outside 1000–9000) is skipped and logged;
the rest of the feed still syncs. An unterminated nested component (`BEGIN:VALARM` without
`END:VALARM`) ends at `END:VEVENT`. ICS events are read-only, and no credential is needed. A private
ICS link contains a secret: Muster never prints the URL in errors or `--json` output, but it does
sit in `config.toml` in plain text. v1 has no Keychain option for it, so keep that file private:
`chmod 600 ~/.config/muster/config.toml`, and leave it out of dotfile repositories and backups
you share. Anyone who has the link can read the calendar; if it leaks, reset the private address
in the calendar provider and update `url`.

`.ics` file import / export and CalDAV are not part of v1.

## Development builds

With the `dev-fixtures` feature (never in release builds):

- the account keys `base_url`, `auth_url` and `token_url` point the provider at a local fixture
  server. Release builds ignore them and always talk to Google; `muster doctor` and
  `muster sync` warn when a release build finds them in a Google account;
- `MUSTER_BROWSER_OPENER=fetch` replaces the browser with a fake that follows the consent redirect
  to the loopback listener. `print` (the default in these builds) only prints the URL, and
  `system` uses macOS `open`.
