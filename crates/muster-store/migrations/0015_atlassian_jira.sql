-- 0015: Atlassian multi-account registry and Jira Cloud sync (SPEC §9.3; ticket 20).
--
-- * `atlassian_accounts` (from 0001) gains the account's auth mode, its primary site URL and
--   when its credential was last verified. `cloud_account_id` holds the Atlassian accountId
--   returned by `/rest/api/3/myself`.
-- * `atlassian_sites` (from 0001, still empty before this ticket) is rebuilt so the same site
--   (`cloud_id`) can be registered by several Muster accounts: the id is unique per account,
--   not globally. It also gains the discovered products / scopes (OAuth 3LO
--   `accessible-resources`), the user's Jira time zone (for the `updated >=` JQL cursor) and
--   the site-specific Sprint custom field id.
-- * `atlassian_widget_cache` keeps the Home `jira` widget data (open issues from the widget JQL
--   and sprint progress) per account, refreshed by each sync so the widget renders offline.
-- * `time_entries.remote_worklog_id` records the Jira worklog created for a time entry, so a
--   worklog push is idempotent (never sent twice for one entry).

ALTER TABLE atlassian_accounts ADD COLUMN auth_mode TEXT NOT NULL DEFAULT 'scoped_api_token'
    CHECK (auth_mode IN ('scoped_api_token', 'oauth_3lo', 'classic_api_token'));
ALTER TABLE atlassian_accounts ADD COLUMN site_url TEXT;
ALTER TABLE atlassian_accounts ADD COLUMN verified_at TEXT;

CREATE TABLE atlassian_sites_new (
    id              TEXT PRIMARY KEY NOT NULL,
    account_id      TEXT NOT NULL REFERENCES atlassian_accounts(id) ON DELETE CASCADE,
    cloud_id        TEXT NOT NULL,
    site_url        TEXT NOT NULL,
    site_name       TEXT NOT NULL,
    workspace_id    TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    updated_at      TEXT NOT NULL,
    products_json   TEXT NOT NULL DEFAULT '[]',
    scopes_json     TEXT NOT NULL DEFAULT '[]',
    self_account_id TEXT,
    time_zone       TEXT,
    sprint_field    TEXT,
    UNIQUE (account_id, cloud_id)
);

INSERT INTO atlassian_sites_new (id, account_id, cloud_id, site_url, site_name, workspace_id,
                                 enabled, updated_at)
SELECT id, account_id, cloud_id, site_url, site_name, workspace_id, enabled, updated_at
FROM atlassian_sites;

DROP TABLE atlassian_sites;
ALTER TABLE atlassian_sites_new RENAME TO atlassian_sites;
CREATE INDEX idx_atlassian_sites_account_id ON atlassian_sites(account_id);

CREATE TABLE atlassian_widget_cache (
    account_id   TEXT PRIMARY KEY NOT NULL,
    payload_json TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

ALTER TABLE time_entries ADD COLUMN remote_worklog_id TEXT;
