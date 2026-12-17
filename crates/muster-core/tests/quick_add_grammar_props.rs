//! Grammar-aware property tests for the quick-add date fallback path (ticket 27, AC3).
//!
//! The generic proptests in `quick_add_fixtures.rs` almost never produce a date prefix
//! followed by a phrase that the alias layer rejects, so they never reach the `interim`
//! fallback. These strategies build exactly that shape: a date prefix, a natural-language
//! phrase, then a short mixed-case alphanumeric tail (the shape that used to panic inside
//! `interim`), surrounded by non-date title words that must always survive in the title.

use jiff::ZonedDateTime;
use jiff::civil::{Date, Time};
use jiff::tz::{Offset, TimeZone};
use muster_core::{ParsedQuickAdd, QuickAddContext, parse_quick_add};
use proptest::prelude::*;
use proptest::test_runner::Config;

/// Cases per property. CI runs `cargo test`, so every property runs this many cases.
const CASES: u32 = 10_000;

fn ref_ctx() -> QuickAddContext {
    let tz = TimeZone::fixed(Offset::constant(1));
    let now = tz
        .to_ambiguous_zoned_datetime(Date::constant(2026, 12, 15).at(10, 0, 0, 0))
        .compatible()
        .expect("valid reference now");
    QuickAddContext::new(now)
}

fn config() -> Config {
    Config {
        cases: CASES,
        failure_persistence: None,
        ..Config::default()
    }
}

fn prefix() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "due:", "sched:", "on:", "defer:", "DUE:", "Sched:", "On:", "Defer:",
    ])
}

fn phrase() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "",
        "now",
        "today",
        "tomorrow",
        "yesterday",
        "next week",
        "next month",
        "last friday",
        "friday",
        "friday next week",
        "next friday",
        "this week",
        "dec 20",
        "20 dec",
        "5",
        "5 pm",
        "5pm",
        "in 2",
        "in 2 days",
        "2 days ago",
        "next",
        "last",
        "midnight",
    ])
}

/// Date-only phrases (alias and `interim`-only) used by the time-first oracle (review R1-1).
fn date_only_phrase() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "today",
        "tomorrow",
        "yesterday",
        "friday",
        "next friday",
        "friday next week",
        "friday last week",
        "next week",
        "next month",
        "last friday",
        "this friday",
        "this week",
        "dec 20",
        "20 dec",
        "12/20",
        "in 2 days",
        "2 days ago",
    ])
}

/// A clock time as typed (`9am`, `9 AM`, `9:30pm`, `at 9:30 pm`) and the `Time` it means.
fn clock_time() -> impl Strategy<Value = (String, Time)> {
    (
        1i8..=12,
        prop::sample::select(vec![0i8, 30]),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(h12, min, pm, split, upper, at)| {
            let meridiem = match (pm, upper) {
                (true, true) => "PM",
                (true, false) => "pm",
                (false, true) => "AM",
                (false, false) => "am",
            };
            let clock = if min == 0 {
                format!("{h12}")
            } else {
                format!("{h12}:{min:02}")
            };
            let sep = if split { " " } else { "" };
            let lead = if at { "at " } else { "" };
            let hour = match (h12, pm) {
                (12, false) => 0,
                (12, true) => 12,
                (h, false) => h,
                (h, true) => h + 12,
            };
            (
                format!("{lead}{clock}{sep}{meridiem}"),
                Time::constant(hour, min, 0, 0),
            )
        })
}

/// The date (and time, for `due:`/`defer:`) a lowercased prefix resolved to.
fn resolved(prefix: &str, p: &ParsedQuickAdd) -> Option<(Date, Option<Time>)> {
    let timed = |z: &ZonedDateTime, has_time: bool| (z.date(), has_time.then(|| z.time()));
    match prefix {
        "due:" => p.due_at.as_ref().map(|z| timed(z, p.due_has_time)),
        "sched:" | "on:" => p.scheduled_for.map(|d| (d, None)),
        "defer:" => p
            .defer_until
            .as_ref()
            .map(|z| timed(z, z.time() != Time::midnight())),
        other => panic!("unknown prefix {other}"),
    }
}

/// Run the parser, turning a panic into a test failure, and check span invariants.
fn parse_checked(input: &str) -> Result<Option<ParsedQuickAdd>, TestCaseError> {
    let ctx = ref_ctx();
    let outcome = std::panic::catch_unwind(|| parse_quick_add(input, &ctx));
    let Ok(result) = outcome else {
        return Err(TestCaseError::fail(format!("parser panicked on {input:?}")));
    };
    let Ok(parsed) = result else {
        return Ok(None);
    };
    prop_assert!(!parsed.title.trim().is_empty());
    for span in &parsed.spans {
        prop_assert!(span.start <= span.end, "inverted span {:?}", span);
        prop_assert!(span.end <= input.len(), "span past end {:?}", span);
        prop_assert!(
            input.is_char_boundary(span.start) && input.is_char_boundary(span.end),
            "span off char boundary {:?} in {:?}",
            span,
            input
        );
    }
    Ok(Some(parsed))
}

proptest! {
    #![proptest_config(config())]

    /// Date prefix + short mixed-case alphanumeric payload (`due:m0A`).
    #[test]
    fn prop_date_prefix_short_mixed_case_payload_never_panics(
        prefix in prefix(),
        payload in "[a-zA-Z0-9]{1,4}",
    ) {
        parse_checked(&format!("Alpha {prefix}{payload} Omega"))?;
    }

    /// Date prefix + phrase + hour-like number + mixed-case identifier (`due:next week 9AM`),
    /// both glued (`9AM`) and split (`9 AM`). Non-date title words must never be swallowed.
    #[test]
    fn prop_date_prefix_phrase_then_time_like_tail_keeps_title(
        prefix in prefix(),
        phrase in phrase(),
        hour in 0u32..30,
        ident in "[a-zA-Z0-9]{1,4}|[a-zA-Z]{14,20}",
        glued in any::<bool>(),
    ) {
        let tail = if glued { format!("{hour}{ident}") } else { format!("{hour} {ident}") };
        let input = format!("Alpha {prefix}{phrase} {tail} Omega");
        if let Some(parsed) = parse_checked(&input)? {
            let words: Vec<&str> = parsed.title.split(' ').collect();
            prop_assert_eq!(words.first().copied(), Some("Alpha"), "title {:?} for {:?}", parsed.title, input);
            prop_assert_eq!(words.last().copied(), Some("Omega"), "title {:?} for {:?}", parsed.title, input);
        } else {
            prop_assert!(false, "title cannot be empty for {:?}", input);
        }
    }

    /// Date prefix at the very start of the input with a time-first value and title words after
    /// it (`due:5pm Call bank`); the title words must survive.
    #[test]
    fn prop_leading_date_prefix_keeps_following_title_words(
        prefix in prefix(),
        phrase in phrase(),
        tail in "[a-zA-Z0-9]{0,4}",
    ) {
        let input = format!("{prefix}{phrase} {tail} Call bank");
        if let Some(parsed) = parse_checked(&input)? {
            prop_assert!(parsed.title.ends_with("Call bank"), "title {:?} for {:?}", parsed.title, input);
        } else {
            prop_assert!(false, "title cannot be empty for {:?}", input);
        }
    }

    /// Review R1-1 oracle: `<time> <date-only phrase>` resolves to the date the phrase alone
    /// gives, at that time (date only for `sched:`/`on:`), and the whole value leaves the title.
    #[test]
    fn prop_time_first_then_date_phrase_matches_phrase_date(
        prefix in prefix(),
        (time_text, time) in clock_time(),
        phrase in date_only_phrase(),
    ) {
        let key = prefix.to_ascii_lowercase();
        let Some(alone) = parse_checked(&format!("Alpha {prefix}{phrase} Omega"))? else {
            return Err(TestCaseError::fail("phrase alone must parse"));
        };
        prop_assert_eq!(&alone.title, "Alpha Omega", "phrase {:?} alone", phrase);
        let Some((date, _)) = resolved(&key, &alone) else {
            return Err(TestCaseError::fail(format!("phrase {phrase:?} alone gave no date")));
        };

        let input = format!("Alpha {prefix}{time_text} {phrase} Omega");
        let Some(parsed) = parse_checked(&input)? else {
            return Err(TestCaseError::fail(format!("{input:?} did not parse")));
        };
        prop_assert_eq!(&parsed.title, "Alpha Omega", "title for {:?}", input);
        let want_time = match key.as_str() {
            "sched:" | "on:" => None,
            _ => Some(time),
        };
        // `defer:` cannot tell 12:00 am from a date-only value; compare its date only then.
        let got = resolved(&key, &parsed);
        if key == "defer:" && time == Time::midnight() {
            prop_assert_eq!(got.map(|g| g.0), Some(date), "date for {:?}", input);
        } else {
            prop_assert_eq!(got, Some((date, want_time)), "date for {:?}", input);
        }
    }
}
