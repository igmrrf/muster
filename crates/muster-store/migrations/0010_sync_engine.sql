-- 0010: Sync engine outbox, per-account health and conflicts (SPEC §9, §9.4; ticket 16).
--
-- * `sync_outbox` gains `account_id` (per-account FIFO; NULL = the provider's default account,
--   which keeps the planner's `google` time-block rows from ticket 21 valid) and `retries`
--   (transient 5xx/network failures counted against the 5 automatic retries; 429 waits do not
--   count).
-- * `sync_accounts` mirrors each configured account's push flags (so local writes know whether
--   to enqueue a status push) and records its health: auth state, rate-limit window, last pull /
--   full reconcile / push and the last error. Credentials are never stored here (Keychain only).
-- * `sync_conflicts` holds two-sided conflicts (`412 Precondition Failed`, or a newer remote
--   etag while a local push is pending) until the user picks Keep Local or Keep Remote.
-- * `sync_drain_locks` is a per-account drain lease: only the process (engine) holding an
--   unexpired row sends that account's outbox ops, so two drainers (two inline `muster sync`
--   runs, or one next to the TUI / daemon scheduler) never push the same op twice or break FIFO.
--   A crashed holder's row simply expires.

ALTER TABLE sync_outbox ADD COLUMN account_id TEXT;
ALTER TABLE sync_outbox ADD COLUMN retries INTEGER NOT NULL DEFAULT 0 CHECK (retries >= 0);

CREATE INDEX idx_sync_outbox_account_fifo ON sync_outbox(provider, account_id, status, created_at);
CREATE INDEX idx_sync_outbox_entity ON sync_outbox(entity_id, status);

CREATE TABLE sync_accounts (
    provider           TEXT NOT NULL,
    account_id         TEXT NOT NULL,
    label              TEXT,
    enabled            INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    push_status        INTEGER NOT NULL DEFAULT 0 CHECK (push_status IN (0, 1)),
    push_worklogs      INTEGER NOT NULL DEFAULT 0 CHECK (push_worklogs IN (0, 1)),
    auth_state         TEXT NOT NULL DEFAULT 'unknown'
        CHECK (auth_state IN ('unknown', 'ok', 'missing', 'expired')),
    last_pull_at       TEXT,
    last_full_at       TEXT,
    last_push_at       TEXT,
    last_success_at    TEXT,
    rate_limited_until TEXT,
    last_error         TEXT,
    updated_at         TEXT NOT NULL,
    PRIMARY KEY (provider, account_id)
);

CREATE TABLE sync_conflicts (
    id          TEXT PRIMARY KEY NOT NULL,
    provider    TEXT NOT NULL,
    account_id  TEXT,
    outbox_id   TEXT REFERENCES sync_outbox(id) ON DELETE SET NULL,
    entity_type TEXT NOT NULL,
    entity_id   TEXT NOT NULL,
    summary     TEXT NOT NULL,
    local_json  TEXT NOT NULL DEFAULT '{}',
    remote_json TEXT NOT NULL DEFAULT '{}',
    detected_at TEXT NOT NULL,
    resolution  TEXT CHECK (resolution IS NULL OR resolution IN ('keep_local', 'keep_remote')),
    resolved_at TEXT
);

CREATE TABLE sync_drain_locks (
    provider   TEXT NOT NULL,
    account_id TEXT NOT NULL,
    owner      TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY (provider, account_id)
);

CREATE INDEX idx_sync_conflicts_open ON sync_conflicts(resolved_at, detected_at);
