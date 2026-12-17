//! Regression tests for the ticket 04 audit follow-up (ticket 27): parser panics in the
//! `interim` fallback (F-01), title words swallowed or misdated (F-02, F-04), silent invalid
//! `month on <D>` (F-05), DST-gap time blocks (F-06), and the minor behaviours in F-08.

use jiff::ZonedDateTime;
use jiff::civil::{Date, Time};
use jiff::tz::{Offset, TimeZone};
use muster_core::{
    ParsedQuickAdd, QuickAddContext, QuickAddWarning, RecurrenceMode, RecurrenceSpec, TokenKind,
    parse_quick_add,
};

/// Reference `now` from `docs/quick-add-fixtures.md`: Tue 2026-12-15 10:00 at UTC+01:00.
fn ref_ctx() -> QuickAddContext {
    QuickAddContext::new(ref_zoned(2026, 12, 15, 10, 0))
}

fn ref_zoned(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> ZonedDateTime {
    TimeZone::fixed(Offset::constant(1))
        .to_ambiguous_zoned_datetime(Date::constant(y, m, d).at(hh, mm, 0, 0))
        .compatible()
        .expect("valid zoned")
}

fn parse(input: &str) -> ParsedQuickAdd {
    parse_quick_add(input, &ref_ctx()).unwrap_or_else(|e| panic!("{input:?}: {e}"))
}

fn assert_spans_valid(input: &str, parsed: &ParsedQuickAdd) {
    for span in &parsed.spans {
        assert!(
            span.start <= span.end && span.end <= input.len(),
            "{span:?}"
        );
        assert!(
            input.is_char_boundary(span.start) && input.is_char_boundary(span.end),
            "{span:?} in {input:?}"
        );
    }
}

const DATE_PREFIXES: [&str; 4] = ["due:", "sched:", "on:", "defer:"];

/// What a date prefix resolved to, normalised so `sched:`/`on:` (date only) compare too.
#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    None,
    DateTime(ZonedDateTime),
    DateOnly(Date),
}

fn resolved_for(prefix: &str, p: &ParsedQuickAdd) -> Resolved {
    match prefix {
        "due:" => match (&p.due_at, p.due_has_time) {
            (Some(z), true) => Resolved::DateTime(z.clone()),
            (Some(z), false) => Resolved::DateOnly(z.date()),
            (None, _) => Resolved::None,
        },
        "sched:" | "on:" => p.scheduled_for.map_or(Resolved::None, Resolved::DateOnly),
        "defer:" => p
            .defer_until
            .clone()
            .map_or(Resolved::None, Resolved::DateTime),
        other => panic!("unknown prefix {other}"),
    }
}

/// Expected resolution for `prefix` given the instant a timed value should produce.
fn expect_timed(prefix: &str, z: ZonedDateTime) -> Resolved {
    match prefix {
        "sched:" | "on:" => Resolved::DateOnly(z.date()),
        _ => Resolved::DateTime(z),
    }
}

/// Expected resolution for `prefix` given a date-only value.
fn expect_date_only(prefix: &str, d: Date) -> Resolved {
    match prefix {
        "defer:" => Resolved::DateTime(ref_zoned(d.year(), d.month(), d.day(), 0, 0)),
        _ => Resolved::DateOnly(d),
    }
}

/// Parse every char-boundary prefix of `input`, as the TUI does on each keystroke.
fn parse_every_keystroke(input: &str) {
    let ctx = ref_ctx();
    for (idx, _) in input.char_indices().skip(1).chain([(input.len(), ' ')]) {
        let typed = &input[..idx];
        let outcome = std::panic::catch_unwind(|| parse_quick_add(typed, &ctx));
        let result = outcome.unwrap_or_else(|_| panic!("parser panicked on keystroke {typed:?}"));
        if let Ok(parsed) = result {
            assert_spans_valid(typed, &parsed);
        }
    }
}

/// Run one F-01 trigger behind every date prefix, char by char, then check the final parse.
fn check_trigger(value: &str, title: &str, expected: impl Fn(&str) -> Resolved) {
    for prefix in DATE_PREFIXES {
        let input = format!("Task {prefix}{value}");
        parse_every_keystroke(&input);
        let p = parse(&input);
        assert_spans_valid(&input, &p);
        let want_title = title.replace("{prefix}", prefix);
        assert_eq!(p.title, want_title, "title for {input:?}");
        assert_eq!(
            resolved_for(prefix, &p),
            expected(prefix),
            "date for {input:?}"
        );
    }
}

// ============================================================================
// AC1 / F-01: no interim panics, under every date prefix, typed char by char
// ============================================================================

#[test]
fn f01_trigger_m0a_stays_literal() {
    check_trigger("m0A", "Task {prefix}m0A", |_| Resolved::None);
}

#[test]
fn f01_trigger_next_week_9am() {
    check_trigger("next week 9AM", "Task", |p| {
        expect_timed(p, ref_zoned(2026, 12, 22, 9, 0))
    });
}

#[test]
fn f01_trigger_last_friday_9am() {
    check_trigger("last friday 9AM", "Task", |p| {
        expect_timed(p, ref_zoned(2026, 12, 11, 9, 0))
    });
}

#[test]
fn f01_trigger_now_9am() {
    check_trigger("now 9AM", "Task", |p| {
        expect_timed(p, ref_zoned(2026, 12, 15, 9, 0))
    });
}

#[test]
fn f01_trigger_next_month_9am() {
    check_trigger("next month 9AM", "Task", |p| {
        expect_timed(p, ref_zoned(2027, 1, 15, 9, 0))
    });
}

#[test]
fn f01_trigger_next_week_5pm_mixed_case() {
    check_trigger("next week 5Pm", "Task", |p| {
        expect_timed(p, ref_zoned(2026, 12, 22, 17, 0))
    });
}

#[test]
fn f01_trigger_long_identifier_after_hour() {
    check_trigger(
        "next week 5abcdefghijklmnop",
        "Task 5abcdefghijklmnop",
        |p| expect_date_only(p, Date::constant(2026, 12, 22)),
    );
}

#[test]
fn f01_uppercase_identifier_after_hour_mid_title() {
    // Found by the grammar-aware proptest on the pre-fix source.
    let p = parse("due:yesterday 0 Call bank");
    assert_eq!(p.title, "0 Call bank");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 14))
    );
    assert!(!p.due_has_time);
}

// ============================================================================
// AC2 / F-02: interim fallback stops at the first non-date word
// ============================================================================

#[test]
fn f02_time_only_due_keeps_following_title_words() {
    let p = parse("Task due:5pm Call bank");
    assert_eq!(p.title, "Task Call bank");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 17, 0)));
    assert!(p.due_has_time);
}

#[test]
fn f02_leading_time_only_due_is_not_an_empty_title() {
    let input = "due:5pm Call bank";
    let p = parse(input);
    assert_eq!(p.title, "Call bank");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 17, 0)));
    assert!(p.due_has_time);
    let due = p.spans.iter().find(|s| s.kind == TokenKind::Due).unwrap();
    assert_eq!(&input[due.start..due.end], "due:5pm");
}

#[test]
fn f02_time_then_date_resolves_to_that_date() {
    let p = parse("Task due:5 pm tomorrow");
    assert_eq!(p.title, "Task");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 16, 17, 0)));
    assert!(p.due_has_time);

    let p = parse("Task due:5pm tomorrow Call bank");
    assert_eq!(p.title, "Task Call bank");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 16, 17, 0)));

    let p = parse("Task sched:9am fri");
    assert_eq!(p.title, "Task");
    assert_eq!(p.scheduled_for, Some(Date::constant(2026, 12, 18)));
}

#[test]
fn f02_interim_value_stops_before_title_words() {
    let p = parse("Task due:next week Review notes");
    assert_eq!(p.title, "Task Review notes");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 22))
    );
    assert!(!p.due_has_time);
}

#[test]
fn f02_bare_number_after_prefix_is_not_a_year() {
    let p = parse("Task due:9");
    assert_eq!(p.title, "Task due:9");
    assert_eq!(p.due_at, None);
}

// ============================================================================
// AC2 / F-04: alias layer consumes the whole date phrase
// ============================================================================

#[test]
fn f04_alias_with_split_meridiem_time() {
    let p = parse("Call bank due:tomorrow 5 PM");
    assert_eq!(p.title, "Call bank");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 16, 17, 0)));
    assert!(p.due_has_time);

    let p = parse("Call bank due:fri at 5:30 pm");
    assert_eq!(p.title, "Call bank");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 18, 17, 30)));
}

#[test]
fn f04_weekday_next_week_with_time() {
    let p = parse("Task due:friday next week 9AM");
    assert_eq!(p.title, "Task");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 25, 9, 0)));
    assert!(p.due_has_time);

    let p = parse("Task due:mon next week");
    assert_eq!(p.title, "Task");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 21))
    );
    assert!(!p.due_has_time);
}

#[test]
fn f04_bare_date_with_split_meridiem_time() {
    let p = parse("Pay rent tomorrow 5 PM");
    assert_eq!(p.title, "Pay rent");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 16, 17, 0)));
    assert!(p.due_has_time);
}

// ============================================================================
// AC4 / F-05: invalid `month on <D>` warns instead of silently falling back
// ============================================================================

#[test]
fn f05_out_of_range_month_day_warns() {
    for day in ["32", "0", "99th"] {
        let input = format!("Pay rent every:month on {day}");
        let p = parse(&input);
        assert_spans_valid(&input, &p);
        assert_eq!(p.title, "Pay rent", "{input}");
        assert_eq!(p.recurrence, None, "{input}");
        assert!(p.has_ambiguity, "{input}");
        assert_eq!(
            p.warnings,
            vec![QuickAddWarning::UnrecognisedRecurrence {
                expression: format!("month on {day}"),
            }],
            "{input}"
        );
    }
}

#[test]
fn f05_invalid_month_day_does_not_swallow_following_title_words() {
    let p = parse("every:month on 32 Pay rent");
    assert_eq!(p.title, "Pay rent");
    assert!(p.has_ambiguity);
}

#[test]
fn f05_valid_month_days_still_parse() {
    let p = parse("Pay rent every:month on 31");
    assert_eq!(
        p.recurrence,
        Some(RecurrenceSpec {
            mode: RecurrenceMode::Fixed,
            rrule: "FREQ=MONTHLY;BYMONTHDAY=31".to_owned(),
        })
    );
    assert!(!p.has_ambiguity);
    assert!(p.warnings.is_empty());
}

// ============================================================================
// AC4 / F-06: DST spring-forward gap in a time block warns
// ============================================================================

fn new_york_ctx(y: i16, m: i8, d: i8) -> QuickAddContext {
    // POSIX rule for US Eastern time keeps the test independent of the host tz database.
    let tz = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").expect("valid POSIX TZ");
    let now = tz
        .to_ambiguous_zoned_datetime(Date::new(y, m, d).unwrap().at(10, 0, 0, 0))
        .compatible()
        .unwrap();
    QuickAddContext::new(now)
}

#[test]
fn f06_time_block_in_dst_gap_warns() {
    // 2027-03-14 02:00-03:00 does not exist in US Eastern time.
    let ctx = new_york_ctx(2027, 3, 13);
    let p = parse_quick_add("Task tomorrow 2:00-3:00", &ctx).unwrap();
    assert_eq!(p.scheduled_for, Some(Date::constant(2027, 3, 14)));
    let tb = p.time_block.as_ref().unwrap();
    assert_eq!(tb.start.time(), Time::constant(3, 0, 0, 0));
    assert_eq!(
        p.warnings,
        vec![QuickAddWarning::NonexistentLocalTime {
            requested: "2027-03-14 02:00".to_owned(),
            resolved: "03:00".to_owned(),
        }]
    );
    assert_eq!(
        p.warnings[0].to_string(),
        "Local time 2027-03-14 02:00 does not exist (DST change); using 03:00"
    );
    // R1-4: the shifted block is flagged as ambiguous for the preview.
    assert!(p.has_ambiguity);
}

#[test]
fn f06_time_block_outside_dst_gap_has_no_warning() {
    let ctx = new_york_ctx(2027, 3, 13);
    let p = parse_quick_add("Task tomorrow 9:00-10:00", &ctx).unwrap();
    assert!(p.warnings.is_empty());
    assert!(!p.has_ambiguity);
    assert_eq!(p.estimate_min, Some(60));
}

// ============================================================================
// F-08: minor behaviours (fixed or characterised as accepted)
// ============================================================================

#[test]
fn f08_empty_description_is_none() {
    let input = "Task //";
    let p = parse(input);
    assert_eq!(p.title, "Task");
    assert_eq!(p.description, None);
    assert!(p.spans.iter().any(|s| s.kind == TokenKind::Description));

    let p = parse("Task //   ");
    assert_eq!(p.description, None);
}

#[test]
fn f08_bare_in_hours_or_minutes_is_not_a_date() {
    let p = parse("Call mom in 2h");
    assert_eq!(p.title, "Call mom in 2h");
    assert_eq!(p.due_at, None);

    let p = parse("Call mom in 30 minutes");
    assert_eq!(p.title, "Call mom in 30 minutes");
    assert_eq!(p.due_at, None);

    // Bare `in N d/w` is still extracted; prefixed `in 2h` still works.
    let p = parse("Call mom in 2d");
    assert_eq!(p.title, "Call mom");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 17))
    );
    let p = parse("Call mom due:in 2h");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 12, 0)));
}

#[test]
fn f08_accepted_past_due_date_has_no_warning() {
    // Accepted: past due dates are valid capture (logging something already overdue).
    let p = parse("Task due:yesterday");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 14))
    );
    assert!(p.warnings.is_empty());
}

#[test]
fn f08_accepted_cross_midnight_block_stays_literal() {
    // Accepted: v1 time blocks are same-day (`end > start`); the text is kept, never lost.
    let p = parse("Task 11pm-1am");
    assert_eq!(p.title, "Task 11pm-1am");
    assert_eq!(p.time_block, None);
}

// ============================================================================
// Review R1-1: time before an `interim`-only date phrase (`due:9am next week`)
// ============================================================================

/// Time-first values whose date part only `interim` understands, under every date prefix,
/// typed char by char: the date comes from the phrase, the time from the leading clock words,
/// and nothing leaks into the title.
#[test]
fn r1_1_time_then_interim_phrase_resolves_phrase_date() {
    let cases: [(&str, ZonedDateTime); 9] = [
        ("9am next week", ref_zoned(2026, 12, 22, 9, 0)),
        ("9am last friday", ref_zoned(2026, 12, 11, 9, 0)),
        ("9am this friday", ref_zoned(2026, 12, 18, 9, 0)),
        ("5pm last friday", ref_zoned(2026, 12, 11, 17, 0)),
        ("9am next month", ref_zoned(2027, 1, 15, 9, 0)),
        ("noon next week", ref_zoned(2026, 12, 22, 12, 0)),
        ("9 am next week", ref_zoned(2026, 12, 22, 9, 0)),
        ("9:30 PM next week", ref_zoned(2026, 12, 22, 21, 30)),
        ("at 9am next week", ref_zoned(2026, 12, 22, 9, 0)),
    ];
    for (value, want) in cases {
        check_trigger(value, "Task", |p| expect_timed(p, want.clone()));
        check_trigger(&format!("{value} Call bank"), "Task Call bank", |p| {
            expect_timed(p, want.clone())
        });
    }
}

/// The time-first and date-first orders of the same phrase agree.
#[test]
fn r1_1_time_first_matches_date_first() {
    for phrase in [
        "next week",
        "last friday",
        "this friday",
        "next month",
        "12/20",
    ] {
        for prefix in DATE_PREFIXES {
            let time_first = parse(&format!("Task {prefix}9am {phrase}"));
            let date_first = parse(&format!("Task {prefix}{phrase} 9am"));
            assert_eq!(time_first.title, "Task", "{prefix}9am {phrase}");
            assert_eq!(date_first.title, "Task", "{prefix}{phrase} 9am");
            assert_eq!(
                resolved_for(prefix, &time_first),
                resolved_for(prefix, &date_first),
                "{prefix} {phrase}"
            );
        }
    }
}

/// Bare units and numbers after a time are not a date: they stay in the title and the time
/// resolves to today, as before.
#[test]
fn r1_1_time_then_bare_unit_keeps_unit_in_title() {
    for tail in ["week", "day", "2 hours", "2 days", "next", "ago", "3 Call"] {
        let p = parse(&format!("Task due:5pm {tail}"));
        assert_eq!(p.title, format!("Task {tail}"), "due:5pm {tail}");
        assert_eq!(
            p.due_at,
            Some(ref_zoned(2026, 12, 15, 17, 0)),
            "due:5pm {tail}"
        );
        assert!(p.due_has_time);
    }
}

// ============================================================================
// Review R1-2 / R1-5: `<weekday> last week`, `at` between date phrase and time
// ============================================================================

#[test]
fn r1_2_weekday_last_week() {
    let p = parse("Task due:friday last week");
    assert_eq!(p.title, "Task");
    assert_eq!(
        p.due_at.as_ref().map(ZonedDateTime::date),
        Some(Date::constant(2026, 12, 11))
    );
    assert!(!p.due_has_time);

    let p = parse("Task due:mon last week 9am Call");
    assert_eq!(p.title, "Task Call");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 7, 9, 0)));
}

#[test]
fn r1_5_at_joins_interim_date_and_time() {
    let p = parse("Task due:next week at 9am");
    assert_eq!(p.title, "Task");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 22, 9, 0)));
    assert!(p.due_has_time);

    let p = parse("Task due:12/20 at 9 am Call");
    assert_eq!(p.title, "Task Call");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 20, 9, 0)));

    let p = parse("Task due:at 5pm Call");
    assert_eq!(p.title, "Task Call");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 17, 0)));

    let p = parse("Task due:at");
    assert_eq!(p.title, "Task due:at");
    assert_eq!(p.due_at, None);
}
