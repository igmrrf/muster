-- Ticket 22: AI usage accounting and one-time consent (SPEC §10.2).
--
-- `ai_usage` (created in 0001) gains normalized cache-read tokens and whether the row counts
-- toward the monthly cloud budget (local `auth = "none"` providers such as ollama are logged
-- with counts_toward_budget = 0). Rows never contain prompts, payloads or keys.

-- `cost_usd` becomes nullable: NULL means "no price known for this model" (shown as `—`), so
-- it is never confused with a real $0 (local providers store 0.0). SQLite cannot drop NOT NULL
-- in place, so the table is rebuilt; existing rows keep their values.
CREATE TABLE ai_usage_v13 (
    id                   TEXT PRIMARY KEY NOT NULL,
    provider             TEXT NOT NULL,
    model                TEXT NOT NULL,
    feature              TEXT NOT NULL,
    workspace_id         TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    input_tokens         INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens        INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    cost_usd             REAL CHECK (cost_usd IS NULL OR cost_usd >= 0.0),
    created_at           TEXT NOT NULL,
    cache_read_tokens    INTEGER NOT NULL DEFAULT 0 CHECK (cache_read_tokens >= 0),
    counts_toward_budget INTEGER NOT NULL DEFAULT 1 CHECK (counts_toward_budget IN (0, 1))
);

INSERT INTO ai_usage_v13 (id, provider, model, feature, workspace_id, input_tokens,
                          output_tokens, cost_usd, created_at)
    SELECT id, provider, model, feature, workspace_id, input_tokens, output_tokens, cost_usd,
           created_at
    FROM ai_usage;

DROP TABLE ai_usage;
ALTER TABLE ai_usage_v13 RENAME TO ai_usage;

CREATE INDEX idx_ai_usage_created_at ON ai_usage(created_at DESC);
CREATE INDEX idx_ai_usage_provider_created ON ai_usage(provider, created_at);

-- One row per provider the user consented to send data to, with the workspace ids that were
-- eligible at that time (a workspace flipped ai = false -> true re-prompts).
CREATE TABLE ai_consent (
    provider           TEXT PRIMARY KEY NOT NULL,
    workspace_ids_json TEXT NOT NULL DEFAULT '[]',
    granted_at         TEXT NOT NULL
);
