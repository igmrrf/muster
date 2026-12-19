//! Configurable §5.5 urgency engine and `UrgencyBreakdown` reporting for the detail pane (`i`).

use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::config::UrgencyConfig;
use crate::id::TaskId;
use crate::status::{TaskStatus, is_blocked};
use crate::task::Task;

/// Horizon in days over which `due_proximity` decays linearly from `1.0` to `0.0` (§5.5).
pub const DUE_PROXIMITY_HORIZON_DAYS: f64 = 14.0;

/// Age in days at which `age_norm` saturates at `1.0`.
pub const AGE_SATURATION_DAYS: f64 = 30.0;

const SECONDS_PER_DAY: f64 = 86_400.0;

/// Read-only evaluation context required to score a task's urgency at a point in time.
#[derive(Debug, Clone)]
pub struct UrgencyContext<'a> {
    /// Current evaluation instant.
    pub now: Timestamp,
    /// Current local calendar date (for `is_scheduled_today`).
    pub today: Date,
    /// Set of currently open task IDs (used to derive `is_blocked` from `task.depends_on`).
    pub open_task_ids: &'a HashSet<TaskId>,
    /// Whether this task is depended on by at least one other open task (`is_blocking`).
    pub is_blocking: bool,
    /// Normalized or raw tag names attached to this task (resolved from `task.tags`).
    pub tag_names: &'a [String],
}

/// Per-factor breakdown of a computed urgency score, shown in the detail pane (`i`) (§5.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UrgencyBreakdown {
    pub priority: f64,
    pub due_proximity: f64,
    pub is_next: f64,
    pub is_scheduled_today: f64,
    pub age: f64,
    pub has_estimate: f64,
    pub is_blocking: f64,
    pub is_blocked: f64,
    pub is_waiting: f64,
    pub external_assigned: f64,
    /// Matched tag name -> applied coefficient.
    pub tags: BTreeMap<String, f64>,
    /// Total urgency score (exact sum of all components above).
    pub total: f64,
}

impl UrgencyBreakdown {
    /// Recompute the sum of every component in this breakdown.
    #[must_use]
    pub fn sum_components(&self) -> f64 {
        let tag_sum: f64 = self.tags.values().sum();
        self.priority
            + self.due_proximity
            + self.is_next
            + self.is_scheduled_today
            + self.age
            + self.has_estimate
            + self.is_blocking
            + self.is_blocked
            + self.is_waiting
            + self.external_assigned
            + tag_sum
    }
}

/// Compute normalized `due_proximity` in `[0.0, 1.0]` (§5.5, AC4).
///
/// - `None` -> `0.0`
/// - `due_at <= now` (overdue) -> `1.0`
/// - `due_at > now` -> linear decay from `1.0` at 0 days to `0.0` at 14 days out.
#[must_use]
pub fn due_proximity(due_at: Option<Timestamp>, now: Timestamp) -> f64 {
    let Some(due) = due_at else {
        return 0.0;
    };
    if due <= now {
        return 1.0;
    }
    let seconds_until_due = due.duration_since(now).as_secs_f64();
    let days_out = seconds_until_due / SECONDS_PER_DAY;
    (1.0 - days_out / DUE_PROXIMITY_HORIZON_DAYS).clamp(0.0, 1.0)
}

/// The instant a task's due date is measured against for `due_proximity`: the due time, or
/// for a date-only due (stored at local midnight) approximately the end of that day, so it
/// scores as fully due only once it is about to be overdue (SPEC §6.1, P-05).
///
/// The end of the day is the stored midnight plus a fixed 24 hours, since this module has no
/// time zone. On a DST-change day (23 or 25 local hours) it is therefore up to one hour off
/// the local end of the day that [`Task::is_overdue_at`] uses: `due_proximity` reaches 1.0 an
/// hour early or late: an error of at most `1 / 24 / 14` (about 0.003) of the normalised term,
/// about 0.036 of the score at the default weight of 12. Overdue
/// state itself always comes from [`Task::is_overdue_at`], never from this score.
#[must_use]
pub fn effective_due(task: &Task) -> Option<Timestamp> {
    let due = task.due_at?;
    if task.due_has_time {
        return Some(due);
    }
    Some(
        due.checked_add(jiff::SignedDuration::from_hours(24))
            .unwrap_or(due),
    )
}

/// Compute normalized task age in `[0.0, 1.0]` (linear from 0 to [`AGE_SATURATION_DAYS`]).
#[must_use]
pub fn age_norm(created_at: Timestamp, now: Timestamp) -> f64 {
    if now <= created_at {
        return 0.0;
    }
    let age_days = now.duration_since(created_at).as_secs_f64() / SECONDS_PER_DAY;
    (age_days / AGE_SATURATION_DAYS).clamp(0.0, 1.0)
}

fn normalize_tag_key(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('#')
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase()
}

/// Compute the §5.5 urgency score and full [`UrgencyBreakdown`] for a task.
#[must_use]
pub fn compute_urgency(
    task: &Task,
    ctx: &UrgencyContext<'_>,
    config: &UrgencyConfig,
) -> UrgencyBreakdown {
    let priority = config.priority * task.priority.normalized();
    let due_prox = config.due_proximity * due_proximity(effective_due(task), ctx.now);
    let is_next = if task.status == TaskStatus::Next {
        config.is_next
    } else {
        0.0
    };
    let is_scheduled_today = if task.scheduled_for == Some(ctx.today) {
        config.is_scheduled_today
    } else {
        0.0
    };
    let age = config.age * age_norm(task.created_at, ctx.now);
    let has_estimate = if task.estimate_min.is_some() {
        config.has_estimate
    } else {
        0.0
    };
    let is_blocking = if ctx.is_blocking {
        config.is_blocking
    } else {
        0.0
    };
    let blocked = is_blocked(task, ctx.open_task_ids);
    let is_blocked_score = if blocked { config.is_blocked } else { 0.0 };
    let is_waiting = if task.status == TaskStatus::Waiting {
        config.is_waiting
    } else {
        0.0
    };
    let external_assigned = if task.external_ref.as_ref().is_some_and(|r| r.assigned_to_me) {
        config.external_assigned
    } else {
        0.0
    };

    // Build normalized lookup table for configured tag coefficients (supports "#urgent" or "urgent").
    let mut normalized_cfg: BTreeMap<String, f64> = BTreeMap::new();
    for (k, &v) in &config.tag_coefficients {
        normalized_cfg.insert(normalize_tag_key(k), v);
    }

    let mut tags = BTreeMap::new();
    for raw_tag in ctx.tag_names {
        let key = normalize_tag_key(raw_tag);
        if let Some(&coeff) = normalized_cfg.get(&key) {
            tags.insert(key, coeff);
        }
    }

    let mut breakdown = UrgencyBreakdown {
        priority,
        due_proximity: due_prox,
        is_next,
        is_scheduled_today,
        age,
        has_estimate,
        is_blocking,
        is_blocked: is_blocked_score,
        is_waiting,
        external_assigned,
        tags,
        total: 0.0,
    };
    breakdown.total = breakdown.sum_components();
    breakdown
}

/// Compute the set of task IDs that are currently blocking at least one other open task.
#[must_use]
pub fn blocking_task_ids(tasks: &[Task]) -> HashSet<TaskId> {
    let mut blocking = HashSet::new();
    for task in tasks {
        if !task.is_deleted() && task.status.is_open() {
            for &dep_id in &task.depends_on {
                blocking.insert(dep_id);
            }
        }
    }
    blocking
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::id::{DisplayId, WorkspaceId};
    use crate::task::{ExternalRef, Priority};

    fn base_now() -> Timestamp {
        Timestamp::from_second(1_700_000_000).unwrap()
    }

    fn base_today() -> Date {
        Date::constant(2026, 3, 15)
    }

    fn make_task(now: Timestamp) -> Task {
        Task::new(
            DisplayId::new(1).unwrap(),
            "Test task",
            WorkspaceId::new(),
            now,
        )
        .unwrap()
    }

    #[test]
    fn ac4_due_proximity_boundaries() {
        let now = base_now();
        assert_eq!(due_proximity(None, now), 0.0);

        // Overdue (1 day ago) and due right now => 1.0
        let overdue = Timestamp::from_second(now.as_second() - 86_400).unwrap();
        assert_eq!(due_proximity(Some(overdue), now), 1.0);
        assert_eq!(due_proximity(Some(now), now), 1.0);

        // 7 days out => 0.5
        let seven_days = Timestamp::from_second(now.as_second() + 7 * 86_400).unwrap();
        assert!((due_proximity(Some(seven_days), now) - 0.5).abs() < 1e-12);

        // 14 days out and 30 days out => 0.0
        let fourteen_days = Timestamp::from_second(now.as_second() + 14 * 86_400).unwrap();
        let thirty_days = Timestamp::from_second(now.as_second() + 30 * 86_400).unwrap();
        assert_eq!(due_proximity(Some(fourteen_days), now), 0.0);
        assert_eq!(due_proximity(Some(thirty_days), now), 0.0);
    }

    /// P-05: a date-only due is measured against the end of its day, so a task due today
    /// scored at 09:00 is not yet fully due; a timed due at the same instant still is.
    #[test]
    fn p05_date_only_due_is_measured_against_the_end_of_its_day() {
        let now = base_now();
        let midnight = Timestamp::from_second(now.as_second() - 9 * 3600).unwrap();
        let mut task = make_task(now);
        task.due_at = Some(midnight);
        task.due_has_time = false;
        let ctx_ids = HashSet::new();
        let ctx = UrgencyContext {
            now,
            today: base_today(),
            open_task_ids: &ctx_ids,
            is_blocking: false,
            tag_names: &[],
        };
        let cfg = UrgencyConfig::default();
        let b = compute_urgency(&task, &ctx, &cfg);
        // 15 h to the end of the day: 1 - (15 / 24) / 14.
        let want = cfg.due_proximity * (1.0 - (15.0 / 24.0) / DUE_PROXIMITY_HORIZON_DAYS);
        assert!((b.due_proximity - want).abs() < 1e-9, "{}", b.due_proximity);
        assert!(b.due_proximity < cfg.due_proximity);

        task.due_has_time = true;
        let b = compute_urgency(&task, &ctx, &cfg);
        assert_eq!(b.due_proximity, cfg.due_proximity);
    }

    /// t28 R1-4 (characterisation): the date-only end of day is a fixed 24 h after the stored
    /// midnight, even across a DST change; the doc comment states the bounded error.
    #[test]
    fn p05_date_only_end_of_day_is_a_fixed_24_hours() {
        let now = base_now();
        let mut task = make_task(now);
        task.due_at = Some(now);
        task.due_has_time = false;
        assert_eq!(
            effective_due(&task),
            Some(Timestamp::from_second(now.as_second() + 86_400).unwrap())
        );
        task.due_has_time = true;
        assert_eq!(effective_due(&task), Some(now));
        task.due_at = None;
        assert_eq!(effective_due(&task), None);
    }

    #[test]
    fn ac4_full_formula_exact_match_and_breakdown_sum() {
        let now = base_now();
        let today = base_today();
        let dep_id = TaskId::new();
        let open_ids: HashSet<TaskId> = HashSet::from([dep_id]);

        let mut task = make_task(Timestamp::from_second(now.as_second() - 15 * 86_400).unwrap());
        task.status = TaskStatus::Next;
        task.priority = Priority::Urgent; // 1.0 * 6.0 = 6.0
        task.due_at = Some(Timestamp::from_second(now.as_second() - 3600).unwrap()); // overdue => 1.0 * 12.0 = 12.0
        task.due_has_time = true;
        task.scheduled_for = Some(today); // +3.0
        task.estimate_min = Some(45); // +1.0
        task.depends_on = vec![dep_id]; // is_blocked => -5.0
        task.external_ref = Some(ExternalRef {
            provider: "github".to_owned(),
            account_id: None,
            id: "org/repo#1".to_owned(),
            url: None,
            synced_at: None,
            remote_status: None,
            remote_mapped: None,
            assigned_to_me: true, // +1.5
        });

        let mut cfg = UrgencyConfig::default();
        cfg.tag_coefficients.insert("#urgent".to_owned(), 5.0);
        cfg.tag_coefficients.insert("quick".to_owned(), 1.25);

        let tag_names = vec!["URGENT".to_owned(), "quick".to_owned(), "other".to_owned()];
        let ctx = UrgencyContext {
            now,
            today,
            open_task_ids: &open_ids,
            is_blocking: true, // +5.0
            tag_names: &tag_names,
        };

        let breakdown = compute_urgency(&task, &ctx, &cfg);
        assert_eq!(breakdown.priority, 6.0);
        assert_eq!(breakdown.due_proximity, 12.0);
        assert_eq!(breakdown.is_next, 4.0);
        assert_eq!(breakdown.is_scheduled_today, 3.0);
        assert!((breakdown.age - 1.0).abs() < 1e-12); // 15/30 * 2.0 = 1.0
        assert_eq!(breakdown.has_estimate, 1.0);
        assert_eq!(breakdown.is_blocking, 5.0);
        assert_eq!(breakdown.is_blocked, -5.0);
        assert_eq!(breakdown.is_waiting, 0.0);
        assert_eq!(breakdown.external_assigned, 1.5);
        assert_eq!(breakdown.tags.get("urgent"), Some(&5.0));
        assert_eq!(breakdown.tags.get("quick"), Some(&1.25));
        assert_eq!(breakdown.tags.len(), 2);

        let expected_total =
            6.0 + 12.0 + 4.0 + 3.0 + 1.0 + 1.0 + 5.0 - 5.0 + 0.0 + 1.5 + 5.0 + 1.25;
        assert!((breakdown.total - expected_total).abs() < 1e-12);
        assert!((breakdown.total - breakdown.sum_components()).abs() < 1e-12);
    }

    #[test]
    fn waiting_penalty_applies_only_when_waiting() {
        let now = base_now();
        let today = base_today();
        let open_ids = HashSet::new();
        let cfg = UrgencyConfig::default();

        let mut task = make_task(now);
        task.status = TaskStatus::Waiting;
        let ctx = UrgencyContext {
            now,
            today,
            open_task_ids: &open_ids,
            is_blocking: false,
            tag_names: &[],
        };
        let b = compute_urgency(&task, &ctx, &cfg);
        assert_eq!(b.is_waiting, -3.0);
        assert_eq!(b.total, -3.0);
    }

    fn arb_priority() -> impl Strategy<Value = Priority> {
        prop_oneof![
            Just(Priority::None),
            Just(Priority::Low),
            Just(Priority::Medium),
            Just(Priority::High),
            Just(Priority::Urgent),
        ]
    }

    fn arb_status() -> impl Strategy<Value = TaskStatus> {
        prop_oneof![
            Just(TaskStatus::Inbox),
            Just(TaskStatus::Todo),
            Just(TaskStatus::Next),
            Just(TaskStatus::InProgress),
            Just(TaskStatus::Waiting),
            Just(TaskStatus::Someday),
            Just(TaskStatus::Done),
            Just(TaskStatus::Cancelled),
        ]
    }

    proptest! {
        #[test]
        fn prop_breakdown_always_sums_to_total(
            priority in arb_priority(),
            status in arb_status(),
            due_offset_secs in prop::option::of(-1_000_000i64..3_000_000i64),
            age_secs in 0i64..5_000_000i64,
            scheduled_today in any::<bool>(),
            has_estimate in any::<bool>(),
            is_blocking in any::<bool>(),
            is_blocked_flag in any::<bool>(),
            external_assigned in any::<bool>(),
            tag_coeff in -20.0f64..20.0f64,
        ) {
            let now = base_now();
            let today = base_today();
            let created = Timestamp::from_second(now.as_second() - age_secs).unwrap();
            let mut task = make_task(created);
            task.priority = priority;
            task.status = status;
            task.due_at = due_offset_secs.map(|d| Timestamp::from_second(now.as_second() + d).unwrap());
            task.scheduled_for = if scheduled_today { Some(today) } else { None };
            task.estimate_min = if has_estimate { Some(30) } else { None };
            if external_assigned {
                task.external_ref = Some(ExternalRef {
                    provider: "linear".to_owned(),
                    account_id: None,
                    id: "ENG-1".to_owned(),
                    url: None,
                    synced_at: None,
                    remote_status: None,
                    remote_mapped: None,
                    assigned_to_me: true,
                });
            }

            let dep_id = TaskId::new();
            let mut open_ids = HashSet::new();
            if is_blocked_flag {
                task.depends_on.push(dep_id);
                open_ids.insert(dep_id);
            }

            let mut cfg = UrgencyConfig::default();
            cfg.tag_coefficients.insert("focus".to_owned(), tag_coeff);
            let tag_names = vec!["focus".to_owned()];

            let ctx = UrgencyContext {
                now,
                today,
                open_task_ids: &open_ids,
                is_blocking,
                tag_names: &tag_names,
            };

            let b = compute_urgency(&task, &ctx, &cfg);
            prop_assert!((b.total - b.sum_components()).abs() < 1e-10);
        }

        #[test]
        fn prop_due_proximity_bounds_and_monotonicity(
            offset_a in -500_000i64..2_000_000i64,
            delta in 0i64..2_000_000i64,
        ) {
            let now = base_now();
            let due_a = Timestamp::from_second(now.as_second() + offset_a).unwrap();
            let due_b = Timestamp::from_second(now.as_second() + offset_a + delta).unwrap();

            let prox_a = due_proximity(Some(due_a), now);
            let prox_b = due_proximity(Some(due_b), now);

            prop_assert!((0.0..=1.0).contains(&prox_a));
            prop_assert!((0.0..=1.0).contains(&prox_b));
            // Later due date never has higher proximity than earlier due date.
            prop_assert!(prox_b <= prox_a + 1e-12);
            if offset_a <= 0 {
                prop_assert_eq!(prox_a, 1.0);
            }
            if offset_a >= 14 * 86_400 {
                prop_assert_eq!(prox_a, 0.0);
            }
        }

        #[test]
        fn prop_blocking_and_blocked_deltas_are_exact(
            priority in arb_priority(),
            status in arb_status(),
        ) {
            let now = base_now();
            let today = base_today();
            let cfg = UrgencyConfig::default();
            let mut task = make_task(now);
            task.priority = priority;
            task.status = status;

            let empty_open = HashSet::new();
            let base = compute_urgency(
                &task,
                &UrgencyContext {
                    now,
                    today,
                    open_task_ids: &empty_open,
                    is_blocking: false,
                    tag_names: &[],
                },
                &cfg,
            );

            let blocking = compute_urgency(
                &task,
                &UrgencyContext {
                    now,
                    today,
                    open_task_ids: &empty_open,
                    is_blocking: true,
                    tag_names: &[],
                },
                &cfg,
            );
            prop_assert!(((blocking.total - base.total) - 5.0).abs() < 1e-12);

            let dep_id = TaskId::new();
            task.depends_on.push(dep_id);
            let open_with_dep = HashSet::from([dep_id]);
            let blocked = compute_urgency(
                &task,
                &UrgencyContext {
                    now,
                    today,
                    open_task_ids: &open_with_dep,
                    is_blocking: false,
                    tag_names: &[],
                },
                &cfg,
            );
            prop_assert!(((blocked.total - base.total) - (-5.0)).abs() < 1e-12);
        }
    }
}
