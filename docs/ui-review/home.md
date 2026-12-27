# Home UI review (d3b04e7)

Area: Home, News and Notes pages, widgets, page switching, layout editor.
Captures are in `captures/` (`<data>-<preset>-<width>-<page>.txt` and `.ansi`).

Datasets:
- `fresh`: `muster init --defaults`, captured in the first seconds, before the first feed refresh finished. All feeds empty.
- `freshf`: the same empty database plus a copied cache of 224 feed items. This is what a new user sees after the first feed refresh.
- `busy`: 18 tasks (4 inbox, 14 in Next up), 4 meetings, 224 feed items. Task status and events were set directly in the sandbox database, so task sort order here is not evidence.

## Verdict

Two causes explain most of the complaint.
1. In the default `rail` preset the selected row uses exactly the tile's own background colour (1.00:1), while the *unselected* titles sit on a darker patch. The highlight is effectively inverted.
2. Tile height is a fixed share of the screen. Nothing looks at how much content a tile has, so Agenda, empty Next up and similar tiles stay mostly blank while neighbours say "+N more".

## Blank space, measured

Blank = wholly empty rows inside tiles, plus grid cells no tile covers, as a share of the page area (below the page strip, above the footer).
At 80x24 it is blank rows out of the 19 or 20 page rows. Full table: `captures/blank-metrics.txt`; script: `blank.py`.

| Home page | rail | bento | cockpit |
|---|---|---|---|
| fresh 80x24 | 25% | 58% | 30% |
| fresh 120x40 | 74% | 66% | 67% |
| fresh 200x60 | 83% | 78% | 79% |
| freshf 80x24 | 25% | 58% | 30% |
| freshf 120x40 | 43% | 38% | 42% |
| freshf 200x60 | 49% | 46% | 48% |
| busy 80x24 | 10% | 42% | 15% |
| busy 120x40 | 20% | 22% | 18% |
| busy 200x60 | 31% | 27% | 29% |

Other pages: busy News is 0-12% blank at 120x40 and 200x60, which is fine. The custom Notes page is 70-85% blank there (Notes 6 lines of 21, Weather 3 of 21, Quote 2 of 11 in rail 120x40).

Where it comes from (rail 120x40, used rows / available rows):

| Tile | fresh | freshf | busy | Reason |
|---|---|---|---|---|
| Agenda | 3/16 | 3/16 | 5/16 | `h = 8` of 16 grid rows, whatever the day holds |
| Next up | 2/11 | 2/11 | 11/11 (+4 more) | fixed height; inbox tasks are excluded |
| Daily Brief | 5/7 | 5/7 | 7/7 (+2 more) | too short exactly when it has content |
| Feed, Trending | 1/12 | 12/12 | 12/12 | empty until the first refresh |
| No tile | 323 cells | 323 cells | 323 cells | grid rows 8-10 under Agenda are unassigned, plus tile gaps |

## Findings

### H1 (high) Selected news row is invisible in rail
- Seen: rail, 120x40, dusk, light, gruvbox, tokyo-night and catppuccin-latte. Evidence: `captures/sel-rail-*-feed.ansi`.
- The user presses `j` twice in Feed and sees almost no change. The selected title is on `(26,29,38)`, the tile is also `(26,29,38)`, and the unselected titles are on `(17,19,24)`.
- Contrast of selected-row background against what surrounds it:

| Theme | rail (tile = surface) | bento, cockpit (tile = bg) | selected text on its bg |
|---|---|---|---|
| dusk | 1.00 | 1.10 | 12.7 |
| light | 1.00 | 1.09 | 14.8 |
| tokyo-night | 1.00 | 1.17 | 9.0 |
| catppuccin-latte | 1.00 | 1.17 | 6.0 |
| gruvbox | 1.00 | 1.27 | 8.5 |
| catppuccin-mocha (computed) | 1.00 | 1.30 | not computed |
| rose-pine (computed) | 1.00 | 1.16 | not computed |
| nord (computed) | 1.00 | 1.24 | not computed |

- `terminal` is the exception: it uses reverse video and is clear.
- No non-colour cue: no marker, and bold is also used for every unread title. The highlight covers the title text only, not the row, the dot or the metadata line.
- Cause: `theme.rs:285-296` (`selected_style`) uses `tokens.surface`; `view/screens.rs:51` paints rail tiles with `surface_style`; `view/feeds.rs:168-174` styles only the title span, and its unselected branches use `base_style`, which carries `bg`.
- Fix:
  1. Add a `selection` token per theme, at least 3:1 against both `bg` and `surface`, or use `reversed_accent_style` (4.3:1 to 10.5:1 against `bg` in the built-in RGB themes).
  2. Put `▌` (ASCII `>`) in column 0 on both lines of the item, and pad the style to the full tile width.
  3. Text inside tiles should set only `fg`, so the dark patches disappear.
  4. Unfocused tile: keep the bar in `text_muted`, with no fill.

### H2 (high) Tile height ignores content
- Seen: all presets at 120x40 and 200x60. Evidence: table above, `captures/busy-bento-120-home.txt`.
- Agenda has 10 blank rows beside a Brief that shows `Top 3:` then `+3 more` with no task at all.
- Cause: `home/grid.rs:138-157` scales `row`/`h` to the screen. `view/home.rs:127-137` never asks a widget how tall its content is.
- Fix: the height rule below.

### H3 (high) A new user with captured tasks is told there is nothing to do
- Seen: rail 120x40 dusk, 18 tasks just added with `muster add`. Evidence: `captures/t1-home.txt`.
- Footer says `18 open · 18 inbox`. Brief says `Top 3: nothing open - a to add a task`. Next up says `Nothing here.` The default page has no Inbox tile.
- Cause: `home/data.rs:190-193` drops inbox tasks from the top 3; `view/home.rs:689-694` has one empty message for every case; default layout at `muster-core/src/config.rs:463-487`.
- Fix: when the view is empty and the inbox is not, show `18 tasks in Inbox, not planned yet. Press 3, then T to triage.` Add an Inbox tile to the default page.

### H4 (medium) bento at 80x24 shows one tile and a blank lower half
- Seen: Home 42% blank with busy data, 58% fresh; Notes 53%. Evidence: `captures/busy-bento-80-home.txt`.
- Four of five widgets are only names in a tab line, with no counts. Rail at the same size shows a summary of each.
- Cause: `view/home.rs:139-143` gives the focused widget all remaining rows.
- Fix: size the focused tile to its content, then use the rest for the next tiles or `widget_summary` lines.

### H5 (medium) Rail at 80x24 spends 4 of 20 rows on rules, and collapsed lines are hard to read
- Evidence: `captures/busy-rail-80-home.txt`, `captures/fresh-rail-80-home.txt`.
- Title and summary run together: `Next up Next up is empty`, `Agenda next: Team standup in 7h37m`, `Feed IACR Board...`.
- Cause: `home/grid.rs:200-205` reserves 2 rows per collapsed widget; `view/home.rs:409-425` separates label and summary with one space, both muted.
- Fix: one row each, label padded to a fixed 16-column field, count first, no rules between them.

### H6 (medium) Next up does not show due dates
- Seen: every preset and size. Evidence: `captures/busy-rail-200-home.txt`, with about 80 free columns on each row.
- Rows show status, title and workspace only. `Renew passport` is due today and nothing says so. Agenda, Brief and Next up therefore cannot be compared.
- Cause: `view/home.rs:698-714`.
- Fix: right-align the due label (`today`, `Fri`, red `2d late`) and priority; drop workspace first when narrow.

### H7 (medium) `j`/`k` do nothing on Next up, and the news cursor is shared
- Evidence: `captures/tsk-a.ansi` and `tsk-b.ansi` are identical after `j j`. `captures/share-*.ansi`: row 4 selected in Feed becomes row 4 in Trending, then row 4 on the News page.
- Cause: only feed widgets handle the keys (`feeds/mod.rs:996-1006`); one global `widget_cursor` (`feeds/mod.rs:151`) is not reset or stored per tile.
- Fix: a cursor per widget. Let list tiles (tasks, inbox, agenda) select rows, with `enter` opening that row.

### H8 (medium) Focused tile is weak in rail
- The cue is a `▸` in the title and an accent rule. In bento the whole border changes, in cockpit the label is reversed. Both are clear.
- Focused title on the tile measures 6.7:1 in dusk, 4.5:1 in light and 3.7:1 in catppuccin-latte, so the text is readable but the area it owns is not marked.
- Evidence: `captures/sel-rail-dusk-feed.txt`. Cause: `view/home.rs:442-447`.
- Fix: draw a left accent bar down the focused tile, or reverse the title as cockpit does.

### H9 (medium) Tiles for services that are not connected stay full size
- Seen: bento 120x40 with GitHub Inbox, GitHub Notifications, Linear and Jira. Evidence: `captures/dd-work.txt`.
- Each shows 2 to 4 lines in a tile 13 to 18 rows tall. The GitHub text appears twice. These widgets are not in the default layout, so this affects only pages the user builds.
- Fix: report natural height 1 with one line, `GitHub not connected: muster auth github`, and let neighbours grow.

### H10 (low) Hints do not match the focused tile
- With Feed focused the footer still says `[ ] pages  tab focus  enter open  e edit`. `j/k`, `o`, `s` and `a` are not shown. Evidence: `captures/sel-rail-dusk-feed.txt`; cause: `view/hints.rs:308-324`.
- An expanded Brief is 9 lines on a 34-row panel and offers only `collapse` (`captures/exp-brief.txt`).

### H11 (low) Layout editor hides the content you are sizing
- Tiles show `brief · col 0 row 0` and `8 x 4`, so the user cannot tell whether content will fit. The entry toast covers the lower tiles at 80x24. Evidence: `captures/ed-120-edit.txt`, `captures/ed-80-first.txt`. The selected tile itself is clear (thick border, reversed title).
- Fix: show `fits 5 of 16 rows` per tile; put the toast text in the footer.

### H12 (low) Docs describe a layout the code does not use
- `docs/home-widgets.md` says 100-159 columns reflows to 2 columns. `view/home.rs:127` uses the 12-column grid at that size, and `layout_two_column` has no caller outside `grid.rs`.

## Proposed default layout

Two independent stacks, so there is no hole and each stack can share its own height. Trending moves to the narrow side because repo names are short; Feed gets the width its titles need.

| Widget | col | row | w | h |
|---|---|---|---|---|
| brief | 0 | 0 | 8 | 4 |
| tasks (Next up) | 0 | 4 | 8 | 6 |
| feed | 0 | 10 | 8 | 6 |
| agenda | 8 | 0 | 4 | 5 |
| inbox | 8 | 5 | 4 | 5 |
| github_trending | 8 | 10 | 4 | 6 |

Observed in the real binary, by loading this `home.toml` (`captures/nb-*`, `captures/nf-*`):

| | rail 120 | bento 120 | cockpit 120 | rail 200 | bento 200 | cockpit 200 |
|---|---|---|---|---|---|---|
| busy now | 20% | 22% | 18% | 31% | 27% | 29% |
| busy, new layout | 14% | 15% | 11% | 26% | 24% | 25% |
| freshf now | 43% | 38% | 42% | 49% | 46% | 48% |
| freshf, new layout | 41% | 38% | 39% | 48% | 46% | 46% |

The layout alone barely helps a new user. The height rule is the part that matters.

By size: 120x40 uses the table as is. 200x60 uses the same stacks; if the right stack runs out of content, add `capacity` or `stats` below Trending. 80x24 uses the single-column mockup below.

## Height rule

1. Each widget reports `min` and `natural` rows for its current content, and whether it is elastic. Elastic: feed, oss_news, github_trending, releases, arxiv. Not elastic: brief, agenda, tasks, inbox, focus, stats, weather, quote, and any empty or unconnected tile.
2. Split the page into stacks where a vertical line crosses no tile. If a page does not split cleanly, keep today's scaling.
3. In each stack give every tile `min`, then raise non-elastic tiles to `natural` in reading order.
4. Give what is left to elastic tiles in proportion to `h`, up to their item count.
5. If rows still remain, leave them at the bottom of the stack as one gap, never inside tiles.
6. If space is short, shrink the lowest tile first. `h` in `home.toml` becomes a weight and a tie-break, so existing files stay valid.

Simulated with this rule and the new layout (`sim.py`, not observed in the app): 0 leftover rows in both stacks at 120x40 for all presets, busy and freshf. At 200x60 the left stack has 0 and the right has 7 to 16, because the cache holds only 15 trending repos.

## Mockups

120x40, bento, busy data (heights from the simulation; long lists cut here with `...`):

```
 ▸Home   News
╭ ▸ Daily Brief ─────────────────────────────────────────╮ ╭ Agenda ─────────────────────╮
│ Good morning · Tuesday 22 December                     │ │ Next: Team standup in 38m   │
│ Meetings   4 today, next 09:30 Team standup            │ │   09:30 ● Team standup      │
│ Due        3 today, 0 overdue                          │ │   11:00 ● Design review     │
│ Wins       0 completed yesterday                       │ │   14:00 ● 1:1 with Dana     │
│ Top 3                                                  │ │   16:00 ● Sprint planning   │
│  1. Renew passport                                     │ ╰─────────────────────────────╯
│  2. Draft Q1 roadmap                                   │ ╭ Inbox (4) ──────────────────╮
│  3. Ship billing migration                             │ │ 4 untriaged  enter: triage  │
╰────────────────────────────────────────────────────────╯ │ ◇ Read paper on CRDTs       │
╭ Next up (14) ──────────────────────────────────────────╮ │ ◇ Call plumber              │
│ ◎ Renew passport                 @personal  !2   today │ │ ◇ Order new monitor         │
│ ◎ Draft Q1 roadmap               @acme      !2     Wed │ │ ◇ Plan team offsite         │
│ ◎ Ship billing migration         @acme      !1   today │ ╰─────────────────────────────╯
│ ... 11 more rows, all 14 tasks fit                     │ ╭ GitHub Trending ────────────╮
╰────────────────────────────────────────────────────────╯ │   Leonxlnx/cinetic          │
╭ Feed ──────────────────────────────────────────────────╮ │   GH Trending 1926 · 1h     │
│▌ IACR Board Statement on AI and the Future of Open Cr… │ │   google/GNM                │
│▌ HN 33 · iacr.org · 1h                                 │ │   GH Trending 1839 · 1h     │
│  Highlights from Git 2.98                              │ │ ... 8 repos in 17 rows      │
╰────────────────────────────────────────────────────────╯ ╰─────────────────────────────╯
```

The `▌` bar shows the proposed selected row; it would appear only once Feed has focus.

80x24, rail (74x20 page area), busy data:

```
 ▸ Daily Brief ───────────────────────────────────────────────────────────
▌ Good morning · Tuesday 22 December
▌ Meetings   4 today, next 09:30 Team standup
▌ Due        3 today, 0 overdue
▌ Wins       0 completed yesterday
▌ Top 3
▌  1. Renew passport
▌  2. Draft Q1 roadmap
▌  3. Ship billing migration
 Next up (14) ────────────────────────────────────────────────────────────
  ◎ Renew passport                               @personal  !2      today
  ◎ Draft Q1 roadmap                             @acme      !2        Wed
  ◎ Ship billing migration                       @acme      !1      today
  ◎ Reply to Dana about contract                 @beta                Wed
  +10 more
 ─────────────────────────────────────────────────────────────────────────
 Agenda           4 today    next 09:30 Team standup
 Inbox            4 to triage
 Feed             40 unread  IACR Board Statement on AI and the Future of…
 GitHub Trending  11 unread  Leonxlnx/cinetic
```

Rule for 80x24: the focused tile gets its natural height, the next tile in reading order gets the leftover rows as a preview, and every other tile is one aligned line. bento uses the same split with boxes. cockpit should cut its KPI band from 6 rows to 3 to make room.

## Limits

- Feeds could not be refreshed from the CLI (`error sending request`), so `busy` and `freshf` use the sandbox's cached items. The TUI itself did fetch some later items.
- Animations were turned off for captures.
- Contrast for catppuccin-mocha, rose-pine and nord is computed from `theme.rs`, not read from a capture.
- Capacity, Clock, System, Command and Countdown tiles were not reviewed in depth.
