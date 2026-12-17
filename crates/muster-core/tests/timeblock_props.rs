//! Property tests for side-by-side overlap columns and free-slot search (ticket 09, V1).

use jiff::Timestamp;
use muster_core::timeblock::{
    Interval, layout_overlap_columns, merge_intervals, next_free_slot, subtract_busy,
};
use proptest::prelude::*;

const BASE: i64 = 1_797_325_920; // 2026-12-15T09:12:00Z

fn interval_strategy() -> impl Strategy<Value = Interval> {
    (0i64..(24 * 60), 1i64..240).prop_map(|(start, len)| {
        let s = Timestamp::from_second(BASE + start * 60).unwrap();
        let e = Timestamp::from_second(BASE + (start + len) * 60).unwrap();
        Interval::new(s, e).unwrap()
    })
}

proptest! {
    #[test]
    fn overlapping_intervals_never_share_a_column(ivs in prop::collection::vec(interval_strategy(), 0..40)) {
        let lanes = layout_overlap_columns(&ivs);
        prop_assert_eq!(lanes.len(), ivs.len());
        for (i, a) in ivs.iter().enumerate() {
            prop_assert!(lanes[i].column < lanes[i].columns);
            prop_assert!(lanes[i].columns >= 1);
            for (j, b) in ivs.iter().enumerate() {
                if i != j && a.overlaps(b) {
                    prop_assert_ne!(lanes[i].column, lanes[j].column);
                    // Overlapping intervals belong to the same cluster -> same column count.
                    prop_assert_eq!(lanes[i].columns, lanes[j].columns);
                }
            }
        }
    }

    #[test]
    fn column_count_never_exceeds_input(ivs in prop::collection::vec(interval_strategy(), 1..40)) {
        let lanes = layout_overlap_columns(&ivs);
        let max_cols = lanes.iter().map(|l| l.columns).max().unwrap();
        prop_assert!(max_cols <= ivs.len());
    }

    #[test]
    fn free_slots_never_overlap_busy(
        windows in prop::collection::vec(interval_strategy(), 1..4),
        busy in prop::collection::vec(interval_strategy(), 0..12),
        dur in 1i64..180,
    ) {
        let free = subtract_busy(&windows, &busy);
        let merged_windows = merge_intervals(windows.clone());
        for f in &free {
            prop_assert!(f.start < f.end);
            for b in &busy {
                prop_assert!(!f.overlaps(b));
            }
            prop_assert!(merged_windows.iter().any(|w| w.start <= f.start && f.end <= w.end));
        }
        if let Some(slot) = next_free_slot(&free, dur, None) {
            prop_assert_eq!(slot.duration_min(), dur);
            prop_assert!(free.iter().any(|f| f.start <= slot.start && slot.end <= f.end));
            prop_assert_eq!(slot.start.as_second() % 300, 0);
        }
    }
}
