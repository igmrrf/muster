# Quick-Add Parser Test Fixtures (v1)

Canonical example inputs and expected parses for `muster-core`'s deterministic quick-add parser ([SPEC.md §6.1](../SPEC.md#61-quick-add-capture)).

## Reference Test Environment

Unless a fixture specifies otherwise:

- **Reference `now`**: `2026-12-15T10:00:00+01:00` (Tuesday, 15 Dec 2026; local timezone `Europe/Lagos` / `UTC+01:00`)
- **Active Context**: `All` (CLI default or TUI "All" view)
- **`default_workspace`**: `personal`
- **Workspace work-hours end (`eod`)**: `17:00`
- **Known Workspaces**: `personal`, `umbrella`, `umbrella/api-service` (`ai = false`), `client-acme`
- **Known Projects**: `payments` (in `umbrella`), `Q1 Plan` (in `umbrella`), `taxes` (in `personal`)
- **Known Categories**: `Technical`, `Research`, `Reviews`, `Meetings`, `Admin`, `Errand`, `Health`, `Finance`
- **Known Tags**: `review`, `calls`, `area/backend`, `kyb`, `urgent-fix`
- **Known Task IDs**: `12`, `15`, `123`

## Fixtures (34 Cases)

### 1. Basic Capture & Defaults

#### F01 — Plain title (Context = `All`)
- **Input**: `Buy coffee beans`
- **Expected**:
  - `title`: `"Buy coffee beans"`
  - `workspace`: `personal` (fallback `default_workspace`)
  - `status`: `inbox`
  - `priority`: `0`

#### F02 — Plain title inherits single-workspace Context
- **Context**: `umbrella`
- **Input**: `Rotate webhook signing secret`
- **Expected**:
  - `title`: `"Rotate webhook signing secret"`
  - `workspace`: `umbrella` (inherited from active Context)
  - `status`: `inbox`
  - `priority`: `0`

#### F03 — Explicit workspace overrides active Context (including nested `@parent/child`)
- **Context**: `personal`
- **Input**: `Fix retry jitter @umbrella/api-service +payments #area/backend !3`
- **Expected**:
  - `title`: `"Fix retry jitter"`
  - `workspace`: `umbrella/api-service`
  - `project`: `payments`
  - `tags`: `["area/backend"]`
  - `priority`: `3`
  - `status`: `inbox`

#### F04 — Full token line (SPEC §6.1 example 1)
- **Input**: `Review webhook PR @umbrella +payments #review !3 due:fri 5pm ~45m every:weekday`
- **Expected**:
  - `title`: `"Review webhook PR"`
  - `workspace`: `umbrella`
  - `project`: `payments`
  - `tags`: `["review"]`
  - `priority`: `3`
  - `due_at`: `2026-12-18T17:00:00+01:00` (`due_has_time = true`)
  - `estimate_min`: `45`
  - `recurrence`: `{ mode: fixed, rrule: "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR" }`
  - `status`: `inbox`

#### F05 — Category, scheduled date, estimate, energy (SPEC §6.1 example 3)
- **Input**: `Write Q1 plan ^Admin sched:mon est:2h energy:high`
- **Expected**:
  - `title`: `"Write Q1 plan"`
  - `workspace`: `personal`
  - `category`: `Admin`
  - `scheduled_for`: `2026-12-21`
  - `estimate_min`: `120`
  - `energy`: `high`
  - `status`: `todo` (upgraded from `inbox` because `sched:` is set)

---

### 2. Priority, Estimates & Energy

#### F06 — Bang-count priority shorthands
- **Input**: `Check staging alerts !! ~1h30m`
- **Expected**:
  - `title`: `"Check staging alerts"`
  - `priority`: `2`
  - `estimate_min`: `90`
  - `status`: `inbox`

#### F07 — Word priority aliases (case-insensitive)
- **Input**: `Patch auth middleware !URGENT energy:MED`
- **Expected**:
  - `title`: `"Patch auth middleware"`
  - `priority`: `4`
  - `energy`: `med`
  - `status`: `inbox`

#### F08 — Explicit zero priority
- **Input**: `Clean desk !0 ~15m`
- **Expected**:
  - `title`: `"Clean desk"`
  - `priority`: `0`
  - `estimate_min`: `15`
  - `status`: `inbox`

---

### 3. Dates, Aliases & Time Blocks

#### F09 — Date-only `due:` vs timed `due:`
- **Input**: `Submit VAT return @personal ^Finance due:2026-12-20`
- **Expected**:
  - `title`: `"Submit VAT return"`
  - `workspace`: `personal`
  - `category`: `Finance`
  - `due_at`: `2026-12-20` (`due_has_time = false`)
  - `status`: `inbox`

#### F10 — Muster date aliases (`eod`, `eow`, `eom`, `noon`, `+3d`)
- **Input**: `Send invoice @client-acme due:eow`
- **Expected**:
  - `title`: `"Send invoice"`
  - `workspace`: `client-acme`
  - `due_at`: `2026-12-18` (`due_has_time = false`, Friday of current week)

#### F11 — Relative offset `due:+3d` and `defer:next mon`
- **Input**: `Follow up on KYB docs #kyb due:+3d defer:next mon`
- **Expected**:
  - `title`: `"Follow up on KYB docs"`
  - `tags`: `["kyb"]`
  - `due_at`: `2026-12-18` (`due_has_time = false`)
  - `defer_until`: `2026-12-21T00:00:00+01:00` (date-only `defer:` is the start of that day)

#### F12 — `due:eod` uses workspace work-hours end
- **Input**: `Reply to legal @umbrella due:eod`
- **Expected**:
  - `title`: `"Reply to legal"`
  - `workspace`: `umbrella`
  - `due_at`: `2026-12-15T17:00:00+01:00` (`due_has_time = true`)

#### F13 — Bare date + time block sets `scheduled_for` and `TimeBlock`, not `due_at` (SPEC §6.1 example 2)
- **Input**: `Call Ada about contract tomorrow 3pm-3:30pm @personal #calls`
- **Expected**:
  - `title`: `"Call Ada about contract"`
  - `workspace`: `personal`
  - `tags`: `["calls"]`
  - `due_at`: `None`
  - `scheduled_for`: `2026-12-16`
  - `time_block`: `{ start: "2026-12-16T15:00:00+01:00", end: "2026-12-16T15:30:00+01:00" }`
  - `estimate_min`: `30` (derived from time-block duration)
  - `status`: `todo`

#### F14 — Time block without date defaults to today; explicit `~` overrides derived duration
- **Input**: `Deep work on parser 14:00-16:00 ~90m`
- **Expected**:
  - `title`: `"Deep work on parser"`
  - `scheduled_for`: `2026-12-15`
  - `time_block`: `{ start: "2026-12-15T14:00:00+01:00", end: "2026-12-15T16:00:00+01:00" }`
  - `estimate_min`: `90` (explicit `~90m` wins over 120m range)
  - `status`: `todo`

#### F15 — Standalone bare date at end of title sets `due_at`
- **Input**: `Renew SSL cert fri 5pm`
- **Expected**:
  - `title`: `"Renew SSL cert"`
  - `due_at`: `2026-12-18T17:00:00+01:00` (`due_has_time = true`)
  - `status`: `inbox`

#### F16 — Bare date at start of title sets `due_at`
- **Input**: `tomorrow Prepare board deck @umbrella`
- **Expected**:
  - `title`: `"Prepare board deck"`
  - `workspace`: `umbrella`
  - `due_at`: `2026-12-16` (`due_has_time = false`)

#### F17 — Bare date ignored when `due:` is already specified
- **Input**: `Review tomorrow migration plan due:fri`
- **Expected**:
  - `title`: `"Review tomorrow migration plan"` (`tomorrow` kept verbatim because `due:` is present and `tomorrow` is interior)
  - `due_at`: `2026-12-18` (`due_has_time = false`)

#### F18 — Ambiguous prose words and bare years are NOT extracted as dates
- **Input**: `May need to fix 2025 tax export @personal`
- **Expected**:
  - `title`: `"May need to fix 2025 tax export"`
  - `workspace`: `personal`
  - `due_at`: `None`

#### F19 — `on:` alias for `sched:`
- **Input**: `Draft architecture RFC on:thu ~1h`
- **Expected**:
  - `title`: `"Draft architecture RFC"`
  - `scheduled_for`: `2026-12-17`
  - `estimate_min`: `60`
  - `status`: `todo`

#### F20 — Greedy `due:` stops at non-date title words
- **Input**: `due:fri Review release notes`
- **Expected**:
  - `title`: `"Review release notes"`
  - `due_at`: `2026-12-18` (`due_has_time = false`)

---

### 4. Recurrence (`every:` / `every!:`)

#### F21 — Fixed interval recurrence
- **Input**: `Pay AWS bill ^Finance due:2026-12-31 every:month on 1`
- **Expected**:
  - `title`: `"Pay AWS bill"`
  - `category`: `Finance`
  - `due_at`: `2026-12-31` (`due_has_time = false`)
  - `recurrence`: `{ mode: fixed, rrule: "FREQ=MONTHLY;BYMONTHDAY=1" }`

#### F22 — `after_completion` recurrence (`every!:`)
- **Input**: `Water plants @personal every!:3d`
- **Expected**:
  - `title`: `"Water plants"`
  - `workspace`: `personal`
  - `recurrence`: `{ mode: after_completion, rrule: "FREQ=DAILY;INTERVAL=3" }`

#### F23 — Multi-weekday and ordinal monthly recurrence
- **Input**: `Team standup prep every:mon,wed,fri`
- **Expected**:
  - `title`: `"Team standup prep"`
  - `recurrence`: `{ mode: fixed, rrule: "FREQ=WEEKLY;BYDAY=MO,WE,FR" }`

#### F24 — Ordinal monthly recurrence (`month on 1st mon`)
- **Input**: `Security dependency audit @umbrella every:month on 1st mon`
- **Expected**:
  - `title`: `"Security dependency audit"`
  - `workspace`: `umbrella`
  - `recurrence`: `{ mode: fixed, rrule: "FREQ=MONTHLY;BYDAY=1MO" }`

#### F25 — Unrecognised recurrence phrase triggers ambiguity warning
- **Input**: `Quarterly review every:first business day of quarter`
- **Expected**:
  - `title`: `"Quarterly review"`
  - `recurrence`: `None`
  - `warnings`: `["Unrecognised recurrence expression: 'first business day of quarter' (use ctrl-a AI parse or detail editor)"]`
  - `has_ambiguity`: `true`

---

### 5. Waiting, Dependencies & Descriptions

#### F26 — `wait:` sets `waiting_on` and status `waiting` (quoted multi-word)
- **Input**: `Contract redlines wait:"Ada Lovelace" @umbrella`
- **Expected**:
  - `title`: `"Contract redlines"`
  - `workspace`: `umbrella`
  - `waiting_on`: `"Ada Lovelace"`
  - `status`: `waiting`

#### F27 — `dep:` accepts `#id`, bare `id`, comma list, and repeated tokens
- **Input**: `Deploy v2 API dep:#12,15 dep:123 dep:999`
- **Expected**:
  - `title`: `"Deploy v2 API"`
  - `depends_on`: `[12, 15, 123]`
  - `warnings`: `["Unknown dependency task #999"]`

#### F28 — `//` terminates token parsing; URLs are unaffected
- **Input**: `Fix webhook crash https://sentry.io/issues/42 @umbrella // ping @ada about #482 due:tomorrow`
- **Expected**:
  - `title`: `"Fix webhook crash https://sentry.io/issues/42"`
  - `workspace`: `umbrella`
  - `description`: `"ping @ada about #482 due:tomorrow"`
  - `due_at`: `None`
  - `tags`: `[]`

---

### 6. Sigil Collisions, Escaping & Quoting

#### F29 — Numeric `#482` and email addresses stay literal
- **Input**: `Review PR #482 and email ops@umbrella.example #review`
- **Expected**:
  - `title`: `"Review PR #482 and email ops@umbrella.example"`
  - `tags`: `["review"]`

#### F30 — Backslash escaping forces sigils into title; quoted multi-word project
- **Input**: `Ask \@ada about \#general +"Q1 Plan" @umbrella`
- **Expected**:
  - `title`: `"Ask @ada about #general"`
  - `workspace`: `umbrella`
  - `project`: `"Q1 Plan"`

---

### 7. Duplicates, Unknown Entities & Validation Errors

#### F31 — Duplicate single-valued tokens: last wins + warning; tags accumulate & deduplicate
- **Input**: `Ship release @umbrella @personal !2 !4 #review #kyb #review`
- **Expected**:
  - `title`: `"Ship release"`
  - `workspace`: `personal`
  - `priority`: `4`
  - `tags`: `["review", "kyb"]`
  - `warnings`: `["Duplicate @workspace: using @personal (overrode @umbrella)", "Duplicate priority: using !4 (overrode !2)"]`

#### F32 — Unknown `#tag` auto-creates; unknown `+project` / `@workspace` / `^category` flagged
- **Input**: `Audit ledger @umbrela +billing #ledger-v2 ^Ops`
- **Expected**:
  - `title`: `"Audit ledger"`
  - `tags`: `[{ name: "ledger-v2", is_new: true }]` (auto-created on save in both TUI and CLI)
  - `unresolved`:
    - `workspace`: `"umbrela"` (suggestion: `"umbrella"`; TUI prompts confirm/fix, CLI fails unless `--create`)
    - `project`: `"billing"` (TUI prompts create under resolved workspace, CLI fails unless `--create`)
    - `category`: `"Ops"` (TUI prompts confirm/fix, CLI fails unless `--create`)

#### F33 — Empty title after token extraction is a validation error
- **Input**: `@umbrella !3 due:tomorrow`
- **Expected**:
  - `error`: `"Title cannot be empty"` (blocks save in TUI; non-zero exit in CLI)

#### F34 — Privacy gate on AI fallback (`workspace.ai = false`)
- **Context**: `umbrella/api-service` (`ai = false`)
- **Input**: `Investigate latency spike sometime next sprint`
- **Expected**:
  - `title`: `"Investigate latency spike sometime next sprint"`
  - `workspace`: `umbrella/api-service`
  - `ai_fallback_allowed`: `false` (`ctrl-a` in TUI disabled with privacy indicator; `mr add --ai` fails with privacy error)

---

## Hardening Regression Cases (ticket 27)

These cases come from the ticket 04 audit. They are not part of the 34 canonical fixtures above; they are encoded in `crates/muster-core/tests/quick_add_hardening.rs` and the grammar-aware property tests in `crates/muster-core/tests/quick_add_grammar_props.rs`. Same reference environment.

| Input | Expected |
|-------|----------|
| `Task due:next week 9AM` (also `sched:`, `on:`, `defer:`) | `title`: `"Task"`; `due_at`: `2026-12-22T09:00` (`due_has_time = true`); never panics, including while typed character by character |
| `Task due:m0A` | `title`: `"Task due:m0A"`; no date (not date vocabulary) |
| `Task due:next week 5abcdefghijklmnop` | `title`: `"Task 5abcdefghijklmnop"`; `due_at`: `2026-12-22` (date only) |
| `Task due:5pm Call bank` | `title`: `"Task Call bank"`; `due_at`: `2026-12-15T17:00` |
| `due:5pm Call bank` | `title`: `"Call bank"`; `due_at`: `2026-12-15T17:00` |
| `Task due:5 pm tomorrow` | `title`: `"Task"`; `due_at`: `2026-12-16T17:00` |
| `Call bank due:tomorrow 5 PM` | `title`: `"Call bank"`; `due_at`: `2026-12-16T17:00` |
| `Task due:friday next week 9AM` | `title`: `"Task"`; `due_at`: `2026-12-25T09:00` |
| `Task due:9` | `title`: `"Task due:9"`; no date (a bare number is not a year) |
| `Task due:9am next week` (also `sched:`, `on:`, `defer:`; `9 am`, `at 9am`, `noon`) | `title`: `"Task"`; `due_at`: `2026-12-22T09:00` (a time before a date phrase takes the phrase's date) |
| `Task due:5pm last friday` | `title`: `"Task"`; `due_at`: `2026-12-11T17:00` |
| `Task due:5pm week` | `title`: `"Task week"`; `due_at`: `2026-12-15T17:00` (a bare unit after a time is not a date) |
| `Task due:friday last week` | `title`: `"Task"`; `due_at`: `2026-12-11` (date only) |
| `Task due:next week at 9am` | `title`: `"Task"`; `due_at`: `2026-12-22T09:00` |
| `Pay rent every:month on 32` | `title`: `"Pay rent"`; `recurrence`: none; `has_ambiguity = true`; warning `Unrecognised recurrence expression: 'month on 32' …` |
| `Task tomorrow 2:00-3:00` (US Eastern, now `2027-03-13`) | block starts `03:00`; `has_ambiguity = true`; warning `Local time 2027-03-14 02:00 does not exist (DST change); using 03:00` |
| `Task //` | `title`: `"Task"`; `description`: none |
| `Call mom in 2h` | `title`: `"Call mom in 2h"`; no date (bare dates accept only `in N d/w`; `due:in 2h` still works) |

Greedy date values hand only leading date-vocabulary words to `interim` (weekday and month names, clock times, numbers, numeric dates, and `now`, `today`, `tomorrow`, `yesterday`, `next`, `last`, `this`, `ago`, `am`, `pm` and unit words). They stop at the first other word.

## Polish Regression Cases (ticket 28)

Same reference `now` (Tue 2026-12-15 10:00, UTC+01:00). Pinned by `crates/muster-core/tests/quick_add_polish.rs`.

| Input | Expected |
|-------|----------|
| `Task due:9am 12.20` | `title`: `"Task 12.20"`; `due_at`: `2026-12-15T09:00` (a two-part dotted number is a decimal, not a time or date) |
| `Task due:3.14` | `title`: `"Task due:3.14"`; no date |
| `Task due:9am next week 5pm` | `title`: `"Task next week 5pm"`; `due_at`: `2026-12-15T09:00`; `has_ambiguity = true`; warning `due: did not use 'next week 5pm' (kept in the title); check the date` |
| `Task due:jan` / `due:may` / `due:june` | `title`: `"Task"`; the 1st of the next such month (`2027-01-01`, `2027-05-01`, `2027-06-01`), never a past month start |
| `Task due:dec` / `Task due:9am dec` (the current month, after the 1st) | `due_at`: `2027-12-01` (next year); `has_ambiguity = true`; warning `due:dec is the current month, so it means 2027-12-01 (next year); check the date`. `due:dec 1` (an explicit day) and a bare month typed on its 1st do not warn |
| `Task due:feb 29` / `Task due:march 32` | the next 1 Feb / 1 Mar; `title` keeps the day (`"Task 29"`); `has_ambiguity = true`; warning `due: did not use '29' …` |
| `Watch the sun` | `title`: `"Watch the"`; `due_at`: `2026-12-20` (accepted: a trailing weekday word is a conservative bare date, §6.1; the preview shows the chip. Keep the word with any `due:` value or mid-title) |

Two-part dotted numbers (`12.20`, `3.14`, `1.5`) are never date vocabulary.
