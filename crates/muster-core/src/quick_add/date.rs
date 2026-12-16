//! Muster date alias layer, `interim` (`jiff_1`) fallback, conservative bare dates,
//! time blocks, and duration estimate parsing (§6.1).

use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{ToSpan, ZonedDateTime};

/// A resolved date/time paired with whether an explicit clock time was specified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedDateTime {
    pub zoned: ZonedDateTime,
    pub has_time: bool,
}

/// Parse an estimate duration (`45m`, `2h`, `1h30m`, `90m`) into positive minutes.
pub(crate) fn parse_estimate_minutes(raw: &str) -> Option<u32> {
    let lower = raw.to_ascii_lowercase();
    if lower.is_empty() || !lower.is_ascii() {
        return None;
    }

    // Combined `<H>h<M>m` form, e.g. `1h30m`.
    if let Some((h_part, m_rest)) = lower.split_once('h')
        && !m_rest.is_empty()
    {
        let m_part = m_rest
            .strip_suffix("mins")
            .or_else(|| m_rest.strip_suffix("min"))
            .or_else(|| m_rest.strip_suffix('m'))?;
        let hours: u32 = h_part.parse().ok()?;
        let mins: u32 = m_part.parse().ok()?;
        let total = hours.checked_mul(60)?.checked_add(mins)?;
        return (total > 0).then_some(total);
    }

    if let Some(h_part) = lower
        .strip_suffix("hrs")
        .or_else(|| lower.strip_suffix("hr"))
        .or_else(|| lower.strip_suffix('h'))
    {
        let hours: u32 = h_part.parse().ok()?;
        let total = hours.checked_mul(60)?;
        return (total > 0).then_some(total);
    }

    if let Some(m_part) = lower
        .strip_suffix("mins")
        .or_else(|| lower.strip_suffix("min"))
        .or_else(|| lower.strip_suffix('m'))
    {
        let mins: u32 = m_part.parse().ok()?;
        return (mins > 0).then_some(mins);
    }

    None
}

/// Parse a clock time (`5pm`, `3:30pm`, `14:00`, `09:30`, `noon`, `midnight`).
pub(crate) fn parse_clock_time(raw: &str) -> Option<Time> {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "noon" => return Some(Time::constant(12, 0, 0, 0)),
        "midnight" => return Some(Time::constant(0, 0, 0, 0)),
        _ => {}
    }

    // 12-hour clock with am/pm suffix.
    if let Some(body) = lower
        .strip_suffix("am")
        .or_else(|| lower.strip_suffix("pm"))
    {
        let is_pm = lower.ends_with("pm");
        let (hour_12, minute) = if let Some((h_str, m_str)) = body.split_once(':') {
            if m_str.len() != 2 {
                return None;
            }
            (h_str.parse::<i8>().ok()?, m_str.parse::<i8>().ok()?)
        } else {
            (body.parse::<i8>().ok()?, 0)
        };

        if !(1..=12).contains(&hour_12) || !(0..=59).contains(&minute) {
            return None;
        }

        let hour_24 = match (hour_12, is_pm) {
            (12, false) => 0,
            (12, true) => 12,
            (h, false) => h,
            (h, true) => h + 12,
        };
        return Time::new(hour_24, minute, 0, 0).ok();
    }

    // 24-hour clock `HH:MM` (colon required so bare numbers are never treated as times).
    if let Some((h_str, m_str)) = lower.split_once(':') {
        if !(1..=2).contains(&h_str.len()) || m_str.len() != 2 {
            return None;
        }
        let hour: i8 = h_str.parse().ok()?;
        let minute: i8 = m_str.parse().ok()?;
        if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
            return None;
        }
        return Time::new(hour, minute, 0, 0).ok();
    }

    None
}

/// Parse a time range (`3pm-3:30pm`, `14:00-16:00`), returning `(start, end)` iff `end > start`.
pub(crate) fn parse_time_range(raw: &str) -> Option<(Time, Time)> {
    let (lhs, rhs) = raw.split_once('-').or_else(|| raw.split_once('–'))?;
    if lhs.is_empty() || rhs.is_empty() || rhs.contains('-') || rhs.contains('–') {
        return None;
    }
    let start = parse_clock_time(lhs)?;
    let end = parse_clock_time(rhs)?;
    if end <= start {
        return None;
    }
    Some((start, end))
}

/// Compute positive duration in minutes between `start` and `end` (same day, `end > start`).
pub(crate) fn time_range_minutes(start: Time, end: Time) -> u32 {
    let start_min = i32::from(start.hour()) * 60 + i32::from(start.minute());
    let end_min = i32::from(end.hour()) * 60 + i32::from(end.minute());
    u32::try_from((end_min - start_min).max(0)).unwrap_or(0)
}

/// Construct a `ZonedDateTime` at `(date, time)` in `tz`.
pub(crate) fn make_zoned(date: Date, time: Time, tz: &TimeZone) -> Option<ZonedDateTime> {
    tz.to_ambiguous_zoned_datetime(date.to_datetime(time))
        .compatible()
        .ok()
}

/// Parse a prefixed date expression (`due:`, `sched:`, `on:`, `defer:`).
///
/// Runs Muster's deterministic alias layer first, then falls back to `interim` (`jiff_1`).
/// Returns `(ParsedDateTime, words_consumed)`.
pub(crate) fn parse_prefixed_date(
    words: &[&str],
    now: &ZonedDateTime,
    eod_time: Time,
) -> Option<(ParsedDateTime, usize)> {
    if words.is_empty() {
        return None;
    }

    // 1. Muster alias layer (highest priority).
    if let Some(res) = parse_muster_alias(words, now, eod_time, true) {
        return Some(res);
    }

    // 2. Fallback to `interim` (`jiff_1`), trying longest contiguous slice first (up to 4 words).
    let max_len = words.len().min(4);
    for len in (1..=max_len).rev() {
        let candidate = words[..len].join(" ");
        // Guard against bare 4-digit years or single ambiguous words being accepted by interim.
        if len == 1 && is_bare_four_digit_year(words[0]) {
            continue;
        }
        if let Ok(parsed) =
            interim::parse_date_string(&candidate, now.clone(), interim::Dialect::Us)
        {
            let has_time = candidate_has_explicit_time(&words[..len]);
            let zoned = if has_time {
                parsed
            } else {
                make_zoned(parsed.date(), Time::constant(0, 0, 0, 0), now.time_zone())?
            };
            return Some((ParsedDateTime { zoned, has_time }, len));
        }
    }

    None
}

/// Parse a conservative bare date at the start of `words` (§6.1).
///
/// Only accepts unambiguous date phrases (`today`/`tod`, `tomorrow`/`tom`/`tmr`,
/// `mon`–`sun`, `next <day>`, `in N<d|w|h|m>`, `15 dec`, `YYYY-MM-DD`, optionally
/// followed by a clock time). Never matches bare years or standalone month names.
pub(crate) fn parse_bare_date_at_start(
    words: &[&str],
    now: &ZonedDateTime,
    eod_time: Time,
) -> Option<(ParsedDateTime, usize)> {
    parse_muster_alias(words, now, eod_time, false)
}

/// Parse a conservative bare date at the end of `words`, returning `(ParsedDateTime, word_count)`.
pub(crate) fn parse_bare_date_at_end(
    words: &[&str],
    now: &ZonedDateTime,
    eod_time: Time,
) -> Option<(ParsedDateTime, usize)> {
    let max_len = words.len().min(4);
    for len in (1..=max_len).rev() {
        let start_idx = words.len() - len;
        if let Some((dt, consumed)) = parse_muster_alias(&words[start_idx..], now, eod_time, false)
            && consumed == len
        {
            return Some((dt, len));
        }
    }
    None
}

/// Core Muster date alias layer.
///
/// When `allow_prefixed_aliases` is `true`, also accepts `eod`, `eow`, `eom`, `noon`, and `+N<d|w>`.
/// When `false` (conservative bare-date mode), restricts to the unambiguous bare-date set.
fn parse_muster_alias(
    words: &[&str],
    now: &ZonedDateTime,
    eod_time: Time,
    allow_prefixed_aliases: bool,
) -> Option<(ParsedDateTime, usize)> {
    if words.is_empty() {
        return None;
    }

    let tz = now.time_zone();
    let today = now.date();
    let w0 = words[0].to_ascii_lowercase();

    // A. `in <N><m|h|d|w>` (2 words) or `in <N> <unit>` (3 words)
    if w0 == "in" {
        if words.len() >= 3
            && let Ok(n) = words[1].parse::<i64>()
            && n > 0
            && let Some(unit) = parse_relative_unit(&words[2].to_ascii_lowercase())
        {
            return apply_relative_offset(now, n, unit, &words[3..], 3);
        }
        if words.len() >= 2
            && let Some((n, unit)) = parse_compact_offset(&words[1].to_ascii_lowercase())
        {
            return apply_relative_offset(now, n, unit, &words[2..], 2);
        }
        return None;
    }

    // B. Prefixed-only aliases: `+<N><d|w|h|m>`, `eod`, `eow`, `eom`, `noon`
    if allow_prefixed_aliases {
        if let Some(rest) = w0.strip_prefix('+')
            && let Some((n, unit)) = parse_compact_offset(rest)
        {
            return apply_relative_offset(now, n, unit, &words[1..], 1);
        }
        match w0.as_str() {
            "eod" => {
                let zoned = make_zoned(today, eod_time, tz)?;
                return Some((
                    ParsedDateTime {
                        zoned,
                        has_time: true,
                    },
                    1,
                ));
            }
            "noon" => {
                let zoned = make_zoned(today, Time::constant(12, 0, 0, 0), tz)?;
                return Some((
                    ParsedDateTime {
                        zoned,
                        has_time: true,
                    },
                    1,
                ));
            }
            "eow" => {
                let date = compute_eow(now, eod_time)?;
                return finish_date_with_optional_time(date, &words[1..], 1, tz);
            }
            "eom" => {
                let date = Date::new(today.year(), today.month(), today.days_in_month()).ok()?;
                return finish_date_with_optional_time(date, &words[1..], 1, tz);
            }
            _ => {}
        }
    }

    // C. `tod`/`today`, `tom`/`tmr`/`tomorrow`
    match w0.as_str() {
        "tod" | "today" => {
            return finish_date_with_optional_time(today, &words[1..], 1, tz);
        }
        "tom" | "tmr" | "tomorrow" => {
            let date = today.checked_add(1.day()).ok()?;
            return finish_date_with_optional_time(date, &words[1..], 1, tz);
        }
        _ => {}
    }

    // D. `next <weekday>` (2 words)
    if w0 == "next"
        && words.len() >= 2
        && let Some(wd) = parse_weekday(&words[1].to_ascii_lowercase())
    {
        let date = next_weekday_strictly_after(today, wd)?;
        return finish_date_with_optional_time(date, &words[2..], 2, tz);
    }

    // E. Bare weekday (`mon`–`sun`, `monday`–`sunday`)
    if let Some(wd) = parse_weekday(&w0) {
        let date = next_weekday_strictly_after(today, wd)?;
        return finish_date_with_optional_time(date, &words[1..], 1, tz);
    }

    // F. ISO date `YYYY-MM-DD`
    if let Some(date) = parse_iso_date(&w0) {
        return finish_date_with_optional_time(date, &words[1..], 1, tz);
    }

    // G. `<D> <month>` (e.g. `15 dec`) or `<month> <D>` (e.g. `dec 15`)
    if words.len() >= 2 {
        if let (Some(day), Some(month)) = (parse_day_number(words[0]), parse_month(words[1]))
            && let Some(date) = resolve_month_day(today, month, day)
        {
            return finish_date_with_optional_time(date, &words[2..], 2, tz);
        }
        if let (Some(month), Some(day)) = (parse_month(words[0]), parse_day_number(words[1]))
            && let Some(date) = resolve_month_day(today, month, day)
        {
            return finish_date_with_optional_time(date, &words[2..], 2, tz);
        }
    }

    None
}

fn finish_date_with_optional_time(
    date: Date,
    trailing: &[&str],
    base_consumed: usize,
    tz: &TimeZone,
) -> Option<(ParsedDateTime, usize)> {
    if let Some(&first) = trailing.first() {
        if let Some(time) = parse_clock_time(first) {
            let zoned = make_zoned(date, time, tz)?;
            return Some((
                ParsedDateTime {
                    zoned,
                    has_time: true,
                },
                base_consumed + 1,
            ));
        }
        if first.eq_ignore_ascii_case("at")
            && let Some(&second) = trailing.get(1)
            && let Some(time) = parse_clock_time(second)
        {
            let zoned = make_zoned(date, time, tz)?;
            return Some((
                ParsedDateTime {
                    zoned,
                    has_time: true,
                },
                base_consumed + 2,
            ));
        }
    }

    let zoned = make_zoned(date, Time::constant(0, 0, 0, 0), tz)?;
    Some((
        ParsedDateTime {
            zoned,
            has_time: false,
        },
        base_consumed,
    ))
}

#[derive(Debug, Clone, Copy)]
enum OffsetUnit {
    Minute,
    Hour,
    Day,
    Week,
}

fn parse_relative_unit(s: &str) -> Option<OffsetUnit> {
    match s {
        "m" | "min" | "mins" | "minute" | "minutes" => Some(OffsetUnit::Minute),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(OffsetUnit::Hour),
        "d" | "day" | "days" => Some(OffsetUnit::Day),
        "w" | "wk" | "wks" | "week" | "weeks" => Some(OffsetUnit::Week),
        _ => None,
    }
}

fn parse_compact_offset(s: &str) -> Option<(i64, OffsetUnit)> {
    if s.len() < 2 || !s.is_ascii() {
        return None;
    }
    let split = s.len() - 1;
    let (num_str, unit_str) = s.split_at(split);
    let n: i64 = num_str.parse().ok()?;
    if n <= 0 {
        return None;
    }
    let unit = match unit_str {
        "m" => OffsetUnit::Minute,
        "h" => OffsetUnit::Hour,
        "d" => OffsetUnit::Day,
        "w" => OffsetUnit::Week,
        _ => return None,
    };
    Some((n, unit))
}

fn apply_relative_offset(
    now: &ZonedDateTime,
    n: i64,
    unit: OffsetUnit,
    trailing: &[&str],
    base_consumed: usize,
) -> Option<(ParsedDateTime, usize)> {
    // Cap large offsets so jiff arithmetic cannot overflow on adversarial inputs.
    if n > 36_500 {
        return None;
    }
    match unit {
        OffsetUnit::Minute => {
            let zoned = now.checked_add(n.minutes()).ok()?;
            Some((
                ParsedDateTime {
                    zoned,
                    has_time: true,
                },
                base_consumed,
            ))
        }
        OffsetUnit::Hour => {
            let zoned = now.checked_add(n.hours()).ok()?;
            Some((
                ParsedDateTime {
                    zoned,
                    has_time: true,
                },
                base_consumed,
            ))
        }
        OffsetUnit::Day => {
            let date = now.date().checked_add(n.days()).ok()?;
            finish_date_with_optional_time(date, trailing, base_consumed, now.time_zone())
        }
        OffsetUnit::Week => {
            let days = n.checked_mul(7)?;
            let date = now.date().checked_add(days.days()).ok()?;
            finish_date_with_optional_time(date, trailing, base_consumed, now.time_zone())
        }
    }
}

/// Friday of current week, or next Friday if already Friday >= `eod_time` or weekend (§6.1).
fn compute_eow(now: &ZonedDateTime, eod_time: Time) -> Option<Date> {
    let today = now.date();
    let days_ahead: i64 = match today.weekday() {
        Weekday::Monday => 4,
        Weekday::Tuesday => 3,
        Weekday::Wednesday => 2,
        Weekday::Thursday => 1,
        Weekday::Friday => {
            if now.time() < eod_time {
                0
            } else {
                7
            }
        }
        Weekday::Saturday => 6,
        Weekday::Sunday => 5,
    };
    today.checked_add(days_ahead.days()).ok()
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    match s {
        "mon" | "monday" => Some(Weekday::Monday),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tuesday),
        "wed" | "wednesday" => Some(Weekday::Wednesday),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thursday),
        "fri" | "friday" => Some(Weekday::Friday),
        "sat" | "saturday" => Some(Weekday::Saturday),
        "sun" | "sunday" => Some(Weekday::Sunday),
        _ => None,
    }
}

fn next_weekday_strictly_after(from: Date, target: Weekday) -> Option<Date> {
    let from_num = i64::from(from.weekday().to_monday_zero_offset());
    let target_num = i64::from(target.to_monday_zero_offset());
    let mut delta = (target_num - from_num).rem_euclid(7);
    if delta == 0 {
        delta = 7;
    }
    from.checked_add(delta.days()).ok()
}

fn parse_iso_date(s: &str) -> Option<Date> {
    if s.len() != 10 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i16 = s[0..4].parse().ok()?;
    let month: i8 = s[5..7].parse().ok()?;
    let day: i8 = s[8..10].parse().ok()?;
    Date::new(year, month, day).ok()
}

fn parse_month(s: &str) -> Option<i8> {
    match s.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_day_number(s: &str) -> Option<i8> {
    let lower = s.to_ascii_lowercase();
    let digits = lower
        .strip_suffix("st")
        .or_else(|| lower.strip_suffix("nd"))
        .or_else(|| lower.strip_suffix("rd"))
        .or_else(|| lower.strip_suffix("th"))
        .unwrap_or(&lower);
    let d: i8 = digits.parse().ok()?;
    if (1..=31).contains(&d) { Some(d) } else { None }
}

fn resolve_month_day(today: Date, month: i8, day: i8) -> Option<Date> {
    let this_year = Date::new(today.year(), month, day).ok()?;
    if this_year < today {
        Date::new(today.year().checked_add(1)?, month, day).ok()
    } else {
        Some(this_year)
    }
}

fn is_bare_four_digit_year(w: &str) -> bool {
    w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit())
}

fn candidate_has_explicit_time(words: &[&str]) -> bool {
    words.iter().any(|w| {
        let lower = w.to_ascii_lowercase();
        parse_clock_time(&lower).is_some()
            || lower.contains(':')
            || lower.ends_with("am")
            || lower.ends_with("pm")
            || matches!(lower.as_str(), "noon" | "midnight")
    })
}
