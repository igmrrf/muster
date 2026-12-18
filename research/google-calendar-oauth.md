# Google Calendar OAuth for a desktop/TUI app

Research for ticket `04-google-calendar-oauth`. Question: what does a personal desktop/TUI app (Muster, SPEC §8.2) need to use Google Calendar two-way, and what is the least-friction setup for a single user?

Sources were read on 2026-12-15. Every claim below cites the Google page that owns it.

## TL;DR

- Use the **Desktop app** OAuth client type with the **loopback redirect** (`http://127.0.0.1:{random port}`) and **PKCE S256**. This matches SPEC §8.2 as written. OOB copy/paste and custom URI schemes are no longer supported. [1]
- `calendar.events` is a **sensitive** scope (Google cites "reading events stored in Google Calendar" as its example of sensitive data). A public External app using it must pass sensitive-scope verification: homepage, privacy policy on a verified domain, demo video, justification, up to ~10 days. [2][3]
- External + **Testing** status: max **100 test users**, and their grants (including refresh tokens) **expire 7 days** after consent. Not usable for a daily-driver app. [4][5]
- **Internal** user type needs the Cloud project to belong to a Google Cloud Organization; only org members can authorize. No verification, no unverified screen, no user cap. [4][6]
- Google now offers a **Personal** user type: only the creating Google Account can authorize, no verification, no user cap, no 7-day expiry, no unverified-app screen. This is the least-friction option for a single user. [4][7]
- So each user should **bring their own OAuth client ID** (created in Personal mode). Shipping one shared client ID would force External + production + sensitive-scope verification.
- Incremental sync: store `nextSyncToken` per calendar; on `410 Gone`, clear local state for that calendar and do a full sync. `syncToken` **cannot be combined with `timeMin`/`timeMax`** or `privateExtendedProperty`. [8][9]
- `extendedProperties.private.muster_task_id` works: keys ≤44 chars, values ≤1024 chars, ≤300 properties / 32 kB per event. [10]
- Quota: **10,000 requests/min per project** and **600 requests/min per user per project**; no daily limit is listed. Exceeding it gives `403` or `429` `usageLimits`; use truncated exponential backoff. [11]

## 1. Installed-app OAuth: loopback + PKCE

From "OAuth 2.0 for Mobile & Desktop Apps" [1]:

- Loopback IP is the recommended redirect for macOS, Linux and Windows desktop apps. The redirect URI is `http://127.0.0.1:port` or `http://[::1]:port`. The app starts an HTTP listener on a random free port. `localhost` also works, but the page warns it may conflict with client firewalls.
- "Always use PKCE (Proof Key for Code Exchange) when requesting authorization codes." S256 is recommended: the challenge is the Base64URL (no padding) SHA-256 of the verifier.
- "Desktop apps are public clients and cannot keep secrets confidential." `client_secret` is optional in the token exchange and refresh requests. The Desktop client still has a secret, but it is not a security boundary.
- Manual copy/paste (OOB) "is no longer supported". Custom URI schemes "are no longer supported due to the risk of app impersonation". Loopback is deprecated only for Android, iOS and Chrome app client types, not Desktop.
- "Refresh tokens are always returned for installed applications."
- Revoke with `POST https://oauth2.googleapis.com/revoke`. Revoking an access token also revokes its refresh token. Revocation removes all scopes granted to the project.

Refresh tokens stop working when [5]:

- the user revokes access;
- the token is unused for **six months**;
- the account exceeds the **100 live refresh tokens per Google Account per client ID** (the oldest is silently invalidated);
- the user granted time-based access and it ended;
- a Workspace admin restricts the service (`admin_policy_enforced`) or a GCP session-control length elapses (`invalid_grant`);
- the project is External + **Testing** and the grant is older than **7 days** (unless only `openid`/email/profile scopes were requested).

Implication for Muster: on `invalid_grant` during refresh, drop the stored token and rerun the browser flow. Do not create a new refresh token on every launch, or the 100-per-client cap will evict older ones (for example on a second machine).

## 2. Scopes

Calendar API scopes (all prefixed `https://www.googleapis.com/auth/`) [12]. Selected rows:

| Scope | Grants |
|---|---|
| `calendar` | Full access to all calendars, including sharing and delete |
| `calendar.events` | View and edit events on all your calendars |
| `calendar.events.owned` | Events on calendars you own only |
| `calendar.app.created` | Create secondary calendars, and manage events on them |
| `calendar.calendarlist.readonly` | See the list of calendars you're subscribed to |
| `calendar.readonly` | See and download any calendar you can access |

Which method needs which scope (from the method reference pages):

- `events.list` accepts `calendar.events`, `calendar.app.created`, `calendar.events.owned`, `calendar.readonly` and others. [9]
- `events.patch` accepts `calendar`, `calendar.events`, `calendar.app.created` or `calendar.events.owned`. [13]
- `calendars.insert` (create the `Muster` secondary calendar) accepts **only** `calendar`, `calendar.app.created` or `calendar.calendars`. **`calendar.events` cannot create the calendar.** [14]
- `calendarList.list` accepts `calendar.readonly`, `calendar`, `calendar.calendarlist` or `calendar.calendarlist.readonly`. [15]

**Gap in SPEC §8.2:** the spec lists `calendar.events` + `calendar.readonly`. That set cannot create the default `Muster` secondary calendar. `calendar.readonly` is also broader than needed just to list calendars. Minimum set for the spec's features:

- `calendar.events`: read all calendars, create meetings on any writable calendar.
- `calendar.calendarlist.readonly`: list calendars. Replaces `calendar.readonly`.
- `calendar.app.created`: create the `Muster` calendar and manage its events.

### Sensitivity and verification

- "Sensitive scopes require review by Google before any Google Account can grant access." The page gives "reading events stored in Google Calendar" as an example of sensitive access. [2]
- Sensitive-scope verification needs: a public homepage, a privacy policy on the same domain, domain ownership verified in Search Console, an unlisted YouTube demo video of the consent flow, and a per-scope justification explaining why a narrower scope won't do. It "can take up to 10 days". [2][3]
- Calendar scopes are not in the restricted tier, which adds an annual third-party security assessment (Gmail and Drive scopes are). [3]
- Verification is not needed for: personal use ("you are the only user of your app or ... a few users, all of whom are known personally to you"), internal use within a Workspace/Cloud Identity org, development/testing/staging, or apps an admin has marked trusted. [2][6]

## 3. Consent-screen user types and publishing status

From "Manage App Audience" [4]:

| User type | Who can authorize | Verification | User cap | 7-day token expiry | Unverified-app screen |
|---|---|---|---|---|---|
| External, Testing | Up to **100 listed test users** | Not required | 100 | **Yes** | Yes |
| External, In production | Any Google Account | Required for sensitive scopes | 100 until verified [6] | No | Until verified |
| Internal | Members of the project's Cloud Organization | Not required [6] | None | No | No |
| **Personal** | **Only the Google Account that created the app** | **Not required** | **None** | **No** | **No** |

Notes:

- Internal "requires a project associated with a Google Cloud Organization". A Workspace account normally has an Organization. A consumer `@gmail.com` account does not, so Internal is impossible for it. Outside users get `org_internal`. [4]
- Personal is "a one-time selection when configuring a new application". It cannot later switch to External/Internal, and other accounts get `client_user_mismatch`. Publishing status does not apply. [4]
- If the creator's account is in a Workspace org, "restricted Google Workspace services" may still need admin configuration. Admins can also allow-list only trusted OAuth client IDs, or block apps, which invalidates their refresh tokens. [4][16]
- Personal-mode onboarding lives at `https://console.cloud.google.com/auth/overview/personal`. It creates (or reuses) a project named `personal-mode-app` and issues a client of the chosen type, including **Desktop app**. The client secret is shown only once at creation; download the JSON. [7]

## 4. Bring-your-own client ID vs a shipped client ID

**Shipped client ID** (one client embedded in the Muster binary/repo):

- needs External + In production + sensitive-scope verification (homepage, privacy policy, verified domain, demo video, re-verification when scopes change);
- or Testing mode: hand-maintained test-user list of ≤100 and a forced re-login every 7 days.

**Bring your own client ID** (each user creates a Desktop client in their own Google Cloud project):

- With **Personal** user type there is no verification, no cap, no 7-day expiry, and no warning screen.
- Cost: a one-time ~5-minute Cloud Console setup per user. Muster should import the downloaded `client_secret_*.json` (e.g. `mr auth google --client-json PATH`) and store client ID and secret in the keyring with the tokens.

The Calendar API must also be enabled in the project. That is a standard step and was not re-checked here.

For Muster's single-user, personal-tool scope, BYO client is the right default. A shipped, verified client ID is only worth it if Muster gets a public user base.

**Multiple Google accounts (SPEC: one per workspace):** a Personal-mode client authorizes **only its creating account**. Each additional Google account needs its own Personal-mode client, created while signed in as that account. If that account is a Workspace account, Internal under that org's Cloud Organization is the alternative. Muster's config should allow one client per linked account.

## 5. Incremental sync

From the sync guide [8] and `events.list` [9]:

1. **Full sync:** call `events.list` with `timeMin`/`timeMax` (SPEC window −30 d / +180 d), paging with `pageToken`. `nextSyncToken` appears only on the last page. Store it per calendar.
2. **Incremental sync:** call `events.list?syncToken=…`, keeping the other parameters the same as the initial request. If a page returns `nextPageToken`, repeat the same query plus `pageToken` until a page returns `nextSyncToken`.
3. Incremental results "always contain deleted entries" (status `cancelled`). Apply them as deletes.
4. These cannot be combined with `syncToken`: `iCalUID`, `orderBy`, `privateExtendedProperty`, `q`, `sharedExtendedProperty`, `timeMin`, `timeMax`, `updatedMin`. Disallowed combinations return `400`. [8][9]
5. **410 Gone:** the token expired or was invalidated (e.g. ACL change). "The client should clear its storage" for that calendar and run a full sync without a token. [8][9]

**Implication for SPEC §8.2:** the −30/+180 day window bounds only the full sync. Incremental results include changes outside the window, so the client must filter them locally. The window does not slide by itself: events that age into the +180 d horizon arrive only if they change. A periodic full resync (or a separate windowed fetch) is needed to pull in far-future events as the window advances. This is an inference from the parameter restrictions, not stated by Google.

- `maxResults` defaults to 250 and maxes at 2500. [9]
- `calendarList.list` also supports `syncToken` with the same 410 semantics. [15]

## 6. Writes, conflicts, task links

- **Task link:** set `extendedProperties.private.muster_task_id`. Private properties live on one attendee's copy of the event, keyed by `calendarId`+`eventId`, and other attendees do not see them. Shared properties are visible to and editable by all attendees. Limits: key ≤44 chars (longer keys are silently dropped), value ≤1024 chars (silently truncated), ≤300 properties and ≤32 kB per event. [10]
- **Lookup:** `events.list?privateExtendedProperty=muster_task_id%3D<id>` finds an event by task. This filter is not allowed together with `syncToken`. [9][10]
- **Conflict detection:** send `If-Match: <etag>` on PATCH. The server returns `412 Precondition Failed` if the event changed. This backs SPEC's etag plan. [17]

## 7. Quotas

From the Calendar API quota page [11]:

- **10,000 requests/min per project**; **600 requests/min per user per project**; no daily cap listed.
- Over-quota responses: `403 usageLimits` or `429 usageLimits`. Use truncated exponential backoff: `min(2^n + rand(0..1000 ms), 32–64 s)`.
- Separate "operational limits" (e.g. rapid writes to one calendar) "might be triggered at any time". No numbers are published on that page.

The SPEC polling plan (every 2 min in the TUI, every 10 min in the daemon, one incremental `events.list` per calendar) is a few requests per minute. That is far below 600/min/user.

## 8. Recommended least-friction setup (single user)

1. Sign in to Google Cloud Console as the Google account whose calendar Muster will sync.
2. Open `https://console.cloud.google.com/auth/overview/personal` and create a **Desktop app** client in **Personal** mode. Download the JSON immediately, because the secret is shown once. [7]
3. Enable the Google Calendar API in that project.
4. Run `mr auth google --client-json <file>`. Muster stores client ID and secret plus tokens in the Keychain, runs loopback + PKCE S256 on `127.0.0.1:{random}`, and requests `calendar.events`, `calendar.calendarlist.readonly` and `calendar.app.created`.
5. Result: no verification, no unverified-app warning, no 100-user cap, no 7-day re-login. The refresh token lasts until revoked or unused for 6 months.
6. For a second Google account, repeat step 2 signed in as that account. A Workspace account can alternatively use an Internal client in its org, if the admin allows it.
7. Fallback if Personal mode is unavailable (e.g. blocked by a Workspace policy): use Internal for a Workspace account, or External + Testing with yourself as test user. External + Testing means re-authorizing every 7 days.

Do not ship a shared client ID in v1.

## Unverified / open points

- No Google page found gives a scope-by-scope sensitivity table. `calendar.events` is called sensitive here because Google's own sensitive-scope page uses Calendar event reading as its example. The tier of `calendar.app.created` and `calendar.calendarlist.readonly` was **not confirmed**; the Cloud Console scope picker shows it.
- Personal mode is new. Its eligibility for Workspace-managed accounts, and whether org policies can disable it, are not stated beyond the "restricted Google Workspace services" caveat. The Google pages do not say whether Personal mode allows every scope.
- The help-center pages carry no "last updated" date.
- Rate limits for "operational limits" (calendar/event creation bursts) are not published on the quota page.
- The need for a periodic full resync to slide the window forward is inferred, not documented.

## Sources

1. OAuth 2.0 for Mobile & Desktop Apps: https://developers.google.com/identity/protocols/oauth2/native-app
2. Sensitive scope verification: https://developers.google.com/identity/protocols/oauth2/production-readiness/sensitive-scope-verification
3. Verification requirements: https://support.google.com/cloud/answer/13464321
4. Manage App Audience: https://support.google.com/cloud/answer/15549945
5. Using OAuth 2.0 to Access Google APIs (Refresh token expiration): https://developers.google.com/identity/protocols/oauth2
6. When is verification not needed: https://support.google.com/cloud/answer/13464323
7. OAuth quick setup, Personal mode onboarding: https://support.google.com/cloud/answer/15544987#personal-mode-onboarding
8. Calendar API, Synchronize resources efficiently: https://developers.google.com/workspace/calendar/api/guides/sync
9. Events: list: https://developers.google.com/workspace/calendar/api/v3/reference/events/list
10. Extended properties: https://developers.google.com/workspace/calendar/api/guides/extended-properties
11. Calendar API quotas: https://developers.google.com/workspace/calendar/api/guides/quota
12. Calendar API scopes: https://developers.google.com/workspace/calendar/api/auth
13. Events: patch: https://developers.google.com/workspace/calendar/api/v3/reference/events/patch
14. Calendars: insert: https://developers.google.com/workspace/calendar/api/v3/reference/calendars/insert
15. CalendarList: list: https://developers.google.com/workspace/calendar/api/v3/reference/calendarList/list
16. Additional considerations for Google Workspace: https://developers.google.com/identity/protocols/oauth2/production-readiness/google-workspace
17. Version resources (ETags): https://developers.google.com/workspace/calendar/api/guides/version-resources
