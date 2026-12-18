//! The merged-feed `Ranked` score (SPEC §7.3):
//! `recency_decay(age, half_life = 24h) + 0.35·interest + 0.25·multi_source + popularity`, where the
//! popularity tiebreaker is at most [`POPULARITY_WEIGHT`]. Ranking only orders items; it never hides
//! one.

use jiff::Timestamp;

/// Recency half-life in hours.
pub const HALF_LIFE_HOURS: f64 = 24.0;
/// Boost when at least one interest matches.
pub const INTEREST_BOOST: f64 = 0.35;
/// Boost when the item was seen on two or more sources.
pub const MULTI_SOURCE_BOOST: f64 = 0.25;
/// Maximum weight of the normalised source-popularity tiebreaker.
pub const POPULARITY_WEIGHT: f64 = 0.05;

/// `0.5^(age_hours / 24)`, `1.0` for items from the future.
#[must_use]
pub fn recency_decay(published: Timestamp, now: Timestamp) -> f64 {
    let secs = now.duration_since(published).as_secs_f64().max(0.0);
    0.5_f64.powf(secs / 3600.0 / HALF_LIFE_HOURS)
}

/// Inputs of the ranked score for one item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankInputs {
    /// Publication time (or first-seen time when the source gives none).
    pub published: Timestamp,
    pub interest: bool,
    pub source_count: usize,
    /// Best `score / max score of that source` over the item's sources, in `0..=1`.
    pub popularity: f64,
}

/// Ranked score.
#[must_use]
pub fn score(inputs: &RankInputs, now: Timestamp) -> f64 {
    recency_decay(inputs.published, now)
        + if inputs.interest { INTEREST_BOOST } else { 0.0 }
        + if inputs.source_count >= 2 {
            MULTI_SOURCE_BOOST
        } else {
            0.0
        }
        + POPULARITY_WEIGHT * inputs.popularity.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;

    fn now() -> Timestamp {
        "2026-12-17T12:00:00Z".parse().unwrap()
    }

    fn ago(h: i64) -> Timestamp {
        now() - SignedDuration::from_hours(h)
    }

    fn r(h: i64, interest: bool, sources: usize, pop: f64) -> f64 {
        score(
            &RankInputs {
                published: ago(h),
                interest,
                source_count: sources,
                popularity: pop,
            },
            now(),
        )
    }

    #[test]
    fn decay_halves_every_24h() {
        assert!((recency_decay(ago(0), now()) - 1.0).abs() < 1e-9);
        assert!((recency_decay(ago(24), now()) - 0.5).abs() < 1e-9);
        assert!((recency_decay(ago(48), now()) - 0.25).abs() < 1e-9);
        assert!((recency_decay(now() + SignedDuration::from_hours(5), now()) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn boosts_and_tiebreak_order() {
        // Interest boost: a 12h-old interest item beats a fresh plain one? 0.707+0.35 > 1.0.
        assert!(r(12, true, 1, 0.0) > r(0, false, 1, 0.0));
        // Multi-source boost is +0.25 exactly.
        assert!((r(6, false, 2, 0.0) - r(6, false, 1, 0.0) - MULTI_SOURCE_BOOST).abs() < 1e-9);
        assert!((r(6, true, 1, 0.0) - r(6, false, 1, 0.0) - INTEREST_BOOST).abs() < 1e-9);
        // Popularity only breaks ties: it never outweighs one hour of recency difference... much.
        assert!(r(6, false, 1, 1.0) > r(6, false, 1, 0.0));
        assert!(r(6, false, 1, 1.0) - r(6, false, 1, 0.0) <= POPULARITY_WEIGHT + 1e-9);
        // An interest item from 3 days ago still ranks below a fresh multi-source item.
        assert!(r(72, true, 1, 1.0) < r(0, false, 2, 0.0));
    }
}
