# Feeds

Muster collects headlines from public, unauthenticated sources into one local cache (SQLite) and
shows them in a merged, ranked list. `feeds.toml` (`$XDG_CONFIG_HOME/muster/feeds.toml`) is the
source of truth for which feeds you follow, your interests, and your mute rules.

Reading the cache never touches the network. `muster feed refresh` and the background scheduler
fetch. Only one process runs the scheduled refresh: `muster daemon` when it is running, otherwise the
TUI that holds the scheduler lease. That TUI does it in the background (first visit to Home or Feeds,
then a 5-minute due check while those screens are open), so the screen never waits. Other open TUIs
pick up new items when the database changes. With a daemon running, `r` / `R` ask the daemon to
refresh; without one, they refresh in the TUI. The daemon polls each source at twice its TUI interval
and never more often than `[refresh] daemon_floor_minutes` (default 30). See [daemon.md](daemon.md).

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

## Feeds reader (`6`)

Three panes: **sources** (All sources, Read later, then each `feeds.toml` source with the number of
rows it lists: muted items are not counted, saved ones are) → **items** → **preview**. Below 90 content columns the focused pane fills the screen under
a one-line strip naming the source. Keys: [`docs/keymaps.md`](keymaps.md#feeds-feeds).

- **Items** are deduplicated rows with combined source badges, interest badges and an unread dot.
  The merged view defaults to `Ranked`, one source and Read later to `Newest`; `t` toggles.
- **Preview.** Selecting an item shows its summary and link only. `enter` loads the article:
  Muster fetches the page once, keeps the main content (semantic `<article>` / `<main>`, else the
  block with the most paragraph text; navigation, sidebars, share and comment widgets dropped) and
  renders it as markdown: headings, lists, quotes, code blocks, bold / italic / code / links.
  Images show as `[image: alt]`, with the image itself drawn under the caption in terminals that
  support graphics (see [Inline images](#inline-images)). Nothing is ever prefetched in the
  background.
- **Readability cache.** The extracted article is stored in `feed_readability_cache`: reopening it
  costs no request. Unsaved items keep it `refresh.readability_cache_days` (default 7); saved items
  keep it forever, so read-later articles work offline. Expired rows are pruned after a successful
  refresh, and retention removes a pruned item's article with it.
- **Failures stay inline.** A non-HTML page (PDF, image), a 404, a timeout (15 s) or a page with no
  readable content shows a message plus the link in the preview pane (`o` opens it).
- **Comments (`c`).** Hacker News threads come from the Firebase item API (at most 200 comments,
  6 levels), Lobsters threads from `/s/<short_id>.json`. The thread renders as an indented tree.
  An item seen on both shows a picker. A failed thread load stays in the preview pane.
- **Read later (`s`).** Saved items are exempt from mutes and retention; they appear under Read
  later.
- **Task (`a`).** Creates `Read: <title>` tagged `#reading`, with the link as description and task
  link (`o` on the task opens it). `u` undoes it.
- **Mute (`m`).** A compact picker offers the item's source (the selected source in the reader),
  its domain, and an editable keyword (prefilled with the matched interest or first tag). `enter`
  mutes at once (hidden items disappear; saved items stay); then `y` writes the rule to
  `feeds.toml` through `export-config` (comments and layout kept, `.bak` backup) and `n` keeps it in
  SQLite only (`muster feed export-config` can save it later).
- **Opening links (`o`)** uses the platform launcher; `MUSTER_URL_OPENER` replaces it (for example
  `MUSTER_URL_OPENER=true` in tests and sandboxes).

### Inline images

Article images are drawn inline (via `ratatui-image`) when the terminal speaks a graphics protocol:
Kitty (Kitty, Ghostty), Sixel (for example foot, or xterm with Sixel enabled) or iTerm2 (iTerm2,
WezTerm).
Everywhere else the clean `[image: alt]` caption stays, so the article reads the same.

- **Detection** runs once at startup, right after the TUI switches to its own (alternate) screen:
  one capability query (Kitty graphics, device attributes, cell size), finished by a status report
  that every terminal answers, with a 300 ms ceiling if nothing replies. The screen is cleared
  before the first paint, so a terminal that prints the query instead of answering it leaves no
  text in your shell. It is skipped, and text is used, inside tmux or GNU screen (passthrough is
  unreliable and probing would change tmux options), in Terminal.app (no graphics protocol), when
  stdin or stdout is not a terminal, and with `TERM=dumb`. The halfblock fallback is never used for articles.
- **Terminal safety.** The query runs in raw mode entered the same way as the TUI's, so quitting
  restores the exact terminal settings you launched with, even when the terminal never answers.
  A reply that arrives after the 300 ms ceiling (slow SSH link, slow terminal) is dropped from the
  key stream for the first minute instead of being read as keystrokes, also when a slow link splits
  it right after its ESC byte. A real `alt-_` or `esc` key press in that minute is only delayed by a
  tenth of a second. Set `[ui] images = false` to skip the query entirely.
- **Known limitation: keys typed during the query.** While the query waits for the terminal (at
  most 300 ms right after launch), `ratatui-image` reads stdin itself, so a key pressed in that
  window is dropped (press it again). The terminal settings are not affected. Forwarding those
  bytes would need our own probe and key decoder, since crossterm cannot accept injected input
  (`ratatui-image` does expose its reply parser, so reading stdin ourselves is possible, but the
  non-reply bytes could not be handed back to crossterm as key events). `[ui] images = false`
  avoids the window.
- **Loading** happens only for the article you open (`enter`), never in the background: at most 6
  `http(s)` images, each capped at 2 MiB, `image/*` responses only, 10 s per image. They are decoded
  (PNG, JPEG, GIF, WebP) with size and allocation limits, downscaled to at most 1024 px, and kept in
  memory for the open article only; opening another article drops them. Images are not stored in
  SQLite (the readability cache keeps only the markdown).
- **Drawing.** Each image sits under its caption, at most 72 columns × 14 rows, and is drawn only
  while it is entirely inside the preview (scrolling never shows half an image). A missing,
  oversized or undecodable image keeps the caption.
- **Turning it off:** `images = false` under `[ui]` in `config.toml`. This is independent of
  `animations` / `NO_MOTION`.

## Library API (for the TUI and daemon)

`muster-feeds` exposes:

- **Fetching:**
  - `FeedEngine::fetch_sources` (async) and then `apply_fetches` (sync, run off the async thread)
  - `refresh_blocking` for synchronous callers
  - `skip_reason` and `interval_for` for scheduling
- **Reading:** `list_feed` / `build_views`, which return a `FeedItemView` with the item, its
  domain, matched interests, `muted_by`, rank and source badges.
- **Engine sharing:** `FeedEngine::with_http` reuses one `HttpClient` (pool and per-host limiter).
- **Comments:** `HnClient::comment_tree` (Hacker News Firebase), `LobstersClient::comment_tree`
  (`/s/<id>.json`), `discussions(view)` (one HN / Lobsters discussion per item) and `fetch_thread`,
  which returns either as a flattened `CommentThread` of depth-annotated `CommentNode`s.
- **Readability:** `fetch_article` (lazy, HTML only, `reader_policy()` timeouts), `extract_article`
  (HTML → markdown), `cached_article` / `store_article` over `feed_readability_cache`.
- **Configuration:** `sync_config`, `export_config`, `parse_opml`, `import_into_config`,
  `config_outlines` and `render_opml`.
- **Mutes:** `MuteRule` and `MuteSet`.

`muster-store` exposes `FeedsRepo` for sources, items, read and saved flags, mute rules and
pruning, plus `get_readability` / `put_readability` / `prune_readability` for the article cache.
