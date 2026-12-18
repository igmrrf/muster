-- 0011: Google Calendar two-way sync, time blocks and read-only ICS subscriptions (SPEC §8.2;
-- ticket 17).
--
-- * `calendars` gains the owning sync account, the remote access role and the per-calendar
--   `visible` (shown on Calendar / Today) and `blocks_planner` (busy for free-slot search) flags.
--   `enabled` keeps its meaning: only enabled calendars are pulled.
-- * `events` gains `visible` (copied from its calendar, so read paths need no join) and
--   `organizer_self` (other people's invites are read-only: edits and deletes are refused).
-- * `calendar_bindings` materialises the workspace -> account binding from `config.toml`
--   (`default_workspace` plus per-workspace calendar overrides). Child workspaces without a row
--   inherit their parent's; a workspace with no binding keeps time blocks local-only.
-- * `calendar_task_blocks` links a task's single time block (0..1 per task) to the remote event
--   that mirrors it, with the last pushed etag and times. Time-block events are never mirrored
--   into `events` (the task itself is the block).

-- `calendars` is rebuilt: the remote id is unique per account, not globally (two linked
-- accounts can both subscribe to the same shared calendar).
CREATE TABLE calendars_new (
    id             TEXT PRIMARY KEY NOT NULL,
    workspace_id   TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    provider       TEXT NOT NULL,
    external_id    TEXT NOT NULL,
    name           TEXT NOT NULL,
    color          TEXT,
    is_primary     INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    read_only      INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    enabled        INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    sync_token     TEXT,
    updated_at     TEXT NOT NULL,
    account_id     TEXT,
    access_role    TEXT,
    visible        INTEGER NOT NULL DEFAULT 1 CHECK (visible IN (0, 1)),
    blocks_planner INTEGER NOT NULL DEFAULT 1 CHECK (blocks_planner IN (0, 1))
);

INSERT INTO calendars_new (id, workspace_id, provider, external_id, name, color, is_primary,
                           read_only, enabled, sync_token, updated_at)
SELECT id, workspace_id, provider, external_id, name, color, is_primary, read_only, enabled,
       sync_token, updated_at
FROM calendars;

DROP TABLE calendars;
ALTER TABLE calendars_new RENAME TO calendars;

CREATE INDEX idx_calendars_workspace_id ON calendars(workspace_id);
CREATE UNIQUE INDEX idx_calendars_remote ON calendars(provider, IFNULL(account_id, ''), external_id);

ALTER TABLE events ADD COLUMN visible INTEGER NOT NULL DEFAULT 1 CHECK (visible IN (0, 1));
ALTER TABLE events ADD COLUMN organizer_self INTEGER NOT NULL DEFAULT 1
    CHECK (organizer_self IN (0, 1));

CREATE TABLE calendar_bindings (
    workspace_id TEXT PRIMARY KEY NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    provider     TEXT NOT NULL,
    account_id   TEXT NOT NULL,
    -- Local `calendars.id` of the target calendar; NULL until the account's first pull resolves
    -- it (the `Muster` calendar is created then).
    calendar_id  TEXT,
    -- What the config asked for: `muster`, `primary` or a remote calendar id.
    target       TEXT NOT NULL DEFAULT 'muster',
    updated_at   TEXT NOT NULL
);

CREATE TABLE calendar_task_blocks (
    task_id              TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    provider             TEXT NOT NULL,
    account_id           TEXT NOT NULL,
    calendar_id          TEXT NOT NULL,
    external_calendar_id TEXT NOT NULL,
    event_id             TEXT NOT NULL,
    etag                 TEXT,
    start_at             TEXT NOT NULL,
    end_at               TEXT NOT NULL,
    summary              TEXT NOT NULL,
    updated_at           TEXT NOT NULL,
    UNIQUE (provider, account_id, event_id)
);

