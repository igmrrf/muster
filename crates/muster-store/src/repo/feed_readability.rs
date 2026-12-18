//! Article readability cache (`feed_readability_cache`, SPEC §7.3).
//!
//! The Feeds reader extracts an article lazily when it is opened and stores the markdown here.
//! A row is served while it is fresh (`expires_at` in the future, default 7 days after the fetch)
//! or for as long as its item is saved (read-later items stay readable offline forever). Deleting
//! a feed item (retention) cascades to its cache row.

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::error::StoreError;
use crate::repo::feeds::FeedsRepo;
use crate::repo::{opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Default readability cache lifetime for unsaved items, in days.
pub const READABILITY_CACHE_DAYS: i64 = 7;

/// One cached, readability-extracted article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedArticle {
    pub feed_item_id: String,
    pub markdown: String,
    pub fetched_at: Timestamp,
    /// When the row stops being served for an unsaved item (`None` = never).
    pub expires_at: Option<Timestamp>,
}

impl FeedsRepo {
    /// The cached article for `item_id` when it is still servable at `now`: the item is saved, or
    /// the row has not expired. Expired rows of unsaved items are treated as missing.
    pub fn get_readability(
        conn: &Connection,
        item_id: &str,
        now: Timestamp,
    ) -> Result<Option<CachedArticle>, StoreError> {
        let row = conn
            .query_row(
                "SELECT c.content_markdown, c.fetched_at, c.expires_at, i.is_saved \
                 FROM feed_readability_cache c JOIN feed_items i ON i.id = c.feed_item_id \
                 WHERE c.feed_item_id = ?1;",
                params![item_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)? != 0,
                    ))
                },
            )
            .optional()?;
        let Some((markdown, fetched, expires, saved)) = row else {
            return Ok(None);
        };
        let expires_at = opt_ts_from_sql(expires, "feed_readability_cache.expires_at")?;
        if !saved && expires_at.is_some_and(|e| e <= now) {
            return Ok(None);
        }
        Ok(Some(CachedArticle {
            feed_item_id: item_id.to_owned(),
            markdown,
            fetched_at: ts_from_sql(&fetched, "feed_readability_cache.fetched_at")?,
            expires_at,
        }))
    }

    /// Store (or replace) the extracted article for `item_id`, expiring `ttl_days` after `now`
    /// unless the item is (or later becomes) saved.
    pub fn put_readability(
        conn: &Connection,
        item_id: &str,
        markdown: &str,
        now: Timestamp,
        ttl_days: i64,
    ) -> Result<(), StoreError> {
        let expires = now
            .checked_add(SignedDuration::from_hours(
                ttl_days.max(0).saturating_mul(24),
            ))
            .map_err(|err| StoreError::InvalidData {
                context: "feeds.put_readability",
                reason: err.to_string(),
            })?;
        conn.execute(
            "INSERT INTO feed_readability_cache (feed_item_id, content_markdown, fetched_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(feed_item_id) DO UPDATE SET content_markdown = excluded.content_markdown, \
             fetched_at = excluded.fetched_at, expires_at = excluded.expires_at;",
            params![item_id, markdown, ts_to_sql(now), ts_to_sql(expires)],
        )?;
        Ok(())
    }

    /// Delete expired cache rows of unsaved items. Returns the number of rows deleted.
    pub fn prune_readability(conn: &Connection, now: Timestamp) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "DELETE FROM feed_readability_cache WHERE expires_at IS NOT NULL AND expires_at <= ?1 \
             AND feed_item_id IN (SELECT id FROM feed_items WHERE is_saved = 0);",
            params![ts_to_sql(now)],
        )?)
    }

    /// Whether a cache row exists for `item_id` (expired or not).
    pub fn has_readability_row(conn: &Connection, item_id: &str) -> Result<bool, StoreError> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM feed_readability_cache WHERE feed_item_id = ?1;",
                params![item_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use crate::repo::feeds::{FeedSourceKind, FeedSourceSpec, NewFeedItem};

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn setup() -> (Store, String) {
        let mut store = Store::open_in_memory().unwrap();
        FeedsRepo::reconcile_sources(
            store.connection_mut(),
            &[FeedSourceSpec {
                key: "hn:top".to_owned(),
                name: "hn:top".to_owned(),
                kind: FeedSourceKind::Aggregator,
                fetcher: "hn".to_owned(),
                url: "https://hn.example/front".to_owned(),
                enabled: true,
                refresh_interval_sec: None,
            }],
        )
        .unwrap();
        let source = FeedsRepo::list_sources(store.connection()).unwrap()[0]
            .id
            .clone();
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &source,
            &[NewFeedItem {
                canonical_url: "https://blog.example/post".to_owned(),
                title: "A post".to_owned(),
                ..NewFeedItem::default()
            }],
            ts("2025-12-01T00:00:00Z"),
        )
        .unwrap();
        let id = FeedsRepo::list_items(store.connection(), None).unwrap()[0]
            .id
            .clone();
        (store, id)
    }

    #[test]
    fn unsaved_rows_expire_after_ttl_and_saved_rows_never_do() {
        let (store, id) = setup();
        let conn = store.connection();
        let t0 = ts("2025-12-01T10:00:00Z");
        assert!(FeedsRepo::get_readability(conn, &id, t0).unwrap().is_none());
        FeedsRepo::put_readability(conn, &id, "# Hello", t0, 7).unwrap();

        let day6 = ts("2025-12-07T09:59:00Z");
        let day7 = ts("2025-12-08T10:00:00Z");
        let hit = FeedsRepo::get_readability(conn, &id, day6)
            .unwrap()
            .unwrap();
        assert_eq!(hit.markdown, "# Hello");
        assert_eq!(hit.expires_at, Some(day7));
        assert!(
            FeedsRepo::get_readability(conn, &id, day7)
                .unwrap()
                .is_none()
        );

        // Saving the item keeps the (already expired) row servable forever.
        FeedsRepo::set_saved(conn, &id, true).unwrap();
        let later = ts("2027-01-01T00:00:00Z");
        assert!(
            FeedsRepo::get_readability(conn, &id, later)
                .unwrap()
                .is_some()
        );
        assert_eq!(FeedsRepo::prune_readability(conn, later).unwrap(), 0);

        // Unsaving makes it prunable again.
        FeedsRepo::set_saved(conn, &id, false).unwrap();
        assert_eq!(FeedsRepo::prune_readability(conn, later).unwrap(), 1);
        assert!(!FeedsRepo::has_readability_row(conn, &id).unwrap());
    }

    #[test]
    fn put_replaces_and_retention_cascades() {
        let (mut store, id) = setup();
        let t0 = ts("2025-12-01T10:00:00Z");
        FeedsRepo::put_readability(store.connection(), &id, "v1", t0, 7).unwrap();
        FeedsRepo::put_readability(store.connection(), &id, "v2", t0, 7).unwrap();
        let hit = FeedsRepo::get_readability(store.connection(), &id, t0)
            .unwrap()
            .unwrap();
        assert_eq!(hit.markdown, "v2");
        // 40 days later the unsaved item is pruned by retention; its cache row goes with it.
        let pruned =
            FeedsRepo::prune_items(store.connection_mut(), ts("2026-01-10T00:00:00Z"), 30).unwrap();
        assert_eq!(pruned, 1);
        assert!(!FeedsRepo::has_readability_row(store.connection(), &id).unwrap());
    }
}
