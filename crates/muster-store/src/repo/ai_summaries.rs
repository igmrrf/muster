//! Scope-keyed cache of AI-written summaries (`ai_summaries`; migration 0016, ticket 23,
//! SPEC §10.2).
//!
//! One row per `(kind, period, sorted included workspace ids)`. Only AI output is stored
//! (deterministic templates are rebuilt from local data). A trigger on `workspaces` deletes every
//! row whose scope included a workspace whose `ai` / `ai_provider` (or `kind` / `parent_id`)
//! changed, so a flip invalidates the cache immediately, whichever process wrote it.

use jiff::Timestamp;
use muster_core::WorkspaceId;
use rusqlite::{Connection, params};

use crate::error::StoreError;
use crate::repo::{ts_from_sql, ts_to_sql};

/// A cached AI summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiSummaryRow {
    /// `brief`, `daily`, `standup`, `weekly` or `digest`.
    pub kind: String,
    /// Local date (`2026-12-19`), week (`week-2026-12-14`) or `latest` (digest).
    pub period: String,
    /// Included workspace ids, sorted.
    pub workspace_ids: Vec<WorkspaceId>,
    pub body: String,
    pub provider: String,
    pub model: String,
    pub created_at: Timestamp,
}

/// Repository for `ai_summaries`.
pub struct AiSummariesRepo;

/// The cache scope key: sorted, de-duplicated workspace ids joined by `,`.
#[must_use]
pub fn scope_key(ids: &[WorkspaceId]) -> String {
    let mut v: Vec<String> = ids.iter().map(ToString::to_string).collect();
    v.sort();
    v.dedup();
    v.join(",")
}

fn parse_ids(key: &str) -> Result<Vec<WorkspaceId>, StoreError> {
    key.split(',')
        .filter(|s| !s.is_empty())
        .map(|s| {
            WorkspaceId::parse(s).map_err(|e| StoreError::InvalidData {
                context: "ai_summaries.scope_key",
                reason: e.to_string(),
            })
        })
        .collect()
}

/// A raw `ai_summaries` row (all seven columns as stored).
pub(crate) type RawSummaryRow = [String; 7];

impl AiSummariesRepo {
    /// Raw rows whose scope includes any of `ids` (P-105: kept across a workspace update that
    /// leaves every affected workspace's *effective* `ai` / `ai_provider` unchanged, which the
    /// raw-column trigger would otherwise purge).
    pub(crate) fn stash_scoped(
        conn: &Connection,
        ids: &[WorkspaceId],
    ) -> Result<Vec<RawSummaryRow>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT kind, period, scope_key, body, provider, model, created_at
             FROM ai_summaries
             WHERE instr(',' || scope_key || ',', ',' || ?1 || ',') > 0;",
        )?;
        let mut out: Vec<RawSummaryRow> = Vec::new();
        for id in ids {
            let rows = stmt.query_map([id.to_string()], |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ])
            })?;
            for row in rows {
                let row = row?;
                if !out.iter().any(|o| o[..3] == row[..3]) {
                    out.push(row);
                }
            }
        }
        Ok(out)
    }

    /// Put back rows taken with [`Self::stash_scoped`] (rows still present are kept as is).
    pub(crate) fn restore_stash(
        conn: &Connection,
        rows: &[RawSummaryRow],
    ) -> Result<(), StoreError> {
        for r in rows {
            conn.execute(
                "INSERT OR IGNORE INTO ai_summaries
                     (kind, period, scope_key, body, provider, model, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params![r[0], r[1], r[2], r[3], r[4], r[5], r[6]],
            )?;
        }
        Ok(())
    }

    /// Insert or replace the row for `(kind, period, scope)`.
    ///
    /// An empty scope is never cached (all-excluded renders the template).
    pub fn put(conn: &Connection, row: &AiSummaryRow) -> Result<bool, StoreError> {
        let key = scope_key(&row.workspace_ids);
        if key.is_empty() {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO ai_summaries (kind, period, scope_key, body, provider, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (kind, period, scope_key) DO UPDATE SET
                 body = excluded.body, provider = excluded.provider, model = excluded.model,
                 created_at = excluded.created_at;",
            params![
                row.kind,
                row.period,
                key,
                row.body,
                row.provider,
                row.model,
                ts_to_sql(row.created_at),
            ],
        )?;
        Ok(true)
    }

    /// Every cached row for `(kind, period)`, newest first.
    pub fn list(
        conn: &Connection,
        kind: &str,
        period: &str,
    ) -> Result<Vec<AiSummaryRow>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT kind, period, scope_key, body, provider, model, created_at
             FROM ai_summaries WHERE kind = ?1 AND period = ?2
             ORDER BY created_at DESC, scope_key;",
        )?;
        let rows = stmt.query_map(params![kind, period], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, period, key, body, provider, model, at) = row?;
            out.push(AiSummaryRow {
                kind,
                period,
                workspace_ids: parse_ids(&key)?,
                body,
                provider,
                model,
                created_at: ts_from_sql(&at, "ai_summaries.created_at")?,
            });
        }
        Ok(out)
    }

    /// Delete every row whose scope includes any of `ids`. Returns the number of rows removed.
    pub fn invalidate_workspaces(
        conn: &Connection,
        ids: &[WorkspaceId],
    ) -> Result<usize, StoreError> {
        let mut n = 0;
        for id in ids {
            n += conn.execute(
                "DELETE FROM ai_summaries
                 WHERE instr(',' || scope_key || ',', ',' || ?1 || ',') > 0;",
                params![id.to_string()],
            )?;
        }
        Ok(n)
    }

    /// Number of cached rows (diagnostics and tests).
    pub fn count(conn: &Connection) -> Result<usize, StoreError> {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM ai_summaries;", [], |r| r.get(0))?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Store, WorkspacesRepo};
    use muster_core::{AuditActor, Workspace, WorkspaceKind};

    fn ws(store: &mut Store, slug: &str, parent: Option<WorkspaceId>) -> Workspace {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let w = Workspace::new(slug, slug, WorkspaceKind::Personal, parent, now).unwrap();
        store
            .batch(AuditActor::User, now, |b| WorkspacesRepo::create(b, &w))
            .unwrap()
            .0
    }

    fn row(kind: &str, ids: &[WorkspaceId], body: &str) -> AiSummaryRow {
        AiSummaryRow {
            kind: kind.into(),
            period: "2026-12-19".into(),
            workspace_ids: ids.to_vec(),
            body: body.into(),
            provider: "fixture".into(),
            model: "m".into(),
            created_at: Timestamp::from_second(1_800_000_100).unwrap(),
        }
    }

    #[test]
    fn put_upserts_per_scope_and_never_caches_empty_scope() {
        let mut store = Store::open_in_memory().unwrap();
        let a = ws(&mut store, "alpha", None);
        let b = ws(&mut store, "beta", None);
        let conn = store.connection();
        assert!(AiSummariesRepo::put(conn, &row("brief", &[a.id, b.id], "one")).unwrap());
        assert!(AiSummariesRepo::put(conn, &row("brief", &[b.id, a.id], "two")).unwrap());
        assert!(AiSummariesRepo::put(conn, &row("brief", &[a.id], "only a")).unwrap());
        assert!(!AiSummariesRepo::put(conn, &row("brief", &[], "none")).unwrap());
        let rows = AiSummariesRepo::list(conn, "brief", "2026-12-19").unwrap();
        assert_eq!(rows.len(), 2, "same scope in another order is the same key");
        let both = rows.iter().find(|r| r.workspace_ids.len() == 2).unwrap();
        assert_eq!(both.body, "two");
        let mut sorted = vec![a.id, b.id];
        sorted.sort_by_key(ToString::to_string);
        assert_eq!(both.workspace_ids, sorted);
        assert!(
            AiSummariesRepo::list(conn, "digest", "latest")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn flipping_ai_or_pin_invalidates_rows_that_included_the_workspace() {
        let mut store = Store::open_in_memory().unwrap();
        let a = ws(&mut store, "alpha", None);
        let b = ws(&mut store, "beta", None);
        let child = ws(&mut store, "beta-child", Some(b.id));
        let conn = store.connection();
        AiSummariesRepo::put(conn, &row("brief", &[a.id, b.id], "ab")).unwrap();
        AiSummariesRepo::put(conn, &row("brief", &[a.id], "a")).unwrap();
        AiSummariesRepo::put(conn, &row("digest", &[child.id], "c")).unwrap();
        assert_eq!(AiSummariesRepo::count(conn).unwrap(), 3);

        // Renaming does not invalidate.
        let now = Timestamp::from_second(1_800_000_200).unwrap();
        let mut renamed = b.clone();
        renamed.name = "Beta renamed".into();
        store
            .batch(AuditActor::User, now, |t| {
                WorkspacesRepo::update(t, &renamed)
            })
            .unwrap();
        assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 3);

        // `ai = false` on beta drops the rows containing beta or its child.
        let mut off = renamed.clone();
        off.ai_enabled = Some(false);
        store
            .batch(AuditActor::User, now, |t| WorkspacesRepo::update(t, &off))
            .unwrap();
        let conn = store.connection();
        let left = AiSummariesRepo::list(conn, "brief", "2026-12-19").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].body, "a");
        assert!(
            AiSummariesRepo::list(conn, "digest", "2026-12-19")
                .unwrap()
                .is_empty()
        );

        // An `ai_provider` pin change on alpha drops alpha's row.
        let mut pinned = a.clone();
        pinned.ai_provider = Some("ollama".into());
        store
            .batch(AuditActor::User, now, |t| {
                WorkspacesRepo::update(t, &pinned)
            })
            .unwrap();
        assert_eq!(AiSummariesRepo::count(store.connection()).unwrap(), 0);
    }

    #[test]
    fn explicit_invalidation_matches_whole_ids_only() {
        let mut store = Store::open_in_memory().unwrap();
        let a = ws(&mut store, "alpha", None);
        let b = ws(&mut store, "beta", None);
        let conn = store.connection();
        AiSummariesRepo::put(conn, &row("weekly", &[a.id], "a")).unwrap();
        AiSummariesRepo::put(conn, &row("weekly", &[b.id], "b")).unwrap();
        assert_eq!(
            AiSummariesRepo::invalidate_workspaces(conn, &[b.id]).unwrap(),
            1
        );
        assert_eq!(AiSummariesRepo::count(conn).unwrap(), 1);
    }
}
