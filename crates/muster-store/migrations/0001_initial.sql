-- Muster v1 initial schema (SPEC §5.1–§5.6, §13.2, ADR-0005)
-- Executed transactionally by the PRAGMA user_version migration runner.

-- ---------------------------------------------------------------------------
-- Ownership & Organization
-- ---------------------------------------------------------------------------

CREATE TABLE workspaces (
    id                   TEXT PRIMARY KEY NOT NULL,
    name                 TEXT NOT NULL,
    slug                 TEXT NOT NULL UNIQUE COLLATE NOCASE,
    color                TEXT,
    icon                 TEXT,
    kind                 TEXT NOT NULL CHECK (kind IN ('personal', 'company', 'product', 'client')),
    parent_id            TEXT REFERENCES workspaces(id) ON DELETE RESTRICT,
    work_hours_json      TEXT,
    ai_enabled           INTEGER CHECK (ai_enabled IS NULL OR ai_enabled IN (0, 1)),
    ai_provider          TEXT,
    linked_accounts_json TEXT NOT NULL DEFAULT '[]',
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE INDEX idx_workspaces_parent_id ON workspaces(parent_id);

CREATE TABLE projects (
    id           TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    slug         TEXT NOT NULL COLLATE NOCASE,
    description  TEXT NOT NULL DEFAULT '',
    color        TEXT,
    icon         TEXT,
    archived     INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    position     REAL NOT NULL DEFAULT 1000.0,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    UNIQUE (workspace_id, slug)
);

CREATE INDEX idx_projects_workspace_id ON projects(workspace_id);

CREATE TABLE categories (
    id       TEXT PRIMARY KEY NOT NULL,
    name     TEXT NOT NULL UNIQUE COLLATE NOCASE,
    color    TEXT,
    icon     TEXT,
    position REAL NOT NULL DEFAULT 1000.0
);

CREATE TABLE tags (
    id    TEXT PRIMARY KEY NOT NULL,
    name  TEXT NOT NULL UNIQUE COLLATE NOCASE,
    color TEXT
);

-- ---------------------------------------------------------------------------
-- Recurrence & Tasks
-- ---------------------------------------------------------------------------

CREATE TABLE recurrence_series (
    id         TEXT PRIMARY KEY NOT NULL,
    rrule      TEXT NOT NULL,
    mode       TEXT NOT NULL CHECK (mode IN ('fixed', 'after_completion')),
    anchor     TEXT NOT NULL,
    active     INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE recurrence_exdates (
    series_id TEXT NOT NULL REFERENCES recurrence_series(id) ON DELETE CASCADE,
    exdate    TEXT NOT NULL,
    PRIMARY KEY (series_id, exdate)
);

-- Monotonic per-DB short_id sequence (#1, #2, ...) never reused after Trash purge.
CREATE TABLE task_short_id_seq (
    id INTEGER PRIMARY KEY AUTOINCREMENT
);

CREATE TABLE tasks (
    id                TEXT PRIMARY KEY NOT NULL,
    short_id          INTEGER NOT NULL UNIQUE CHECK (short_id >= 1),
    title             TEXT NOT NULL,
    description       TEXT NOT NULL DEFAULT '',
    status            TEXT NOT NULL CHECK (
        status IN ('inbox', 'todo', 'next', 'in_progress', 'waiting', 'someday', 'done', 'cancelled')
    ),
    priority          INTEGER NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 4),
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
    project_id        TEXT REFERENCES projects(id) ON DELETE SET NULL,
    category_id       TEXT REFERENCES categories(id) ON DELETE SET NULL,
    due_at            TEXT,
    due_has_time      INTEGER NOT NULL DEFAULT 0 CHECK (due_has_time IN (0, 1)),
    scheduled_for     TEXT,
    start_at          TEXT,
    end_at            TEXT,
    defer_until       TEXT,
    estimate_min      INTEGER CHECK (estimate_min IS NULL OR estimate_min >= 0),
    energy            TEXT CHECK (energy IS NULL OR energy IN ('low', 'medium', 'high')),
    parent_id         TEXT REFERENCES tasks(id) ON DELETE CASCADE,
    series_id         TEXT REFERENCES recurrence_series(id) ON DELETE SET NULL,
    rollover_count    INTEGER NOT NULL DEFAULT 0 CHECK (rollover_count >= 0),
    waiting_on        TEXT,
    external_ref_json TEXT,
    urgency           REAL NOT NULL DEFAULT 0.0,
    position          REAL NOT NULL DEFAULT 1000.0,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    completed_at      TEXT,
    deleted_at        TEXT
);

CREATE INDEX idx_tasks_workspace_status ON tasks(workspace_id, status) WHERE deleted_at IS NULL;
CREATE INDEX idx_tasks_project_id ON tasks(project_id) WHERE project_id IS NOT NULL;
CREATE INDEX idx_tasks_parent_id ON tasks(parent_id) WHERE parent_id IS NOT NULL;
CREATE INDEX idx_tasks_due_at ON tasks(due_at) WHERE due_at IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX idx_tasks_scheduled_for ON tasks(scheduled_for) WHERE scheduled_for IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX idx_tasks_deleted_at ON tasks(deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX idx_tasks_urgency ON tasks(urgency DESC) WHERE deleted_at IS NULL;

CREATE TABLE task_tags (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    tag_id  TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, tag_id)
);

CREATE INDEX idx_task_tags_tag_id ON task_tags(tag_id);

CREATE TABLE task_deps (
    task_id       TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    depends_on_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, depends_on_id),
    CHECK (task_id != depends_on_id)
);

CREATE INDEX idx_task_deps_depends_on ON task_deps(depends_on_id);

CREATE TABLE task_notes (
    id         TEXT PRIMARY KEY NOT NULL,
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    body       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_task_notes_task_id ON task_notes(task_id);

CREATE TABLE task_attachments (
    id         TEXT PRIMARY KEY NOT NULL,
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('link', 'file')),
    label      TEXT NOT NULL,
    target     TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_task_attachments_task_id ON task_attachments(task_id);

-- ---------------------------------------------------------------------------
-- Time Tracking & Calendar
-- ---------------------------------------------------------------------------

CREATE TABLE time_entries (
    id       TEXT PRIMARY KEY NOT NULL,
    task_id  TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    start_at TEXT NOT NULL,
    end_at   TEXT,
    source   TEXT NOT NULL CHECK (source IN ('focus', 'manual', 'timer')),
    note     TEXT
);

CREATE INDEX idx_time_entries_task_id ON time_entries(task_id);
CREATE INDEX idx_time_entries_running ON time_entries(end_at) WHERE end_at IS NULL;

CREATE TABLE calendars (
    id           TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    provider     TEXT NOT NULL,
    external_id  TEXT NOT NULL,
    name         TEXT NOT NULL,
    color        TEXT,
    is_primary   INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    read_only    INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    enabled      INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    sync_token   TEXT,
    updated_at   TEXT NOT NULL,
    UNIQUE (provider, external_id)
);

CREATE INDEX idx_calendars_workspace_id ON calendars(workspace_id);

CREATE TABLE events (
    id             TEXT PRIMARY KEY NOT NULL,
    workspace_id   TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    calendar_id    TEXT NOT NULL,
    provider_id    TEXT NOT NULL,
    etag           TEXT,
    title          TEXT NOT NULL,
    start_at       TEXT NOT NULL,
    end_at         TEXT NOT NULL,
    all_day        INTEGER NOT NULL DEFAULT 0 CHECK (all_day IN (0, 1)),
    location       TEXT,
    meet_url       TEXT,
    attendees_json TEXT NOT NULL DEFAULT '[]',
    status         TEXT NOT NULL DEFAULT 'confirmed' CHECK (status IN ('confirmed', 'tentative', 'cancelled')),
    transparency   TEXT NOT NULL DEFAULT 'opaque' CHECK (transparency IN ('opaque', 'transparent')),
    blocks_planner INTEGER NOT NULL DEFAULT 1 CHECK (blocks_planner IN (0, 1)),
    linked_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    updated_at     TEXT NOT NULL,
    UNIQUE (calendar_id, provider_id)
);

CREATE INDEX idx_events_workspace_range ON events(workspace_id, start_at, end_at);
CREATE INDEX idx_events_linked_task_id ON events(linked_task_id) WHERE linked_task_id IS NOT NULL;

-- ---------------------------------------------------------------------------
-- External Integrations & Sync Engine
-- ---------------------------------------------------------------------------

CREATE TABLE atlassian_accounts (
    id               TEXT PRIMARY KEY NOT NULL,
    label            TEXT NOT NULL,
    account_email    TEXT,
    cloud_account_id TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);

CREATE TABLE atlassian_sites (
    id           TEXT PRIMARY KEY NOT NULL,
    account_id   TEXT NOT NULL REFERENCES atlassian_accounts(id) ON DELETE CASCADE,
    cloud_id     TEXT NOT NULL UNIQUE,
    site_url     TEXT NOT NULL,
    site_name    TEXT NOT NULL,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    enabled      INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    updated_at   TEXT NOT NULL
);

CREATE INDEX idx_atlassian_sites_account_id ON atlassian_sites(account_id);

CREATE TABLE sync_cursors (
    provider       TEXT NOT NULL,
    scope_key      TEXT NOT NULL,
    cursor         TEXT,
    etag           TEXT,
    last_synced_at TEXT,
    last_error     TEXT,
    PRIMARY KEY (provider, scope_key)
);

CREATE TABLE sync_outbox (
    id            TEXT PRIMARY KEY NOT NULL,
    provider      TEXT NOT NULL,
    entity_type   TEXT NOT NULL,
    entity_id     TEXT NOT NULL,
    operation     TEXT NOT NULL,
    payload_json  TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'in_flight', 'failed', 'completed')),
    attempts      INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_retry_at TEXT,
    last_error    TEXT,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);

CREATE INDEX idx_sync_outbox_status_retry ON sync_outbox(status, next_retry_at);

-- ---------------------------------------------------------------------------
-- Feeds
-- ---------------------------------------------------------------------------

CREATE TABLE feed_sources (
    id                   TEXT PRIMARY KEY NOT NULL,
    name                 TEXT NOT NULL,
    kind                 TEXT NOT NULL CHECK (
        kind IN ('aggregator', 'rss', 'atom', 'json_feed', 'github_trending', 'github_releases')
    ),
    url                  TEXT NOT NULL UNIQUE,
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    refresh_interval_sec INTEGER CHECK (refresh_interval_sec IS NULL OR refresh_interval_sec > 0),
    etag                 TEXT,
    last_fetched_at      TEXT
);

CREATE TABLE feed_items (
    id            TEXT PRIMARY KEY NOT NULL,
    source_id     TEXT NOT NULL REFERENCES feed_sources(id) ON DELETE CASCADE,
    canonical_url TEXT NOT NULL UNIQUE,
    title         TEXT NOT NULL,
    author        TEXT,
    published_at  TEXT,
    fetched_at    TEXT NOT NULL,
    summary       TEXT,
    tags_json     TEXT NOT NULL DEFAULT '[]',
    score         INTEGER,
    comments_url  TEXT,
    is_read       INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),
    is_saved      INTEGER NOT NULL DEFAULT 0 CHECK (is_saved IN (0, 1)),
    is_muted      INTEGER NOT NULL DEFAULT 0 CHECK (is_muted IN (0, 1))
);

CREATE INDEX idx_feed_items_source_id ON feed_items(source_id);
CREATE INDEX idx_feed_items_published_at ON feed_items(published_at DESC);

CREATE TABLE feed_item_sources (
    feed_item_id   TEXT NOT NULL REFERENCES feed_items(id) ON DELETE CASCADE,
    feed_source_id TEXT NOT NULL REFERENCES feed_sources(id) ON DELETE CASCADE,
    seen_at        TEXT NOT NULL,
    PRIMARY KEY (feed_item_id, feed_source_id)
);

CREATE TABLE feed_mutes (
    id         TEXT PRIMARY KEY NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('domain', 'keyword', 'author', 'source')),
    pattern    TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (kind, pattern)
);

CREATE TABLE feed_readability_cache (
    feed_item_id     TEXT PRIMARY KEY NOT NULL REFERENCES feed_items(id) ON DELETE CASCADE,
    content_markdown TEXT NOT NULL,
    fetched_at       TEXT NOT NULL,
    expires_at       TEXT
);

-- ---------------------------------------------------------------------------
-- Summaries, Saved Views, AI Usage & Audit Log
-- ---------------------------------------------------------------------------

CREATE TABLE summaries (
    id           TEXT PRIMARY KEY NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('daily', 'weekly', 'standup', 'custom')),
    period_start TEXT NOT NULL,
    period_end   TEXT NOT NULL,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    body         TEXT NOT NULL,
    generated_by TEXT NOT NULL,
    created_at   TEXT NOT NULL
);

CREATE INDEX idx_summaries_kind_period ON summaries(kind, period_start DESC);

CREATE TABLE saved_views (
    id             TEXT PRIMARY KEY NOT NULL,
    name           TEXT NOT NULL UNIQUE COLLATE NOCASE,
    query          TEXT NOT NULL,
    layout         TEXT NOT NULL DEFAULT 'list' CHECK (layout IN ('list', 'board', 'tree', 'calendar')),
    group_by       TEXT,
    sort_by        TEXT,
    pinned_to_home INTEGER NOT NULL DEFAULT 0 CHECK (pinned_to_home IN (0, 1)),
    position       REAL NOT NULL DEFAULT 1000.0
);

CREATE TABLE ai_usage (
    id            TEXT PRIMARY KEY NOT NULL,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    feature       TEXT NOT NULL,
    workspace_id  TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    input_tokens  INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    cost_usd      REAL NOT NULL DEFAULT 0.0 CHECK (cost_usd >= 0.0),
    created_at    TEXT NOT NULL
);

CREATE INDEX idx_ai_usage_created_at ON ai_usage(created_at DESC);

CREATE TABLE audit_log (
    id          TEXT PRIMARY KEY NOT NULL,
    batch_id    TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    entity_id   TEXT NOT NULL,
    field       TEXT NOT NULL,
    old_value   TEXT,
    new_value   TEXT,
    actor       TEXT NOT NULL,
    timestamp   TEXT NOT NULL
);

CREATE INDEX idx_audit_log_batch_id ON audit_log(batch_id);
CREATE INDEX idx_audit_log_entity ON audit_log(entity_type, entity_id);
CREATE INDEX idx_audit_log_timestamp ON audit_log(timestamp);

-- ---------------------------------------------------------------------------
-- FTS5 Virtual Tables & Sync Triggers
-- ---------------------------------------------------------------------------

CREATE VIRTUAL TABLE tasks_fts USING fts5(
    title,
    description,
    content='tasks',
    content_rowid='rowid',
    tokenize='unicode61'
);

CREATE TRIGGER tasks_fts_ai AFTER INSERT ON tasks BEGIN
    INSERT INTO tasks_fts(rowid, title, description)
    VALUES (new.rowid, new.title, new.description);
END;

CREATE TRIGGER tasks_fts_ad AFTER DELETE ON tasks BEGIN
    INSERT INTO tasks_fts(tasks_fts, rowid, title, description)
    VALUES ('delete', old.rowid, old.title, old.description);
END;

CREATE TRIGGER tasks_fts_au AFTER UPDATE ON tasks BEGIN
    INSERT INTO tasks_fts(tasks_fts, rowid, title, description)
    VALUES ('delete', old.rowid, old.title, old.description);
    INSERT INTO tasks_fts(rowid, title, description)
    VALUES (new.rowid, new.title, new.description);
END;

CREATE VIRTUAL TABLE feed_items_fts USING fts5(
    title,
    summary,
    author,
    content='feed_items',
    content_rowid='rowid',
    tokenize='unicode61'
);

CREATE TRIGGER feed_items_fts_ai AFTER INSERT ON feed_items BEGIN
    INSERT INTO feed_items_fts(rowid, title, summary, author)
    VALUES (new.rowid, new.title, COALESCE(new.summary, ''), COALESCE(new.author, ''));
END;

CREATE TRIGGER feed_items_fts_ad AFTER DELETE ON feed_items BEGIN
    INSERT INTO feed_items_fts(feed_items_fts, rowid, title, summary, author)
    VALUES ('delete', old.rowid, old.title, COALESCE(old.summary, ''), COALESCE(old.author, ''));
END;

CREATE TRIGGER feed_items_fts_au AFTER UPDATE ON feed_items BEGIN
    INSERT INTO feed_items_fts(feed_items_fts, rowid, title, summary, author)
    VALUES ('delete', old.rowid, old.title, COALESCE(old.summary, ''), COALESCE(old.author, ''));
    INSERT INTO feed_items_fts(rowid, title, summary, author)
    VALUES (new.rowid, new.title, COALESCE(new.summary, ''), COALESCE(new.author, ''));
END;

CREATE VIRTUAL TABLE events_fts USING fts5(
    title,
    location,
    content='events',
    content_rowid='rowid',
    tokenize='unicode61'
);

CREATE TRIGGER events_fts_ai AFTER INSERT ON events BEGIN
    INSERT INTO events_fts(rowid, title, location)
    VALUES (new.rowid, new.title, COALESCE(new.location, ''));
END;

CREATE TRIGGER events_fts_ad AFTER DELETE ON events BEGIN
    INSERT INTO events_fts(events_fts, rowid, title, location)
    VALUES ('delete', old.rowid, old.title, COALESCE(old.location, ''));
END;

CREATE TRIGGER events_fts_au AFTER UPDATE ON events BEGIN
    INSERT INTO events_fts(events_fts, rowid, title, location)
    VALUES ('delete', old.rowid, old.title, COALESCE(old.location, ''));
    INSERT INTO events_fts(rowid, title, location)
    VALUES (new.rowid, new.title, COALESCE(new.location, ''));
END;
