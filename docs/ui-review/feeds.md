# Feeds / Trends review (commit d3b04e7)

The complaint is reproduced. The selected item differs from its neighbours only by a tint of 1.09 to 1.30:1 behind the title text. In two common situations (the rail preset, 256-colour mode) that tint disappears completely. Captures are in `captures/` (`.txt` and `.ansi`). Contrast scripts: `contrast.py`, `propose.py`.

## Measured contrast, current style

`Theme::selected_style()` (theme.rs:285) is `fg=text, bg=surface, BOLD`. Truecolor fill figures come from the theme tokens. Captures confirmed the exact RGB for dusk, light, latte, gruvbox and nord.

| Theme | Fill vs bg | Text on fill | Fill vs popup or rail panel | Fill vs bg, 256-colour |
|---|---|---|---|---|
| dusk | 1.10 | 12.72 | 1.00 | **1.00** |
| light | 1.09 | 14.81 | 1.00 | **1.00** |
| catppuccin-mocha | 1.30 | 8.69 | 1.00 | 1.17 |
| catppuccin-latte | 1.17 | 6.04 | 1.00 | **1.00** |
| tokyo-night | 1.17 | 9.02 | 1.00 | 1.17 |
| gruvbox | 1.27 | 8.45 | 1.00 | 2.37 |
| rose-pine | 1.16 | 11.51 | 1.00 | 1.17 |
| nord | 1.24 | 8.73 | 1.00 | 1.17 |
| terminal | reversed video | user palette | reversed | reversed |

`terminal` and NO_COLOR use reversed video and are clear when focused.

Unfocused panes have no fill:
- Items: the first line is underlined, colours unchanged (fill 1.00:1).
- Sources: the label turns accent and bold.

## Findings

### F1 HIGH: the selected feed item is almost invisible (all sizes, bento and cockpit, every RGB theme)
- Seen: the fill covers only the title's characters. For "Highlights from Git 2.98" that is 24 of 46 columns. The second line is unstyled.
- Unread neighbours are also bold in the same text colour and carry an accent dot. A selected item that has been read has no dot, so it looks weaker than the rows around it.
- The accent-bold source name and preview title draw the eye more than the selected row.
- There is no marker.
- Evidence: `items3.ansi` line 11; `t_light_items.ansi`, `t_nord_items.ansi`.
- Cause: view/feeds.rs:145-203 (`item_lines`), theme.rs:285-296.
- Fix: the shared treatment below.

### F2 HIGH: in rail, and in popups, the highlight is inverted (rail 120x40 dusk; overlays in bento dusk)
- Seen: the panel or popup is painted `surface`, and the selected row is also `surface` (1.00:1). Unselected text gets `bg`, so every row except the selected one has a dark patch.
- Evidence: `p_rail_120_feeds.ansi` line 12, `mute.ansi` lines 20-21, `palette.ansi`, `ctx.ansi`.
- Cause: `panel_block` rail arm, view/screens.rs:42-51; popup blocks, for example view/feeds.rs:775 and view/overlays.rs:457 and 567; `base_style()` always sets a bg (theme.rs:226).
- Fix: the shared treatment. Unselected rows inside a surface panel should set only fg.

### F3 HIGH: no highlight in 256-colour mode (120x40 dusk)
- Seen: `bg` and `surface` both become index 16. Only the missing dot marks the row.
- Evidence: `t_dusk256_items.ansi` line 11 (title on 16, neighbours on 16).
- Cause: `rgb_to_ansi256` truncates (`r * 5 / 255`, theme.rs:632) instead of picking the nearest xterm colour. It also ignores the grey ramp for near-greys.
- Reach: any terminal without `COLORTERM=truecolor`. The detector also puts kitty and ghostty here when only TERM is set.
- Fix: choose the nearest of the 6x6x6 levels (0, 95, 135, 175, 215, 255) and the grey ramp. This alone gives only 1.10 to 1.33:1, so the shared treatment is still needed.

### F4 HIGH: no position in the list, and the cursor sticks to the bottom row (120x40, 80x24)
- Seen: the pane title is "All sources · Ranked", with no "24/228" and no scrollbar. Past the first page the selection always sits on the last row. Pressing `k` three times scrolls the text and leaves the highlight where it was.
- Evidence: `items23.txt`, then `items20.txt` (selected item is on the last row in both).
- Cause: `window_start` returns `selected - (visible - 1)` with no remembered offset, view/feeds.rs:206-209. The same formula is at view/home.rs:1606, view/overlays.rs:502 and 595, and view/sync_panel.rs:250.
- Fix: keep a scroll offset per list and move it only when the cursor comes within 2 items of an edge. Put `24/228` at the right of the pane's top border.

### F5 MEDIUM: selection in the unfocused pane is easy to miss (120x40 bento dusk)
- Seen: with Preview focused, the open item is marked only by an underline, so it is hard to find which item the preview belongs to. Sources uses a different cue (accent bold).
- Evidence: `preview_focus.ansi`, `sources_focus.ansi`.
- Cause: view/feeds.rs:604-612 and 512-519.
- Fix: the unfocused variant below, in both panes.

### F6 MEDIUM: Home feed tiles have the same weak cursor (Home, News page, 120x40 bento dusk)
- Seen: same title-only tint. All tiles share one `widget_cursor`: after moving to item 9 in Feed, Tab lands deep in OSS News instead of at its top.
- Evidence: `home_news_j8.ansi` line 24, `home_news_tabbed.ansi` line 24.
- Cause: view/feeds.rs:294-309; `widget_cursor` is a single field, feeds/mod.rs:151.
- Fix: the shared treatment, a counter in the tile title, and a cursor per widget key.

### F7 MEDIUM: the empty state gives useless advice when no source is configured (120x40)
- Seen: "No items - press r to refresh." with no sources enabled. Refresh can never fill it. Home tiles handle this case correctly.
- Evidence: `empty_feeds.txt`, `empty_feeds_r.txt`.
- Cause: view/feeds.rs:583-594.
- Fix: "No sources yet. Add aggregators or RSS feeds to feeds.toml, then run `muster feed sync-config`."

### F8 LOW: the narrow layout repeats itself (80x24, rail and bento)
- Seen: "All sources  228 items · Ranked", then "All sources · Ranked" on the next line.
- Evidence: `p_bento_80_feeds.txt`, `p_rail_80_feeds.txt`.
- Cause: view/feeds.rs:537 (strip) and 569 (pane title).
- Fix: replace the strip with a pane path, `Sources > [Items] > Preview`, and move the count into the pane title. That also shows which pane is open.

### F9 LOW: space (120x40 and 200x60 bento)
- Seen: at 120 columns the Sources pane cuts names ("GH Trending d…", "Lobsters hott…") while 19 of its 32 rows are blank. At 200x60 the preview of a link-only item uses 9 of about 53 rows.
- Evidence: `items3.txt`, `p_bento_200_feeds.txt`.
- Cause: fixed 20-column pane, view/feeds.rs:363.
- Fix: 24 columns from 110 up. The blank preview is acceptable.

Fine as they are: comments thread, article view, "Read later" empty state, focused pane border (accent and bold).

## Shared selection treatment for every list

One helper, `theme.selection(focused)`, and one row builder, used by every list.

| | Focused pane | Unfocused pane |
|---|---|---|
| Fill, column 1 to the end | `accent` | new token `selection_dim` |
| Text | `on_accent`, BOLD, for every span on the filled line | `text`, BOLD |
| Marker, column 0, on the pane background | `▌` in `accent` (`>` in ascii) | `▌` in `accent` (`>` in ascii) |
| Second line of 2-line rows | marker `▌` in accent, normal colours | marker only |
| Counter in top border | `24/228`, accent | `24/228`, muted |
| terminal, NO_COLOR | REVERSED + BOLD + marker | BOLD + UNDERLINED + marker |

Token changes in theme.rs:
- `on_accent`: whichever of `bg` and `text` contrasts more with `accent`; if neither reaches 4.5:1, use black or white. With the built-in themes in truecolor this is `bg` everywhere except latte, which gets `#ffffff`.
- `selection_dim`: `bg` mixed toward `text` until it reaches 1.3:1 against both `bg` and `surface`. Computed at load, so custom themes work too.
- `selected_style()` returns the focused style, so existing call sites pick it up.
- Fix `rgb_to_ansi256` (F3).

Minimum to guarantee, with a test over every built-in RGB theme in truecolor and 256-colour, like the existing workspace-colour tests:
- focused fill at least 3:1 against `bg` and `surface`
- text on either fill at least 4.5:1
- unfocused fill at least 1.3:1 in truecolor; the accent marker, at least 3:1, is the guaranteed cue in 256-colour

Computed result (truecolor):

| Theme | Fill/bg | Fill/surface | Text on fill | Dim fill | Dim/bg | Dim/surface | Text on dim |
|---|---|---|---|---|---|---|---|
| dusk | 7.38 | 6.68 | 7.38 | #2f3237 | 1.44 | 1.31 | 9.72 |
| light | 4.91 | 4.48 | 4.91 | #d0d1d4 | 1.45 | 1.32 | 11.18 |
| mocha | 7.79 | 5.97 | 7.79 | #434558 | 1.74 | 1.34 | 6.51 |
| latte | 4.34 | 3.71 | 4.91 | #c3c5cf | 1.52 | 1.30 | 4.64 |
| tokyo-night | 6.79 | 5.78 | 6.79 | #383a4b | 1.53 | 1.30 | 6.94 |
| gruvbox | 8.69 | 6.84 | 8.69 | #4d4a42 | 1.67 | 1.31 | 6.45 |
| rose-pine | 10.45 | 8.99 | 10.45 | #393745 | 1.52 | 1.31 | 8.82 |
| nord | 6.24 | 5.03 | 6.24 | #4e545f | 1.64 | 1.32 | 6.61 |

In 256-colour with the nearest-colour fix, the focused fill is at least 4.05:1 and its text at least 4.95:1. The dim fill falls to 1.16:1 in the worst case (tokyo-night, rose-pine).

Why not a stronger tint of the present kind: a tint that reaches 3:1 leaves body text at 1.99 to 4.92:1, so most themes would fail on readability.

### Mockup (120x40; `█` stands for the accent fill)

```
╭ Sources ─────────────╮╭ All sources · Ranked ─────────── 24/228 ╮╭ Preview ───────────
│▌All sources       228││   ● HKUDS/Vibe-Trading                  ││ The Death of Flash
│  Read later         0││     GH Trending 311 · 1h                ││ Lobsters 8 · 1h
│ ─────────────────────││▌█ ● The Death of Flash █████████████████││
│  HN top            40││▌    Lobsters 8 · selfawaresoup.com · 1h ││
│  GH Trending daily 15││   ● HuskerMinion/techo5                 ││
```

## Compared with Tasks, and what else changes

Tasks uses the same `selected_style()` on the title only, with no marker (bento 120x40, `tasks.ansi` line 7: `Fix login bug` on 26,29,38). It is equally faint; it looks slightly better because its neighbours are not bold. Today (view/today.rs:305-325) is the best existing model: marker plus a fill padded across most of the row.

There are 44 `selected_style()` calls in 16 view files:
- **Lists, change as wanted:** feeds (4: sources, items, discussion picker, mute), screens (Projects, Tasks list, cockpit table), board, tree, today, sync_panel, focus time entries, review, settings rows, recurrence options, home widget catalog, ai_interactive subtasks, overlays (palette, context picker, quick-add suggestions, help search match).
- **Not a cursor, give these the unfocused variant:** rail screen and workspace entries (view/rail.rs, 4), or the rail will compete with the list cursor.
- **Check by eye:** task detail fields (view/screens.rs, 8 calls), calendar timeline slot (view/timeline.rs:343), onboarding value and input (2), AI task references.

Rows that colour each span separately (Tasks tags, board, tree, sync panel) must drop those colours on the filled line, because info and warn colours are not checked against `accent`. The style digests in the snapshot tests will change for every snapshot that shows a selected row.

## Not observed
- 16-colour mode, offline mode and a failed article load: source only.
- Overlay contrast in themes other than dusk is computed from tokens.
- The proposal is computed, not rendered.
- The user's own terminal and theme are unknown.
- The sandbox held seeded and previously cached data, and feeds were refreshed from public sources.
