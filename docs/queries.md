# Muster Query Language

One filter language is used by the `/` live filter, saved views and smart lists, the command palette, the CLI, and MCP (SPEC §6.5).

```text
status:open @acme +payments #review due:<=eow -#someday
priority:>=high and (due:today or sched:today)
ext:github is:assigned updated:>-2d
text:"webhook"  est:<30m  energy:low
```

## Syntax

| Form | Meaning |
|------|---------|
| `field:value` | Equals |
| `field:>value`, `field:<value`, `field:>=value`, `field:<=value` | Comparisons (dates, priority, estimate) |
| `a b` or `a and b` | Both must match (implicit `and`) |
| `a or b` | Either matches |
| `( ... )` | Grouping |
| `-term`, `-( ... )`, `not term` | Negation |
| `word`, `"a phrase"` | Full-text search over title and description (same as `text:`) |

`and` binds tighter than `or`: `#a or #b #c` means `#a or (#b and #c)`. Keywords and field names are case-insensitive. Quote values that contain spaces or special characters (`@"my workspace"`, `text:"say \"hi\""`); a quoted `"none"` is a literal name, not the keyword.

## Fields

| Field (aliases) | Values | Operators |
|-----------------|--------|-----------|
| `status` (`st`) | `open`, `closed`, `blocked`, `inbox`, `todo`, `next`, `in_progress`, `waiting`, `someday`, `done`, `cancelled` | `:` |
| `priority` (`pri`, `prio`) | `none`, `low`, `medium`, `high`, `urgent`, `0`–`4`, `!0`–`!4` | all |
| `@slug`, `ws:` (`workspace`) | Workspace slug or name. A parent workspace includes its child workspaces. | `:` |
| `+slug`, `proj:` (`project`) | Project slug or name, or `none` | `:` |
| `#tag`, `tag:` | Tag name; `#area` also matches `#area/sub`. `tag:none` = untagged | `:` |
| `^name`, `cat:` (`category`) | Category name, or `none` | `:` |
| `due` | Date (see below), `none`, `any` | all |
| `sched` (`scheduled`) | Date, `none`, `any` | all |
| `created`, `updated` (`modified`), `completed` | Date, `none`, `any` | all |
| `est` (`estimate`) | Duration `15m`, `1h`, `1h30m`, `90` (minutes), `none`, `any` | all |
| `energy` | `low`, `medium`, `high` | `:` |
| `ext` (`external`, `provider`) | Provider name (`github`, `linear`, `jira`), `any`, `none`. Jira issues are stored under the provider id `atlassian`; `ext:jira` and `ext:atlassian` are the same filter | `:` |
| `is` | `assigned` (external item assigned to me), `blocked` (open dependency), `overdue` (open and past due: a timed due once its time has passed, a date-only due from 00:00 local time the day after its due date, so a task due today without a time is in Today, not Overdue), `external`, `recurring`, `subtask`, `deferred` (snoozed) | `:` |
| `text` (`title`) | Words or a quoted phrase | `:` |

## Dates

Relative: `today`, `tomorrow`, `yesterday`, `sow` (Monday of the current week), `eow` (end of the work week: Friday of the current week, or next Friday on Saturday and Sunday), `som` / `eom` (start / end of month), and signed offsets `-3d`, `+1w`, `+2m` (days, weeks, months). Absolute: `YYYY-MM-DD`.

The query `eow` matches the quick-add `due:eow` alias, with one exception. On a Friday after EOD (the workspace work-hours end, default 17:00), quick-add rolls to next Friday, while the query `eow` stays on this Friday, because query dates are whole calendar days.

Comparisons use the task's calendar date in your local time zone: `due:today` matches anything due today regardless of time, `due:<=eow` everything due by Friday, and `updated:>-2d` anything changed after the day two days ago. A comparison against an unset field never matches, so `-due:<today` includes undated tasks.

## Text search

`text:"webhook retry"` (or a bare `"webhook retry"`) matches when the words appear consecutively in the title or the description; the last word matches as a prefix (`text:web` finds "webhook"). Search is case-insensitive, ignores punctuation and folds diacritics on Latin letters: `text:cafe` matches "café" and `text:café` matches "cafe". Other scripts are matched as written: `й` and `и`, `が` and `か`, or `ά` and `α` are different letters. Characters that are FTS5 operators (`"`, `*`, `NEAR`, `OR`, `:`) are treated as plain words.

The TUI `/` filter evaluates `text:` in memory, while store queries, `muster ls` and palette global search use SQLite FTS5 (`unicode61` with its default `remove_diacritics=1`). The in-memory filter folds the way FTS5 does, so a query returns the same tasks in either place:

- Text is put in Unicode NFC form first, so an accent typed as a separate combining mark counts as part of its letter.
- A letter that is an ASCII letter plus exactly one mark folds to that letter (`é`, `ç`, `ş`, `ơ`, `ọ` become `e`, `c`, `s`, `o`, `o`).
- A Latin letter with two marks (Vietnamese `ệ`, `ế`, `ǖ`) or with a non-ASCII base (`ǽ`, `ǿ`) is not folded, and neither are `ø`, `ł` or `ß`. Type these as written.
- Every other script (Cyrillic, Greek, Japanese, Korean, Indic and others) is case-folded only, never stripped of marks. Exact words always match.

Known differences, all outside everyday text (an exhaustive check of every character in the Basic Multilingual Plane found no difference for Latin letters encoded in Unicode 6.1 or earlier):

- Scripts with combining vowel signs or points (Devanagari, Hebrew, Arabic): FTS5 treats those signs as word breaks and the `/` filter keeps them in the word. The exact word matches in both, but FTS5 can also match a word that differs only in those signs, and a query that stops in the middle of such a word can match in one place and not the other.
- Letters added to Unicode after version 6.1 (for example Cherokee upper case, and 34 Latin Extended-D capitals in U+A796–U+A7F5 such as `Ꞗ`) are case-folded only in the `/` filter: a task titled `QꞖQ` matches the `/` filter `qꞗq`, but `muster ls text:qꞗq` (or `text:QꞖQ`) does not find it. Compatibility characters that NFC replaces (CJK compatibility ideographs, Greek letters with oxia) are matched by their NFC form in the `/` filter and as stored in FTS5.
- Non-Latin text stored in decomposed form (for example `и` followed by a separate combining breve): FTS5 drops the mark or breaks the word at it, while the `/` filter composes it first (`й`). Text typed at a keyboard is normally composed already.

## Smart lists

The 11 built-in smart lists are saved views seeded with fixed IDs (store migration `0002`). They can be applied from the command palette (`gv`) and their queries can be edited; they cannot be renamed or deleted.

Like every active view, smart lists and saved views hide snoozed tasks (`defer_until` still in the future) and deleted tasks, in the TUI and in the store query path alike. A snoozed task reappears once its `defer_until` passes.

| Smart list | Query | Sort |
|------------|-------|------|
| Next up | `status:open -status:inbox -status:waiting -status:someday -is:blocked` | urgency |
| Today | `status:open (due:today or sched:<=today)` | urgency |
| Overdue | `is:overdue` | due |
| This week | `status:open (due:<=eow or sched:<=eow)` | due |
| Waiting | `status:waiting` | manual |
| Someday | `status:someday` | manual |
| No due date | `status:open -status:someday due:none` | urgency |
| Quick wins | `status:open -is:blocked est:<15m` | urgency |
| Low energy | `status:open -is:blocked energy:low` | urgency |
| Assigned to me (external) | `status:open is:assigned` | urgency |
| Recently completed | `status:done completed:>=-7d` | completed |

The `urgency` sort uses the SPEC §5.5 score. Its due-proximity term measures a date-only due
against the end of its local day (the same rule as `is:overdue`), so a task due today without a
time scores slightly below 1.0 of that term until the day is over; a timed due scores 1.0 from
its time. The end of the day is taken as 24 hours after the due date's local midnight, so on a
day with a DST change (23 or 25 hours) the term reaches 1.0 up to an hour early or late. This
moves the score by at most about 0.04 (at the default weight of 12) and never changes
`is:overdue`.

## Saved views

A saved view stores a name, a query, a layout (`list`, `board`, `tree`), and an optional sort. In the TUI, set a `/` filter (optionally on top of an active view), then run `View: Save current filter as view...` from the palette; the current layout is saved with it. `View: Edit active view query...` validates the query before saving, and every create / edit / rename / delete is recorded in the AuditLog and can be undone with `u`.

## Live filter and errors

`/` opens the filter prompt and applies the query on every keystroke. If the text does not parse, the prompt shows the error (for example ``missing `)` for `(` at column 12``) and the list shows the filter you had before opening the prompt (the title reads `[query error: previous filter]`), never a half-typed prefix; `enter` stays in the prompt until the query is fixed, and `esc` restores the filter you had before opening the prompt. On the Tasks screen the filter is combined with the active saved view.

## Global search

In the command palette, type `/` followed by words to search tasks (title, description), calendar events (title, location), and feed items (title, summary, author) with SQLite FTS5. Each word matches as a prefix and all words must match. Choosing a task opens it on the Tasks screen.

## Safety

Queries are compiled to SQL with every value bound as a parameter; values are never spliced into SQL text. FTS5 match strings are rebuilt from plain words and quoted.
