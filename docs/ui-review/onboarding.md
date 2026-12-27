# Onboarding redesign

Logged for later. Not implemented.

## Problem

The wizard (`crates/muster-tui/src/onboarding.rs`, `view/onboarding.rs`, SPEC §12.5) puts about nine decisions
into four steps, so each screen stacks several headings, options and notes. Below 90 columns the other steps
in the header shrink to bare dots. Goal: one clear question per screen, clear options and a clear position,
like the powerlevel10k wizard.

## Approved by the user

Seven steps, one question each:

| Step | Question | Options |
|---|---|---|
| 1. Icons | Which row looks right? | nerd, unicode, ascii, each showing its own sample |
| 2. Theme | Which colours? | Built-in themes, live preview |
| 3. Layout | Which layout? | rail, bento, cockpit, live preview |
| 4. Workspaces | Separate work from personal? | Just Personal, or add one: name, then kind, then "add another?" |
| 5. Shell | Add the `mr` shortcut to the shell rc file? | No (default), or yes; exact lines shown |
| 6. Reminders | Run Muster in the background? | No (default), or yes |
| 7. First task | What do you need to do? | One input, live chips |

Navigation: `j`/`k` or up/down moves between options; `h`/`l` or left/right goes back and forward.
After setup the flow continues into an optional tutorial, because Muster offers more than adding tasks.

## Proposed, not yet confirmed

- A review screen after step 7: all choices, plus the detected AI keys and `gh`. Enter applies.
  It then offers "Take the tour" or "Go to Home".
- Enter also goes forward. Number keys only move the highlight.
- On text inputs (workspace name, first task) letters type and left/right moves the cursor; Enter goes forward.
- Esc goes back everywhere. `ctrl-c` skips setup after a confirmation. Today Esc skips the whole setup from any screen.
- Steps that do not apply are dropped and the total shrinks (for example step 5 with `--no-shell`).
- Pressing Enter through every step never edits the rc file or installs the daemon.
- `OnboardingChoices` keeps its shape, so the CLI save code should not need to change.
- SPEC §12.5 must be updated: it mandates four steps and Esc as skip.

Screen skeleton:

```text
  Muster setup                                             Step 3 of 7 · Layout
  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────

  Which layout do you want?
  You can change this later in Settings.

  > 1  Rail      Slim sidebar, one main list
    2  Bento     Tiled panels
    3  Cockpit   Dense, everything visible

  ┌ Preview ─────────────────────────────────────────────────────────────────┐
  │                                                                          │
  └──────────────────────────────────────────────────────────────────────────┘

  ↑/↓ or 1-3 choose    enter continue    esc back
```

## Checklist and tour

Requested by the user: a checklist that can be called up while the top features have not all been tried,
and an optional tutorial after onboarding.

Proposed design, treating both as one feature:

- The tour walks through the checklist items in order on the real screens. Each shows the goal and the key,
  and moves on once the user has done it. Leaving early keeps the unfinished items in the checklist.
- The checklist opens from the command palette. A small Home tile shows progress until finished or dismissed.
- Items tick themselves when the feature is used, with or without the tour.
- Items suggested by the settings review, in order: capture (`a`), triage (`3`, `T`), plan day (`2` or `5`, `P`),
  focus (`2`, `f`), save an article (`6`, `s`), arrange Home (`1`, `e`), connect an account (`,` Sync tab, plus
  `muster auth` in the shell), shutdown review (`7`, `s`).
- Detection: the first five and connecting an account have stored signals, some indirect (the account one is
  untested). Arranging Home needs a `home.toml` comparison. The shutdown review stores nothing. The review
  recommends a small permanent "done" record per item.
- Suggested key: `g s`, which is free. Details and the full table are in [rest.md](rest.md).
