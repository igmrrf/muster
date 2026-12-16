//! Ticket 08: `rrule` adapter + rollover property tests (§6.7, AC3, AC5).
//!
//! Every property cross-checks the `rrule`-backed adapter against an independent `jiff`
//! calendar computation, across DST transitions (America/New_York, Europe/London,
//! Australia/Sydney) and month-end rules, plus rollover invariants.

use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan};
use muster_core::{
    DisplayId, QuickAddContext, RRuleRecurrence, Recurrence, RecurrenceMode, SeriesId, Task,
    TaskStatus, WorkspaceId, apply_rollover, is_rollover_candidate, local_timestamp,
    parse_quick_add, project_instance,
};
use proptest::prelude::*;

fn date_strategy() -> impl Strategy<Value = Date> {
    (2020i16..=2035, 1i8..=12, 1i8..=28).prop_map(|(y, m, d)| Date::new(y, m, d).unwrap())
}

fn add_days(d: Date, n: i64) -> Date {
    d.checked_add(Span::new().days(n)).unwrap()
}

fn fixed(rule: &str, anchor: Date, exdates: Vec<Date>) -> RRuleRecurrence {
    RRuleRecurrence::new(rule, RecurrenceMode::Fixed, anchor, exdates).unwrap()
}

const WEEKDAY_CODES: [(&str, Weekday); 7] = [
    ("MO", Weekday::Monday),
    ("TU", Weekday::Tuesday),
    ("WE", Weekday::Wednesday),
    ("TH", Weekday::Thursday),
    ("FR", Weekday::Friday),
    ("SA", Weekday::Saturday),
    ("SU", Weekday::Sunday),
];

const ZONES: [&str; 3] = ["America/New_York", "Europe/London", "Australia/Sydney"];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// `every:Nd` matches plain `jiff` day arithmetic from the anchor.
    #[test]
    fn daily_interval_matches_jiff(anchor in date_strategy(), n in 1i64..=14) {
        let r = fixed(&format!("FREQ=DAILY;INTERVAL={n}"), anchor, vec![]);
        let got = r.occurrences_from(anchor, 6).unwrap();
        let want: Vec<Date> = (0..6).map(|i| add_days(anchor, i * n)).collect();
        prop_assert_eq!(got, want);
    }

    /// Weekday-set rules return exactly the matching days, in order, with no gaps.
    #[test]
    fn weekly_byday_is_exhaustive(anchor in date_strategy(), mask in 1u8..128) {
        let picked: Vec<(&str, Weekday)> = WEEKDAY_CODES
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, c)| *c)
            .collect();
        let codes: Vec<&str> = picked.iter().map(|(c, _)| *c).collect();
        let r = fixed(&format!("FREQ=WEEKLY;BYDAY={}", codes.join(",")), anchor, vec![]);
        let got = r.occurrences_from(anchor, 10).unwrap();
        let mut want = Vec::new();
        let mut d = anchor;
        while want.len() < 10 {
            if picked.iter().any(|(_, w)| *w == d.weekday()) {
                want.push(d);
            }
            d = d.tomorrow().unwrap();
        }
        prop_assert_eq!(got, want);
    }

    /// `every:month on last` lands on each month's last day, consecutive months.
    #[test]
    fn month_on_last_is_last_day(anchor in date_strategy()) {
        let r = fixed("FREQ=MONTHLY;BYMONTHDAY=-1", anchor, vec![]);
        let got = r.occurrences_from(anchor, 13).unwrap();
        prop_assert_eq!(got.len(), 13);
        prop_assert_eq!(got[0], anchor.last_of_month());
        for pair in got.windows(2) {
            prop_assert_eq!(pair[1], pair[0].first_of_month().checked_add(1.month()).unwrap().last_of_month());
        }
    }

    /// `every:month on 1st mon` / `last fri` match `jiff::nth_weekday_of_month`.
    #[test]
    fn month_on_ordinal_weekday(anchor in date_strategy(), ord in prop::sample::select(vec![1i8, 2, 3, 4, -1]), wd in 0usize..7) {
        let (code, weekday) = WEEKDAY_CODES[wd];
        let r = fixed(&format!("FREQ=MONTHLY;BYDAY={ord}{code}"), anchor, vec![]);
        let got = r.occurrences_from(anchor, 6).unwrap();
        let mut want = Vec::new();
        let mut month = anchor.first_of_month();
        while want.len() < 6 {
            let d = month.nth_weekday_of_month(ord, weekday).unwrap();
            if d >= anchor {
                want.push(d);
            }
            month = month.checked_add(1.month()).unwrap();
        }
        prop_assert_eq!(got, want);
    }

    /// EXDATEs are removed and nothing else changes.
    #[test]
    fn exdates_are_excluded(anchor in date_strategy(), skips in prop::collection::vec(0i64..20, 0..6)) {
        let exdates: Vec<Date> = skips.iter().map(|n| add_days(anchor, *n)).collect();
        let r = fixed("FREQ=DAILY", anchor, exdates.clone());
        let got = r.occurrences_from(anchor, 10).unwrap();
        let want: Vec<Date> = (0..40)
            .map(|i| add_days(anchor, i))
            .filter(|d| !exdates.contains(d))
            .take(10)
            .collect();
        prop_assert_eq!(got, want);
    }

    /// Completing a fixed instance overdue by `late` days yields exactly one future date: the
    /// first occurrence after `completed_on` (no pile-up of the `late` missed dates).
    #[test]
    fn fixed_completion_never_piles_up(anchor in date_strategy(), late in 0i64..60, wd in 0usize..7) {
        let (code, _) = WEEKDAY_CODES[wd];
        let r = fixed(&format!("FREQ=WEEKLY;BYDAY={code}"), anchor, vec![]);
        let current = r.first_on_or_after(anchor).unwrap().unwrap();
        let completed_on = add_days(current, late);
        let next = r.next_after_completion(current, completed_on).unwrap().unwrap();
        prop_assert!(next > completed_on);
        prop_assert!(next > current);
        let first_after = r.occurrences_after(completed_on, 1).unwrap()[0];
        prop_assert_eq!(next, first_after);
        prop_assert!(next <= add_days(completed_on, 7));
    }

    /// `after_completion` is anchored at the completion date.
    #[test]
    fn after_completion_anchors_on_completion(anchor in date_strategy(), late in 0i64..60, n in 1i64..10) {
        let r = RRuleRecurrence::new(&format!("FREQ=DAILY;INTERVAL={n}"), RecurrenceMode::AfterCompletion, anchor, vec![]).unwrap();
        let completed_on = add_days(anchor, late);
        prop_assert_eq!(
            r.next_after_completion(anchor, completed_on).unwrap(),
            Some(add_days(completed_on, n))
        );
    }

    /// Dates are identical whatever the zone (DST never shifts a civil occurrence) and a
    /// projected wall-clock time is preserved across DST transitions.
    #[test]
    fn dst_preserves_dates_and_wall_clock(
        anchor in date_strategy(),
        zone in prop::sample::select(ZONES.to_vec()),
        hour in 0i8..24,
        minute in prop::sample::select(vec![0i8, 15, 30, 45]),
        rule in prop::sample::select(vec!["FREQ=DAILY", "FREQ=WEEKLY", "FREQ=MONTHLY;BYMONTHDAY=-1", "FREQ=MONTHLY;BYDAY=1MO", "FREQ=WEEKLY;BYDAY=SU"]),
    ) {
        let tz = TimeZone::get(zone).unwrap();
        let r = fixed(rule, anchor, vec![]);
        let utc_dates = r.preview(anchor, 8, &TimeZone::UTC).unwrap();
        let zoned_dates = r.preview(anchor, 8, &tz).unwrap();
        prop_assert_eq!(&utc_dates, &zoned_dates);

        let time = Time::new(hour, minute, 0, 0).unwrap();
        let first = r.first_on_or_after(anchor).unwrap().unwrap();
        let mut template = Task::new(DisplayId::new(1).unwrap(), "t", WorkspaceId::new(), Timestamp::UNIX_EPOCH).unwrap();
        template.due_at = Some(local_timestamp(first, time, &tz).unwrap());
        template.scheduled_for = Some(first);
        let template_local = template.due_at.unwrap().to_zoned_datetime(tz.clone());
        for occ in utc_dates {
            let p = project_instance(&template, first, occ, &tz).unwrap();
            prop_assert_eq!(p.scheduled_for, Some(occ));
            let z = p.due_at.unwrap().to_zoned_datetime(tz.clone());
            prop_assert_eq!(z.date(), occ);
            // Wall clock preserved unless the template's own local time was itself shifted
            // by a gap; in a destination gap the time resolves forward to a later instant.
            let expected = local_timestamp(occ, template_local.time(), &tz).unwrap();
            prop_assert_eq!(p.due_at.unwrap(), expected);
        }
    }

    /// Rollover invariants: idempotent, `due_at` untouched, only eligible tasks change,
    /// count increments by exactly one.
    #[test]
    fn rollover_invariants(
        offset in -30i64..30,
        status_idx in 0usize..8,
        recurring in any::<bool>(),
        deleted in any::<bool>(),
        has_sched in any::<bool>(),
        prior in 0u32..10,
        due_secs in prop::option::of(1_700_000_000i64..1_900_000_000),
    ) {
        let today = Date::constant(2026, 12, 16);
        let statuses = [
            TaskStatus::Inbox, TaskStatus::Todo, TaskStatus::Next, TaskStatus::InProgress,
            TaskStatus::Waiting, TaskStatus::Someday, TaskStatus::Done, TaskStatus::Cancelled,
        ];
        let mut t = Task::new(DisplayId::new(1).unwrap(), "t", WorkspaceId::new(), Timestamp::UNIX_EPOCH).unwrap();
        t.status = statuses[status_idx];
        t.series_id = recurring.then(SeriesId::new);
        t.deleted_at = deleted.then_some(Timestamp::UNIX_EPOCH);
        t.scheduled_for = has_sched.then(|| add_days(today, offset));
        t.rollover_count = prior;
        t.due_at = due_secs.map(|s| Timestamp::from_second(s).unwrap());
        let before = t.clone();
        let eligible = is_rollover_candidate(&t, today);
        let changed = apply_rollover(&mut t, today);
        prop_assert_eq!(eligible, changed);
        prop_assert_eq!(eligible, !recurring && !deleted && has_sched && offset < 0 && statuses[status_idx].is_open());
        prop_assert_eq!(t.due_at, before.due_at);
        if changed {
            prop_assert_eq!(t.scheduled_for, Some(today));
            prop_assert_eq!(t.rollover_count, prior + 1);
        } else {
            prop_assert_eq!(&t, &before);
        }
        let snapshot = t.clone();
        prop_assert!(!apply_rollover(&mut t, today));
        prop_assert_eq!(t, snapshot);
    }
}

/// Every §6.1 `every:` / `every!:` pattern parsed by Quick-add evaluates through the adapter
/// and yields 5 strictly increasing preview dates.
#[test]
fn all_quick_add_patterns_evaluate() {
    let tz = TimeZone::get("America/New_York").unwrap();
    let now = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 3, 1).at(10, 0, 0, 0))
        .compatible()
        .unwrap();
    let today = now.date();
    let ctx = QuickAddContext::new(now);
    let phrases = [
        "every:day",
        "every:daily",
        "every:weekday",
        "every:weekdays",
        "every:week",
        "every:weekly",
        "every:month",
        "every:monthly",
        "every:year",
        "every:yearly",
        "every:3d",
        "every:2w",
        "every:6m",
        "every:1y",
        "every:2 weeks",
        "every!:3d",
        "every:mon",
        "every:mon,wed,fri",
        "every:month on 1",
        "every:month on 15th",
        "every:month on 31",
        "every:month on last",
        "every:month on 1st mon",
        "every:month on last fri",
        "every:month on 2nd tue",
    ];
    for phrase in phrases {
        let parsed = parse_quick_add(&format!("Task {phrase}"), &ctx).unwrap();
        let spec = parsed
            .recurrence
            .unwrap_or_else(|| panic!("{phrase} should parse"));
        let r = RRuleRecurrence::new(&spec.rrule, spec.mode, today, vec![]).unwrap();
        let dates = r.preview(today, 5, &tz).unwrap();
        assert_eq!(dates.len(), 5, "{phrase}");
        assert!(dates.windows(2).all(|w| w[0] < w[1]), "{phrase}");
        assert!(dates[0] > today, "{phrase}");
    }
}

/// AC3 reference: `every:month on last` and `every:month on 1st mon` across the 2026
/// America/New_York DST transitions (8 Mar, 1 Nov).
#[test]
fn reference_previews_across_new_york_dst() {
    let tz = TimeZone::get("America/New_York").unwrap();
    let last = fixed(
        "FREQ=MONTHLY;BYMONTHDAY=-1",
        Date::constant(2026, 1, 15),
        vec![],
    );
    assert_eq!(
        last.preview(Date::constant(2026, 1, 15), 5, &tz).unwrap(),
        vec![
            Date::constant(2026, 1, 31),
            Date::constant(2026, 2, 28),
            Date::constant(2026, 3, 31),
            Date::constant(2026, 4, 30),
            Date::constant(2026, 5, 31),
        ]
    );
    let first_mon = fixed(
        "FREQ=MONTHLY;BYDAY=1MO",
        Date::constant(2026, 9, 10),
        vec![],
    );
    assert_eq!(
        first_mon
            .preview(Date::constant(2026, 9, 10), 5, &tz)
            .unwrap(),
        vec![
            Date::constant(2026, 10, 5),
            Date::constant(2026, 11, 2),
            Date::constant(2026, 12, 7),
            Date::constant(2027, 1, 4),
            Date::constant(2027, 2, 1),
        ]
    );
}
