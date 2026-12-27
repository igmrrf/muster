# UI clarity review: work screens (commit d3b04e7)

Area: Today, Inbox, Tasks (list, board, tree), Projects, Calendar, task detail, planner proposal, triage.
Captures are in `captures/` as `<name>.txt`, `<name>.ansi` and, for some, `<name>.png`. Tools: `ansi.py`, `row.py` (contrast per span), `png.py`, `themes.py`.
In the PNGs, box-drawing characters appear as small boxes (font gap) and black areas at line ends are cells tmux trims. Neither is an app defect.

## Selection contrast, measured

`selected_style()` paints `text` on `surface`. It is used by every list in this area.

| theme | selected bg vs normal bg | selected text on its bg | same, 256-colour terminal (bg) |
|---|---|---|---|
| dusk | 1.10 | 12.7 | 1.00 (identical index 16) |
| light | 1.09 | 14.8 | 1.00 (identical index 188) |
| catppuccin-mocha | 1.30 | 8.7 | 1.17 |
| catppuccin-latte | 1.17 | 6.0 | 1.00 |
| tokyo-night | 1.17 | 9.0 | 1.17 |
| gruvbox | 1.27 | 8.5 | 2.37 |
| rose-pine | 1.16 | 11.5 | 1.17 |
| nord | 1.24 | 8.7 | 1.17 |
| terminal | reversed + bold | terminal's own | reversed + bold |

WCAG asks 3:1 for a non-text cue. Only `terminal` gives a clear selection. Dusk and light at 24-bit, dusk at 256 colours, and the other captured themes were measured on real captures; catppuccin, rose-pine and the remaining 256-colour values are computed from theme.rs.

| list | what marks the selection | marker | width of highlight |
|---|---|---|---|
| Tasks list, Inbox (bento, rail) | bold + surface bg | none | title only |
| Board, Tree | bold + surface bg | none (board has a column marker) | title only |
| Cockpit table | bold + surface bg | none | full row |
| Today list | bold + surface bg | `▸` | title, not priority or date |
| Projects | bold + surface bg | `>` | name only |
| Calendar day, proposal block | accent bg, 7.4:1 in dusk | reversed | good |

## Findings

### W1 (high) The selected task is almost invisible in Tasks, Inbox, Board and Tree
- Seen: all sizes, bento and cockpit, every theme except `terminal`.
- User sees: one title slightly bolder than its neighbours. No marker, no bar, and the highlight stops at the end of the title. On a 256-colour terminal in dusk, bold is the only cue left.
- Evidence: `captures/tasks-bento-120-dusk.png`, `tasks-bento-200-dusk.png`, `tasks-256-dusk.ansi`, `board-cockpit-120-dusk.ansi`.
- Cause: theme.rs:285 (`selected_style`), theme.rs:632 (`rgb_to_ansi256` floors, so bg and surface collapse); view/screens.rs:922-998 (title span only; the marker slot at 994 is used for visual mode only); view/board.rs:164-183; view/tree.rs:69-107; view/screens.rs:1094 (cockpit).
- Fix: (a) add a `selection` token of its own at 3:1 or more against bg, or use the accent background as the calendar does; (b) paint the whole row, padded to the pane width; (c) draw the existing `▸` marker in the first column in every list; (d) keep bg, surface and selection distinct after 256-colour conversion. W1 and the Feeds complaint share cause (a).

### W2 (high) In the rail preset the selection is inverted
- Seen: rail, 120x40 dusk, 80x24 light, 200x60 nord.
- User sees: every *unselected* title sits on its own dark (or light) strip and the selected one has no strip. The same happens in the rail's screen and workspace lists, so the active screen is marked by bold alone. The list looks patchy.
- Evidence: `captures/tasks-rail-120-dusk.png`, `cal2-rail-200-nord.png`.
- Cause: rail panels are filled with `surface` (view/screens.rs:51) and `selected_style` also uses `surface`, a 1.00 ratio. Ordinary rows use `base_style()`, which sets bg to `bg` (theme.rs `base_style`; view/screens.rs:927, view/rail.rs:92-96, view/timeline.rs:304).
- Fix: text spans set fg only and inherit the panel background; then the W1 selection token.

### W3 (high) Tab in Tasks sends focus to a pane that is not there, and the keyboard goes dead
- Seen: 120x40 bento dusk. The same code runs at every width below 160 and for Inbox, which never has a second pane (inferred for those).
- User sees: after `tab` the border dims and nothing else is lit. `j`, `x` and `enter` do nothing, and `esc` does not recover it. Only another `tab` does.
- At 200x60 the detail pane is there and lights up, and its title says `[j/k field, enter edit, ...]`, but no field is marked and `j` and `enter` do nothing.
- Evidence: `captures/focus-tab1.ansi`, `f1` to `f4`, `detail-focus-200.png`, `detail-focus-200e.txt`.
- Cause: model.rs:1719-1757 cycles to Secondary without checking that a pane exists; model.rs:701 enables list keys only for Primary; model.rs:1422 handles detail keys only when `model.detail` is set, which `tab` does not do.
- Fix: cycle only through panes that are drawn. On Wide, `tab` into the detail pane should create the `DetailState` as `enter` does (model.rs:1886), so the field marker appears.

### W4 (high) Due date, priority and workspace fall off the end of long rows
- Seen: Tasks and Inbox, 80x24 and 120x40, bento and rail.
- User sees: `…mailing list  @acme-` and `+planning t`, cut with no ellipsis. In the 24-task list at 80 columns, 4 rows lose their due date, three of them due today or tomorrow. Where rows do fit, the facts start at a different column on each line, so dates cannot be scanned down.
- Evidence: `captures/tasks-bento-80-dusk.txt`, `tasks-rail-80-light.txt`, `tasks-bento-120-dusk.png`.
- Cause: view/screens.rs:995-1043 appends title first at full length, then chips, with the due date near the end; no `fit` call. The rail row at 944-968 is the same.
- Fix: reserve right-aligned columns for due, priority and workspace, then ellipsize the title into what is left. The Today list already does this (view/today.rs, `render_today_list`).

```
now   │ ◐ Ship release notes for v1.2 to the customer portal and mailing list  @acme-│
      │ ○ Prepare quarterly planning slides for leadership  @acme-corp !2 +planning t│

fixed │▸ ◐ Ship release notes for v1.2 to the customer portal…  acme-corp  !1   today│
      │  ○ Prepare quarterly planning slides for leadership     acme-corp  !2     tom│
      │  ◎ Fix flaky integration test in sync worker            acme-corp  !1     -2d│
```

### W5 (medium) Today, Inbox and Tasks show no screen keys
- Seen: all sizes and presets.
- User sees: only `@ ctx  ctrl-k cmd  ? help  q quit` on Tasks and Today. Nothing says how to add, open, complete, filter or change layout, or that Today has a planner (`P`). About 65 columns of that line are empty at 120 wide. Calendar, Projects and the proposal do list their keys.
- Evidence: `captures/tasks-bento-120-dusk.txt`, `today-bento-120-dusk.txt`; compare `cal2-rail-120-dusk.txt`.
- Cause: view/hints.rs:151 returns an empty list for these three screens; Inbox offers only `T triage`.
- Fix: Tasks `enter open  x done  a add  / filter  w board`; Today `enter open  x done  P plan  S schedule  tab timeline`; Inbox `T triage  enter open  x done  a add`.

### W6 (medium) The board silently leaves out Someday tasks
- Seen: every board capture.
- User sees: 24 open tasks in the list, 21 on the board. The three Someday tasks have no column and no note. The title also jumps from `Tasks (24)` to `Tasks (65)` because Done is counted, and most of the Done column is old finished work, some with a red overdue age such as `-1h`.
- Evidence: `captures/board-bento-120-dusk.txt`, `board-bento-200-dusk.txt`.
- Cause: task_views.rs:32 (`BOARD_COLUMNS` has 6 statuses); view/board.rs:189 shows overdue on done cards; the title count is at view/screens.rs:103.
- Fix: show `3 someday hidden` in the title or add the column; count open tasks in the title; limit Done to recent items; no overdue colour on done cards.

### W7 (medium) Counts disagree between badge, title and list
- Seen: Inbox, all sizes.
- User sees: tab `Inbox(11)`, title `Inbox (11)`, 9 rows, `TRIAGE 1/9`. The footer says `26 open` and Tasks says 24.
- Evidence: `captures/inbox-bento-120-dusk.txt`, `triage-bento-120-dusk.txt`.
- Cause: `inbox_count` (model.rs:943) and `open_count` (model.rs:958) include snoozed tasks; the list does not. The database holds exactly two snoozed inbox tasks.
- Fix: count what is listed, and add `· 2 snoozed` where it matters.

### W8 (medium) Toasts cover the controls and the work
- Seen: triage at 120x40; board, detail and calendar at 80x24.
- User sees: entering triage puts a toast over `u undo` and `esc exit` for 4 seconds, repeating keys already on that line. Layout and view changes each stack a toast (three were on screen at once), although the title already shows the layout or view.
- Evidence: `captures/triage-bento-120-dusk.txt`, `detail-bento-80-dusk.txt`, `projects-bento-120-dusk.txt`.
- Cause: view/overlays.rs:857-900 lifts toasts only for the proposal bar and the Home editor; `TOAST_TTL` 4 s, model.rs:39.
- Fix: no toast for layout, view or triage entry; a newer toast of the same kind replaces the older one; lift toasts above the triage legend.

### W9 (medium) Day grids open on empty night hours, and long days hide the rest without a sign
- Seen: Today and 3-day at 80x24, 01:57 local time; cockpit Today at 120x40.
- User sees: 80x24 shows 00:00 to 08:00, all 17 rows blank, while the first block is at 09:00. The cockpit strip shows 00 to 09 h and cuts the 09:00 task; four later items are off screen with no hint. This depends on the time of day: the window follows the clock, so it is worst early in the morning.
- Evidence: `captures/today-bento-80-dusk.txt`, `cal1-bento-80-dusk.txt`, `today-cockpit-120-dusk.txt`.
- Cause: view/timeline.rs:153 (`first_visible_minute`) and `render_horizontal_day` in the same file use the cursor only.
- Fix: if the cursor is outside work hours and has not been moved, start one hour before the first block or work start. Add `▼ 4 later, next 10:00` on the last row when blocks are off screen.

```
│08:00                                  │
│09:00 ░░ Ship release notes for v1.2   │
│10:00 ░░            ▇▇ Team standup    │
│11:00 ▇▇ Design review ▇▇ 1:1          │
│▼ 1 later, next 14:00                  │
```

### W10 (medium) Triage uses 6 of about 30 rows, and its actions sit far from the task
- Seen: Inbox triage, 120x40 and 200x60.
- User sees: the task at top left, then 25 blank rows at 120x40, then nine equal-weight keys on the bottom border. Nothing shows what comes next.
- Evidence: `captures/triage-bento-120-dusk.txt`, `triage-bento-200-dusk.txt`.
- Cause: view/triage.rs:83-90 (`Min(3)` body, legend pinned to the bottom).
- Fix: centred card about 70 wide, actions directly below it, main choices separated from the rest.

```
              Triage  1 of 9  ━━──────────────
              ◇ Review budget
                personal · captured today

              t todo    n next    s someday    d due    m move
              → skip    u undo    # delete     esc exit

              Up next: Fix login bug · Web task four
```

### W11 (low) "No results" looks like "no tasks"
- User sees: filtering for `zzzq` gives `No tasks in this view.  a add task  @ switch context`. It does not mention the filter or how to clear it. (Inbox zero, empty Today and empty Projects are fine; empty board columns are plain but clear.)
- Evidence: `captures/nomatch2.txt`. Cause: view/screens.rs:873-882.
- Fix: `No tasks match "zzzq".  esc clear filter  / edit`. I did not test which key clears it.

### W12 (low) Wide screens leave the detail pane and the year view mostly blank
- User sees: at 200x60, 24 list rows and 22 detail rows in 55-row panes. Year view uses 10 rows and about 110 of 198 columns.
- Evidence: `captures/tasks-bento-200-dusk.png`, `cal4-bento-200-dusk.txt`. Cause: view/calendar.rs:306 caps year cells at 2 columns; the detail pane has a fixed field list.
- Fix: year view could list the selected day's or month's completed tasks below the heat map. The list's blank space is normal for a short list and needs no change.

## Fine as it is
- Planner proposal: clear selected block, status bar and keys (`plan-cockpit-120-dusk.png`).
- Calendar month and week: cursor day and hour are obvious, keys are listed. In week view, overlapping titles shrink to 3-8 characters at 120 columns.
- Task detail opened with `enter`: field marker present.
- Tree: clear indentation and fold marks; only W1 applies.

## Limits
- Data is seeded in the sandbox; events were inserted straight into its database.
- 11 size/preset/theme combinations were captured, not the full grid. catppuccin and rose-pine were not run.
- `board-rail-*` captures show the list, not the board: in rail my `tab tab` left focus on the rail, so `w` was ignored.
- Mouse, move mode, editing and `NO_COLOR` were not reviewed.
