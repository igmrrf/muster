//! Recurrence domain types, the `jiff`-only [`Recurrence`] trait boundary, and the
//! `rrule`-backed [`RRuleRecurrence`] adapter (§6.7, ADR-0003, ADR-0006).
//!
//! The `rrule` crate only speaks `chrono`. Every conversion between `rrule`/`chrono` and
//! `jiff` happens inside this module's private helpers (the boundary is an ISO-8601 calendar
//! date string), so no `chrono` type ever appears in Muster's public domain model and the
//! adapter can later be swapped for a native `jiff` implementation without touching callers.
//!
//! ## Date-level evaluation and DST
//!
//! Muster recurrences produce *civil dates* (the do-on / due date of the next instance),
//! never instants. RRULEs are therefore evaluated in a floating calendar (`DTSTART` at
//! `12:00` UTC on the anchor date): civil dates do not depend on UTC offsets, so a DST
//! transition can never shift an occurrence onto the wrong day. Wall-clock times (for
//! example a `due:fri 5pm` deadline) are re-attached per occurrence by [`project_instance`],
//! which resolves the local time in the user's IANA zone via `jiff` (a time inside a
//! spring-forward gap resolves forward; an ambiguous fall-back time resolves to the earlier
//! offset, matching RFC 5545 §3.3.5).

use std::fmt::Write as _;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::SeriesId;
use crate::task::Task;

/// Number of upcoming dates shown when setting or inspecting a recurrence (§6.7).
pub const PREVIEW_COUNT: usize = 5;

/// Upper bound on occurrences scanned while searching for a match (guards pathological rules
/// such as a daily series anchored decades ago or EXDATE-saturated rules).
const MAX_SCAN: usize = 50_000;

/// Scheduling anchor semantics for a recurring task series (§6.7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecurrenceMode {
    /// Next occurrence follows the RRULE calendar schedule regardless of when the instance was completed.
    #[default]
    Fixed,
    /// Next occurrence is computed relative to the completion date of the previous instance.
    AfterCompletion,
}

impl RecurrenceMode {
    /// Stable SQL/serialization label (`fixed` / `after_completion`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::AfterCompletion => "after_completion",
        }
    }

    /// Quick-add token prefix for this mode (`every:` / `every!:`).
    #[must_use]
    pub const fn token_prefix(self) -> &'static str {
        match self {
            Self::Fixed => "every:",
            Self::AfterCompletion => "every!:",
        }
    }
}

/// Hidden series template linked by `Task::series_id` (§5.2, §6.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurrenceSeries {
    pub id: SeriesId,
    /// RFC 5545 RRULE string (e.g. `"FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"`).
    pub rrule: String,
    /// Whether occurrences follow the fixed schedule or completion date.
    pub mode: RecurrenceMode,
    /// Anchor start date for evaluating the series.
    pub anchor: Date,
    /// Excluded exception dates (`EXDATE`) skipped when materializing instances.
    pub exdates: Vec<Date>,
    /// Whether the series is still active.
    pub active: bool,
    /// Scheduled occurrence date represented by the currently materialised open instance.
    #[serde(default)]
    pub current_occurrence: Option<Date>,
    /// Series this one was split from via "this and following" (lineage only).
    #[serde(default)]
    pub split_from: Option<SeriesId>,
}

impl RecurrenceSeries {
    /// Construct a new active recurrence series with a non-empty RRULE string.
    pub fn new(
        rrule: impl Into<String>,
        mode: RecurrenceMode,
        anchor: Date,
    ) -> Result<Self, DomainError> {
        let rrule = rrule.into();
        if rrule.trim().is_empty() {
            return Err(DomainError::InvalidRecurrence {
                reason: "RRULE string must not be empty".to_owned(),
            });
        }
        Ok(Self {
            id: SeriesId::new(),
            rrule,
            mode,
            anchor,
            exdates: Vec::new(),
            active: true,
            current_occurrence: None,
            split_from: None,
        })
    }

    /// Record an `EXDATE` exception for a skipped or deleted instance without ending the series.
    pub fn add_exception(&mut self, date: Date) {
        if !self.exdates.contains(&date) {
            self.exdates.push(date);
            self.exdates.sort();
        }
    }

    /// Build the `rrule`-backed evaluator for this series.
    pub fn evaluator(&self) -> Result<RRuleRecurrence, DomainError> {
        RRuleRecurrence::new(&self.rrule, self.mode, self.anchor, self.exdates.clone())
    }

    /// Quick-add style label, e.g. `every:monthly on the last day`.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}{}",
            self.mode.token_prefix(),
            describe_rrule(&self.rrule)
        )
    }
}

/// Pure `jiff`-based boundary trait for evaluating recurrence schedules (ADR-0006).
pub trait Recurrence {
    /// Return the next occurrence strictly after `after` in `tz`, skipping any `EXDATE` exceptions.
    fn next_occurrence(&self, after: Date, tz: &TimeZone) -> Result<Option<Date>, DomainError>;

    /// Return up to `count` upcoming occurrences strictly after `after` in `tz`, skipping `EXDATE`s.
    fn preview(&self, after: Date, count: usize, tz: &TimeZone) -> Result<Vec<Date>, DomainError> {
        let mut results = Vec::with_capacity(count);
        let mut cursor = after;
        for _ in 0..count {
            match self.next_occurrence(cursor, tz)? {
                Some(next) => {
                    results.push(next);
                    cursor = next;
                }
                None => break,
            }
        }
        Ok(results)
    }

    /// Return the scheduling mode (`Fixed` or `AfterCompletion`).
    fn mode(&self) -> RecurrenceMode;

    /// Return excluded exception dates (`EXDATE`).
    fn exdates(&self) -> &[Date];
}

/// `rrule`-backed [`Recurrence`] implementation evaluating date-level RFC 5545 RRULEs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RRuleRecurrence {
    rule: String,
    mode: RecurrenceMode,
    anchor: Date,
    exdates: Vec<Date>,
}

impl RRuleRecurrence {
    /// Validate `rrule` (with or without an `RRULE:` prefix) and build an evaluator anchored at
    /// `anchor` (`DTSTART`).
    ///
    /// Only date-level frequencies (`DAILY`, `WEEKLY`, `MONTHLY`, `YEARLY`) are accepted;
    /// sub-day parts (`BYHOUR`, `BYMINUTE`, `BYSECOND`) and embedded `DTSTART` lines are rejected.
    pub fn new(
        rrule: &str,
        mode: RecurrenceMode,
        anchor: Date,
        mut exdates: Vec<Date>,
    ) -> Result<Self, DomainError> {
        let rule = normalize_rrule(rrule)?;
        exdates.sort();
        exdates.dedup();
        let me = Self {
            rule,
            mode,
            anchor,
            exdates,
        };
        // Fail fast on rules the `rrule` crate rejects (e.g. `INTERVAL=abc`).
        me.build_set()?;
        Ok(me)
    }

    /// Canonical RRULE body (without `RRULE:` prefix).
    #[must_use]
    pub fn rule(&self) -> &str {
        &self.rule
    }

    /// Anchor (`DTSTART`) date.
    #[must_use]
    pub const fn anchor(&self) -> Date {
        self.anchor
    }

    /// Return a copy re-anchored at `anchor` (used for `after_completion` series).
    #[must_use]
    pub fn reanchored(&self, anchor: Date) -> Self {
        Self {
            anchor,
            ..self.clone()
        }
    }

    /// Return up to `count` occurrences on or after `start` (inclusive), skipping `EXDATE`s.
    pub fn occurrences_from(&self, start: Date, count: usize) -> Result<Vec<Date>, DomainError> {
        let mut out = Vec::with_capacity(count);
        if count == 0 {
            return Ok(out);
        }
        let set = self.build_set()?.limit();
        for (scanned, dt) in (&set).into_iter().enumerate() {
            if scanned >= MAX_SCAN {
                break;
            }
            let date = rrule_occurrence_to_date(&dt)?;
            if date < start || self.exdates.binary_search(&date).is_ok() {
                continue;
            }
            out.push(date);
            if out.len() >= count {
                break;
            }
        }
        Ok(out)
    }

    /// Return up to `count` occurrences strictly after `after`, skipping `EXDATE`s.
    pub fn occurrences_after(&self, after: Date, count: usize) -> Result<Vec<Date>, DomainError> {
        match after.tomorrow() {
            Ok(start) => self.occurrences_from(start, count),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// First occurrence on or after `date` (places a brand-new series' first instance).
    pub fn first_on_or_after(&self, date: Date) -> Result<Option<Date>, DomainError> {
        Ok(self.occurrences_from(date, 1)?.into_iter().next())
    }

    /// Next instance date after completing the instance scheduled for `current` on `completed_on`.
    ///
    /// - `Fixed`: the first RRULE occurrence strictly after both `current` and `completed_on`,
    ///   so completing an instance that is days overdue yields exactly one *future* instance
    ///   (missed dates are skipped, never piled up).
    /// - `AfterCompletion`: the rule is re-anchored at `completed_on`, returning its first
    ///   occurrence strictly after the completion date.
    pub fn next_after_completion(
        &self,
        current: Date,
        completed_on: Date,
    ) -> Result<Option<Date>, DomainError> {
        match self.mode {
            RecurrenceMode::Fixed => Ok(self
                .occurrences_after(current.max(completed_on), 1)?
                .into_iter()
                .next()),
            RecurrenceMode::AfterCompletion => Ok(self
                .reanchored(completed_on)
                .occurrences_after(completed_on, 1)?
                .into_iter()
                .next()),
        }
    }

    /// Next instance date after skipping/deleting the instance scheduled for `current` on `today`.
    ///
    /// - `Fixed`: the first occurrence strictly after `current` that is not before `today`
    ///   (skipping an overdue instance lands on today's or the next scheduled occurrence).
    /// - `AfterCompletion`: re-anchored at `max(current, today)`, first occurrence after it.
    pub fn next_after_skip(&self, current: Date, today: Date) -> Result<Option<Date>, DomainError> {
        match self.mode {
            RecurrenceMode::Fixed => {
                let start = current.tomorrow().map_or(today, |d| d.max(today));
                Ok(self.occurrences_from(start, 1)?.into_iter().next())
            }
            RecurrenceMode::AfterCompletion => {
                let anchor = current.max(today);
                Ok(self
                    .reanchored(anchor)
                    .occurrences_after(anchor, 1)?
                    .into_iter()
                    .next())
            }
        }
    }

    fn build_set(&self) -> Result<rrule::RRuleSet, DomainError> {
        let text = format!(
            "DTSTART:{:04}{:02}{:02}T120000Z\nRRULE:{}",
            self.anchor.year(),
            self.anchor.month(),
            self.anchor.day(),
            self.rule
        );
        text.parse::<rrule::RRuleSet>()
            .map_err(|err| DomainError::InvalidRecurrence {
                reason: format!("`{}`: {err}", self.rule),
            })
    }
}

impl Recurrence for RRuleRecurrence {
    fn next_occurrence(&self, after: Date, _tz: &TimeZone) -> Result<Option<Date>, DomainError> {
        Ok(self.occurrences_after(after, 1)?.into_iter().next())
    }

    fn preview(&self, after: Date, count: usize, _tz: &TimeZone) -> Result<Vec<Date>, DomainError> {
        self.occurrences_after(after, count)
    }

    fn mode(&self) -> RecurrenceMode {
        self.mode
    }

    fn exdates(&self) -> &[Date] {
        &self.exdates
    }
}

/// Convert an `rrule` occurrence (a `chrono` date-time) to a civil `jiff` [`Date`].
///
/// Generic over `Display` so no `chrono` type is named outside the `rrule` crate: the
/// boundary is the leading ISO-8601 `YYYY-MM-DD` of the occurrence's display form.
fn rrule_occurrence_to_date<T: std::fmt::Display>(dt: &T) -> Result<Date, DomainError> {
    let text = dt.to_string();
    text.get(..10)
        .and_then(|iso| iso.parse::<Date>().ok())
        .ok_or_else(|| DomainError::InvalidRecurrence {
            reason: format!("occurrence `{text}` is not a valid date"),
        })
}

/// Validate and canonicalize an RRULE body: strips an optional `RRULE:` prefix, uppercases
/// keys/values, rewrites date-only `UNTIL=YYYYMMDD` to an end-of-day UTC instant, and rejects
/// sub-day frequencies/parts.
pub fn normalize_rrule(raw: &str) -> Result<String, DomainError> {
    let invalid = |reason: String| DomainError::InvalidRecurrence { reason };
    let trimmed = raw.trim();
    let body = if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("RRULE:") {
        trimmed[6..].trim()
    } else {
        trimmed
    };
    if body.is_empty() {
        return Err(invalid("RRULE string must not be empty".to_owned()));
    }
    if body.contains('\n') || body.to_ascii_uppercase().contains("DTSTART") {
        return Err(invalid(
            "RRULE must be a single rule line without DTSTART".to_owned(),
        ));
    }
    let mut parts = Vec::new();
    let mut has_freq = false;
    for part in body.split(';').filter(|p| !p.trim().is_empty()) {
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| invalid(format!("malformed RRULE part `{part}`")))?;
        let key = key.trim().to_ascii_uppercase();
        let mut value = value.trim().to_ascii_uppercase();
        match key.as_str() {
            "FREQ" => {
                if !matches!(value.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY") {
                    return Err(invalid(format!(
                        "unsupported FREQ `{value}` (Muster recurrences are date-level)"
                    )));
                }
                has_freq = true;
            }
            "BYHOUR" | "BYMINUTE" | "BYSECOND" => {
                return Err(invalid(format!(
                    "`{key}` is not supported (Muster recurrences are date-level)"
                )));
            }
            "UNTIL" if value.len() == 8 && value.bytes().all(|b| b.is_ascii_digit()) => {
                value.push_str("T235959Z");
            }
            _ => {}
        }
        parts.push(format!("{key}={value}"));
    }
    if !has_freq {
        return Err(invalid("RRULE is missing FREQ".to_owned()));
    }
    Ok(parts.join(";"))
}

/// Human-readable summary of a v1 RRULE (`"monthly on the last day"`, `"every 2 weeks"`).
///
/// Falls back to the canonical rule text for patterns outside the §6.1 vocabulary.
#[must_use]
pub fn describe_rrule(rrule: &str) -> String {
    let Ok(rule) = normalize_rrule(rrule) else {
        return rrule.to_owned();
    };
    let mut freq = "";
    let mut interval: u32 = 1;
    let mut byday: Option<&str> = None;
    let mut bymonthday: Option<&str> = None;
    for part in rule.split(';') {
        match part.split_once('=') {
            Some(("FREQ", v)) => freq = v,
            Some(("INTERVAL", v)) => interval = v.parse().unwrap_or(1),
            Some(("BYDAY", v)) => byday = Some(v),
            Some(("BYMONTHDAY", v)) => bymonthday = Some(v),
            _ => return rule.clone(),
        }
    }
    let unit = match freq {
        "DAILY" => "day",
        "WEEKLY" => "week",
        "MONTHLY" => "month",
        _ => "year",
    };
    let mut out = if interval > 1 {
        format!("every {interval} {unit}s")
    } else {
        match freq {
            "DAILY" => "daily",
            "WEEKLY" => "weekly",
            "MONTHLY" => "monthly",
            _ => "yearly",
        }
        .to_owned()
    };
    match (freq, byday, bymonthday) {
        ("WEEKLY", Some("MO,TU,WE,TH,FR"), None) if interval == 1 => {
            out = "every weekday".to_owned();
        }
        ("WEEKLY", Some(days), None) => {
            let names: Vec<&str> = days.split(',').map(weekday_name).collect();
            let _ = write!(out, " on {}", names.join(","));
        }
        ("MONTHLY", None, Some("-1")) => out.push_str(" on the last day"),
        ("MONTHLY", None, Some(d)) => {
            let _ = write!(out, " on day {d}");
        }
        ("MONTHLY", Some(pos), None) if pos.len() >= 3 => {
            let (ord, day) = pos.split_at(pos.len() - 2);
            let ord_label = match ord {
                "1" | "+1" => "1st",
                "2" | "+2" => "2nd",
                "3" | "+3" => "3rd",
                "4" | "+4" => "4th",
                "5" | "+5" => "5th",
                "-1" => "last",
                _ => return rule,
            };
            let _ = write!(out, " on the {ord_label} {}", weekday_name(day));
        }
        (_, None, None) => {}
        _ => return rule,
    }
    out
}

fn weekday_name(code: &str) -> &str {
    match code {
        "MO" => "Mon",
        "TU" => "Tue",
        "WE" => "Wed",
        "TH" => "Thu",
        "FR" => "Fri",
        "SA" => "Sat",
        "SU" => "Sun",
        other => other,
    }
}

/// Date/time fields of a materialised instance projected from a template onto an occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceDates {
    pub due_at: Option<Timestamp>,
    pub scheduled_for: Option<Date>,
    pub start_at: Option<Timestamp>,
    pub end_at: Option<Timestamp>,
}

/// Project a template task's dates from `template_occurrence` onto `occurrence` in `tz`.
///
/// Calendar dates shift by the whole-day distance between the two occurrences while
/// wall-clock times are preserved in `tz` (a `09:00` deadline stays `09:00` local across DST
/// changes; a local time inside a spring-forward gap resolves forward).
pub fn project_instance(
    template: &Task,
    template_occurrence: Date,
    occurrence: Date,
    tz: &TimeZone,
) -> Result<InstanceDates, DomainError> {
    let invalid = |err: jiff::Error| DomainError::InvalidRecurrence {
        reason: err.to_string(),
    };
    let delta_days = template_occurrence
        .until(occurrence)
        .map_err(invalid)?
        .get_days();
    let shift_date = |d: Date| d.checked_add(Span::new().days(delta_days)).map_err(invalid);
    let shift_ts = |ts: Timestamp| -> Result<Timestamp, DomainError> {
        let local = ts.to_zoned_datetime(tz.clone()).datetime();
        local_timestamp(shift_date(local.date())?, local.time(), tz)
    };
    Ok(InstanceDates {
        due_at: template.due_at.map(shift_ts).transpose()?,
        scheduled_for: template.scheduled_for.map(shift_date).transpose()?,
        start_at: template.start_at.map(shift_ts).transpose()?,
        end_at: template.end_at.map(shift_ts).transpose()?,
    })
}

/// The civil date an instance represents: its `scheduled_for`, else its local due date.
#[must_use]
pub fn instance_date(task: &Task, tz: &TimeZone) -> Option<Date> {
    task.scheduled_for.or_else(|| {
        task.due_at
            .map(|ts| ts.to_zoned_datetime(tz.clone()).date())
    })
}

/// Resolve a local wall-clock time on `date` in `tz` to an instant (DST-safe, gap-forward).
pub fn local_timestamp(date: Date, time: Time, tz: &TimeZone) -> Result<Timestamp, DomainError> {
    tz.to_ambiguous_zoned_datetime(DateTime::from_parts(date, time))
        .compatible()
        .map(|z| z.timestamp())
        .map_err(|err| DomainError::InvalidRecurrence {
            reason: err.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use jiff::ToSpan;

    use super::*;

    struct DailyMock {
        mode: RecurrenceMode,
        exdates: Vec<Date>,
    }

    impl Recurrence for DailyMock {
        fn next_occurrence(
            &self,
            after: Date,
            _tz: &TimeZone,
        ) -> Result<Option<Date>, DomainError> {
            let mut candidate =
                after
                    .checked_add(1.day())
                    .map_err(|e| DomainError::InvalidRecurrence {
                        reason: e.to_string(),
                    })?;
            while self.exdates.contains(&candidate) {
                candidate =
                    candidate
                        .checked_add(1.day())
                        .map_err(|e| DomainError::InvalidRecurrence {
                            reason: e.to_string(),
                        })?;
            }
            Ok(Some(candidate))
        }

        fn mode(&self) -> RecurrenceMode {
            self.mode
        }

        fn exdates(&self) -> &[Date] {
            &self.exdates
        }
    }

    #[test]
    fn recurrence_trait_previews_dates_and_skips_exdates() {
        let skip = Date::constant(2026, 3, 3);
        let mock = DailyMock {
            mode: RecurrenceMode::Fixed,
            exdates: vec![skip],
        };
        let tz = TimeZone::UTC;
        let start = Date::constant(2026, 3, 1);
        let preview = mock.preview(start, 3, &tz).unwrap();
        assert_eq!(
            preview,
            vec![
                Date::constant(2026, 3, 2),
                Date::constant(2026, 3, 4),
                Date::constant(2026, 3, 5),
            ]
        );
        assert_eq!(mock.mode(), RecurrenceMode::Fixed);
        assert_eq!(mock.exdates(), &[skip]);
    }

    #[test]
    fn series_rejects_empty_rrule_and_dedups_exdates() {
        assert!(
            RecurrenceSeries::new("   ", RecurrenceMode::Fixed, Date::constant(2026, 1, 1))
                .is_err()
        );
        let mut s = RecurrenceSeries::new(
            "FREQ=DAILY",
            RecurrenceMode::AfterCompletion,
            Date::constant(2026, 1, 1),
        )
        .unwrap();
        let d1 = Date::constant(2026, 1, 5);
        let d2 = Date::constant(2026, 1, 3);
        s.add_exception(d1);
        s.add_exception(d2);
        s.add_exception(d1);
        assert_eq!(s.exdates, vec![d2, d1]);
    }

    fn rec(rule: &str, anchor: Date) -> RRuleRecurrence {
        RRuleRecurrence::new(rule, RecurrenceMode::Fixed, anchor, Vec::new()).unwrap()
    }

    #[test]
    fn normalize_rejects_sub_day_and_accepts_prefix_and_date_until() {
        assert_eq!(
            normalize_rrule("RRULE:freq=weekly;byday=mo").unwrap(),
            "FREQ=WEEKLY;BYDAY=MO"
        );
        assert_eq!(
            normalize_rrule("FREQ=DAILY;UNTIL=20270101").unwrap(),
            "FREQ=DAILY;UNTIL=20270101T235959Z"
        );
        assert!(normalize_rrule("FREQ=HOURLY").is_err());
        assert!(normalize_rrule("FREQ=DAILY;BYHOUR=9").is_err());
        assert!(normalize_rrule("BYDAY=MO").is_err());
        assert!(normalize_rrule("DTSTART:20260101T000000Z\nRRULE:FREQ=DAILY").is_err());
        assert!(normalize_rrule("FREQ").is_err());
        assert!(
            RRuleRecurrence::new(
                "FREQ=DAILY;INTERVAL=abc",
                RecurrenceMode::Fixed,
                Date::constant(2026, 1, 1),
                vec![]
            )
            .is_err()
        );
    }

    #[test]
    fn until_bounds_the_series() {
        let r = rec("FREQ=DAILY;UNTIL=20260103", Date::constant(2026, 1, 1));
        assert_eq!(
            r.occurrences_from(Date::constant(2026, 1, 1), 10).unwrap(),
            vec![
                Date::constant(2026, 1, 1),
                Date::constant(2026, 1, 2),
                Date::constant(2026, 1, 3)
            ]
        );
    }

    #[test]
    fn month_on_last_handles_short_months_and_leap_years() {
        let r = rec("FREQ=MONTHLY;BYMONTHDAY=-1", Date::constant(2027, 12, 1));
        assert_eq!(
            r.occurrences_from(Date::constant(2027, 12, 1), 5).unwrap(),
            vec![
                Date::constant(2027, 12, 31),
                Date::constant(2028, 1, 31),
                Date::constant(2028, 2, 29),
                Date::constant(2028, 3, 31),
                Date::constant(2028, 4, 30),
            ]
        );
    }

    #[test]
    fn month_on_first_monday() {
        let r = rec("FREQ=MONTHLY;BYDAY=1MO", Date::constant(2026, 1, 1));
        assert_eq!(
            r.occurrences_from(Date::constant(2026, 1, 1), 5).unwrap(),
            vec![
                Date::constant(2026, 1, 5),
                Date::constant(2026, 2, 2),
                Date::constant(2026, 3, 2),
                Date::constant(2026, 4, 6),
                Date::constant(2026, 5, 4),
            ]
        );
    }

    #[test]
    fn month_on_31_skips_short_months_per_rfc5545() {
        let r = rec("FREQ=MONTHLY;BYMONTHDAY=31", Date::constant(2026, 1, 1));
        assert_eq!(
            r.occurrences_from(Date::constant(2026, 1, 1), 3).unwrap(),
            vec![
                Date::constant(2026, 1, 31),
                Date::constant(2026, 3, 31),
                Date::constant(2026, 5, 31),
            ]
        );
    }

    #[test]
    fn dst_transitions_do_not_shift_dates_new_york() {
        // 2026-03-08 (spring forward) and 2026-11-01 (fall back) in America/New_York.
        let tz = TimeZone::get("America/New_York").unwrap();
        let daily = rec("FREQ=DAILY", Date::constant(2026, 3, 6));
        assert_eq!(
            daily.preview(Date::constant(2026, 3, 6), 5, &tz).unwrap(),
            vec![
                Date::constant(2026, 3, 7),
                Date::constant(2026, 3, 8),
                Date::constant(2026, 3, 9),
                Date::constant(2026, 3, 10),
                Date::constant(2026, 3, 11),
            ]
        );
        let weekly_sun = rec("FREQ=WEEKLY;BYDAY=SU", Date::constant(2026, 10, 20));
        assert_eq!(
            weekly_sun
                .occurrences_from(Date::constant(2026, 10, 20), 3)
                .unwrap(),
            vec![
                Date::constant(2026, 10, 25),
                Date::constant(2026, 11, 1),
                Date::constant(2026, 11, 8),
            ]
        );
    }

    fn task_with_due(due: Timestamp) -> Task {
        let mut t = Task::new(
            crate::id::DisplayId::new(1).unwrap(),
            "Standup",
            crate::id::WorkspaceId::new(),
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        t.due_at = Some(due);
        t.due_has_time = true;
        t
    }

    #[test]
    fn project_instance_preserves_wall_clock_across_dst() {
        let tz = TimeZone::get("America/New_York").unwrap();
        let fri = Date::constant(2026, 3, 6);
        let due = local_timestamp(fri, Time::constant(9, 0, 0, 0), &tz).unwrap();
        let template = task_with_due(due);
        let mon = Date::constant(2026, 3, 9);
        let projected = project_instance(&template, fri, mon, &tz).unwrap();
        let z = projected.due_at.unwrap().to_zoned_datetime(tz.clone());
        assert_eq!(z.date(), mon);
        assert_eq!((z.hour(), z.minute()), (9, 0));
        // 9:00 EST is 14:00Z; 9:00 EDT is 13:00Z.
        assert_eq!(due.as_second() % 86_400, 14 * 3600);
        assert_eq!(projected.due_at.unwrap().as_second() % 86_400, 13 * 3600);

        // Fall back: 2026-11-01.
        let oct = Date::constant(2026, 10, 30);
        let due2 = local_timestamp(oct, Time::constant(9, 0, 0, 0), &tz).unwrap();
        let nov = Date::constant(2026, 11, 2);
        let p2 = project_instance(&task_with_due(due2), oct, nov, &tz).unwrap();
        let z2 = p2.due_at.unwrap().to_zoned_datetime(tz.clone());
        assert_eq!((z2.date(), z2.hour()), (nov, 9));
    }

    #[test]
    fn spring_forward_gap_resolves_forward() {
        let tz = TimeZone::get("America/New_York").unwrap();
        let ts =
            local_timestamp(Date::constant(2026, 3, 8), Time::constant(2, 30, 0, 0), &tz).unwrap();
        let z = ts.to_zoned_datetime(tz);
        assert_eq!((z.hour(), z.minute()), (3, 30));
    }

    #[test]
    fn fixed_completion_overdue_by_five_days_yields_one_future_date() {
        let r = rec("FREQ=DAILY", Date::constant(2026, 1, 1));
        let current = Date::constant(2026, 1, 10);
        let today = Date::constant(2026, 1, 15);
        assert_eq!(
            r.next_after_completion(current, today).unwrap(),
            Some(Date::constant(2026, 1, 16))
        );
        let weekly = rec("FREQ=WEEKLY;BYDAY=MO", Date::constant(2026, 1, 5));
        // Overdue Monday instance completed the following Saturday -> next Monday only.
        assert_eq!(
            weekly
                .next_after_completion(Date::constant(2026, 1, 5), Date::constant(2026, 1, 10))
                .unwrap(),
            Some(Date::constant(2026, 1, 12))
        );
    }

    #[test]
    fn after_completion_anchors_from_completion_date() {
        let r = RRuleRecurrence::new(
            "FREQ=DAILY;INTERVAL=3",
            RecurrenceMode::AfterCompletion,
            Date::constant(2026, 1, 1),
            vec![],
        )
        .unwrap();
        assert_eq!(
            r.next_after_completion(Date::constant(2026, 1, 1), Date::constant(2026, 1, 8))
                .unwrap(),
            Some(Date::constant(2026, 1, 11))
        );
    }

    #[test]
    fn skip_lands_on_today_or_later_and_honours_exdates() {
        let r = RRuleRecurrence::new(
            "FREQ=DAILY",
            RecurrenceMode::Fixed,
            Date::constant(2026, 1, 1),
            vec![Date::constant(2026, 1, 15)],
        )
        .unwrap();
        assert_eq!(
            r.next_after_skip(Date::constant(2026, 1, 10), Date::constant(2026, 1, 15))
                .unwrap(),
            Some(Date::constant(2026, 1, 16))
        );
        assert_eq!(
            r.next_after_skip(Date::constant(2026, 1, 20), Date::constant(2026, 1, 15))
                .unwrap(),
            Some(Date::constant(2026, 1, 21))
        );
    }

    #[test]
    fn describe_covers_v1_vocabulary() {
        assert_eq!(describe_rrule("FREQ=DAILY"), "daily");
        assert_eq!(
            describe_rrule("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"),
            "every weekday"
        );
        assert_eq!(describe_rrule("FREQ=WEEKLY;INTERVAL=2"), "every 2 weeks");
        assert_eq!(
            describe_rrule("FREQ=WEEKLY;BYDAY=MO,WE,FR"),
            "weekly on Mon,Wed,Fri"
        );
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYMONTHDAY=-1"),
            "monthly on the last day"
        );
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYMONTHDAY=1"),
            "monthly on day 1"
        );
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYDAY=1MO"),
            "monthly on the 1st Mon"
        );
        assert_eq!(describe_rrule("FREQ=DAILY;INTERVAL=3"), "every 3 days");
        assert_eq!(describe_rrule("FREQ=YEARLY"), "yearly");
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYSETPOS=-1;BYDAY=MO,TU,WE,TH,FR"),
            "FREQ=MONTHLY;BYSETPOS=-1;BYDAY=MO,TU,WE,TH,FR"
        );
    }
}
