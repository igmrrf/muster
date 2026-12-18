-- Ticket 13: feed engine state (conditional GET, backoff, config identity) and per-source item
-- metadata for canonical-URL deduplication (SPEC §7.3).

-- Stable config identity (`hn:top`, `rss:<url>`, `releases:owner/repo`, ...) and fetcher state.
ALTER TABLE feed_sources ADD COLUMN key TEXT;
ALTER TABLE feed_sources ADD COLUMN fetcher TEXT;
ALTER TABLE feed_sources ADD COLUMN in_config INTEGER NOT NULL DEFAULT 1 CHECK (in_config IN (0, 1));
ALTER TABLE feed_sources ADD COLUMN last_modified TEXT;
ALTER TABLE feed_sources ADD COLUMN last_success_at TEXT;
ALTER TABLE feed_sources ADD COLUMN fail_count INTEGER NOT NULL DEFAULT 0 CHECK (fail_count >= 0);
ALTER TABLE feed_sources ADD COLUMN next_attempt_at TEXT;
ALTER TABLE feed_sources ADD COLUMN last_error TEXT;

CREATE UNIQUE INDEX idx_feed_sources_key ON feed_sources(key) WHERE key IS NOT NULL;

-- Per-source metadata for a canonical item seen on several sources.
ALTER TABLE feed_item_sources ADD COLUMN external_id TEXT;
ALTER TABLE feed_item_sources ADD COLUMN score INTEGER;
ALTER TABLE feed_item_sources ADD COLUMN comments_count INTEGER;
ALTER TABLE feed_item_sources ADD COLUMN discussion_url TEXT;
ALTER TABLE feed_item_sources ADD COLUMN fetched_at TEXT;
ALTER TABLE feed_item_sources ADD COLUMN position INTEGER;

CREATE INDEX idx_feed_item_sources_source ON feed_item_sources(feed_source_id);
CREATE INDEX idx_feed_items_fetched_at ON feed_items(fetched_at);
