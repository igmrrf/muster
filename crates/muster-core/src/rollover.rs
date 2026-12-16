//! Daily rollover rules for non-recurring `scheduled_for` tasks (§6.7).
//!
//! At day start, unfinished **non-recurring** tasks whose do-on date (`scheduled_for`) is
//! before today move to today and increment `rollover_count`. Hard `due_at` deadlines are
//! never mutated, recurring instances (which have their own schedule) never roll, and the
//! operation is idempotent for a given `today`. Tasks that have rolled
//! [`ROLLOVER_REVIEW_THRESHOLD`] or more times are flagged for the Shutdown review
//! ("still relevant? defer / someday / delete").

use jiff::civil::Date;

use crate::task::Task;

/// Rollover count at which a task is flagged for the Shutdown review (§6.7).
pub const ROLLOVER_REVIEW_THRESHOLD: u32 = 3;

/// `true` when `task` must roll forward to `today`.
#[must_use]
pub fn is_rollover_candidate(task: &Task, today: Date) -> bool {
    task.series_id.is_none()
        && task.status.is_open()
        && !task.is_deleted()
        && task.scheduled_for.is_some_and(|d| d < today)
}

/// Roll `task` forward to `today` if it is a candidate, returning whether it changed.
///
/// Only `scheduled_for` and `rollover_count` change; `due_at` is never touched.
pub fn apply_rollover(task: &mut Task, today: Date) -> bool {
    if !is_rollover_candidate(task, today) {
        return false;
    }
    task.scheduled_for = Some(today);
    task.rollover_count = task.rollover_count.saturating_add(1);
    true
}

/// `true` when an open task has rolled over often enough to surface in the Shutdown review.
#[must_use]
pub fn needs_rollover_review(task: &Task) -> bool {
    task.status.is_open() && !task.is_deleted() && task.rollover_count >= ROLLOVER_REVIEW_THRESHOLD
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::id::{DisplayId, SeriesId, WorkspaceId};
    use crate::status::TaskStatus;

    fn task(sched: Option<Date>) -> Task {
        let mut t = Task::new(
            DisplayId::new(1).unwrap(),
            "Write report",
            WorkspaceId::new(),
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        t.status = TaskStatus::Todo;
        t.scheduled_for = sched;
        t
    }

    #[test]
    fn rolls_only_past_open_non_recurring_and_is_idempotent() {
        let today = Date::constant(2026, 12, 16);
        let due = Timestamp::from_second(1_800_000_000).unwrap();
        let mut t = task(Some(Date::constant(2026, 12, 14)));
        t.due_at = Some(due);
        assert!(apply_rollover(&mut t, today));
        assert_eq!(t.scheduled_for, Some(today));
        assert_eq!(t.rollover_count, 1);
        assert_eq!(t.due_at, Some(due));
        assert!(!apply_rollover(&mut t, today));
        assert_eq!(t.rollover_count, 1);

        let mut recurring = task(Some(Date::constant(2026, 12, 1)));
        recurring.series_id = Some(SeriesId::new());
        assert!(!apply_rollover(&mut recurring, today));

        let mut done = task(Some(Date::constant(2026, 12, 1)));
        done.status = TaskStatus::Done;
        assert!(!apply_rollover(&mut done, today));

        let mut future = task(Some(Date::constant(2026, 12, 20)));
        assert!(!apply_rollover(&mut future, today));
        assert!(!apply_rollover(&mut task(None), today));
    }

    #[test]
    fn review_flag_threshold() {
        let mut t = task(None);
        t.rollover_count = 2;
        assert!(!needs_rollover_review(&t));
        t.rollover_count = 3;
        assert!(needs_rollover_review(&t));
        t.status = TaskStatus::Done;
        assert!(!needs_rollover_review(&t));
    }
}
