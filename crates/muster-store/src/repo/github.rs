//! GitHub widget caches (migration 0012; ticket 18): pulled items with their PR / CI badges,
//! the last fetched notifications and the daily repo-pulse samples.
//!
//! The GitHub provider gathers these during a pull and the sync engine persists them right after
//! applying the pull ([`GithubRepo::persist`]). The Home widgets (`github_inbox`,
//! `github_notifications`, `repo_pulse`) and the CLI badges only ever read this cache, so they
//! render instantly and offline.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use rusqlite::{Connection, params};

use crate::error::StoreError;
use crate::repo::{date_from_sql, date_to_sql, opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Issue or pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubItemKind {
    Issue,
    PullRequest,
}

impl GithubItemKind {
    /// Stored identifier (`issue` / `pr`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pr",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "issue" => Ok(Self::Issue),
            "pr" => Ok(Self::PullRequest),
            other => Err(StoreError::InvalidData {
                context: "github_items.kind",
                reason: format!("unknown kind `{other}`"),
            }),
        }
    }
}

/// Roll-up of a PR head commit's check runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    Success,
    Failure,
    Pending,
}

impl CiState {
    /// Stored identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Pending => "pending",
        }
    }

    /// Badge glyph (`✓` / `✗` / `●`, SPEC §9.1).
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Success => "✓",
            Self::Failure => "✗",
            Self::Pending => "●",
        }
    }

    /// Parse a stored identifier.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "success" => Some(Self::Success),
            "failure" => Some(Self::Failure),
            "pending" => Some(Self::Pending),
            _ => None,
        }
    }
}

/// One pulled GitHub issue / PR.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubItem {
    pub account_id: String,
    /// GraphQL node id (the task's `external_ref.id`).
    pub node_id: String,
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    pub kind: GithubItemKind,
    pub title: String,
    pub url: Option<String>,
    /// Raw remote status (`open`, `closed:completed`, `closed:not_planned`, `merged`, `closed`).
    pub state: String,
    pub assigned: bool,
    pub authored: bool,
    pub review_requested: bool,
    pub mentioned: bool,
    /// PR check roll-up (`None` for issues and PRs without checks).
    pub ci: Option<CiState>,
    pub updated_at: Option<Timestamp>,
}

impl GithubItem {
    /// `owner/name#42`.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// Whether the item is still open remotely.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    /// Badge text: `PR ✓`, `PR ✗`, `PR ●`, `PR` or `issue`.
    #[must_use]
    pub fn badge(&self) -> String {
        match (self.kind, self.ci) {
            (GithubItemKind::PullRequest, Some(ci)) => format!("PR {}", ci.glyph()),
            (GithubItemKind::PullRequest, None) => "PR".to_owned(),
            (GithubItemKind::Issue, _) => "issue".to_owned(),
        }
    }
}

/// One GitHub notification thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubNotification {
    pub account_id: String,
    pub thread_id: String,
    pub repo: String,
    /// `Issue`, `PullRequest`, `Release`, `Discussion`, ...
    pub subject_type: String,
    pub title: String,
    /// `mention`, `review_requested`, `assign`, `ci_activity`, ...
    pub reason: String,
    pub unread: bool,
    pub api_url: Option<String>,
    pub updated_at: Option<Timestamp>,
}

/// One daily repo-pulse sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulseSample {
    pub account_id: String,
    pub repo: String,
    /// UTC day of the sample (one row per repo per day; later samples replace earlier ones).
    pub day: Date,
    pub stars: u64,
    pub open_issues: u64,
    pub open_prs: u64,
}

/// What one successful GitHub pull learned, persisted atomically by [`GithubRepo::persist`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubCacheUpdate {
    pub account_id: String,
    /// Items seen by the pull (upserted).
    pub items: Vec<GithubItem>,
    /// The pull was a full listing: drop cached items of the account it did not return.
    pub prune_items: bool,
    /// CI refreshes for already cached PRs (`node_id`, roll-up).
    pub ci: Vec<(String, Option<CiState>)>,
    /// Fresh notification list (`None` = unchanged, e.g. a `304`).
    pub notifications: Option<Vec<GithubNotification>>,
    pub pulse: Vec<PulseSample>,
    /// Optional side-data sources the pull attempted (`notifications`, `ci`, `pulse`):
    /// `Some(reason)` = skipped (recorded in `github_side_skips`), `None` = read (clears an
    /// earlier skip). The work items synced either way.
    pub side: Vec<(String, Option<String>)>,
    /// Node ids of closed linked tasks that GitHub no longer resolves (deleted, transferred,
    /// no longer visible): their `remote_status` becomes `deleted`, a terminal state, so full
    /// pulls stop looking them up (ticket 28 P-81).
    pub gone: Vec<String>,
}

/// Optional side data the last pull of an account could not read (shown by
/// `muster sync --status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSkip {
    pub account_id: String,
    /// `notifications`, `ci` or `pulse`.
    pub source: String,
    /// Why (the scrubbed HTTP error), e.g. `HTTP 403: Resource not accessible by ...`.
    pub message: String,
    pub skipped_at: Timestamp,
}

impl GithubCacheUpdate {
    /// Nothing to write.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
            && !self.prune_items
            && self.ci.is_empty()
            && self.notifications.is_none()
            && self.pulse.is_empty()
            && self.side.is_empty()
            && self.gone.is_empty()
    }
}

/// Everything the GitHub widgets render.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubCache {
    /// Open items, newest update first.
    pub items: Vec<GithubItem>,
    /// Unread notifications, newest first.
    pub notifications: Vec<GithubNotification>,
    /// Samples since the requested day, oldest first per repo.
    pub pulse: Vec<PulseSample>,
}

impl GithubCache {
    /// No GitHub data cached yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.notifications.is_empty() && self.pulse.is_empty()
    }
}

/// Repository for the GitHub caches.
pub struct GithubRepo;

fn u64_sql(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn sql_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

impl GithubRepo {
    /// Persist one pull's cache update in a single transaction.
    pub fn persist(
        conn: &Connection,
        update: &GithubCacheUpdate,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        if update.is_empty() {
            return Ok(());
        }
        let tx = conn.unchecked_transaction()?;
        let synced = ts_to_sql(now);
        for node in &update.gone {
            tx.execute(
                "UPDATE tasks
                    SET external_ref_json = json_remove(
                        json_set(external_ref_json, '$.remote_status', 'deleted'),
                        '$.remote_mapped')
                  WHERE external_ref_json IS NOT NULL
                    AND json_extract(external_ref_json, '$.provider') = 'github'
                    AND IFNULL(json_extract(external_ref_json, '$.account_id'), '') = ?1
                    AND json_extract(external_ref_json, '$.id') = ?2;",
                params![update.account_id, node],
            )?;
        }
        if update.prune_items {
            tx.execute(
                "DELETE FROM github_items WHERE account_id = ?1;",
                params![update.account_id],
            )?;
        }
        for it in &update.items {
            tx.execute(
                "INSERT INTO github_items (account_id, node_id, repo, number, kind, title, url,
                     state, assigned, authored, review_requested, mentioned, ci, updated_at,
                     synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(account_id, node_id) DO UPDATE SET
                     repo = excluded.repo, number = excluded.number, kind = excluded.kind,
                     title = excluded.title, url = excluded.url, state = excluded.state,
                     assigned = excluded.assigned, authored = excluded.authored,
                     review_requested = excluded.review_requested,
                     mentioned = excluded.mentioned,
                     ci = COALESCE(excluded.ci, github_items.ci),
                     updated_at = excluded.updated_at, synced_at = excluded.synced_at;",
                params![
                    update.account_id,
                    it.node_id,
                    it.repo,
                    u64_sql(it.number),
                    it.kind.as_str(),
                    it.title,
                    it.url,
                    it.state,
                    it.assigned,
                    it.authored,
                    it.review_requested,
                    it.mentioned,
                    it.ci.map(CiState::as_str),
                    it.updated_at.map(ts_to_sql),
                    synced,
                ],
            )?;
        }
        for (node, ci) in &update.ci {
            tx.execute(
                "UPDATE github_items SET ci = ?3, synced_at = ?4
                 WHERE account_id = ?1 AND node_id = ?2;",
                params![update.account_id, node, ci.map(CiState::as_str), synced],
            )?;
        }
        if let Some(list) = &update.notifications {
            tx.execute(
                "DELETE FROM github_notifications WHERE account_id = ?1;",
                params![update.account_id],
            )?;
            for n in list {
                tx.execute(
                    "INSERT OR REPLACE INTO github_notifications (account_id, thread_id, repo,
                         subject_type, title, reason, unread, api_url, updated_at, synced_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
                    params![
                        update.account_id,
                        n.thread_id,
                        n.repo,
                        n.subject_type,
                        n.title,
                        n.reason,
                        n.unread,
                        n.api_url,
                        n.updated_at.map(ts_to_sql),
                        synced,
                    ],
                )?;
            }
        }
        for p in &update.pulse {
            tx.execute(
                "INSERT OR REPLACE INTO github_repo_pulse (account_id, repo, day, stars,
                     open_issues, open_prs, sampled_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params![
                    update.account_id,
                    p.repo,
                    date_to_sql(p.day),
                    u64_sql(p.stars),
                    u64_sql(p.open_issues),
                    u64_sql(p.open_prs),
                    synced,
                ],
            )?;
        }
        for (source, skipped) in &update.side {
            match skipped {
                Some(message) => tx.execute(
                    "INSERT OR REPLACE INTO github_side_skips (account_id, source, message,
                         skipped_at)
                     VALUES (?1, ?2, ?3, ?4);",
                    params![update.account_id, source, message, synced],
                )?,
                None => tx.execute(
                    "DELETE FROM github_side_skips WHERE account_id = ?1 AND source = ?2;",
                    params![update.account_id, source],
                )?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// Side data skipped by the last pulls, per account and source.
    pub fn skips(conn: &Connection) -> Result<Vec<GithubSkip>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT account_id, source, message, skipped_at FROM github_side_skips
             ORDER BY account_id, source;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (account_id, source, message, at) = row?;
            out.push(GithubSkip {
                account_id,
                source,
                message,
                skipped_at: ts_from_sql(&at, "github_side_skips.skipped_at")?,
            });
        }
        Ok(out)
    }

    /// All cached items of every account (open and closed).
    pub fn items(conn: &Connection) -> Result<Vec<GithubItem>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT account_id, node_id, repo, number, kind, title, url, state, assigned,
                    authored, review_requested, mentioned, ci, updated_at
             FROM github_items
             ORDER BY IFNULL(updated_at, synced_at) DESC, repo, number;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                (
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ),
                (
                    r.get::<_, String>(7)?,
                    r.get::<_, bool>(8)?,
                    r.get::<_, bool>(9)?,
                    r.get::<_, bool>(10)?,
                    r.get::<_, bool>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                ),
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                (account_id, node_id, repo, number, kind, title, url),
                (state, assigned, authored, review_requested, mentioned, ci, updated),
            ) = row?;
            out.push(GithubItem {
                account_id,
                node_id,
                repo,
                number: sql_u64(number),
                kind: GithubItemKind::parse(&kind)?,
                title,
                url,
                state,
                assigned,
                authored,
                review_requested,
                mentioned,
                ci: ci.as_deref().and_then(CiState::parse),
                updated_at: opt_ts_from_sql(updated, "github_items.updated_at")?,
            });
        }
        Ok(out)
    }

    /// Unread notifications of every account, newest first.
    pub fn notifications(conn: &Connection) -> Result<Vec<GithubNotification>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT account_id, thread_id, repo, subject_type, title, reason, unread, api_url,
                    updated_at
             FROM github_notifications WHERE unread = 1
             ORDER BY IFNULL(updated_at, synced_at) DESC, repo, thread_id;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, bool>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (account_id, thread_id, repo, subject_type, title, reason, unread, api_url, upd) =
                row?;
            out.push(GithubNotification {
                account_id,
                thread_id,
                repo,
                subject_type,
                title,
                reason,
                unread,
                api_url,
                updated_at: opt_ts_from_sql(upd, "github_notifications.updated_at")?,
            });
        }
        Ok(out)
    }

    /// Pulse samples on or after `since`, ordered by repo then day.
    pub fn pulse(conn: &Connection, since: Date) -> Result<Vec<PulseSample>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT account_id, repo, day, stars, open_issues, open_prs
             FROM github_repo_pulse WHERE day >= ?1
             ORDER BY repo, account_id, day;",
        )?;
        let rows = stmt.query_map(params![date_to_sql(since)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (account_id, repo, day, stars, issues, prs) = row?;
            out.push(PulseSample {
                account_id,
                repo,
                day: date_from_sql(&day, "github_repo_pulse.day")?,
                stars: sql_u64(stars),
                open_issues: sql_u64(issues),
                open_prs: sql_u64(prs),
            });
        }
        Ok(out)
    }

    /// Everything the widgets need: open items, unread notifications, pulse since `since`.
    pub fn cache(conn: &Connection, since: Date) -> Result<GithubCache, StoreError> {
        Ok(GithubCache {
            items: Self::items(conn)?
                .into_iter()
                .filter(GithubItem::is_open)
                .collect(),
            notifications: Self::notifications(conn)?,
            pulse: Self::pulse(conn, since)?,
        })
    }

    /// Badge text per node id (`PR ✓`, `issue`, ...) for task lists.
    pub fn badges(conn: &Connection) -> Result<HashMap<String, String>, StoreError> {
        Ok(Self::items(conn)?
            .into_iter()
            .map(|it| {
                let badge = format!("{} {}", it.badge(), it.key());
                (it.node_id, badge)
            })
            .collect())
    }

    /// Drop pulse samples older than `before` (keeps the sparkline window bounded).
    pub fn prune_pulse(conn: &Connection, before: Date) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "DELETE FROM github_repo_pulse WHERE day < ?1;",
            params![date_to_sql(before)],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn ts(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap()
    }

    fn item(node: &str, kind: GithubItemKind, ci: Option<CiState>) -> GithubItem {
        GithubItem {
            account_id: "work".into(),
            node_id: node.into(),
            repo: "acme/web".into(),
            number: 7,
            kind,
            title: format!("Item {node}"),
            url: Some("https://example.invalid/acme/web/pull/7".into()),
            state: "open".into(),
            assigned: false,
            authored: true,
            review_requested: false,
            mentioned: false,
            ci,
            updated_at: Some(ts(5)),
        }
    }

    #[test]
    fn persist_roundtrip_prune_and_ci_merge() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.connection();
        let mut up = GithubCacheUpdate {
            account_id: "work".into(),
            items: vec![
                item("PR_1", GithubItemKind::PullRequest, Some(CiState::Failure)),
                item("I_2", GithubItemKind::Issue, None),
            ],
            prune_items: true,
            notifications: Some(vec![GithubNotification {
                account_id: "work".into(),
                thread_id: "11".into(),
                repo: "acme/web".into(),
                subject_type: "PullRequest".into(),
                title: "Review please".into(),
                reason: "review_requested".into(),
                unread: true,
                api_url: None,
                updated_at: Some(ts(1)),
            }]),
            pulse: vec![PulseSample {
                account_id: "work".into(),
                repo: "acme/web".into(),
                day: Date::constant(2027, 1, 15),
                stars: 10,
                open_issues: 3,
                open_prs: 2,
            }],
            ..GithubCacheUpdate::default()
        };
        GithubRepo::persist(conn, &up, ts(10)).unwrap();
        let cache = GithubRepo::cache(conn, Date::constant(2027, 1, 1)).unwrap();
        assert_eq!(cache.items.len(), 2);
        assert_eq!(cache.notifications.len(), 1);
        assert_eq!(cache.pulse[0].stars, 10);
        let badges = GithubRepo::badges(conn).unwrap();
        assert_eq!(badges["PR_1"], "PR ✗ acme/web#7");
        assert_eq!(badges["I_2"], "issue acme/web#7");

        // An incremental pull without CI keeps the cached roll-up; a CI refresh replaces it.
        up.items = vec![item("PR_1", GithubItemKind::PullRequest, None)];
        up.prune_items = false;
        up.notifications = None;
        up.pulse.clear();
        GithubRepo::persist(conn, &up, ts(20)).unwrap();
        assert_eq!(GithubRepo::items(conn).unwrap().len(), 2);
        assert_eq!(
            GithubRepo::items(conn).unwrap()[0].ci,
            Some(CiState::Failure)
        );
        up.items.clear();
        up.ci = vec![("PR_1".into(), Some(CiState::Success))];
        GithubRepo::persist(conn, &up, ts(30)).unwrap();
        let pr = GithubRepo::items(conn)
            .unwrap()
            .into_iter()
            .find(|i| i.node_id == "PR_1")
            .unwrap();
        assert_eq!(pr.badge(), "PR ✓");

        // A full listing prunes items it did not return; notifications survive a `None`.
        up.ci.clear();
        up.items = vec![item("PR_1", GithubItemKind::PullRequest, None)];
        up.prune_items = true;
        GithubRepo::persist(conn, &up, ts(40)).unwrap();
        assert_eq!(GithubRepo::items(conn).unwrap().len(), 1);
        assert_eq!(GithubRepo::notifications(conn).unwrap().len(), 1);
        assert_eq!(
            GithubRepo::prune_pulse(conn, Date::constant(2027, 2, 1)).unwrap(),
            1
        );
    }

    #[test]
    fn side_skips_are_recorded_and_cleared_per_source() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.connection();
        let mut up = GithubCacheUpdate {
            account_id: "work".into(),
            side: vec![
                ("notifications".into(), Some("HTTP 403: no access".into())),
                ("ci".into(), None),
            ],
            ..GithubCacheUpdate::default()
        };
        assert!(!up.is_empty());
        GithubRepo::persist(conn, &up, ts(1)).unwrap();
        let skips = GithubRepo::skips(conn).unwrap();
        assert_eq!(skips.len(), 1);
        assert_eq!(
            (skips[0].source.as_str(), skips[0].message.as_str()),
            ("notifications", "HTTP 403: no access")
        );
        assert_eq!(skips[0].skipped_at, ts(1));
        // A source the pull did not attempt keeps its row; a successful read clears it.
        up.side = vec![("pulse".into(), None)];
        GithubRepo::persist(conn, &up, ts(2)).unwrap();
        assert_eq!(GithubRepo::skips(conn).unwrap().len(), 1);
        up.side = vec![("notifications".into(), None)];
        GithubRepo::persist(conn, &up, ts(3)).unwrap();
        assert!(GithubRepo::skips(conn).unwrap().is_empty());
    }
}
