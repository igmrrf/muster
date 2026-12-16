//! Fractional indexing helpers for manual list and Kanban column ordering (§5.2).

use crate::error::DomainError;

/// Default spacing between freshly assigned or rebalanced positions.
pub const DEFAULT_STEP: f64 = 1024.0;

/// Minimum recommended gap before rebalancing a list/column to preserve float precision.
pub const MIN_GAP: f64 = 1e-6;

/// Initial position for the first item in an empty list/column.
#[must_use]
pub const fn position_first() -> f64 {
    DEFAULT_STEP
}

/// Compute a position strictly before `first`.
pub fn position_before(first: f64) -> Result<f64, DomainError> {
    if !first.is_finite() {
        return Err(DomainError::InvalidPosition {
            reason: "neighbor position must be finite".to_owned(),
        });
    }
    let next = first - DEFAULT_STEP;
    if !next.is_finite() {
        return Err(DomainError::InvalidPosition {
            reason: "position underflowed f64 range".to_owned(),
        });
    }
    Ok(next)
}

/// Compute a position strictly after `last`.
pub fn position_after(last: f64) -> Result<f64, DomainError> {
    if !last.is_finite() {
        return Err(DomainError::InvalidPosition {
            reason: "neighbor position must be finite".to_owned(),
        });
    }
    let next = last + DEFAULT_STEP;
    if !next.is_finite() {
        return Err(DomainError::InvalidPosition {
            reason: "position overflowed f64 range".to_owned(),
        });
    }
    Ok(next)
}

/// Compute a fractional position strictly between optional `before` and `after` neighbors.
///
/// - `(None, None)` -> [`DEFAULT_STEP`]
/// - `(Some(a), None)` -> `a + DEFAULT_STEP`
/// - `(None, Some(b))` -> `b - DEFAULT_STEP`
/// - `(Some(a), Some(b))` -> midpoint `a + (b - a) / 2.0`, or an error if `a >= b` or floating-point
///   precision is exhausted (signaling the caller to rebalance).
pub fn position_between(before: Option<f64>, after: Option<f64>) -> Result<f64, DomainError> {
    match (before, after) {
        (None, None) => Ok(DEFAULT_STEP),
        (Some(a), None) => position_after(a),
        (None, Some(b)) => position_before(b),
        (Some(a), Some(b)) => {
            if !a.is_finite() || !b.is_finite() {
                return Err(DomainError::InvalidPosition {
                    reason: "neighbor positions must be finite".to_owned(),
                });
            }
            if a >= b {
                return Err(DomainError::InvalidPosition {
                    reason: format!("before position ({a}) must be strictly less than after ({b})"),
                });
            }
            let mid = a + (b - a) * 0.5;
            if !mid.is_finite() || mid <= a || mid >= b {
                return Err(DomainError::InvalidPosition {
                    reason: "fractional gap exhausted; rebalance required".to_owned(),
                });
            }
            Ok(mid)
        }
    }
}

/// Return `true` when the gap between two adjacent positions is smaller than [`MIN_GAP`].
#[must_use]
pub fn needs_rebalance(a: f64, b: f64) -> bool {
    !a.is_finite() || !b.is_finite() || (b - a).abs() < MIN_GAP
}

/// Generate `count` evenly spaced positions (`1024.0, 2048.0, ...`) for rebalancing.
#[must_use]
pub fn rebalance_positions(count: usize) -> Vec<f64> {
    (1..=count).map(|i| (i as f64) * DEFAULT_STEP).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_insertion_maintains_strict_order() {
        let first = position_between(None, None).unwrap();
        let second = position_between(Some(first), None).unwrap();
        let zeroth = position_between(None, Some(first)).unwrap();
        let mid = position_between(Some(first), Some(second)).unwrap();

        assert!(zeroth < first);
        assert!(first < mid);
        assert!(mid < second);
    }

    #[test]
    fn invalid_and_exhausted_gaps_return_error() {
        assert!(position_between(Some(2.0), Some(1.0)).is_err());
        assert!(position_between(Some(1.0), Some(1.0)).is_err());
        assert!(position_between(Some(f64::NAN), Some(1.0)).is_err());

        // Adjacent f64 representable numbers have no midpoint.
        let a = 1.0_f64;
        let b = f64::from_bits(a.to_bits() + 1);
        assert!(position_between(Some(a), Some(b)).is_err());
        assert!(needs_rebalance(a, b));
    }

    #[test]
    fn rebalance_produces_strictly_increasing_spaced_positions() {
        let pos = rebalance_positions(5);
        assert_eq!(pos, vec![1024.0, 2048.0, 3072.0, 4096.0, 5120.0]);
        for pair in pos.windows(2) {
            assert!(!needs_rebalance(pair[0], pair[1]));
        }
    }
}
