//! DB-worker side of the review wizards: one read op that loads a whole wizard's data.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_ai::features::summary::{SummaryKind, period};
use muster_core::Context;
use muster_store::{ShutdownReview, Store, WeeklyReview, shutdown_review, weekly_review};

use super::ReviewKind;
use crate::db::DbResponse;

/// Load a wizard's data (read-only).
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewDbOp {
    /// Load sequence; stale answers are dropped.
    pub seq: u64,
    pub kind: ReviewKind,
    pub context: Context,
    pub now: Timestamp,
    pub tz: TimeZone,
}

/// Loaded wizard data.
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewData {
    Shutdown(Box<ShutdownReview>),
    Weekly(Box<WeeklyReview>),
}

/// Result of a [`ReviewDbOp`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewDbResult {
    pub seq: u64,
    pub data: Result<ReviewData, String>,
}

/// The week window the Weekly review uses: the one ticket 23's weekly summary uses
/// (Monday 00:00 to next Monday 00:00, local).
#[must_use]
pub fn week_window(now: Timestamp, tz: &TimeZone) -> (Timestamp, Timestamp) {
    let p = period(SummaryKind::Weekly, now, tz);
    (p.from, p.events_to)
}

/// Load the data for `op` on the DB worker.
pub fn load(store: &Store, op: &ReviewDbOp) -> Result<ReviewData, String> {
    let conn = store.connection();
    match op.kind {
        ReviewKind::Shutdown => shutdown_review(conn, op.context, op.now, &op.tz)
            .map(|d| ReviewData::Shutdown(Box::new(d))),
        ReviewKind::Weekly => {
            let (from, to) = week_window(op.now, &op.tz);
            weekly_review(conn, op.context, from, to, op.now, &op.tz)
                .map(|d| ReviewData::Weekly(Box::new(d)))
        }
    }
    .map_err(|e| e.to_string())
}

/// Run a [`ReviewDbOp`] on the DB worker.
#[must_use]
pub fn handle_review_op(store: &Store, op: ReviewDbOp) -> DbResponse {
    DbResponse::Review(ReviewDbResult {
        seq: op.seq,
        data: load(store, &op),
    })
}
