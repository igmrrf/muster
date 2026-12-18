# Feeds

Muster collects headlines from public, unauthenticated sources into one local cache (SQLite) and
shows them in a merged, ranked list. `feeds.toml` (`$XDG_CONFIG_HOME/muster/feeds.toml`) is the
source of truth for which feeds you follow, your interests, and your mute rules.

Reading the cache never touches the network. Only `muster feed refresh` (and, in later releases, the
TUI and the background daemon) fetches.

## Quick start

```sh
muster feed refresh          # fetch every enabled source
muster feed                  # merged list, ranked
muster feed hn               # one source, newest first
muster feed --json | jq '.[0]'
```

The first `feed` command copies `feeds.toml` into SQLite automatically. After you edit the file,
run `muster feed sync-config`.

## Sources

| `feeds.toml` | Source key | What it fetches |
|---|---|---|
| `aggregators = ["hn:top"]` (also `hn:show`, `hn:ask`, `hn:new`) | `hn:top` | Hacker News front page through the Algolia API, in one request |
| `"lobsters:hottest"` (also `lobsters:newest`, `lobsters:tag/rust`) | `lobsters:hottest` | Lobsters JSON |
| `"devto:top"` (also `devto:latest`, `devto:tag/rust`) | `devto:top` | dev.to articles API |
| `[github_trending]` `since = "daily" \| "weekly" \| "monthly"`, `languages = []` | `github_trending:daily`, `github_trending:rust:daily` | The GitHub Trending page |
| `[[oss_news]]`, `[[custom]]` (`name`, `url`, `enabled`, `refresh_minutes`) | `rss:<url>` | Any RSS, Atom or JSON Feed |
| `releases = ["owner/repo"]` | `releases:owner/repo` | The repository's `releases.atom` |
| `arxiv_enabled = true`, `arxiv_categories = ["cs.AI"]` | `arxiv:cs.AI` | arXiv category RSS (off by default) |

A `[[custom]]` or `[[oss_news]]` entry without `enabled` is enabled.

GitHub Trending has no official API, so Muster scrapes the page. If the page cannot be fetched or
its markup has changed, Muster falls back to the GitHub Search API: repositories created in the
window, sorted by stars. That is "new and starred", not true trending, and the refresh output says
when the fallback was used.

In filters (`muster feed <source>`, `feed refresh <source>`, source mutes), a source can be named by:

- its exact key (`hn:top`)
- its provider (`hn`, `lobsters`, `devto`, `github_trending`, `rss`, `releases`, `arxiv`)
- its display name (`"Hacker News"`)

## Refreshing

`muster feed refresh [source] [--due]`:

- **Conditional GET.** Muster stores each source's `ETag` and `Last-Modified` headers and sends them
  back on the next request. A `304 Not Modified` response stores nothing new. It does count as
  seeing the feed's items again (see [Retention](#retention)).
- **Per-poll cap.** At most `refresh.max_items_per_poll` items (default 50) are stored per source on
  each refresh.
- **Retries.** Network errors, `429` and `5xx` responses are retried twice, after 0.5 s and then
  1 s. Other errors are not retried.
- **Per-host spacing.** Requests to the same host are at least 1 second apart. Different hosts are
  fetched in parallel.
- **Polling floor.** Hacker News, Lobsters and dev.to are polled at most every 5 minutes, even on a
  manual refresh. Lobsters asks clients to poll no more often than that. Requests use a generic
  User-Agent: `muster-feeds/<version> (terminal feed reader)`.
- **Failures stay with one source.** A failed source does not stop the others: Muster reports the
  error, keeps that source's cached items, and backs off. The backoff starts at 1 minute and doubles
  after each consecutive failure, up to 6 hours. A malformed feed or a changed page is reported as a
  parse error for that source.
- **`--due`** polls only the sources whose refresh interval has elapsed and whose backoff has
  expired (this is the scheduler mode). The intervals are:
  - `refresh.aggregator_minutes` (default 15, at least 5) for HN, Lobsters and dev.to
  - 60 minutes for daily GitHub Trending, 6 hours for weekly and monthly
  - `refresh.rss_minutes` (default 60) for RSS, releases and arXiv
  - a source's own `refresh_minutes`, when set, instead of the above

`muster feed refresh` exits `3` only when every polled source failed. When some sources succeed, it
exits `0` and lists the failures. `muster feed sources` shows each source's last error.

## Deduplication

The same link seen on several sources is stored once, with one row per source. Muster matches
links by a canonical URL:

- lowercase host, without `www.`
- `http` becomes `https`
- no `#fragment`, no trailing `/`, no default port
- tracking parameters removed: `utm_*`, `ref`, `source`, `fbclid`, `gclid`, `mc_cid`, `mc_eid`,
  `igshid`, `si`
- every other query parameter is kept (YouTube `?v=`, HN `?id=`)

Self-posts (Ask HN, Lobsters text posts) have no article link, so their discussion URL is the
canonical URL, and two self-posts never collide. A GitHub repository linked from HN, from Lobsters
and from GitHub Trending becomes one item. Titles are never compared.

A merged item shows combined badges, such as `HN 412 · Lobsters 45 · GH Trending 321`. Tags from
all sources are merged. Read and saved state is shared by every source of the item.

## Interests and ranking

`interests = ["ai", "tui"]` badges matching items (`★ ai` in the CLI) and moves them up the merged
list. Interests never hide anything.

An item matches an interest when:

- **The title contains it as a whole word, case-insensitive.** `ai` matches "On-device AI" but never
  "rails", "email", "main" or "daily". Terms that contain punctuation (`c++`, `c#`, `.net`,
  `node.js`) work, and `c` does not match "C++". A multi-word interest matches as a phrase.
- **One of the item's tags is exactly the interest**, case-insensitive.

The merged view sorts by **Ranked**, the sum of:

- a recency score that halves every 24 hours (1.0 when brand new)
- +0.35 when at least one interest matches
- +0.25 when two or more sources reported the item
- up to +0.05 for popularity, compared within each source

A single-source view sorts by **Newest**. `--sort ranked|newest` overrides either default.

## Muting

There are three rule types. Mutes never delete anything: when you remove a rule, the hidden items
come back, as long as they are still within retention. Saved items are never hidden.

| Kind | Matches |
|---|---|
| `source` | A source key, provider or name. Muting a source also pauses its polling. An item is hidden only when every source that reported it is muted. |
| `domain` | The host and every subdomain: `example.com` hides `blog.example.com`, but not `notexample.com`. |
| `keyword` | A whole word or phrase in the title or the tags. `crypto` does not hide "cryptography". |

You can add rules in `feeds.toml`:

```toml
[[mute]]
kind = "domain"
value = "example.com"
```

Then run `muster feed sync-config`. Or add them from the CLI (or the TUI, in a later release):

```sh
muster feed mute keyword crypto      # applies at once, in SQLite
muster feed unmute keyword crypto
muster feed export-config            # writes the current rules back to feeds.toml
```

`muster feed --all` lists muted items too, marked with the rule that hides them.

## Retention

Unsaved items are deleted once no source has reported them for `refresh.retention_days` (default
30 days). Muster prunes after every refresh except one where every polled source failed (for
example while offline): that refresh prunes nothing, so the cache stays intact. An item that is
still on a front page is kept, so an item you have read never comes back as unread. Saved items are
kept forever.

"Reported" includes `304 Not Modified`. A 304 means the feed still lists exactly what the last
successful (`200`) poll returned. So Muster moves the last-seen time of those items to the time of
the 304. A quiet blog or `releases.atom` that answers 304 for months keeps its items, and they keep
their read state. Items that had already dropped out of the feed before that last `200` are not
refreshed. They age out normally. A failed poll refreshes nothing.

## feeds.toml ↔ SQLite

- `muster feed sync-config` makes SQLite match `feeds.toml`: it adds, updates and removes sources
  and mute rules. A removed source that still has saved items is kept, disabled, so those items
  survive. Each feed URL may appear only once in the whole file. For example, a `[[custom]]` entry
  must not repeat the `releases.atom` URL of a watched release or an enabled arXiv category. URLs are
  compared in canonical form. A duplicate is reported as a `feeds.toml` error that names both
  entries (exit `1`), and SQLite is left unchanged.
- `muster feed export-config [--dry-run]` writes changes made in SQLite back into `feeds.toml`:
  - mute rules
  - enabled flags
  - aggregators and watched releases you disabled
  - RSS sources added outside the file

  The update is in place: your comments, ordering and formatting are kept. Muster writes a
  temporary file and renames it over the old one, after copying the old file to `feeds.toml.bak`.
  If nothing differs, the file is not touched. `--dry-run` prints the result instead of writing it.

## OPML

- `muster feed import <file.opml>` adds each new `<outline xmlUrl=...>` (nested folders included) to
  `[[custom]]` in `feeds.toml`, keeping your comments, then syncs. Feeds you already follow are
  skipped. That covers every URL the config already polls: `oss_news`, `custom`, watched releases,
  enabled arXiv categories and the aggregator endpoints. URLs are compared in canonical form. The new
  config is validated and synced to SQLite before `feeds.toml` is replaced, atomically and with a
  `feeds.toml.bak`. If validation or the sync fails, the file is not changed. A file that is not
  OPML, or that is malformed, exits `1` and changes nothing.
- `muster feed export [file]` writes every RSS, Atom and JSON feed in `feeds.toml` as OPML 2.0. That
  covers `oss_news`, `custom`, watched releases and enabled arXiv categories. Hacker News, Lobsters,
  dev.to and GitHub Trending are APIs, not feeds, so they are not exported. Importing the exported
  file into an empty config gives back the same feed URLs. Re-importing it into the config it came
  from changes nothing.

## Endpoint overrides

`[endpoints]` replaces the public API base URLs, for mirrors or for offline testing against a local
fixture server:

```toml
[endpoints]
hn_algolia = "http://127.0.0.1:8080"   # default https://hn.algolia.com
hn_firebase = "http://127.0.0.1:8080"  # default https://hacker-news.firebaseio.com
lobsters = "http://127.0.0.1:8080"     # default https://lobste.rs
devto = "http://127.0.0.1:8080"        # default https://dev.to
github_web = "http://127.0.0.1:8080"   # Trending and releases.atom; default https://github.com
github_api = "http://127.0.0.1:8080"   # Trending fallback; default https://api.github.com
arxiv = "http://127.0.0.1:8080"        # default https://rss.arxiv.org
```

The section is left out of the default file. After editing it, run `muster feed sync-config`.

## Library API (for the TUI and daemon)

`muster-feeds` exposes:

- **Fetching:**
  - `FeedEngine::fetch_sources` (async) and then `apply_fetches` (sync, run off the async thread)
  - `refresh_blocking` for synchronous callers
  - `skip_reason` and `interval_for` for scheduling
- **Reading:** `list_feed` / `build_views`, which return a `FeedItemView` with the item, its
  domain, matched interests, `muted_by`, rank and source badges.
- **Comments:** `HnClient::comment_tree` fetches a Hacker News comment thread from the Firebase API.
- **Configuration:** `sync_config`, `export_config`, `parse_opml`, `import_into_config`,
  `config_outlines` and `render_opml`.
- **Mutes:** `MuteRule` and `MuteSet`.

`muster-store` exposes `FeedsRepo` for sources, items, read and saved flags, mute rules and
pruning.
