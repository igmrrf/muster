# UI review: Settings, Review, focus timer, overlays (d3b04e7)

Captures: `captures/` (.txt, .ansi, some .png). Image sheets: sheet1.png (dusk 120), sheet80.png, sheet200.png.
In the PNGs, black areas to the right of text are an artefact of my renderer, not the app.
Seen: 80x24 rail/light and cockpit/terminal; 120x40 bento/dusk and bento/light; 200x60 cockpit/gruvbox and rail/dusk; empty data at 80x24 bento/dusk.
Not seen: the AI consent, preview and result dialogs (no provider is configured, and no AI call was made), Settings > Sync with a real account, and the Home layout tab in cockpit.

## Contrast (computed from theme.rs, confirmed in the .ansi captures)

`selected_style()` (theme.rs:285) is text on `surface`, bold. The only colour cue is surface against bg.

| theme | selected bg vs normal bg | accent vs bg |
|---|---|---|
| dusk | 1.10 | 7.38 |
| light | 1.09 | 4.91 |
| rose-pine | 1.16 | 10.45 |
| tokyo-night | 1.17 | 6.79 |
| catppuccin-latte | 1.17 | 4.34 |
| nord | 1.24 | 6.24 |
| gruvbox | 1.27 | 8.69 |
| catppuccin-mocha | 1.30 | 7.79 |
| terminal | reverse video, clear | - |

The WCAG target for non-text cues is 3:1. Selected text itself is readable (6.0 or more).

## Findings

### R-1 HIGH: overlay lists highlight every row except the selected one
All sizes and presets, all RGB themes. Command palette, `@` switcher, quick-add suggestions.
- The popup background is `surface`. The selected row is also `surface`, so it is 1.00:1 against the popup. Unselected labels use `base_style()`, which paints `bg` patches behind them, so they look highlighted.
- No marker on the selected row. Bold is the only positive cue.
- The same `bg` patches appear behind Help descriptions, the palette query and the quick-add title.
- Evidence: sheet1.png, pal-sel-120.ansi, rail-light-80-pal.ansi, cockpit-gruvbox-200-pal.ansi.
- Cause: view/overlays.rs:276, 482, 518, 583, 604, 703, 849 (`base_style()` inside a `surface_style()` block); theme.rs:285.
- Fix: inside popups use a foreground-only text style. Draw the selected row full width with a marker and an accent background.
```
 now                                  proposed
 [Screen ] Go to Today  2               Go to Today                      2
 [Screen ] Go to Inbox  3             ▌ Go to Inbox                      3   <- accent bg, full row
 [Screen ] Go to Tasks  4               Go to Tasks                      4
```

### R-2 HIGH: selection is too faint in Settings and Review
All RGB themes. Background change is 1.09 to 1.30. It covers only the label or title, not the row. A `▸` marker exists here, so position can be found, but not at a glance.
- Evidence: rev-shut1-120, set-appear-120, cockpit-gruvbox-200-set2.
- Cause: theme.rs:285; view/review.rs:340-349; view/settings.rs `row_style`.
- Fix: one shared change. Add a `selection` token of at least 3:1 against bg (or use accent bg with bg text, as the tabs do) and paint the whole row. An unfocused list keeps the marker with a muted background. This probably fixes the Feeds complaint too (inferred; that area belongs to another reviewer).

### R-3 HIGH: planner says only "Nothing to plan" when there are 35 due tasks
120x40 bento/dusk, key `P` on Calendar.
- All those tasks were in `inbox` status. The planner accepts only todo, next and in progress. A user who has just captured tasks hits this first.
- After two tasks were started, the same key proposed 2 blocks.
- Evidence: key-T-inbox.txt (toast), planner.txt.
- Cause: core planner/engine.rs:40; tui planner_ui.rs:147.
- Fix: when due inbox tasks exist, say `35 due tasks are still in the Inbox - 3 then T to triage`. The tutorial must triage before it plans.

### R-4 MEDIUM: the palette does not contain the main actions
Typing `plan` or `focus` gives "No matching commands"; `quick` gives only the "Quick wins" view.
- The first 12 rows are screen names and presets.
- Evidence: pal-plan.txt, pal-focus.txt, pal-quick.txt. Cause: model.rs:3529 `build_palette_state` (fixed list, not built from the keymap).
- Fix: add Quick-add, Plan day, Start focus, Triage inbox, Daily Brief, Edit Home layout, Undo and Getting started. Put them first when the query is empty. Notifications has no key and is reachable only here.

### R-5 MEDIUM: Sync tab is a dead end
Its empty state tells the user to hand-edit `[integrations.<provider>.accounts.<id>]`, and is cut off at 80 columns ("to c│"). It never mentions `muster auth github`, which exists. The hint line offers retry and discard when there is nothing to retry.
- Evidence: empty-sync.txt, set-sync-120.txt. Cause: view/sync_panel.rs:80; view/hints.rs `settings_hints`.
```
 No accounts connected.
 Connect one from your shell, then press R:
   muster auth github      issues, PRs, notifications
   muster auth google      calendar
   muster auth linear | atlassian
```
Whether `muster auth` alone also writes the config entry was not tested.

### R-6 MEDIUM: AI tab repeats one error eight times
At 120 columns the same message appears in all 8 routing cells, each cut before the useful part, and cut again on the Provider line. `t` prints it once more as a toast. The 80-column layout already merges the routing rows; use that at every size.
- Evidence: set-ai-120, ai-test, rail-light-80-set5. Cause: view/ai_panel.rs near 281.
- Fix: one "Not set up" block with the command. Hide the routing and budget lines until a provider exists.

### R-7 MEDIUM: Shutdown review changes its keys between steps
Step 1: `ss` is someday and `zt/zw/zm/zd` defers. Step 2: `s` is someday and `d` defers. Step 2 also prints its keys twice (body and hint line), and offers them when the list is empty.
- Evidence: rev-shut1-120, rev-shut2-120. Cause: view/review.rs:28-55, shutdown_lines step 1.
- Fix: accept the same keys in both steps, and hide row actions when there are no rows.

### R-8 MEDIUM: Help is long and does not cover Review
Help opened on Review starts with global keys; no section has the wizard keys. The box is fixed at 70x20, so at 200x60 it still shows 18 lines of a long list, with no position indicator.
- Evidence: rail-light-80-help.txt, help-120.txt. Cause: keymap.rs:722 `help_sections`; model.rs:118 (`Review` has no scope); view/overlays.rs:631.
- Fix: add a Review section, let the height grow to 80% of the screen, use two columns from 120 columns, show `1-18 of N`.

### R-9 MEDIUM: Settings wastes space and hides the choices
Appearance uses about 9 of 33 body rows at 120x40, and about 9 of 53 at 200x60. Values can only be cycled blind: 9 themes, with 4 named and "...".
- `catppuccin` is not a valid name. With `theme = "catppuccin"` in config.toml the app loaded dusk, with no warning on screen (rail-catppuccin-200-set1). Valid names are catppuccin-mocha and catppuccin-latte.
- `tab` does nothing in Settings.
- Cause: view/settings.rs:188 and `render_appearance`; theme.rs:141 (silent fallback).
```
 ▸ Theme      ▌dusk             Preview
   Preset      light             ▸ ◇ Selected task      today
   Icons       terminal            ○ Another task       !3
   Animations  catppuccin-mocha    due -1h   @personal   ok
```

### R-10 LOW: the top bar cuts off Settings at 80 columns
Cockpit shows `,:SE`, bento shows `, Se`. In cockpit the workspace context, sync state and clock vanish too. On the Settings screen the active tab is the cut one.
- Evidence: cockpit-terminal-80-set1, empty-shut1. Cause: view/cockpit.rs:29-48; bento header.
- Fix: below 100 columns show short names, or numbers plus the active name.

### R-11 LOW: Notifications looks and behaves unlike the other overlays
Square border and `bg` fill instead of rounded and `surface`. Keys are printed in both title and footer. There is no row selection, so a fired reminder cannot be opened. The full date is repeated on each row.
- Evidence: notif-120. Cause: view/notifications.rs:115-119, 150-222.
- Fix: shared popup frame, selectable rows, `enter` opens the task, relative time.

### R-12 LOW: small text problems
- The toast "Focus started" repeats what the full-screen timer already shows; pausing adds a second toast (focus-paused-120).
- The `gr` which-key entry is cut at 44 columns (which-g-120).
- Time entries always uses `>` as its marker while other lists use `▸` (view/focus.rs:360).

Fine as they are: focus timer layout, quit prompt, Home layout preset preview, Review step bar, time entries structure.

## Onboarding checklist

Order is by dependency: planning needs triaged tasks. Keys were read in keymap.rs; items 1-6 and 8 were also pressed.

| # | Feature | Key, screen | Stored signal that it was done |
|---|---|---|---|
| 1 | Capture a task | `a` anywhere, quick-add | `tasks` has a row other than the wizard's starter task (`STARTER_TASK`, tui onboarding.rs:43) |
| 2 | Triage the Inbox | `3` then `T` | `audit_log`: entity_type=task, field=status, new_value todo, next or someday. Shows a status change, not that Triage was used |
| 3 | Plan the day | `2` or `5` then `P`, `enter` accepts | `tasks.start_at` not null; accepting wrote `audit_log` field=start_at, both rows in one batch. Manual scheduling may set it too (not checked) |
| 4 | Focus session | `2`, select a task, `f` | `focus_sessions` row with kind=work. `completed=1` if a full session is required |
| 5 | Save an article | `6` then `s` (Read later) | `feed_items.is_saved = 1` (seen going 0 to 1). Un-saving clears it |
| 6 | Arrange Home | `1` then `e` | No DB signal. Compare home.toml with the shipped presets, or store a flag |
| 7 | Connect an account | `,` then Sync tab; sign-in is a shell command (`muster auth ...`) | `sync_accounts.last_success_at` not null, or an `[integrations.*]` entry. Not tested with an account |
| 8 | Shutdown review | `7` then `s` | Nothing stored. No review table exists; needs a new flag |

Not in the list: AI (needs a key; mention it in 7), command palette (nothing stored; teach it as the way to open the checklist).

Because 6 and 8 have no signal, and 2, 3 and 5 are indirect or reversible, store a small sticky record per item (first done at, dismissed) and use the data above only to fill it in for existing users. No such table exists today.

Where to open it:
1. Palette: "Getting started (3/8)". Best main route; one item in `build_palette_state`.
2. Key `g s`: free. Existing `g` chords are gc gd gg gi gp gr gt gv gw. It shows in the `g` popup, so it is discoverable.
3. Home: a one-line "Getting started 3/8 - g s" row while incomplete, removed when done or dismissed. Better than a full tile.
4. The last page of the wizard, offering the tutorial.

Free keys, meaning bound in no scope: `0 8 9 C F I M O U W Y Z` and most punctuation, such as `*` and `;`. Free ctrl keys: a c d e f h i j l m n o p q u v w x, but avoid c, h, i, j and m (terminal meanings) and a, n, p and u (used in text inputs). Pressed `0 8 9 C O W` and `g s` on Home, and `0`, `C` and `g s` on Today, Inbox, Calendar, Feeds, Review and Settings: no visible effect. `Z` and the other letters were checked in the keymap only.

Tutorial order: 1, 2, 3, 4, then 8. It must create or triage a task before `P`, otherwise the user gets R-3.
