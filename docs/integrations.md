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
