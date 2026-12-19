//! Ticket 28 batch a: quick-add date polish (P-01 dotted numerics, P-02 time-first value with
//! leftover date words, P-03 month-only values, P-04 prose weekday words).

use jiff::ZonedDateTime;
use jiff::civil::Date;
use jiff::tz::{Offset, TimeZone};
use muster_core::{ParsedQuickAdd, QuickAddContext, QuickAddWarning, parse_quick_add};

/// Reference `now` from `docs/quick-add-fixtures.md`: Tue 2026-12-15 10:00 at UTC+01:00.
fn ref_zoned(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> ZonedDateTime {
    TimeZone::fixed(Offset::constant(1))
        .to_ambiguous_zoned_datetime(Date::constant(y, m, d).at(hh, mm, 0, 0))
        .compatible()
        .expect("valid zoned")
}

fn parse(input: &str) -> ParsedQuickAdd {
    let ctx = QuickAddContext::new(ref_zoned(2026, 12, 15, 10, 0));
    parse_quick_add(input, &ctx).unwrap_or_else(|e| panic!("{input:?}: {e}"))
}

fn due_date(p: &ParsedQuickAdd) -> Option<Date> {
    p.due_at.as_ref().map(ZonedDateTime::date)
}

// P-01 -----------------------------------------------------------------------

#[test]
fn p01_dotted_decimals_are_not_times_or_dates() {
    let p = parse("Task due:9am 12.20");
    assert_eq!(p.title, "Task 12.20");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 9, 0)));
    assert!(p.due_has_time);

    for v in ["3.14", "1.5", "12.20"] {
        let p = parse(&format!("Task due:{v}"));
        assert_eq!(p.due_at, None, "{v}: no due from a decimal");
        assert_eq!(p.title, format!("Task due:{v}"), "{v}");
    }
}

// P-02 -----------------------------------------------------------------------

#[test]
fn p02_time_first_value_with_leftover_date_words_warns() {
    let p = parse("Task due:9am next week 5pm");
    assert_eq!(p.title, "Task next week 5pm");
    assert_eq!(p.due_at, Some(ref_zoned(2026, 12, 15, 9, 0)));
    assert!(p.has_ambiguity);
    assert_eq!(
        p.warnings,
        vec![QuickAddWarning::IgnoredDateWords {
            token: "due:".to_owned(),
            words: "next week 5pm".to_owned(),
        }]
    );
    assert!(p.warnings[0].to_string().contains("next week 5pm"));
}

#[test]
fn p02_ordinary_title_words_after_a_time_do_not_warn() {
    for input in [
        "Task due:5pm call mom",
        "Task due:9am next week",
        "Task due:5pm tomorrow",
    ] {
        let p = parse(input);
        assert!(!p.has_ambiguity, "{input}: {:?}", p.warnings);
        assert!(p.warnings.is_empty(), "{input}");
    }
}

// P-03 -----------------------------------------------------------------------

#[test]
fn p03_month_only_values_roll_forward_to_the_next_occurrence() {
    for (value, want) in [
        ("jan", Date::constant(2027, 1, 1)),
        ("may", Date::constant(2027, 5, 1)),
        ("june", Date::constant(2027, 6, 1)),
    ] {
        let p = parse(&format!("Task due:{value}"));
        assert_eq!(p.title, "Task", "{value}");
        assert_eq!(due_date(&p), Some(want), "{value}");
        assert!(!p.due_has_time, "{value}");
        assert!(!p.has_ambiguity, "{value}");
    }
    // Since ticket 27 the same path is reachable time-first.
    let p = parse("Task due:9am june");
    assert_eq!(p.due_at, Some(ref_zoned(2027, 6, 1, 9, 0)));
}

/// t28 R1-2: a bare month equal to the current month rolls almost a year out, so it warns;
/// other months, an explicit day and the 1st of the month itself do not.
#[test]
fn p03_current_month_rolling_to_next_year_warns() {
    for (input, month, title) in [
        ("Task due:dec", "dec", "Task"),
        ("Task due:December", "December", "Task"),
        ("Task due:9am dec", "dec", "Task"),
    ] {
        let p = parse(input);
        assert_eq!(due_date(&p), Some(Date::constant(2027, 12, 1)), "{input}");
        assert_eq!(p.title, title, "{input}");
        assert!(p.has_ambiguity, "{input}");
        assert_eq!(
            p.warnings,
            vec![QuickAddWarning::MonthRolledToNextYear {
                token: "due:".to_owned(),
                month: month.to_owned(),
                date: "2027-12-01".to_owned(),
            }],
            "{input}"
        );
    }
    assert_eq!(
        parse("Task due:dec").warnings[0].to_string(),
        "due:dec is the current month, so it means 2027-12-01 (next year); check the date"
    );
    // An explicit day is a date the user chose: no warning.
    let p = parse("Task due:dec 1");
    assert_eq!(due_date(&p), Some(Date::constant(2027, 12, 1)));
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    // On the 1st the bare month is today: no roll, no warning.
    let ctx = QuickAddContext::new(ref_zoned(2026, 12, 1, 10, 0));
    let p = parse_quick_add("Task due:dec", &ctx).unwrap();
    assert_eq!(due_date(&p), Some(Date::constant(2026, 12, 1)));
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
}

#[test]
fn p03_invalid_day_number_after_a_month_warns() {
    for (input, day) in [("Task due:feb 29", "29"), ("Task due:march 32", "32")] {
        let p = parse(input);
        assert!(p.has_ambiguity, "{input}");
        assert_eq!(
            p.warnings,
            vec![QuickAddWarning::IgnoredDateWords {
                token: "due:".to_owned(),
                words: day.to_owned(),
            }],
            "{input}"
        );
        assert_eq!(p.title, format!("Task {day}"), "{input}");
        assert!(
            due_date(&p).is_some_and(|d| d > Date::constant(2026, 12, 15)),
            "{input}: never a past month start: {:?}",
            p.due_at
        );
    }
    // A valid day still parses with no warning.
    let p = parse("Task due:feb 28");
    assert_eq!(due_date(&p), Some(Date::constant(2027, 2, 28)));
    assert!(p.warnings.is_empty());
}

// P-04 (verify, won't-fix) -------------------------------------------------------

/// P-04 reproduced: a prose word that is also a weekday alias at the end of the title becomes
/// a due date. Kept as specified (SPEC §6.1 lists bare `mon`–`sun` at the start or end of the
/// title as conservative bare dates; the preview shows the date chip before saving). This
/// pins the accepted behaviour and the two ways to keep the word: any `due:` value, or a word
/// order that puts it mid-title.
#[test]
fn p04_accepted_trailing_weekday_word_is_a_bare_date() {
    let p = parse("Watch the sun");
    assert_eq!(p.title, "Watch the");
    assert_eq!(due_date(&p), Some(Date::constant(2026, 12, 20)));
    assert!(!p.has_ambiguity);

    let p = parse("Watch the sun due:tom");
    assert_eq!(p.title, "Watch the sun");
    assert_eq!(due_date(&p), Some(Date::constant(2026, 12, 16)));

    let p = parse("Watch the sun set");
    assert_eq!(p.title, "Watch the sun set");
    assert_eq!(p.due_at, None);
}
