-- 0012: GitHub widget caches (SPEC §7.2, §9.1; ticket 18).
--
-- Tasks for GitHub work items live in `tasks` (linked through `external_ref_json`, keyed by the
-- item's GraphQL node id). These tables only cache what the Home widgets and badges need and
-- are rewritten by every successful pull; nothing here is user data and nothing is pushed.
--
-- * `github_items`: one row per pulled issue / PR (kind, repo#number, why it is mine, the PR's
--   CI check roll-up). Drives the `github_inbox` widget and the `PR ✓/✗/●` badges.
-- * `github_notifications`: the last fetched GitHub notifications (unread threads). They stay a
--   lightweight list and never become tasks.
-- * `github_repo_pulse`: one sample per repo per UTC day (stars, open issues, open PRs) for the
--   `repo_pulse` sparklines.
-- * `github_side_skips`: optional side data (`notifications`, `ci`, `pulse`) the last pull could
--   not read (for example a `403` because the token lacks the permission). The work items still
--   sync; `muster sync --status` shows these rows. A later successful fetch deletes the row.
-- Credentials are never stored here (Keychain only).

CREATE TABLE github_items (
    account_id       TEXT NOT NULL,
    node_id          TEXT NOT NULL,
    repo             TEXT NOT NULL,
    number           INTEGER NOT NULL CHECK (number >= 0),
    kind             TEXT NOT NULL CHECK (kind IN ('issue', 'pr')),
    title            TEXT NOT NULL,
    url              TEXT,
    state            TEXT NOT NULL,
    assigned         INTEGER NOT NULL DEFAULT 0 CHECK (assigned IN (0, 1)),
    authored         INTEGER NOT NULL DEFAULT 0 CHECK (authored IN (0, 1)),
    review_requested INTEGER NOT NULL DEFAULT 0 CHECK (review_requested IN (0, 1)),
    mentioned        INTEGER NOT NULL DEFAULT 0 CHECK (mentioned IN (0, 1)),
    ci               TEXT CHECK (ci IS NULL OR ci IN ('success', 'failure', 'pending')),
    updated_at       TEXT,
    synced_at        TEXT NOT NULL,
    PRIMARY KEY (account_id, node_id)
);

CREATE TABLE github_notifications (
    account_id   TEXT NOT NULL,
    thread_id    TEXT NOT NULL,
    repo         TEXT NOT NULL,
    subject_type TEXT NOT NULL,
    title        TEXT NOT NULL,
    reason       TEXT NOT NULL,
    unread       INTEGER NOT NULL DEFAULT 1 CHECK (unread IN (0, 1)),
    api_url      TEXT,
    updated_at   TEXT,
    synced_at    TEXT NOT NULL,
    PRIMARY KEY (account_id, thread_id)
);

CREATE TABLE github_repo_pulse (
    account_id  TEXT NOT NULL,
    repo        TEXT NOT NULL,
    day         TEXT NOT NULL,
    stars       INTEGER NOT NULL CHECK (stars >= 0),
    open_issues INTEGER NOT NULL CHECK (open_issues >= 0),
    open_prs    INTEGER NOT NULL CHECK (open_prs >= 0),
    sampled_at  TEXT NOT NULL,
    PRIMARY KEY (account_id, repo, day)
);

CREATE TABLE github_side_skips (
    account_id TEXT NOT NULL,
    source     TEXT NOT NULL,
    message    TEXT NOT NULL,
    skipped_at TEXT NOT NULL,
    PRIMARY KEY (account_id, source)
);

CREATE INDEX idx_github_items_state ON github_items(state, kind);
CREATE INDEX idx_github_notifications_repo ON github_notifications(unread, repo);
