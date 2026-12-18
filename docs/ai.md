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
  mid-stream.
- Termination reasons normalize to `FinishReason`: `Stop`, `MaxTokens`, `Refusal` or `Other`.

## Privacy guard

Every payload is built by one guard, and the preview shows exactly what it produced.

- **Eligibility:** a workspace is eligible only when its resolved `ai = true` *and* its resolved
  `ai_provider` pin (if any) equals the active provider. Children inherit both settings.
  `company` and `client` workspaces default to `ai = false`. `ai = false` is enforced for every
  provider, local `ollama` included.
- **Exclusion:** tasks, notes, titles, projects and workspace names of excluded workspaces never
  enter a payload. Their `blocks_planner` calendar events become anonymous intervals
  (`{"title": "Busy", "start": …, "end": …}`). Their other events are omitted.
- **Field stripping (even when eligible):** no credentials, no `AuditLog`, no event locations or
  meeting links, and attendee *counts* instead of emails. Free text (titles, notes) has local
  file paths replaced with `[path]`, emails with `[email]`, links with `[link]` and key-like
  tokens with `[secret]`. Path redaction is deliberately greedy: a path is recognised anywhere
  in a word (`see:/Users/…`, `path=~/…`, `(./x)`, quotes, `C:\…`, `C:/…`, `\\host\…`,
  `file:` URLs, `a/b/c`, `dir/file.ext`), and everything from its start to the end of the
  clause (a line break, the matching closing bracket or quote, or `, ; . ! ? :` followed by a
  space) becomes one `[path]`, so paths with spaces never leak a fragment. Some ordinary words
  after a path may be redacted too.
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
| `claude-haiku-5-5` | 0.10 | 0.50 | 0.01 | 2026-11-03 | Anthropic API rates (prompts up to 100K tokens) |
| `claude-fable-5-2` | 8.00 | 40.00 | 0.20 | 2026-11-03 | Anthropic API rates |
| `gpt-5.1` | 1.25 | 10.00 | 0.125 | 2025-12 | OpenAI list price |
| `grok-4` | 3.00 | 15.00 | 0.75 | 2025-12 | xAI list price (prompts up to 128K tokens) |
| `deepseek-chat` | 0.28 | 0.42 | 0.028 | 2025-12 | DeepSeek list price (cache miss / hit) |
| `gemini-2.5-pro` | — | — | — | — | not built in: tiered pricing, set your own |
| `openrouter/auto` | — | — | — | — | not built in: depends on the routed model |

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

## Configuration reference

```toml
[ai]
enabled = true
provider = "auto"            # auto | anthropic | openai | gemini | xai | deepseek | openrouter | ollama | <custom>
# model = "claude-opus-5-5"  # global override (only for the auto / global provider)
monthly_token_budget = 5_000_000
cache_read_weight = 0.1
brief_on_launch = false
digest_auto = false
always_preview = false

[ai.features.plan]           # parse, brief, summary, weekly, plan, breakdown, digest, ask
enabled = true
effort = "high"
# provider = "ollama"
# model = "qwen2.5:14b"

[workspaces.acme]
ai = true
ai_provider = "ollama"       # acme data may only go to local ollama
```

## Development and tests

- All adapter tests use `wiremock` SSE and JSON fixtures (`crates/muster-ai/tests/fixtures/`).
  There are no live calls.
- Tests pass credentials through an injectable `EnvSource` (`MapEnv`) and an in-memory secret
  store. They never read real key env vars or the Keychain.
- Runtime checks use a `dev-fixtures` build with `MUSTER_SECRET_STORE=file:<sandbox>/secrets.json`
  and a custom `[ai.providers.<id>]` pointing at a local fixture server.
