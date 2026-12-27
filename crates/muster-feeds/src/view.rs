//! Merged and per-source item lists: mutes applied, interests badged, `Ranked` or `Newest` order.

use std::collections::HashMap;

use jiff::Timestamp;
use muster_core::FeedsConfig;
use muster_store::{FeedItemRecord, FeedsRepo};
use rusqlite::Connection;

use crate::canonical::host_of;
use crate::error::FeedError;
use crate::interests::InterestMatcher;
use crate::mute::{MuteRule, MuteSet};
use crate::rank::{RankInputs, score};
use crate::sources::source_label;

/// Item ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedSort {
    /// Recency decay + interest / multi-source boosts + popularity tiebreaker (merged default).
    Ranked,
    /// Newest first, then source order (single-source default).
    Newest,
}

/// What to list.
#[derive(Debug, Clone)]
pub struct FeedQuery {
    /// Only items seen on these source ids (`None` = merged view of every source).
    pub source_ids: Option<Vec<String>>,
    pub sort: FeedSort,
    /// Include muted items (flagged with `muted_by`).
    pub include_muted: bool,
    pub limit: Option<usize>,
}

impl Default for FeedQuery {
    fn default() -> Self {
        Self {
            source_ids: None,
            sort: FeedSort::Ranked,
            include_muted: false,
            limit: None,
        }
    }
}

/// One source badge (`HN 412`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBadge {
    pub source_key: String,
    pub source_name: String,
    pub label: String,
    pub score: Option<i64>,
    pub comments_count: Option<i64>,
    pub discussion_url: Option<String>,
    pub external_id: Option<String>,
}

impl SourceBadge {
    /// `HN 412`, or just the label without a score.
    #[must_use]
    pub fn text(&self) -> String {
        match self.score {
            Some(s) => format!("{} {s}", self.label),
            None => self.label.clone(),
        }
    }
}

/// An item ready for display.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItemView {
    pub item: FeedItemRecord,
    /// Host without `www.`.
    pub domain: Option<String>,
    /// Interests that matched (non-empty = interest badge).
    pub interests: Vec<String>,
    /// Rule hiding the item (only present with `include_muted`).
    pub muted_by: Option<MuteRule>,
    /// `Ranked` score (computed for every sort).
    pub rank: f64,
    pub badges: Vec<SourceBadge>,
}

impl FeedItemView {
    /// Combined source badges, e.g. `HN 412 · Lobsters 45`.
    #[must_use]
    pub fn badge_line(&self) -> String {
        self.badge_line_with("·")
    }

    /// [`Self::badge_line`] joined with another separator glyph (e.g. `|` for ASCII displays).
    #[must_use]
    pub fn badge_line_with(&self, sep: &str) -> String {
        self.badges
            .iter()
            .map(SourceBadge::text)
            .collect::<Vec<_>>()
            .join(&format!(" {sep} "))
    }

    /// Publication time, or first-seen time when the source gives none.
    #[must_use]
    pub fn when(&self) -> Timestamp {
        self.item.published_at.unwrap_or(self.item.fetched_at)
    }
}

/// List items from SQLite with mutes (SQLite mirror) and interests (`cfg`) applied.
pub fn list_feed(
    conn: &Connection,
    cfg: &FeedsConfig,
    query: &FeedQuery,
    now: Timestamp,
) -> Result<Vec<FeedItemView>, FeedError> {
    let items = FeedsRepo::list_items(conn, query.source_ids.as_deref())?;
    let mutes = MuteSet::from_records(&FeedsRepo::list_mutes(conn)?);
    let interests = InterestMatcher::new(&cfg.interests);
    Ok(build_views(items, &mutes, &interests, query, now))
}

/// Pure core of [`list_feed`] (exposed for tests and the TUI).
#[must_use]
pub fn build_views(
    items: Vec<FeedItemRecord>,
    mutes: &MuteSet,
    interests: &InterestMatcher,
    query: &FeedQuery,
    now: Timestamp,
) -> Vec<FeedItemView> {
    // Max score per source across the listed items, for the normalised popularity tiebreaker.
    let mut max_score: HashMap<&str, i64> = HashMap::new();
    for item in &items {
        for s in &item.sources {
            if let Some(sc) = s.score {
                let e = max_score.entry(s.source_key.as_str()).or_insert(0);
                *e = (*e).max(sc);
            }
        }
    }
    let popularity = |item: &FeedItemRecord| -> f64 {
        item.sources
            .iter()
            .filter_map(|s| {
                let max = *max_score.get(s.source_key.as_str())?;
                let sc = s.score?;
                (max > 0).then(|| sc.max(0) as f64 / max as f64)
            })
            .fold(0.0, f64::max)
    };
    let mut views: Vec<(FeedItemView, i64)> = Vec::new();
    for item in &items {
        let muted_by = mutes.item_rule(item).cloned();
        if muted_by.is_some() && !query.include_muted {
            continue;
        }
        let matched = interests.matches(&item.title, &item.tags);
        let rank = score(
            &RankInputs {
                published: item.published_at.unwrap_or(item.fetched_at),
                interest: !matched.is_empty(),
                source_count: item.sources.len(),
                popularity: popularity(item),
            },
            now,
        );
        let position = item
            .sources
            .iter()
            .filter_map(|s| s.position)
            .min()
            .unwrap_or(i64::MAX);
        views.push((
            FeedItemView {
                domain: host_of(&item.canonical_url),
                interests: matched,
                muted_by,
                rank,
                badges: item
                    .sources
                    .iter()
                    .map(|s| SourceBadge {
                        source_key: s.source_key.clone(),
                        source_name: s.source_name.clone(),
                        label: source_label(&s.fetcher, &s.source_name),
                        score: s.score,
                        comments_count: s.comments_count,
                        discussion_url: s.discussion_url.clone(),
                        external_id: s.external_id.clone(),
                    })
                    .collect(),
                item: item.clone(),
            },
            position,
        ));
    }
    match query.sort {
        FeedSort::Ranked => views.sort_by(|(a, _), (b, _)| {
            b.rank
                .total_cmp(&a.rank)
                .then_with(|| b.when().cmp(&a.when()))
        }),
        FeedSort::Newest => {
            views.sort_by(|(a, pa), (b, pb)| b.when().cmp(&a.when()).then_with(|| pa.cmp(pb)))
        }
    }
    let mut out: Vec<FeedItemView> = views.into_iter().map(|(v, _)| v).collect();
    if let Some(limit) = query.limit {
        out.truncate(limit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;
    use muster_store::FeedItemSourceRecord;

    fn now() -> Timestamp {
        "2026-12-17T12:00:00Z".parse().unwrap()
    }

    fn src(key: &str, score: Option<i64>) -> FeedItemSourceRecord {
        FeedItemSourceRecord {
            source_id: key.into(),
            source_key: key.into(),
            source_name: key.into(),
            fetcher: key.split(':').next().unwrap().into(),
            external_id: None,
            score,
            comments_count: None,
            discussion_url: None,
            seen_at: now(),
            position: Some(0),
        }
    }

    fn item(
        id: &str,
        title: &str,
        hours_ago: i64,
        sources: Vec<FeedItemSourceRecord>,
    ) -> FeedItemRecord {
        FeedItemRecord {
            id: id.into(),
            canonical_url: format!("https://{id}.example.com/post"),
            title: title.into(),
            author: None,
            published_at: Some(now() - SignedDuration::from_hours(hours_ago)),
            fetched_at: now(),
            summary: None,
            tags: Vec::new(),
            read: false,
            saved: false,
            sources,
        }
    }

    fn fixture() -> Vec<FeedItemRecord> {
        vec![
            item(
                "fresh",
                "A fresh plain story",
                0,
                vec![src("hn:top", Some(10))],
            ),
            item(
                "interest",
                "Building a TUI in Rust",
                12,
                vec![src("hn:top", Some(5))],
            ),
            item(
                "multi",
                "Widget released",
                6,
                vec![src("hn:top", Some(400)), src("lobsters:hottest", Some(40))],
            ),
            item(
                "old",
                "Old email tricks",
                72,
                vec![src("lobsters:hottest", Some(1))],
            ),
        ]
    }

    #[test]
    fn ranked_order_applies_boosts_without_hiding() {
        let interests = InterestMatcher::new(&["ai".into(), "tui".into()]);
        let views = build_views(
            fixture(),
            &MuteSet::default(),
            &interests,
            &FeedQuery::default(),
            now(),
        );
        let order: Vec<&str> = views.iter().map(|v| v.item.id.as_str()).collect();
        // multi: 0.84+0.25+0.05=1.14; interest: 0.707+0.35=1.06; fresh: 1.0; old: 0.125.
        assert_eq!(order, vec!["multi", "interest", "fresh", "old"]);
        assert_eq!(views.len(), 4, "interests never hide items");
        assert_eq!(views[1].interests, vec!["tui"]);
        assert!(views[3].interests.is_empty(), "`ai` must not match `email`");
        assert_eq!(views[0].badge_line(), "HN 400 · Lobsters 40");
    }

    #[test]
    fn newest_sort_and_limit() {
        let q = FeedQuery {
            sort: FeedSort::Newest,
            limit: Some(2),
            ..FeedQuery::default()
        };
        let views = build_views(
            fixture(),
            &MuteSet::default(),
            &InterestMatcher::default(),
            &q,
            now(),
        );
        let order: Vec<&str> = views.iter().map(|v| v.item.id.as_str()).collect();
        assert_eq!(order, vec!["fresh", "multi"]);
    }

    #[test]
    fn mutes_hide_unless_saved_or_include_muted_and_unmute_restores() {
        let mut items = fixture();
        let rules = MuteSet::new(vec![
            MuteRule::parse("domain", "multi.example.com").unwrap(),
            MuteRule::parse("keyword", "email").unwrap(),
        ]);
        let ids = |v: &[FeedItemView]| v.iter().map(|x| x.item.id.clone()).collect::<Vec<_>>();
        let q = FeedQuery::default();
        let i = InterestMatcher::default();
        let hidden = build_views(items.clone(), &rules, &i, &q, now());
        assert_eq!(ids(&hidden), vec!["fresh", "interest"]);

        items.iter_mut().find(|x| x.id == "old").unwrap().saved = true;
        let saved = build_views(items.clone(), &rules, &i, &q, now());
        assert!(
            ids(&saved).contains(&"old".to_owned()),
            "saved items are exempt"
        );

        let all = build_views(
            items.clone(),
            &rules,
            &i,
            &FeedQuery {
                include_muted: true,
                ..FeedQuery::default()
            },
            now(),
        );
        assert_eq!(all.len(), 4);
        assert!(
            all.iter()
                .find(|v| v.item.id == "multi")
                .unwrap()
                .muted_by
                .is_some()
        );

        let restored = build_views(items, &MuteSet::default(), &i, &q, now());
        assert_eq!(restored.len(), 4, "unmuting restores everything");
    }
}
