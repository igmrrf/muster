-- Ticket 23: scope-keyed cache of AI-written summaries (SPEC §10.2 "Prompt caching & local
-- output caching").
--
-- The 0001 `summaries` table has no scope key and no `brief` / `digest` kinds, so AI output
-- gets its own table; `summaries` and its rows are left untouched. One row per
-- (kind, period, sorted included workspace ids). `brief` / `daily` / `standup` use the local
-- date as the period, `weekly` the Monday of the week, and `digest` the constant `latest`, so
-- an upsert keeps only the latest digest per scope. Only AI output is stored: deterministic
-- template output is rebuilt from local data and never written here.
CREATE TABLE ai_summaries (
    kind               TEXT NOT NULL
                       CHECK (kind IN ('brief', 'daily', 'standup', 'weekly', 'digest')),
    period             TEXT NOT NULL,
    -- Sorted included workspace ids joined by ',' (never empty: all-excluded is not cached).
    scope_key          TEXT NOT NULL CHECK (scope_key <> ''),
    body               TEXT NOT NULL,
    provider           TEXT NOT NULL,
    model              TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    PRIMARY KEY (kind, period, scope_key)
);

CREATE INDEX idx_ai_summaries_kind_created ON ai_summaries(kind, created_at DESC);

-- Immediate invalidation: flipping a workspace's `ai` or `ai_provider` (or anything else its
-- children inherit those from: `kind`, `parent_id`) deletes every cached output whose scope
-- included that workspace or one of its direct children. This runs inside the writer's own
-- transaction, whichever process (TUI Settings, undo / redo, CLI, sync) made the change.
CREATE TRIGGER ai_summaries_invalidate_on_workspace_ai
AFTER UPDATE OF ai_enabled, ai_provider, kind, parent_id ON workspaces
WHEN OLD.ai_enabled IS NOT NEW.ai_enabled
  OR OLD.ai_provider IS NOT NEW.ai_provider
  OR OLD.kind IS NOT NEW.kind
  OR OLD.parent_id IS NOT NEW.parent_id
BEGIN
    DELETE FROM ai_summaries
    WHERE instr(',' || scope_key || ',', ',' || NEW.id || ',') > 0
       OR EXISTS (
            SELECT 1 FROM workspaces c
            WHERE c.parent_id = NEW.id
              AND instr(',' || ai_summaries.scope_key || ',', ',' || c.id || ',') > 0
       );
END;
