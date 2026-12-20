# AI providers, privacy, consent and budget

Muster's AI support is optional and provider-agnostic (SPEC §10, §10.2; ADR-0008). This page
covers the foundation in `muster-ai`: providers and credentials, routing, the privacy guard,
consent and payload preview, and the monthly budget. The AI features themselves (brief,
summaries, digest, NL capture, plan re-roll, breakdown, Ask Muster) build on it.

With no provider configured, AI stays silently inactive: nothing is sent and nothing breaks.

## Providers

Three hand-rolled wire adapters sit behind one `AiProvider` trait:

| Adapter | Endpoint | Auth | Streaming |
|---------|----------|------|-----------|
| `anthropic` | `POST {base}/v1/messages` | `x-api-key`, `anthropic-version: 2023-06-01` | SSE `content_block_delta` |
| `openai_compat` | `POST {base}/chat/completions` | `Authorization: Bearer …`, or none (`auth = "none"`) | SSE `data: {…}` … `data: [DONE]` |
| `gemini` | `POST {base}/v1beta/models/{model}:generateContent` (`:streamGenerateContent?alt=sse`) | `x-goog-api-key` | SSE `data: {…}` |

Seven presets ship built in:

| Id | Adapter | Base URL | Key env var | Default model | Budget |
|----|---------|----------|-------------|---------------|--------|
| `anthropic` | anthropic | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` | `claude-opus-5-5` | counted |
| `openai` | openai_compat | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `gpt-5.1` | counted |
| `gemini` | gemini | `https://generativelanguage.googleapis.com` | `GEMINI_API_KEY` | `gemini-2.5-pro` | counted |
| `xai` | openai_compat | `https://api.x.ai/v1` | `XAI_API_KEY` | `grok-4` | counted |
| `deepseek` | openai_compat | `https://api.deepseek.com` | `DEEPSEEK_API_KEY` | `deepseek-chat` | counted |
| `openrouter` | openai_compat | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `openrouter/auto` | counted |
| `ollama` | openai_compat | `http://localhost:11434/v1` | none (`auth = "none"`) | set `default_model` | not counted |

Model ids are configuration, never logic. Every cloud preset ships a default model: `anthropic`
uses `claude-opus-5-5` (SPEC §10.2), and the others use each provider's general-purpose model
as known in 2025-12. Providers rename models, so override any of them with
`[ai.providers.<id>] default_model` (or `ai.model`, or a per-feature `model`). `ollama` has no
default. Until one is set (or if you clear a default with `default_model = ""`), routing to
that provider fails with an actionable message:
`no model configured for ollama: set [ai.providers.ollama] default_model`.

### Custom endpoints

Any `[ai.providers.<id>]` table overrides fields of a preset, or defines a new endpoint (LM
Studio, vLLM, LiteLLM, a corporate gateway). A custom endpoint needs `base_url`. `kind` defaults
to `openai_compat`.

```toml
[ai.providers.lmstudio]
kind = "openai_compat"
base_url = "http://localhost:1234/v1"
auth = "none"                    # unauthenticated local server: no key, not counted
default_model = "qwen2.5-14b-instruct"
structured_outputs = "json_object"   # or "json_schema"
supports_reasoning_effort = false

[ai.providers.corp]
base_url = "https://llm.example.com/v1"
api_key_env = "CORP_LLM_KEY"      # env var checked before the Keychain
default_model = "corp-large"
count_toward_budget = true
```

Provider ids are lower-case `[a-z0-9_-]`, at most 32 characters.

## Get an API key

| Provider | Where to create a key |
|----------|-----------------------|
| `anthropic` | <https://console.anthropic.com/settings/keys> |
| `openai` | <https://platform.openai.com/api-keys> |
| `gemini` | <https://aistudio.google.com/apikey> |
| `xai` | <https://console.x.ai> (API Keys) |
| `deepseek` | <https://platform.deepseek.com/api_keys> |
| `openrouter` | <https://openrouter.ai/settings/keys> |
| `ollama` | No key. Install Ollama, pull a model (`ollama pull <model>`) and set `[ai.providers.ollama] default_model`. |

Cloud providers bill your account for usage; the monthly budget below caps how many tokens
Muster spends.

Quick setup with one provider:

```sh
muster auth ai anthropic       # paste the key, then Enter; verified, then stored in the Keychain
muster auth ai                 # check: anthropic shows `Keychain`, features route to it
muster summary --daily         # first AI call: asks for consent once, then streams
```

With a local model only:

```toml
[ai]
provider = "ollama"

[ai.providers.ollama]
default_model = "llama3.1:8b"   # any model you pulled
```

## Credentials

The lookup order for each provider is the env var first, then the macOS Keychain (service
`"muster"`, account `ai_<id>_api_key`). Keys are only handled as `SecretString`. They never
appear in `config.toml`, SQLite, logs, `--json` output, previews or error messages (provider
error bodies are scrubbed).

```sh
muster auth ai                 # every provider: credential source + routing per feature
muster auth ai anthropic       # paste the key (hidden), verify, store in the Keychain
muster auth ai corp --no-verify
```

`muster auth ai <provider>` reads one line from stdin. On a terminal the prompt goes to stderr
and echo is off. The key is verified with the provider's model-list endpoint
(`GET /v1/models`, `GET /models` or `GET /v1beta/models`), which spends no tokens. A rejected
key (`401` / `403`) exits `1` and nothing is stored. A network failure exits `3`; store the key
anyway with `--no-verify`. When the provider's env var is also set, the output notes that the
env var takes precedence.

## Routing

- **Provider:** `--provider` (one-shot, later AI commands) > `[ai.features.<name>] provider` >
  `ai.provider`.
- **`auto`** (the default): the first provider with a credential and a usable model, in the
  order `anthropic` → `openai` → `gemini` → `xai` → `deepseek` → `openrouter`. A provider with
  a key but no model (its default cleared) is skipped for a later one. If no provider with a key
  has a model, routing reports "no model configured" for the first one with a key. `ollama` and
  custom endpoints are never auto-selected and never probed.
- **Model:** `--model` > `[ai.features.<name>] model` > `ai.model` > the provider's
  `default_model`. `ai.model` only applies when the provider was not overridden for the feature
  or the call, so a global Claude model never leaks to another provider.
- **Effort:** `[ai.features.<name>] effort` > the feature default (`parse` / `digest` low,
  `plan` high, the rest medium). It maps to `output_config.effort` (Anthropic, adaptive
  thinking), `generationConfig.thinkingConfig.thinkingLevel` (Gemini) and `reasoning_effort`
  (OpenAI-compatible, only when `supports_reasoning_effort = true`; built in only for `openai`).
- `ai.enabled = false` turns everything off. `[ai.features.<name>] enabled = false` turns off
  one feature.

Structured output uses each adapter's native mode: Anthropic `output_config.format`, Gemini
`responseMimeType` + `responseSchema`, and OpenAI-compatible `response_format` (`json_schema`
for `openai` / `xai` / `openrouter`, `json_object` for `deepseek` / `ollama` / custom, overridable
with `structured_outputs`). Markdown code fences are stripped before JSON parsing.

## Requests, timeouts and retries

- Prompts put the stable system prompt first (an Anthropic cache breakpoint marks it) and the
  volatile redacted context and request last.
- Connect timeout `10s`. Response and stream-idle timeout `60s` (`90s` for a `high`-effort
  `plan`).
- One jittered retry on `429`, `529` and `5xx`. The retry waits `retry-after` when the provider
  sends it (up to 30 s; longer waits fail without retrying), otherwise 1–2 s. There is never a
  retry on `400`, `401`, `403` or any other `4xx`.
- `esc` cancels an in-flight request immediately, including during the retry wait or
  mid-stream. A cancelled request records no `ai_usage` row: the wire adapters report token
  usage only with a complete response, so input tokens a provider may still bill for a
  cancelled stream are not counted toward the budget (a small under-count).
- Termination reasons normalize to `FinishReason`: `Stop`, `MaxTokens`, `Refusal` or `Other`.

## Privacy guard

Every payload is built by one guard, and the preview shows exactly what it produced.

- **Eligibility:** a workspace is eligible only when its resolved `ai = true` *and* its resolved
  `ai_provider` pin (if any) equals the active provider. Children inherit both settings.
  `company` and `client` workspaces default to `ai = false`. `ai = false` is enforced for every
  provider, local `ollama` included.
- **Exclusion:** tasks, notes, titles, projects and workspace names of excluded workspaces never
  enter a payload. Their calendar events that block time (`blocks_planner`, not cancelled, not
  transparent: the planner's own rule) become anonymous intervals
  (`{"title": "Busy", "start": …, "end": …}`). Their other events are omitted. Time blocks
  (`start_at` / `end_at`) of their tasks inside the request's own period become `Busy` too.
- **Busy shaping:** `Busy` intervals are rounded to 15 minutes (start down, end up), merged when
  they overlap or touch, and capped at 50, so the payload shows when time is taken but not how
  many meetings an excluded workspace has or their exact times.
- **Hidden calendars:** events of calendars with `visible = false` are never described, even in
  an eligible workspace. Every event loader except plan assist's reads only visible calendars (the
  digest sends no events at all), so outside plan assist hidden events are left out of the
  payload entirely, not even as `Busy`. As a second line of defence, the guard itself masks any hidden event
  that reaches it: one that blocks time becomes an anonymous `Busy`, any other is dropped. Plan
  assist is the exception (see below): the planner counts hidden events as busy, so they are
  sent like any other event there.
- **Field stripping (even when eligible):** no credentials, no `AuditLog`, no event locations or
  meeting links, and attendee *counts* instead of emails. Free text (titles, notes) has local
  file paths replaced with `[path]`, emails with `[email]`, links with `[link]` and key-like
  tokens with `[secret]`. Path redaction is deliberately greedy: a path is recognised anywhere
  in a word (`see:/Users/…`, `path=~/…`, `(./x)`, quotes, `C:\…`, `C:/…`, `\\host\…`,
  `file:` URLs, `a/b/c`, `dir/file.ext`). For a rooted path (or one that reaches a file
  extension), everything from its start to the end of the clause becomes one `[path]`, so paths
  with spaces never leak a fragment. The clause ends at a line break, at the closing bracket or
  quote that balances an opener right before the path (`(/a/My (old) dir/x)` is one path), or at
  `, ; . ! ? :` followed by a space, unless a later word on the same line before the next clause
  end still contains a separator (`/Users/a/Smith, John Contracts/x.pdf` is one path). A bare
  `a/b/c` word with no root and no file extension (`Mon/Wed/Fri gym`) is redacted as one word
  and the prose after it is kept, unless a later word in the same clause still contains a
  separator and a letter (`src/c/d.rs`, or `Corp/notes` in `Projects/Clients/Acme Corp/notes`):
  then the run extends to it, so a spaced folder name never leaves its tail in clear text.
  Common prose pairs (`and/or`, `w/o`, `n/a`, `c/o`, `he/she`, `yes/no`, `on/off`, `TCP/IP`,
  `I/O` and a few more) and number pairs (`1/2`, `24/7`) do not extend the run. A
  one-separator word followed by a bare path or another slash word with a letter in the same
  clause starts the run, so `docs/Acme Corp/plan.md` and `docs/Acme Corp/plan` each become one
  `[path]`. Over-redaction is preferred to leaking a path fragment: ordinary words after a
  path, or between two slash words such as `Mon/Wed/Fri gym with Sam/Bob` or
  `Sam/Bob lunch with Ann/Lee`, may still be redacted. Known limit: an unrooted path whose
  last folder name contains a space and has no separator after it cannot be told from prose,
  so `Projects/Clients/Acme Corp notes` becomes `[path] Corp notes`. Write such paths with a
  root (`~/Projects/…`) or a file name at the end to have them redacted whole.
- **Nothing eligible:** the call declines with `AI off for <context>` and points to
  Settings → Workspaces.

## Consent and preview

A one-time consent dialog names the provider and its endpoint, what leaves the machine (task and
event counts, Busy intervals), which workspaces are excluded and why, and what is never sent.
It appears:

- on the first AI request ever,
- for the first request to an external (non-loopback) provider not used before,
- when a workspace became eligible since the last consent (for example flipped from
  `ai = false` to `ai = true`).

Consent is stored per provider in SQLite (`ai_consent`, with the workspace ids it covered).
Turning a workspace's effective `ai` off (directly, or through its parent) removes it from every
stored grant, so turning it back on asks again. A grant given in the current session adds its
workspaces to the provider's earlier grant; a narrower call never shrinks it.

The dialog title is the scope pill: `AI · Anthropic · Personal · 1 workspace excluded`.
`ctrl-p` in the dialog shows the exact request before it is sent: method, URL, headers (keys as
`[REDACTED]`) and the pretty-printed JSON body. With `ai.always_preview = true`, every request
stops at the preview; `enter` sends. CLI commands get the same inspector with `--preview`.

## Monthly budget and usage

Each completed request adds a row to `ai_usage` with the provider, model, feature, input,
output and cache-read tokens, and whether it counts toward the budget. Input excludes cache
reads, normalized across providers. Prompts, payloads and keys are never stored.

- **Budget:** `ai.monthly_token_budget` (default 5,000,000) per calendar month (local time),
  summed across cloud providers as `input + output + cache_read × ai.cache_read_weight` (default
  0.1).
- **Local providers:** `auth = "none"` providers default to `count_toward_budget = false`. Their
  usage is logged for visibility but never counted or gated.
- **80 %:** a warning banner in Settings → AI and in every AI dialog.
- **100 %:** soft stop. Automatic and background calls pause. On-demand calls stop at a prompt
  offering **Allow once** (`o`) or **Raise budget in Settings** (`s`). Cancelling sends nothing.

Cost estimates are informational. They come from a static, config-overridable price table, and
nothing is fetched from the network. Local providers show `$0 (local)` and store `0.0`. A model
without a price shows `—`, and its `ai_usage.cost_usd` is stored as NULL (never `0.0`).

**Built-in prices are estimates as of the date shown; override them in config.** USD per million
tokens:

| Model | Input | Output | Cache read | As of | Source |
|-------|------:|-------:|-----------:|-------|--------|
| `claude-opus-5-5` | 4.00 | 20.00 | 0.20 | 2026-11-03 | Anthropic API rates |
| `claude-sonnet-5-5` | 2.00 | 10.00 | 0.10 | 2026-11-03 | Anthropic API rates |
| `claude-haiku-5-5` | 0.10 | 0.50 | 0.01 | 2026-11-03 | Anthropic API rates (prompts up to 100K tokens); cache read estimated |
| `claude-fable-5-2` | 8.00 | 40.00 | 0.20 | 2026-11-03 | Anthropic API rates |
| `gpt-5.1` | 1.25 | 10.00 | 0.125 | 2025-12 | OpenAI list price |
| `grok-4` | 3.00 | 15.00 | 0.75 | 2025-12 | xAI list price (prompts up to 128K tokens) |
| `deepseek-chat` | 0.28 | 0.42 | 0.028 | 2025-12 | DeepSeek list price (cache miss / hit) |
| `gemini-2.5-pro` | — | — | — | — | not built in: tiered pricing, set your own |
| `openrouter/auto` | — | — | — | — | not built in: depends on the routed model |

The `claude-haiku-5-5` cache-read rate (0.01) is an estimate: the source lists only its input
and output prices. Override it with `[ai.prices]` if your bill differs.

Longer-prompt tiers are not modelled, so long prompts on tiered models are under-estimated.
To correct a price, or to price any other model, add an `[ai.prices]` entry. It replaces the
built-in row for that model:

```toml
[ai.prices."corp-large"]     # example values for a custom model
input_per_mtok = 1.0        # USD per million uncached input tokens
output_per_mtok = 5.0       # USD per million output tokens
cache_read_per_mtok = 0.1   # optional; defaults to the input price
```

## Settings → AI

`,` then `l` to the **AI** tab. It shows:

- the provider setting and what `auto` resolves to,
- whether AI and always-preview are on,
- the budget banner and bar,
- each provider's credential source and this month's tokens and estimated cost,
- the provider / model / effort per feature.

Keys: `t` sends a test request through the whole consent → budget → preview → stream path.
`+` / `-` change the budget by 1M and `p` toggles always-preview (both saved to `config.toml`,
comments kept). `r` refreshes. See [`docs/keymaps.md`](keymaps.md).

## `muster doctor`

The `ai` group reports each provider's credential source (env var *presence* only, never
values), the resolved provider / model / effort per feature, and this month's weighted cloud
tokens against the budget (`warn` from 80 %). It makes no inference or network calls.

## Parse with AI (`parse`)

Natural-language capture runs only on an explicit trigger: `ctrl-a` in Quick-add or
`muster add --ai`. Plain `enter` never calls AI.

- **Sent:** the raw capture text (redacted like any free text), the local time, weekday and
  timezone, and the slugs, project names and used tag names of the eligible workspaces only. No
  tasks or events.
- **Refused before sending (fail closed):** the workspace the capture is aimed at (the parsed
  `@workspace`, or the context default) must be eligible for the routed provider: resolved
  `ai = true`, any `ai_provider` pin equal to that provider, inside the active context, and an
  existing workspace. Otherwise nothing is sent: Quick-add shows a note and a toast
  (`@side pinned to ollama; nothing sent`, `@home is outside the active context; nothing sent`),
  and `muster add --ai` exits `1`. When Parse is routable, the Quick-add border also shows the
  indicator (`AI off for @slug` / `@slug pinned to <id>`) as soon as the target is not allowed.
  Without a configured provider (or with `ai.enabled = false` / `parse` disabled) the indicator
  stays hidden.
- **Result:** the reply is validated (title, priority `0`–`4`, `YYYY-MM-DD[THH:MM]` due, scheduled
  date, estimate `1`–`1440` minutes, energy `low` / `med` / `high`) and rewritten as canonical
  quick-add text (`Renew passport @personal #errands !2 due:2026-12-18 17:00 ~1h`). Title words
  that look like tokens are escaped. A workspace or project the reply names that was not in the
  list sent to the model is ignored: the task stays in the checked target workspace. When the
  capture names its workspace (`@side`), the reply cannot move it to another one, even an
  eligible one. The
  deterministic parser then fills the usual chips, and the normal save path applies (unknown entities still need confirmation or `--create`).
- **Failure** (refusal, truncation, schema error, network): an error toast; the typed text is
  unchanged and nothing is saved.

## Planner re-roll (`plan`)

`r` in Proposal mode or `muster plan --ai`. Effort `high`, 90 s idle timeout.

- The deterministic proposal is computed first. The request carries only the eligible part:
  candidate tasks (placed and unplaced, with required minutes, due, priority, dependencies on
  other eligible candidates and the current slot), work hours and focus caps of eligible
  workspaces for each day, existing blocks of eligible tasks, and the planner rules (grid,
  buffers, minimum block).
- Blocks of excluded workspaces (their deterministic proposal blocks and existing time blocks) are
  sent as `{"title": "Busy", "start", "end"}`; their `blocks_planner` events reach the context as
  `Busy` through the guard. Unplaced reasons are sent as codes, never titles. `x`-rejected tasks
  are never sent.
- Events are loaded for the proposal's own span (day, 3-day or week), not from whatever the
  Calendar view last showed. Events of hidden calendars (`visible = false`) are included: the
  planner counts them as busy, so the AI must plan around them too (masked as `Busy` when their
  workspace is excluded).
- The reply (`{"blocks": [{"id", "start", "end"}], "rationale"}`, local times) is rebuilt into a
  proposal: excluded workspaces' blocks stay pinned, the AI blocks replace the eligible ones. It
  is rejected when it names an unknown, excluded or rejected task, places a task twice, drops a
  task the deterministic proposal placed, has an invalid time, or fails
  `muster_core::validate_proposal` (free slots, buffers, work hours, focus cap, dependency order,
  no splitting, grid, not before now).
- **Fallback:** any rejection, refusal, timeout or network error keeps the deterministic proposal
  with an error toast (`AI plan rejected (…); keeping the deterministic proposal`). In the CLI it
  prints the deterministic proposal with `ai.status = "fallback"` and applies nothing, even with
  `--apply`. AI never writes: blocks are written only by `enter` / `--apply`.

## Task breakdown (`breakdown`)

`B` on a task in a list or the Detail pane.

- Declined with a notice (no request) when the task's workspace has `ai = false` or is pinned to
  another provider.
- Sends that one task (title and redacted, truncated notes). The reply lists up to 12 subtasks
  with estimates (list markers stripped, duplicates and blank titles dropped).
- A checklist opens with nothing ticked: `space` ticks, `a` ticks all, `enter` creates only the
  ticked subtasks (status `todo`, same workspace and project, under the task) in one transaction,
  so one `u` removes them all. `esc` creates nothing.

## Ask Muster (`ask`)

Type `?` and a question in the Command Palette (`ctrl-k`), then `enter`. TUI only.

- **Retrieval is local:** FTS5 matches of the question's words over tasks and events, plus the
  active context's open tasks and completions of the last 14 days, plus events within ±14 days.
  FTS5 matches are kept only from workspaces eligible for the routed provider (not `ai = false`,
  not pinned to another provider, inside the active context), so an excluded task or event that
  matches the question is never sent, not even as a `Busy` interval. The filter runs before the
  30-hit cap (30 task hits and 30 event hits), so excluded matches never crowd out eligible
  ones. The guard then drops every
  other excluded item; events of excluded workspaces inside the ±14-day window are sent only as
  `Busy`. `ai = false` data is never sent.
- **Hidden calendars:** events of calendars with `visible = false` are left out of Ask (window
  events and FTS5 matches alike), as in the Daily Brief and summaries.
- The answer streams into the Ask modal (the AI dialog still handles consent, budget and
  `ctrl-p`). Tasks are cited as `#id`; `tab` selects a reference and `enter` on an empty input
  jumps to the task.
- **History is ephemeral:** the questions and answers live in memory only. The last three turns
  are repeated (redacted) in a follow-up question. Closing the modal (`esc`, a jump, or quitting)
  drops them. Nothing about Ask is written to SQLite except the usual `ai_usage` row.
- When the active context has no eligible workspace, the turn shows the `AI off` notice and
  nothing is sent.

## Structured output

`parse`, `plan` and `breakdown` send a JSON schema (all fields required; empty string / `0` /
`[]` mean "none") through the provider's native schema mode, and the same schema as a compact
cue in the system prompt for `json_object` endpoints. Only a `stop` reply is accepted; fences are
stripped before parsing.

## Configuration reference

```toml
[ai]
enabled = true
provider = "auto"            # auto | anthropic | openai | gemini | xai | deepseek | openrouter | ollama | <custom>
# model = "claude-opus-5-5"  # global override (only for the auto / global provider)
monthly_token_budget = 5_000_000
cache_read_weight = 0.1
brief_on_launch = false      # opt-in: background Daily Brief once a day, at launch or from 06:00
digest_auto = false
always_preview = false

[ai.features.plan]           # parse, brief, summary, weekly, plan, breakdown, digest, ask
enabled = true
effort = "high"
# provider = "ollama"
# model = "qwen2.5:14b"

[workspaces.acme]
ai = false                   # or set in Settings → Workspaces; see configuration.md
ai_provider = "ollama"       # with ai = true: @acme data only ever goes to this provider
```

Workspace privacy is set in `[workspaces.<slug>]`. A hand-edited `ai`, `kind` or `ai_provider`
applies to an existing workspace the next time Muster loads `config.toml`: at the start of every
command, when the TUI starts (and while it runs, before it sends a request), and in a running
daemon before it prepares a background run. So an `ai = false` or an `ai_provider` pin you add
is in force before the next request is built.
Removing the `ai_provider` key clears the pin. Settings → Workspaces sets `ai` and `kind` too and
keeps the file in step. See [configuration.md](configuration.md#workspacesslug).

## Summaries: Daily Brief, daily / standup, weekly and Feed digest

These four features produce streaming text. All four stream over SSE, and `esc` cancels a
streaming reply at once.

| Kind | Feature key | Trigger | Period (only these events are loaded and sent) |
|------|-------------|---------|------------------------------------------------|
| Daily Brief | `brief` | `b`, Home `brief` widget `r`, `ai.brief_on_launch` | today (completions: yesterday) |
| Daily summary | `summary` | `muster summary --daily`, Shutdown review step 4 (`grs`) | today |
| Standup | `summary` | `muster summary --standup` | events: today; completions: yesterday |
| Weekly summary | `weekly` | `muster summary --weekly`, Weekly review step 5 (`grw`) | Monday to Sunday of this week |
| Feed digest | `digest` | Home `digest` widget `r`, `ai.digest_auto` | unread, unmuted feed items (titles + snippets) and `interests` |

### What is sent

Each feature loads a local snapshot of its own period through the DB worker (never the range the
Calendar screen last showed). The request body holds:

- `kind`, `period`.
- The tasks of each section (for example top / overdue / completed yesterday) and the events
  of eligible workspaces only.
- `sections`, which lists task ids by role.
- `time_by_workspace`.
- For the digest: `feed_items` and `interests` only. The digest sends no tasks, events or
  workspace names (its `workspaces`, `tasks` and `events` lists are empty).

Excluded workspaces (`ai = false`, or pinned to another provider) never appear. Their
`blocks_planner` events are sent only as anonymous `Busy` intervals (start / end). Every
string goes through the redactor. `ctrl-p` and `muster summary --preview` show this exact body.

### Template fallback

Muster shows the deterministic template, labelled `Template · <why>`, in these cases:

| Case | Label |
|------|-------|
| AI not configured (no provider, key or model; AI or the feature disabled) | `Template · AI not configured` |
| No eligible workspace in the context | `Template · AI off for @acme` |
| Consent declined | `Template · consent declined, nothing sent` |
| The 100 % budget soft stop | `Template · monthly AI budget reached` |
| Refusal | `Template · AI declined to answer` |
| Truncation (`max_tokens`) | `Template · AI reply was cut off` |
| Timeout | `Template · AI timed out` |
| Network or provider error | `Template · AI request failed` |
| `esc` | `Template · cancelled` |
| Digest with no unread, unmuted feed items (nothing is sent) | `Template · no unread feed items` |

Templates are built locally for the active context and are never cached. When AI is not
configured, the template appears without an error banner.

### Mixed `@all`: the local-only footer

When some workspaces in the context are excluded, AI runs on the eligible ones only. Muster
then appends a footer such as `@acme (AI off): top tasks: 1, events: 1`, built after the call
from local data. The footer is never part of the request. The digest has no footer, because
feeds are not workspace data. The digest still runs only when the context has at least one
AI-eligible workspace (all excluded → `Template · AI off for …`), so turning AI off for every
workspace in a context also stops its digest.

### Cache

Muster caches successful replies in SQLite (`ai_summaries`, migration 0016), keyed by
`(kind, period, sorted included workspace ids)`. The period is the local date, `week-<monday>`
for weekly, and `latest` for the digest, so only the latest digest per scope is kept.

- Home renders the brief and digest from this cache with zero requests. `b` also reuses a valid
  cached brief; `r` regenerates.
- A row is shown only when re-resolving the privacy scope for its provider gives exactly its
  workspace set.
- Changing a workspace's `ai`, `ai_provider`, `kind` or `parent` deletes every row that included
  it, or its children, inside the same write (a SQLite trigger). The open TUI drops those rows
  at once. A change that leaves the effective settings of the workspace and its children as
  they were (for example `inherit (on)` to an explicit `on`) keeps the cached rows.
- Refusals, truncated replies and templates are never cached.

### Background triggers

`ai.brief_on_launch` and `ai.digest_auto` are both `false` by default. While they are off,
nothing is scheduled and no AI credentials are read. When enabled, the scheduler (in the daemon,
or in the TUI that holds the scheduler lease) runs:

- The Daily Brief once per local day, "morning/launch": on the first scheduler tick at or after
  06:00 local time. A daemon or TUI launched after 06:00 generates it at launch; one left
  running overnight generates it at 06:00, never at midnight. A "Daily Brief ready"
  notification follows (`[notifications] daily_brief`). Muster has no notification quiet hours;
  the 06:00 boundary keeps the brief and its notification out of the night.
- The Feed digest at most every 3 hours.

The provider call never holds the scheduler: the due run is claimed and the request prepared
in one tick, the request is sent on a worker thread with no database access (and, in the
daemon, without the core lock), and a later tick records usage, caches the reply and posts the
notification. Reminders, sync and IPC keep running while a background request is in flight.

Background calls never prompt. They send nothing until a consent grant covers the scope, and
they pause at 100 % of the budget. Each run is logged in `scheduler_runs` (`ai.brief`,
`ai.digest`) with `generated` / `skipped: <why>` / `failed: <why>`.

When the scheduler lease moves while a request is in flight (a TUI yields to a starting
daemon, the lease-holding TUI quits, or the daemon stops), the run is closed at once as `error`
(`interrupted: …`), its late reply is not cached, and the next lease holder generates that
day's brief (or the digest) on its next tick. The abandoned request still reached the provider,
so when its reply arrives its token usage is recorded in `ai_usage` and counts toward the
monthly budget (the retry is counted too). This needs the process that sent it to keep running
until the reply arrives: a TUI that yields to a daemon does, but when the daemon stops or the
lease-holding TUI quits, the request ends with the process and its usage is not recorded (the
provider may still bill it, so the budget can undercount by that one call). A run whose process
was killed mid-call has no finish recorded; after 15 minutes it is closed the same way and no
longer counts for its window.

## Development and tests

- All adapter tests use `wiremock` SSE and JSON fixtures (`crates/muster-ai/tests/fixtures/`).
  There are no live calls.
- Tests pass credentials through an injectable `EnvSource` (`MapEnv`) and an in-memory secret
  store. They never read real key env vars or the Keychain.
- Summary tests (`crates/muster-ai/tests/summaries.rs`) check every kind's streamed body
  against wiremock for excluded titles, notes and out-of-period events.
- Runtime checks use a `dev-fixtures` build with `MUSTER_SECRET_STORE=file:<sandbox>/secrets.json`
  and a custom `[ai.providers.<id>]` pointing at a local fixture server.
