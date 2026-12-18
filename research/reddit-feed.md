# Reddit feed feasibility

Research for ticket 07 ("Reddit feed feasibility") against SPEC §7.4.
Researched 2026-12-15.

## Recommendation

**Drop Reddit as a v1 source.** Do not build an OAuth setup flow for it.

- Unauthenticated `.json` is blocked and `.rss` is retired or throttled to
  nothing (direct test, below).
- New Data API access requests closed on 2026-10-31. Public API access for
  all remaining apps is scheduled to close in March 2027. Removal of
  unregistered apps starts 2027-01-12. Muster cannot obtain new credentials,
  and any credentials would stop working shortly after v1 ships.
- Reddit's stated replacement is the Developer Platform (Devvit). Devvit apps
  run inside Reddit, not as an off-platform terminal client.

Keep the `feed` source trait generic, so a user can still add any RSS/Atom
URL that a third-party bridge produces. Do not ship or document a
Reddit-specific bridge. Revisit only if Reddit publishes a new path for
personal off-platform readers.

Spec follow-ups (for the spec owner, not made here): remove the Reddit row
from §7.4, Reddit from the `feed` widget list (§7.2, line 418), "Reddit" from
the `c` comments key (§7.3, line 441) and from phase 2 (line 729), and the Reddit
OAuth quota item from §17 (line 757).

## Source quality

Reddit's own pages could not be read in this session:

- `support.reddithelp.com` (Data API Wiki, Responsible Builder Policy)
  returned HTTP 403 to the fetch tool.
- `redditinc.com`, `www.reddit.com`, and `developers.reddit.com` are blocked
  for the fetch tool. Archive copies were also unavailable.

So the policy timeline below comes from **secondary reports** that link to
the primary Reddit posts. They agree with each other on dates. The direct
`curl` tests and the archived OAuth2 wiki are first-hand.

## 1. Unauthenticated access (direct test, 2026-12-15)

Generic User-Agent `muster-research/0.1 (generic)`, one request each:

| Request | Result |
|---|---|
| `GET https://www.reddit.com/r/rust/hot.json` | `403`, `text/html` |
| `GET https://old.reddit.com/r/rust/top.json?t=day` | `302` to `/login/?reason=lor2&...` |
| `GET https://www.reddit.com/r/rust/top.rss?t=day` | `404`, `application/atom+xml`, empty body |
| `GET https://www.reddit.com/r/rust/top/.rss?t=day` | `404`, empty body, `x-ratelimit-remaining: 0.0` after 1 request |
| `GET https://www.reddit.com/r/rust/.rss` | `429`, `x-ratelimit-used: 1`, `x-ratelimit-remaining: 0.0` |
| `GET https://oauth.reddit.com/r/rust/top?t=day` (no token) | `403` |

Reading: `.json` is behind login. RSS returns 404 or 429 with a quota of
effectively one request. That matches the reported end of RSS support on
2026-11-13 (section 4). Neither path is usable for a polling widget.

Secondary reports say unauthenticated traffic was blocked outright in 2026
(earlier, since July 2023, the documented limit was 10 QPM)
([data365](https://data365.co/blog/reddit-api-limits),
[zernio](https://zernio.com/blog/reddit-api-documentation)).

## 2. App-only OAuth (archived primary doc)

Source: Reddit's OAuth2 wiki, archived on GitHub
(<https://github.com/reddit-archive/reddit/wiki/OAuth2>). The repo was
archived in 2017, but the flows are what `oauth.reddit.com` still used up
to the 2025 policy change.

- App types: **web app** (can keep a secret), **installed app** ("runs on
  devices you don't control"; no secret), **script** ("runs on hardware you
  control").
- Grants with no user context ("application-only OAuth"):
  - `client_credentials` for confidential clients (web, script).
  - `https://oauth.reddit.com/grants/installed_client` for installed apps,
    with a `device_id` of 20-30 ASCII characters
    (`DO_NOT_TRACK_THIS_DEVICE` allowed).
- Installed apps authenticate with HTTP Basic: client ID as username, empty
  password.
- App-only bearer tokens expire after 1 hour and never return a refresh
  token. Request a new one each hour.
- App-only tokens are documented as able to read public listings, such as
  `/r/{sub}/top`. So technically, a user-less token did work for public
  subreddits.

Required User-Agent format, from the archived API wiki
(<https://github.com/reddit-archive/reddit/wiki/API>):
`<platform>:<app ID>:<version string> (by /u/<reddit username>)`.

**Practical status:** every grant needs a registered client ID. Under the
current regime Muster cannot obtain a client ID (section 4). An open-source
build also cannot embed one: the installed-app ID would be shared by all
users and by the 100 QPM quota.

## 3. Free-tier rate limits

- Current: **100 queries per minute per OAuth client ID, averaged over 10
  minutes.** This comes from the Data API Wiki as quoted by secondary
  sources ([data365](https://data365.co/blog/reddit-api-limits),
  [zernio](https://zernio.com/blog/reddit-api-documentation)). It could not
  be confirmed first-hand (403).
- Headers: `X-Ratelimit-Used`, `X-Ratelimit-Remaining`, and
  `X-Ratelimit-Reset` (seconds). These are documented in the archived wiki
  and were observed on the 2026-12-15 responses.
- The archived 2015 wiki says 60 QPM. That figure is stale.

The quota is per client ID. With one ID shared by every install of an
open-source client, the limit applies to all users combined.

## 4. Registration and approval as of late 2026 (secondary)

| Date | Event | Primary post (as linked by reports) |
|---|---|---|
| 2025-11-11 | Responsible Builder Policy. Self-service app registration closed. New apps and tokens need manual approval. Rejections read "Submission is not in compliance with RBP and/or lacks necessary details". Personal scripts are reported as rarely approved. | r/redditdev `1oug31u`, help article `42728983564564` |
| 2026-07-20 | Data API Terms reportedly updated. Use or retention beyond the approved use case is forbidden. | redditinc.com/policies/data-api-terms |
| 2026-09-30 | "Moving Data API apps to the Developer Platform" announced. App owners were asked to register their apps. | r/redditdev `1wubcvf` |
| 2026-10-31 | New requests for public API access no longer accepted. | r/redditdev `1wubcvf` |
| 2026-11-13 | RSS feed support ends. Reddit calls feeds a "common surface for large-scale scraping and automated abuse". No replacement for following feeds outside communities you moderate. | r/modnews `1wubgvt` |
| 2026-11-30 / 12-31 | Migration bounty application and completion deadlines. | r/redditdev `1wubcvf` |
| 2027-01-12 | Removals begin for apps and users that have not registered or responded. | r/redditdev `1wubcvf` |
| 2027-03 | Public API access closes for remaining apps and users. | r/redditdev `1wubcvf` |

Sources for this table:
[WinBuzzer, 2026-10-01](https://winbuzzer.com/2026/10/01/reddit-to-end-feed-reader-updates-and-public-api-access-for-apps-a002-xcxwbn/),
[ChatterAPI status page](https://chatterapi.com/reddit-api-status),
[molehill.io, 2026-02-11](https://molehill.io/blog/reddit_killed_self-service_api_keys_your_options_for_automated_reddit_integration),
[CPO Magazine](https://www.cpomagazine.com/digital/reddits-2026-api-changes-what-enterprise-data-and-privacy-teams-need-to-know/).
Several of these sites sell Reddit-data alternatives. Their dates agree,
but treat their framing with care.

## 5. Terms affecting a personal or open-source terminal client

Paraphrased from secondary summaries. The terms text itself was not readable.

- Commercial use needs a written agreement. Muster as a free personal tool
  would be non-commercial, but non-commercial off-platform clients now have
  no access path. The only non-commercial program named is Reddit for
  Researchers, which is academic-only and serves BigQuery data delayed by 6
  months.
- The Data API Terms require deleting user content that was removed on
  Reddit. Applicants are told to show a 48-hour deletion policy. Muster's
  30-day SQLite retention and "saved items kept forever" (§7.3) would
  conflict with this for Reddit items.
- Use or retention outside the approved use case is reportedly forbidden
  (2026-07-20 update). Model training needs explicit consent. Neither
  affects Muster's design.
- User-Agent must be honest and identify the app. The archived wiki says
  "NEVER lie about your user-agent." A spoofed browser UA would breach the
  terms.

## 6. Fallbacks considered

| Option | Verdict |
|---|---|
| Unauthenticated `.json` / `.rss` | Dead (section 1). |
| App-only OAuth with Muster's own client ID | Cannot be obtained after 2026-10-31. Even a grandfathered ID would be removed by 2027-03. |
| Bring your own client ID (user pastes credentials) | Same closure applies. Few users hold pre-2025 credentials. Not worth a setup flow. |
| Devvit / Developer Platform | Runs inside Reddit, with outbound requests limited to approved domains. Not a data source for an off-platform TUI. |
| Third-party front-ends or bridges (Redlib-style instances, RSS bridges) | They depend on the same closed access. They are unstable and of unclear terms status. Do not ship or recommend them. A user can still add any feed URL through the generic RSS/Atom source. |
| Paid data vendors | Out of scope for a personal tool. |
| Cover the same ground with other sources | HN, Lobsters, dev.to, and the This Week in Rust RSS already in §7.4 give most of the value of r/rust and r/programming. |

## Could not verify first-hand

- The current Data API Wiki text (100 QPM, 10-minute window) and the
  Responsible Builder Policy text (403).
- The exact wording of the 2026-09-30 r/redditdev post and the 2026-11-13
  r/modnews post. Dates come from consistent secondary reports.
- Whether app-only tokens from grandfathered apps still work today.
  Testing that needs a Reddit app, which was out of scope.
- Whether the `.rss` 404 is permanent retirement or only throttling. The
  pattern (404 plus a zero remaining quota) fits retirement.
