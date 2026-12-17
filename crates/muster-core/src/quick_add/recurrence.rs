//! Deterministic v1 recurrence phrase parser for `every:` / `every!:` (§6.1).

use serde::{Deserialize, Serialize};

use crate::recurrence::RecurrenceMode;

/// Structured recurrence parsed from an `every:` (`Fixed`) or `every!:` (`AfterCompletion`) token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurrenceSpec {
    pub mode: RecurrenceMode,
    /// Canonical RFC 5545 RRULE string (e.g. `"FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"`).
    pub rrule: String,
}

/// Attempt to parse a v1 recurrence phrase from a slice of contiguous words starting
/// immediately after `every:` / `every!:`.
///
/// Returns `Some((rrule, words_consumed))` on the longest valid v1 match, or `None`
/// if the leading words do not form a recognized v1 recurrence expression.
pub(crate) fn parse_recurrence_words(words: &[&str]) -> Option<(String, usize)> {
    if words.is_empty() {
        return None;
    }

    let first = words[0].to_ascii_lowercase();

    // 1. `month on ...` (longest match: 4 words, then 3 words)
    if (first == "month" || first == "monthly")
        && words.len() >= 3
        && words[1].eq_ignore_ascii_case("on")
    {
        // `month on <ord> <weekday>` (4 words), e.g. `month on 1st mon`, `month on last fri`
        if words.len() >= 4
            && let (Some(ord), Some(day)) = (parse_ordinal(words[2]), parse_weekday_code(words[3]))
        {
            return Some((format!("FREQ=MONTHLY;BYDAY={ord}{day}"), 4));
        }

        // `month on last` (3 words)
        if words[2].eq_ignore_ascii_case("last") {
            return Some(("FREQ=MONTHLY;BYMONTHDAY=-1".to_owned(), 3));
        }

        // `month on <D>` or `month on <Dth>` (3 words), 1..=31
        if let Some(dom) = parse_day_of_month(words[2]) {
            return Some((format!("FREQ=MONTHLY;BYMONTHDAY={dom}"), 3));
        }
    }

    // 2. `<N> <unit>` (2 words), e.g. `2 weeks`, `3 days`
    if words.len() >= 2
        && let Ok(n) = words[0].parse::<u32>()
        && n > 0
        && let Some(freq) = parse_long_unit(&words[1].to_ascii_lowercase())
    {
        return Some((format_interval_rrule(freq, n), 2));
    }

    // 3. Single-word forms
    match first.as_str() {
        "day" | "daily" => return Some(("FREQ=DAILY".to_owned(), 1)),
        "weekday" | "weekdays" => return Some(("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned(), 1)),
        "week" | "weekly" => return Some(("FREQ=WEEKLY".to_owned(), 1)),
        "month" | "monthly" => return Some(("FREQ=MONTHLY".to_owned(), 1)),
        "year" | "yearly" | "annual" | "annually" => return Some(("FREQ=YEARLY".to_owned(), 1)),
        _ => {}
    }

    // 4. Compact `<N><d|w|m|y>`, e.g. `3d`, `2w`, `6m`, `1y`
    if let Some((n, freq)) = parse_compact_interval(&first) {
        return Some((format_interval_rrule(freq, n), 1));
    }

    // 5. Single or comma-separated weekdays, e.g. `mon`, `mon,wed,fri`
    if let Some(byday) = parse_weekday_list(&first) {
        return Some((format!("FREQ=WEEKLY;BYDAY={byday}"), 1));
    }

    None
}

/// Detect an out-of-range or malformed `month on <D>` phrase (`month on 32`, `month on 0`).
///
/// Returns the number of words in the invalid phrase (always 3) when `words` starts with
/// `month on <X>`, `<X>` looks like a day number (contains a digit), and the phrase is not
/// a valid v1 recurrence. Callers emit an ambiguity warning instead of silently falling back
/// to `FREQ=MONTHLY` and leaving `on <X>` in the title (ticket 27 F-05).
pub(crate) fn invalid_month_on_len(words: &[&str]) -> Option<usize> {
    let first = words.first()?.to_ascii_lowercase();
    if !(first == "month" || first == "monthly")
        || words.len() < 3
        || !words[1].eq_ignore_ascii_case("on")
        || !words[2].bytes().any(|b| b.is_ascii_digit())
    {
        return None;
    }
    match parse_recurrence_words(words) {
        Some((_, consumed)) if consumed >= 3 => None,
        _ => Some(3),
    }
}

fn format_interval_rrule(freq: &str, interval: u32) -> String {
    if interval <= 1 {
        format!("FREQ={freq}")
    } else {
        format!("FREQ={freq};INTERVAL={interval}")
    }
}

fn parse_compact_interval(s: &str) -> Option<(u32, &'static str)> {
    if s.len() < 2 || !s.is_ascii() {
        return None;
    }
    let split = s.len() - 1;
    let (num_part, unit_part) = s.split_at(split);
    let n: u32 = num_part.parse().ok()?;
    if n == 0 {
        return None;
    }
    let freq = match unit_part {
        "d" => "DAILY",
        "w" => "WEEKLY",
        "m" => "MONTHLY",
        "y" => "YEARLY",
        _ => return None,
    };
    Some((n, freq))
}

fn parse_long_unit(s: &str) -> Option<&'static str> {
    match s {
        "d" | "day" | "days" => Some("DAILY"),
        "w" | "wk" | "wks" | "week" | "weeks" => Some("WEEKLY"),
        "m" | "mo" | "mos" | "month" | "months" => Some("MONTHLY"),
        "y" | "yr" | "yrs" | "year" | "years" => Some("YEARLY"),
        _ => None,
    }
}

fn parse_weekday_code(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "mon" | "monday" | "mo" => Some("MO"),
        "tue" | "tues" | "tuesday" | "tu" => Some("TU"),
        "wed" | "wednesday" | "we" => Some("WE"),
        "thu" | "thur" | "thurs" | "thursday" | "th" => Some("TH"),
        "fri" | "friday" | "fr" => Some("FR"),
        "sat" | "saturday" | "sa" => Some("SA"),
        "sun" | "sunday" | "su" => Some("SU"),
        _ => None,
    }
}

fn parse_weekday_list(s: &str) -> Option<String> {
    let mut codes: Vec<&'static str> = Vec::new();
    for part in s.split(',') {
        let code = parse_weekday_code(part)?;
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    if codes.is_empty() {
        None
    } else {
        Some(codes.join(","))
    }
}

fn parse_ordinal(s: &str) -> Option<i8> {
    match s.to_ascii_lowercase().as_str() {
        "1st" | "first" => Some(1),
        "2nd" | "second" => Some(2),
        "3rd" | "third" => Some(3),
        "4th" | "fourth" => Some(4),
        "5th" | "fifth" => Some(5),
        "last" | "-1" => Some(-1),
        _ => None,
    }
}

fn parse_day_of_month(s: &str) -> Option<u8> {
    let lower = s.to_ascii_lowercase();
    let digits = lower
        .strip_suffix("st")
        .or_else(|| lower.strip_suffix("nd"))
        .or_else(|| lower.strip_suffix("rd"))
        .or_else(|| lower.strip_suffix("th"))
        .unwrap_or(&lower);
    let d: u8 = digits.parse().ok()?;
    if (1..=31).contains(&d) { Some(d) } else { None }
}
