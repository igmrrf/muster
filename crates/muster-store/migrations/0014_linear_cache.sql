-- 0014: Linear work sync cache (SPEC §9.2; ticket 19).
--
-- * `linear_issues` mirrors the issues the last pulls saw for each Linear account, keyed by the
--   stable issue UUID (the `ENG-123` identifier changes when an issue moves teams). It feeds the
--   Home `linear` widget (my issues by state for the current cycle) without a network call and
--   tells a status push which team and state the issue is in. Tasks themselves stay in `tasks`
--   (linked through `external_ref`); this table is a disposable cache.
-- * `linear_team_states` caches each team's workflow states so a status push can resolve the
--   `stateId` for `issueUpdate`; a miss refetches the team's states.

CREATE TABLE linear_issues (
    account_id      TEXT NOT NULL,
    issue_id        TEXT NOT NULL,
    identifier      TEXT NOT NULL,
    title           TEXT NOT NULL,
    url             TEXT,
    team_id         TEXT NOT NULL,
    team_key        TEXT NOT NULL,
    state_id        TEXT NOT NULL,
    state_name      TEXT NOT NULL,
    state_type      TEXT NOT NULL,
    state_position  REAL NOT NULL DEFAULT 0,
    -- Linear priority: 0 none, 1 urgent, 2 high, 3 medium, 4 low.
    priority        INTEGER NOT NULL DEFAULT 0,
    due_date        TEXT,
    cycle_id        TEXT,
    cycle_number    INTEGER,
    cycle_name      TEXT,
    cycle_starts_at TEXT,
    cycle_ends_at   TEXT,
    cycle_active    INTEGER NOT NULL DEFAULT 0 CHECK (cycle_active IN (0, 1)),
    labels_json     TEXT NOT NULL DEFAULT '[]',
    assigned_to_me  INTEGER NOT NULL DEFAULT 1 CHECK (assigned_to_me IN (0, 1)),
    archived        INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    -- Remote `updatedAt`.
    updated_at      TEXT NOT NULL,
    synced_at       TEXT NOT NULL,
    PRIMARY KEY (account_id, issue_id)
);

CREATE INDEX idx_linear_issues_team ON linear_issues(account_id, team_id);

CREATE TABLE linear_team_states (
    account_id TEXT NOT NULL,
    team_id    TEXT NOT NULL,
    state_id   TEXT NOT NULL,
    name       TEXT NOT NULL,
    type       TEXT NOT NULL,
    position   REAL NOT NULL DEFAULT 0,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (account_id, team_id, state_id)
);
