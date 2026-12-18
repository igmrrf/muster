//! Feed sources, canonical feed items with per-source rows, mute rules, and retention pruning
//! (SPEC §7.3).
//!
//! This repository is pure synchronous `rusqlite`. Fetching, URL canonicalisation, interest
//! matching, mute evaluation, and ranking live in `muster-feeds`; this module only persists their
//! results. Feed rows are a cache of public data plus the user's read/saved flags, so writes here
//! are not recorded in the task `AuditLog`.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::{opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// Default retention window for unsaved feed items (§7.3). Saved items are kept forever.
pub const FEED_RETENTION_DAYS: i64 = 30;

/// Storage class of a feed source (`feed_sources.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeedSourceKind {
    /// JSON API aggregators: Hacker News, Lobsters, dev.to.
    Aggregator,
    /// Generic RSS / Atom / JSON Feed (including arXiv).
    Rss,
    /// GitHub Trending scraper (with Search API fallback).
    GithubTrending,
    /// Watched GitHub repository `releases.atom`.
    GithubReleases,
}

impl FeedSourceKind {
    /// Value stored in `feed_sources.kind`.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Aggregator => "aggregator",
            Self::Rss => "rss",
            Self::GithubTrending => "github_trending",
            Self::GithubReleases => "github_releases",
        }
    }

    fn from_sql(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "aggregator" => Ok(Self::Aggregator),
            "rss" | "atom" | "json_feed" => Ok(Self::Rss),
            "github_trending" => Ok(Self::GithubTrending),
            "github_releases" => Ok(Self::GithubReleases),
            other => Err(StoreError::InvalidData {
                context: "feed_sources.kind",
                reason: format!("unknown feed source kind `{other}`"),
            }),
        }
    }
}

/// Desired state of one feed source, derived from `feeds.toml` (or OPML / TUI edits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSourceSpec {
    /// Stable identity, e.g. `hn:top`, `rss:https://…`, `releases:owner/repo`.
    pub key: String,
    /// Display name.
    pub name: String,
    /// Storage class.
    pub kind: FeedSourceKind,
    /// Fetcher identifier understood by `muster-feeds` (e.g. `hn`, `lobsters`, `rss`).
    pub fetcher: String,
    /// Fully resolved fetch URL.
    pub url: String,
    /// Whether the source is polled.
    pub enabled: bool,
    /// Per-source refresh override in seconds.
    pub refresh_interval_sec: Option<i64>,
}

/// A persisted feed source with its fetch state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSource {
    pub id: String,
    pub key: String,
    pub name: String,
    pub kind: FeedSourceKind,
    pub fetcher: String,
    pub url: String,
    pub enabled: bool,
    /// `false` once the source left `feeds.toml` but is kept because it still owns saved items.
    pub in_config: bool,
    pub refresh_interval_sec: Option<i64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_fetched_at: Option<Timestamp>,
    pub last_success_at: Option<Timestamp>,
    pub fail_count: u32,
    pub next_attempt_at: Option<Timestamp>,
    pub last_error: Option<String>,
}

/// Outcome of [`FeedsRepo::reconcile_sources`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceReconcileReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    /// Sources dropped from config but kept (disabled) because they still own saved items.
    pub retained: Vec<String>,
}

/// One normalised item from a fetch, already carrying its canonical URL.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewFeedItem {
    pub canonical_url: String,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<Timestamp>,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    /// Source-specific id (HN object id, Lobsters short id, Atom entry id, ...).
    pub external_id: Option<String>,
    /// Source popularity (points, stars today, reactions).
    pub score: Option<i64>,
    pub comments_count: Option<i64>,
    /// Discussion thread URL on that source, when it has one.
    pub discussion_url: Option<String>,
    /// 0-based position in the source's own ordering for this poll.
    pub position: Option<i64>,
}

/// Outcome of [`FeedsRepo::upsert_items`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpsertReport {
    /// Brand-new canonical items.
    pub inserted: usize,
    /// Existing canonical items newly seen on this source (cross-source dedupe).
    pub merged: usize,
    /// Items this source had already reported (metadata refreshed).
    pub updated: usize,
}

/// One `feed_item_sources` row joined with its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedItemSourceRecord {
    pub source_id: String,
    pub source_key: String,
    pub source_name: String,
    pub fetcher: String,
    pub external_id: Option<String>,
    pub score: Option<i64>,
    pub comments_count: Option<i64>,
    pub discussion_url: Option<String>,
    pub seen_at: Timestamp,
    pub position: Option<i64>,
}

/// A canonical feed item with every source it was seen on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedItemRecord {
    pub id: String,
    pub canonical_url: String,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<Timestamp>,
    /// First time any source reported the item.
    pub fetched_at: Timestamp,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub read: bool,
    pub saved: bool,
    pub sources: Vec<FeedItemSourceRecord>,
}

/// A persisted mute rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedMuteRecord {
    pub id: String,
    pub kind: String,
    pub pattern: String,
    pub created_at: Timestamp,
}

/// Repository for feed tables.
pub struct FeedsRepo;

const SOURCE_COLUMNS: &str = "id, key, name, kind, fetcher, url, enabled, in_config, \
     refresh_interval_sec, etag, last_modified, last_fetched_at, last_success_at, fail_count, \
     next_attempt_at, last_error";

fn source_from_row(row: &Row<'_>) -> Result<FeedSource, StoreError> {
    let url: String = row.get(5)?;
    let key: Option<String> = row.get(1)?;
    let kind: String = row.get(3)?;
    let fetcher: Option<String> = row.get(4)?;
    let fail: i64 = row.get(13)?;
    Ok(FeedSource {
        id: row.get(0)?,
        key: key.unwrap_or_else(|| url.clone()),
        name: row.get(2)?,
        kind: FeedSourceKind::from_sql(&kind)?,
        fetcher: fetcher.unwrap_or_else(|| "rss".to_owned()),
        url,
        enabled: row.get::<_, i64>(6)? != 0,
        in_config: row.get::<_, i64>(7)? != 0,
        refresh_interval_sec: row.get(8)?,
        etag: row.get(9)?,
        last_modified: row.get(10)?,
        last_fetched_at: opt_ts_from_sql(row.get(11)?, "feed_sources.last_fetched_at")?,
        last_success_at: opt_ts_from_sql(row.get(12)?, "feed_sources.last_success_at")?,
        fail_count: u32::try_from(fail.max(0)).unwrap_or(u32::MAX),
        next_attempt_at: opt_ts_from_sql(row.get(14)?, "feed_sources.next_attempt_at")?,
        last_error: row.get(15)?,
    })
}

fn tags_to_json(tags: &[String]) -> Result<String, StoreError> {
    Ok(serde_json::to_string(tags)?)
}

fn tags_from_json(raw: &str) -> Result<Vec<String>, StoreError> {
    Ok(serde_json::from_str(raw)?)
}

/// Union of `a` and `b`, case-insensitive, keeping first-seen order and spelling.
fn merge_tags(a: &[String], b: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in a.iter().chain(b) {
        let t = tag.trim();
        if !t.is_empty() && seen.insert(t.to_lowercase()) {
            out.push(t.to_owned());
        }
    }
    out
}

impl FeedsRepo {
    /// All sources in insertion order (approximately `feeds.toml` order).
    pub fn list_sources(conn: &Connection) -> Result<Vec<FeedSource>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SOURCE_COLUMNS} FROM feed_sources ORDER BY rowid;"
        ))?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(source_from_row(row)?);
        }
        Ok(out)
    }

    /// Look up a source by its stable key.
    pub fn get_source_by_key(
        conn: &Connection,
        key: &str,
    ) -> Result<Option<FeedSource>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SOURCE_COLUMNS} FROM feed_sources WHERE key = ?1;"
        ))?;
        let mut rows = stmt.query(params![key])?;
        match rows.next()? {
            Some(row) => Ok(Some(source_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// Make `feed_sources` match `specs` (config is the source of truth).
    ///
    /// Sources missing from `specs` are deleted, except those still owning saved items, which are
    /// kept disabled with `in_config = 0` so saved items survive forever. Items shared with another
    /// source are re-homed before a delete so cross-source items are not lost.
    pub fn reconcile_sources(
        conn: &mut Connection,
        specs: &[FeedSourceSpec],
    ) -> Result<SourceReconcileReport, StoreError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = SourceReconcileReport::default();
        let existing = Self::list_sources(&tx)?;
        let by_key: HashMap<&str, &FeedSource> =
            existing.iter().map(|s| (s.key.as_str(), s)).collect();
        let mut wanted = HashSet::new();

        for spec in specs {
            if !wanted.insert(spec.key.as_str()) {
                continue;
            }
            let row = by_key.get(spec.key.as_str()).copied().or_else(|| {
                // Adopt a legacy row (no key) or a row registered under another key for this URL.
                existing
                    .iter()
                    .find(|s| s.url == spec.url && !specs.iter().any(|o| o.key == s.key))
            });
            match row {
                Some(cur) => {
                    let changed = cur.key != spec.key
                        || cur.name != spec.name
                        || cur.kind != spec.kind
                        || cur.fetcher != spec.fetcher
                        || cur.url != spec.url
                        || cur.enabled != spec.enabled
                        || !cur.in_config
                        || cur.refresh_interval_sec != spec.refresh_interval_sec;
                    if changed {
                        let url_changed = cur.url != spec.url;
                        tx.execute(
                            "UPDATE feed_sources SET key = ?2, name = ?3, kind = ?4, fetcher = ?5, \
                             url = ?6, enabled = ?7, in_config = 1, refresh_interval_sec = ?8, \
                             etag = CASE WHEN ?9 THEN NULL ELSE etag END, \
                             last_modified = CASE WHEN ?9 THEN NULL ELSE last_modified END \
                             WHERE id = ?1;",
                            params![
                                cur.id,
                                spec.key,
                                spec.name,
                                spec.kind.as_sql(),
                                spec.fetcher,
                                spec.url,
                                i64::from(spec.enabled),
                                spec.refresh_interval_sec,
                                url_changed,
                            ],
                        )?;
                        report.updated.push(spec.key.clone());
                    }
                }
                None => {
                    tx.execute(
                        "INSERT INTO feed_sources (id, key, name, kind, fetcher, url, enabled, \
                         in_config, refresh_interval_sec) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8);",
                        params![
                            Ulid::generate().to_string(),
                            spec.key,
                            spec.name,
                            spec.kind.as_sql(),
                            spec.fetcher,
                            spec.url,
                            i64::from(spec.enabled),
                            spec.refresh_interval_sec,
                        ],
                    )?;
                    report.added.push(spec.key.clone());
                }
            }
        }

        for cur in &existing {
            let adopted = specs.iter().any(|s| s.url == cur.url);
            if wanted.contains(cur.key.as_str()) || adopted || !cur.in_config {
                continue;
            }
            // Re-home items whose primary source is going away but that another source also saw.
            tx.execute(
                "UPDATE feed_items SET source_id = (
                     SELECT s.feed_source_id FROM feed_item_sources s
                     WHERE s.feed_item_id = feed_items.id AND s.feed_source_id != ?1 LIMIT 1)
                 WHERE source_id = ?1 AND EXISTS (
                     SELECT 1 FROM feed_item_sources s
                     WHERE s.feed_item_id = feed_items.id AND s.feed_source_id != ?1);",
                params![cur.id],
            )?;
            let saved: i64 = tx.query_row(
                "SELECT COUNT(*) FROM feed_items WHERE source_id = ?1 AND is_saved = 1;",
                params![cur.id],
                |r| r.get(0),
            )?;
            if saved > 0 {
                tx.execute(
                    "UPDATE feed_sources SET enabled = 0, in_config = 0 WHERE id = ?1;",
                    params![cur.id],
                )?;
                report.retained.push(cur.key.clone());
            } else {
                tx.execute("DELETE FROM feed_sources WHERE id = ?1;", params![cur.id])?;
                report.removed.push(cur.key.clone());
            }
        }

        tx.commit()?;
        Ok(report)
    }

    /// Enable or disable a source (TUI toggle); `NotFound` for an unknown key.
    pub fn set_source_enabled(
        conn: &Connection,
        key: &str,
        enabled: bool,
    ) -> Result<(), StoreError> {
        let n = conn.execute(
            "UPDATE feed_sources SET enabled = ?2 WHERE key = ?1;",
            params![key, i64::from(enabled)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound {
                entity: "feed source",
                id: key.to_owned(),
            });
        }
        Ok(())
    }

    /// Record a `200 OK` poll: store validators and clear backoff.
    pub fn record_fetch_success(
        conn: &Connection,
        source_id: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let now = ts_to_sql(now);
        conn.execute(
            "UPDATE feed_sources SET etag = ?2, last_modified = ?3, last_fetched_at = ?4, \
             last_success_at = ?4, fail_count = 0, next_attempt_at = NULL, last_error = NULL \
             WHERE id = ?1;",
            params![source_id, etag, last_modified, now],
        )?;
        Ok(())
    }

    /// Record a `304 Not Modified` poll: nothing changed, validators kept, backoff cleared.
    ///
    /// A 304 means the feed still lists exactly what the last successful poll saw, so those items
    /// count as seen again: their `feed_item_sources.fetched_at` moves to `now`. Without this,
    /// retention (which prunes by last-seen) would delete items still in a quiet feed after 30 days
    /// of 304s, and the next `200` would bring them back unread. The rows bumped are exactly the
    /// ones stamped by the previous success (`fetched_at = last_success_at`; `upsert_items` and
    /// [`Self::record_fetch_success`] share one `now`), so items that already dropped out of the
    /// feed keep ageing normally.
    pub fn record_not_modified(
        conn: &mut Connection,
        source_id: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let now = ts_to_sql(now);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE feed_item_sources SET fetched_at = ?2 \
             WHERE feed_source_id = ?1 AND fetched_at IS NOT NULL AND fetched_at = ( \
                 SELECT last_success_at FROM feed_sources WHERE id = ?1);",
            params![source_id, now],
        )?;
        tx.execute(
            "UPDATE feed_sources SET last_fetched_at = ?2, last_success_at = ?2, fail_count = 0, \
             next_attempt_at = NULL, last_error = NULL WHERE id = ?1;",
            params![source_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record a failed poll: cached items and validators are left untouched.
    pub fn record_fetch_failure(
        conn: &Connection,
        source_id: &str,
        error: &str,
        next_attempt_at: Timestamp,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE feed_sources SET last_fetched_at = ?2, fail_count = fail_count + 1, \
             next_attempt_at = ?3, last_error = ?4 WHERE id = ?1;",
            params![source_id, ts_to_sql(now), ts_to_sql(next_attempt_at), error],
        )?;
        Ok(())
    }

    /// Insert or merge `items` reported by `source_id`, deduplicating on `canonical_url`.
    ///
    /// An item already stored under the same canonical URL (from any source) gains a
    /// `feed_item_sources` row instead of a second `feed_items` row; tags are unioned and missing
    /// author / date / summary are filled in. Read/saved state is never reset.
    pub fn upsert_items(
        conn: &mut Connection,
        source_id: &str,
        items: &[NewFeedItem],
        now: Timestamp,
    ) -> Result<UpsertReport, StoreError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_sql = ts_to_sql(now);
        let mut report = UpsertReport::default();
        for item in items {
            let existing: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT id, tags_json, source_id FROM feed_items WHERE canonical_url = ?1;",
                    params![item.canonical_url],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let fresh = existing.is_none();
            let item_id = match existing {
                Some((id, tags_json, primary)) => {
                    let tags = merge_tags(&tags_from_json(&tags_json)?, &item.tags);
                    let is_primary = primary == source_id;
                    tx.execute(
                        "UPDATE feed_items SET tags_json = ?2, \
                         author = COALESCE(author, ?3), \
                         published_at = COALESCE(published_at, ?4), \
                         summary = COALESCE(summary, ?5), \
                         title = CASE WHEN ?6 THEN ?7 ELSE title END, \
                         score = CASE WHEN ?6 THEN ?8 ELSE score END, \
                         comments_url = CASE WHEN ?6 THEN COALESCE(?9, comments_url) ELSE comments_url END \
                         WHERE id = ?1;",
                        params![
                            id,
                            tags_to_json(&tags)?,
                            item.author,
                            item.published_at.map(ts_to_sql),
                            item.summary,
                            is_primary,
                            item.title,
                            item.score,
                            item.discussion_url,
                        ],
                    )?;
                    id
                }
                None => {
                    let id = Ulid::generate().to_string();
                    tx.execute(
                        "INSERT INTO feed_items (id, source_id, canonical_url, title, author, \
                         published_at, fetched_at, summary, tags_json, score, comments_url) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
                        params![
                            id,
                            source_id,
                            item.canonical_url,
                            item.title,
                            item.author,
                            item.published_at.map(ts_to_sql),
                            now_sql,
                            item.summary,
                            tags_to_json(&merge_tags(&item.tags, &[]))?,
                            item.score,
                            item.discussion_url,
                        ],
                    )?;
                    report.inserted += 1;
                    id
                }
            };
            let linked = tx
                .query_row(
                    "SELECT 1 FROM feed_item_sources WHERE feed_item_id = ?1 AND feed_source_id = ?2;",
                    params![item_id, source_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if linked {
                tx.execute(
                    "UPDATE feed_item_sources SET external_id = ?3, score = ?4, comments_count = ?5, \
                     discussion_url = ?6, fetched_at = ?7, position = ?8 \
                     WHERE feed_item_id = ?1 AND feed_source_id = ?2;",
                    params![
                        item_id,
                        source_id,
                        item.external_id,
                        item.score,
                        item.comments_count,
                        item.discussion_url,
                        now_sql,
                        item.position,
                    ],
                )?;
                report.updated += 1;
            } else {
                tx.execute(
                    "INSERT INTO feed_item_sources (feed_item_id, feed_source_id, seen_at, \
                     external_id, score, comments_count, discussion_url, fetched_at, position) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?3, ?8);",
                    params![
                        item_id,
                        source_id,
                        now_sql,
                        item.external_id,
                        item.score,
                        item.comments_count,
                        item.discussion_url,
                        item.position,
                    ],
                )?;
                if !fresh {
                    report.merged += 1;
                }
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// Every stored item with its sources. `source_ids` keeps only items seen on one of them.
    pub fn list_items(
        conn: &Connection,
        source_ids: Option<&[String]>,
    ) -> Result<Vec<FeedItemRecord>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, canonical_url, title, author, published_at, fetched_at, summary, \
             tags_json, is_read, is_saved FROM feed_items ORDER BY fetched_at DESC, rowid DESC;",
        )?;
        let mut rows = stmt.query([])?;
        let mut items = Vec::new();
        let mut index = HashMap::new();
        while let Some(row) = rows.next()? {
            let item = item_from_row(row)?;
            index.insert(item.id.clone(), items.len());
            items.push(item);
        }
        drop(rows);

        let mut stmt = conn.prepare(
            "SELECT s.feed_item_id, s.feed_source_id, COALESCE(f.key, f.url), f.name, \
             COALESCE(f.fetcher, 'rss'), s.external_id, s.score, s.comments_count, \
             s.discussion_url, COALESCE(s.fetched_at, s.seen_at), s.position \
             FROM feed_item_sources s JOIN feed_sources f ON f.id = s.feed_source_id \
             ORDER BY f.rowid;",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(0)?;
            let Some(&idx) = index.get(&item_id) else {
                continue;
            };
            let seen: String = row.get(9)?;
            items[idx].sources.push(FeedItemSourceRecord {
                source_id: row.get(1)?,
                source_key: row.get(2)?,
                source_name: row.get(3)?,
                fetcher: row.get(4)?,
                external_id: row.get(5)?,
                score: row.get(6)?,
                comments_count: row.get(7)?,
                discussion_url: row.get(8)?,
                seen_at: ts_from_sql(&seen, "feed_item_sources.fetched_at")?,
                position: row.get(10)?,
            });
        }

        if let Some(ids) = source_ids {
            let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
            items.retain(|i| {
                i.sources
                    .iter()
                    .any(|s| wanted.contains(s.source_id.as_str()))
            });
        }
        Ok(items)
    }

    /// One item by id (with sources); `NotFound` when missing.
    pub fn get_item(conn: &Connection, id: &str) -> Result<FeedItemRecord, StoreError> {
        Self::list_items(conn, None)?
            .into_iter()
            .find(|i| i.id == id)
            .ok_or_else(|| StoreError::NotFound {
                entity: "feed item",
                id: id.to_owned(),
            })
    }

    /// Set the unified read flag of an item (shared by every widget and source).
    pub fn set_read(conn: &Connection, id: &str, read: bool) -> Result<(), StoreError> {
        Self::set_flag(conn, id, "is_read", read)
    }

    /// Set the saved (read-later) flag; saved items are exempt from mutes and retention.
    pub fn set_saved(conn: &Connection, id: &str, saved: bool) -> Result<(), StoreError> {
        Self::set_flag(conn, id, "is_saved", saved)
    }

    fn set_flag(conn: &Connection, id: &str, column: &str, value: bool) -> Result<(), StoreError> {
        let n = conn.execute(
            &format!("UPDATE feed_items SET {column} = ?2 WHERE id = ?1;"),
            params![id, i64::from(value)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound {
                entity: "feed item",
                id: id.to_owned(),
            });
        }
        Ok(())
    }

    /// All mute rules, oldest first.
    pub fn list_mutes(conn: &Connection) -> Result<Vec<FeedMuteRecord>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT id, kind, pattern, created_at FROM feed_mutes ORDER BY created_at, rowid;",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let created: String = row.get(3)?;
            out.push(FeedMuteRecord {
                id: row.get(0)?,
                kind: row.get(1)?,
                pattern: row.get(2)?,
                created_at: ts_from_sql(&created, "feed_mutes.created_at")?,
            });
        }
        Ok(out)
    }

    /// Add a mute rule; returns `false` when the identical rule already exists.
    pub fn add_mute(
        conn: &Connection,
        kind: &str,
        pattern: &str,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let n = conn.execute(
            "INSERT OR IGNORE INTO feed_mutes (id, kind, pattern, created_at) VALUES (?1, ?2, ?3, ?4);",
            params![Ulid::generate().to_string(), kind, pattern, ts_to_sql(now)],
        )?;
        Ok(n > 0)
    }

    /// Remove a mute rule; returns `false` when it did not exist.
    pub fn remove_mute(conn: &Connection, kind: &str, pattern: &str) -> Result<bool, StoreError> {
        let n = conn.execute(
            "DELETE FROM feed_mutes WHERE kind = ?1 AND pattern = ?2;",
            params![kind, pattern],
        )?;
        Ok(n > 0)
    }

    /// Make `feed_mutes` match `rules` exactly. Returns `(added, removed)`.
    pub fn reconcile_mutes(
        conn: &mut Connection,
        rules: &[(String, String)],
        now: Timestamp,
    ) -> Result<(usize, usize), StoreError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = Self::list_mutes(&tx)?;
        let wanted: HashSet<(&str, &str)> = rules
            .iter()
            .map(|(k, p)| (k.as_str(), p.as_str()))
            .collect();
        let mut removed = 0;
        for m in &current {
            if !wanted.contains(&(m.kind.as_str(), m.pattern.as_str())) {
                removed += usize::from(Self::remove_mute(&tx, &m.kind, &m.pattern)?);
            }
        }
        let mut added = 0;
        for (kind, pattern) in rules {
            added += usize::from(Self::add_mute(&tx, kind, pattern, now)?);
        }
        tx.commit()?;
        Ok((added, removed))
    }

    /// Delete unsaved items not seen by any source for `retention_days` (default 30). Saved items
    /// are kept forever. Items still being re-polled are kept, so read items never reappear as
    /// unread. Returns the number of items deleted.
    pub fn prune_items(
        conn: &mut Connection,
        now: Timestamp,
        retention_days: i64,
    ) -> Result<usize, StoreError> {
        let cutoff = now
            .checked_sub(SignedDuration::from_hours(retention_days.max(0) * 24))
            .map_err(|err| StoreError::InvalidData {
                context: "feeds.prune_items",
                reason: err.to_string(),
            })?;
        let cutoff = ts_to_sql(cutoff);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "DELETE FROM feed_items WHERE is_saved = 0 AND fetched_at < ?1 AND NOT EXISTS (
                 SELECT 1 FROM feed_item_sources s
                 WHERE s.feed_item_id = feed_items.id
                   AND COALESCE(s.fetched_at, s.seen_at) >= ?1);",
            params![cutoff],
        )?;
        tx.commit()?;
        Ok(n)
    }
}

fn item_from_row(row: &Row<'_>) -> Result<FeedItemRecord, StoreError> {
    let fetched: String = row.get(5)?;
    let tags: String = row.get(7)?;
    Ok(FeedItemRecord {
        id: row.get(0)?,
        canonical_url: row.get(1)?,
        title: row.get(2)?,
        author: row.get(3)?,
        published_at: opt_ts_from_sql(row.get(4)?, "feed_items.published_at")?,
        fetched_at: ts_from_sql(&fetched, "feed_items.fetched_at")?,
        summary: row.get(6)?,
        tags: tags_from_json(&tags)?,
        read: row.get::<_, i64>(8)? != 0,
        saved: row.get::<_, i64>(9)? != 0,
        sources: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn spec(key: &str, url: &str) -> FeedSourceSpec {
        FeedSourceSpec {
            key: key.to_owned(),
            name: key.to_owned(),
            kind: FeedSourceKind::Aggregator,
            fetcher: key.split(':').next().unwrap().to_owned(),
            url: url.to_owned(),
            enabled: true,
            refresh_interval_sec: None,
        }
    }

    fn item(url: &str, title: &str) -> NewFeedItem {
        NewFeedItem {
            canonical_url: url.to_owned(),
            title: title.to_owned(),
            ..NewFeedItem::default()
        }
    }

    fn setup() -> (Store, String, String) {
        let mut store = Store::open_in_memory().unwrap();
        FeedsRepo::reconcile_sources(
            store.connection_mut(),
            &[
                spec("hn:top", "https://hn.example/front"),
                spec("lobsters:hottest", "https://lobsters.example/hottest.json"),
            ],
        )
        .unwrap();
        let sources = FeedsRepo::list_sources(store.connection()).unwrap();
        (store, sources[0].id.clone(), sources[1].id.clone())
    }

    #[test]
    fn same_canonical_url_from_two_sources_is_one_item_with_two_source_rows() {
        let (mut store, hn, lob) = setup();
        let now = ts("2026-12-17T10:00:00Z");
        let mut a = item("https://github.com/acme/widget", "Widget");
        a.tags = vec!["Rust".into()];
        a.score = Some(412);
        let r = FeedsRepo::upsert_items(store.connection_mut(), &hn, &[a], now).unwrap();
        assert_eq!(r.inserted, 1);
        let mut b = item("https://github.com/acme/widget", "Widget (lobsters title)");
        b.tags = vec!["rust".into(), "tui".into()];
        b.score = Some(45);
        let r = FeedsRepo::upsert_items(store.connection_mut(), &lob, &[b], now).unwrap();
        assert_eq!((r.inserted, r.merged), (0, 1));

        let items = FeedsRepo::list_items(store.connection(), None).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Widget");
        assert_eq!(items[0].tags, vec!["Rust", "tui"]);
        assert_eq!(items[0].sources.len(), 2);
        let n: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM feed_item_sources;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);

        // Re-poll is an update, not a new row.
        let r = FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item("https://github.com/acme/widget", "Widget v2")],
            now,
        )
        .unwrap();
        assert_eq!((r.inserted, r.merged, r.updated), (0, 0, 1));
        assert_eq!(
            FeedsRepo::list_items(store.connection(), None).unwrap()[0].title,
            "Widget v2"
        );
    }

    #[test]
    fn flags_persist_and_unknown_item_is_not_found() {
        let (mut store, hn, _) = setup();
        let now = ts("2026-12-17T10:00:00Z");
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item("https://a.example/x", "x")],
            now,
        )
        .unwrap();
        let id = FeedsRepo::list_items(store.connection(), None).unwrap()[0]
            .id
            .clone();
        FeedsRepo::set_saved(store.connection(), &id, true).unwrap();
        FeedsRepo::set_read(store.connection(), &id, true).unwrap();
        // Re-polling never resets read/saved.
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item("https://a.example/x", "x")],
            now,
        )
        .unwrap();
        let got = FeedsRepo::get_item(store.connection(), &id).unwrap();
        assert!(got.saved && got.read);
        assert!(matches!(
            FeedsRepo::set_saved(store.connection(), "nope", true),
            Err(StoreError::NotFound { .. })
        ));
    }

    #[test]
    fn retention_prunes_unsaved_after_30_days_and_keeps_saved_forever() {
        let (mut store, hn, _) = setup();
        let old = ts("2026-10-01T00:00:00Z");
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[
                item("https://a.example/old", "old"),
                item("https://a.example/saved", "saved"),
                item("https://a.example/repolled", "repolled"),
            ],
            old,
        )
        .unwrap();
        let now = ts("2026-12-17T00:00:00Z");
        // Still on the front page today: last-seen is recent, so it is kept.
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[
                item("https://a.example/repolled", "repolled"),
                item("https://a.example/new", "new"),
            ],
            now,
        )
        .unwrap();
        let items = FeedsRepo::list_items(store.connection(), None).unwrap();
        let saved = items.iter().find(|i| i.title == "saved").unwrap();
        FeedsRepo::set_saved(store.connection(), &saved.id, true).unwrap();

        let pruned =
            FeedsRepo::prune_items(store.connection_mut(), now, FEED_RETENTION_DAYS).unwrap();
        assert_eq!(pruned, 1);
        let mut left: Vec<String> = FeedsRepo::list_items(store.connection(), None)
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect();
        left.sort();
        assert_eq!(left, vec!["new", "repolled", "saved"]);
        // Exactly 30 days later than "new" is still inside the window boundary semantics.
        assert_eq!(
            FeedsRepo::prune_items(store.connection_mut(), now, FEED_RETENTION_DAYS).unwrap(),
            0
        );
    }

    #[test]
    fn not_modified_polls_keep_items_still_in_the_feed_and_let_dropped_ones_age_out() {
        let (mut store, hn, _) = setup();
        let day = |d: i64| {
            ts("2026-10-01T00:00:00Z")
                .checked_add(SignedDuration::from_hours(24 * d))
                .unwrap()
        };
        let poll_200 = |store: &mut Store, items: &[NewFeedItem], now: Timestamp| {
            FeedsRepo::upsert_items(store.connection_mut(), &hn, items, now).unwrap();
            FeedsRepo::record_fetch_success(store.connection(), &hn, Some("\"v\""), None, now)
                .unwrap();
        };
        poll_200(
            &mut store,
            &[
                item("https://a.example/stays", "stays"),
                item("https://a.example/drops", "drops"),
            ],
            day(0),
        );
        // Next 200: "drops" fell off the feed. From then on the feed only answers 304.
        poll_200(
            &mut store,
            &[item("https://a.example/stays", "stays")],
            day(1),
        );
        let stays = FeedsRepo::list_items(store.connection(), None)
            .unwrap()
            .into_iter()
            .find(|i| i.title == "stays")
            .unwrap();
        FeedsRepo::set_read(store.connection(), &stays.id, true).unwrap();
        for d in 2..=40 {
            if d == 20 {
                // A failed poll in between neither refreshes nor breaks the chain.
                FeedsRepo::record_fetch_failure(
                    store.connection(),
                    &hn,
                    "http 503",
                    day(d),
                    day(d),
                )
                .unwrap();
                continue;
            }
            FeedsRepo::record_not_modified(store.connection_mut(), &hn, day(d)).unwrap();
            assert_eq!(
                FeedsRepo::prune_items(store.connection_mut(), day(d), FEED_RETENTION_DAYS)
                    .unwrap(),
                usize::from(d == 31),
                "day {d}: only `drops` (last seen day 0) is pruned, on day 31"
            );
        }
        let left = FeedsRepo::list_items(store.connection(), None).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].title, "stays");
        assert!(left[0].read);
        assert_eq!(left[0].sources[0].seen_at, day(40));
    }

    #[test]
    fn reconcile_adds_updates_removes_and_retains_sources_with_saved_items() {
        let (mut store, hn, lob) = setup();
        let now = ts("2026-12-17T10:00:00Z");
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &lob,
            &[
                item("https://a.example/keep", "keep"),
                item("https://a.example/shared", "shared"),
            ],
            now,
        )
        .unwrap();
        FeedsRepo::upsert_items(
            store.connection_mut(),
            &hn,
            &[item("https://a.example/shared", "s")],
            now,
        )
        .unwrap();
        let keep = FeedsRepo::list_items(store.connection(), None)
            .unwrap()
            .into_iter()
            .find(|i| i.title == "keep")
            .unwrap();
        FeedsRepo::set_saved(store.connection(), &keep.id, true).unwrap();

        // Drop lobsters, disable hn, add devto.
        let mut hn_spec = spec("hn:top", "https://hn.example/front");
        hn_spec.enabled = false;
        let report = FeedsRepo::reconcile_sources(
            store.connection_mut(),
            &[hn_spec, spec("devto:top", "https://devto.example/api")],
        )
        .unwrap();
        assert_eq!(report.added, vec!["devto:top"]);
        assert_eq!(report.updated, vec!["hn:top"]);
        assert_eq!(report.retained, vec!["lobsters:hottest"]);
        let sources = FeedsRepo::list_sources(store.connection()).unwrap();
        let lob_row = sources
            .iter()
            .find(|s| s.key == "lobsters:hottest")
            .unwrap();
        assert!(!lob_row.enabled && !lob_row.in_config);
        // Shared item re-homed to hn; saved item survives with its retained source.
        let items = FeedsRepo::list_items(store.connection(), None).unwrap();
        assert_eq!(items.len(), 2);

        // Idempotent.
        let mut hn_spec = spec("hn:top", "https://hn.example/front");
        hn_spec.enabled = false;
        let again = FeedsRepo::reconcile_sources(
            store.connection_mut(),
            &[hn_spec, spec("devto:top", "https://devto.example/api")],
        )
        .unwrap();
        assert_eq!(again, SourceReconcileReport::default());
    }

    #[test]
    fn fetch_state_and_mutes_round_trip() {
        let (mut store, hn, _) = setup();
        let now = ts("2026-12-17T10:00:00Z");
        FeedsRepo::record_fetch_success(store.connection(), &hn, Some("\"abc\""), Some("Wed"), now)
            .unwrap();
        FeedsRepo::record_fetch_failure(
            store.connection(),
            &hn,
            "http 503",
            ts("2026-12-17T10:05:00Z"),
            now,
        )
        .unwrap();
        let s = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
            .unwrap()
            .unwrap();
        assert_eq!(s.etag.as_deref(), Some("\"abc\""));
        assert_eq!(s.fail_count, 1);
        assert_eq!(s.last_error.as_deref(), Some("http 503"));
        FeedsRepo::record_not_modified(store.connection_mut(), &hn, now).unwrap();
        let s = FeedsRepo::get_source_by_key(store.connection(), "hn:top")
            .unwrap()
            .unwrap();
        assert_eq!((s.fail_count, s.etag.as_deref()), (0, Some("\"abc\"")));

        let rules = vec![
            ("domain".to_owned(), "example.com".to_owned()),
            ("keyword".to_owned(), "crypto".to_owned()),
        ];
        assert_eq!(
            FeedsRepo::reconcile_mutes(store.connection_mut(), &rules, now).unwrap(),
            (2, 0)
        );
        assert_eq!(
            FeedsRepo::reconcile_mutes(store.connection_mut(), &rules[..1], now).unwrap(),
            (0, 1)
        );
        assert!(!FeedsRepo::add_mute(store.connection(), "domain", "example.com", now).unwrap());
        assert!(FeedsRepo::remove_mute(store.connection(), "domain", "example.com").unwrap());
        assert!(
            FeedsRepo::list_mutes(store.connection())
                .unwrap()
                .is_empty()
        );
    }
}
