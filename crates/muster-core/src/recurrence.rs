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
        recurrence_token_label(self.mode, &self.rrule)
    }
}

/// Format a recurrence rule as a quick-add style token (`every:<desc>` / `every!:<desc>`).
///
/// Strips any leading `"every "` from [`describe_rrule`] so `every weekday` renders as
/// `every:weekday` rather than `every:every weekday`. Shared by every surface that shows a
/// repeat label (quick-add chip, Detail, toasts, CLI).
#[must_use]
pub fn recurrence_token_label(mode: RecurrenceMode, rrule: &str) -> String {
    let desc = describe_rrule(rrule);
    let rest = desc.strip_prefix("every ").unwrap_or(&desc);
    format!("{}{rest}", mode.token_prefix())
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

/// Result of [`RRuleRecurrence::occurrences_between`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowOccurrences {
    /// Occurrence dates inside the window, ascending.
    pub dates: Vec<Date>,
    /// The rule produced no date for the `rrule` crate's whole loop limit (a valid rule that
    /// never matches), so the scan stopped there: a bounded but comparatively expensive scan.
    pub runaway: bool,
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

    /// Occurrences on or after `start` and on or before `end` (both inclusive), at most `max`,
    /// skipping `EXDATE`s.
    ///
    /// Unlike [`Self::occurrences_from`], the scan starts near `start`, not at the anchor: a
    /// rule without `COUNT` is re-anchored at the latest date on or before `start` that keeps
    /// the rule's periods aligned (a whole number of `INTERVAL` periods from the anchor; whole
    /// years for monthly and yearly rules, so the default day and month stay valid). The
    /// expansion is the same, and a series anchored decades before `start` costs only the
    /// window. A rule that produces no date for the `rrule` crate's whole loop limit (a valid
    /// rule that never matches, such as `BYMONTH=2;BYMONTHDAY=30`) stops there and is reported
    /// as [`WindowOccurrences::runaway`].
    pub fn occurrences_between(
        &self,
        start: Date,
        end: Date,
        max: usize,
    ) -> Result<WindowOccurrences, DomainError> {
        let mut out = WindowOccurrences::default();
        if max == 0 || end < start {
            return Ok(out);
        }
        let until = self.rule.split(';').find_map(|p| p.strip_prefix("UNTIL="));
        let has_count = self.rule.split(';').any(|p| p.starts_with("COUNT="));
        // A series that ended before the window needs no scan.
        if let Some(day) = until
            .and_then(|u| u.get(..8))
            .and_then(|u| Date::strptime("%Y%m%d", u).ok())
            && day < start
        {
            return Ok(out);
        }
        let set = self
            .reanchored(self.expansion_anchor(start))
            .build_set()?
            .limit();
        let mut produced = false;
        for (scanned, dt) in (&set).into_iter().enumerate() {
            produced = true;
            // Past year 9999 (unparseable) is past the window too.
            let Ok(date) = rrule_occurrence_to_date(&dt) else {
                break;
            };
            if date > end || scanned >= MAX_SCAN {
                break;
            }
            if date < start || self.exdates.binary_search(&date).is_ok() {
                continue;
            }
            out.dates.push(date);
            if out.dates.len() >= max {
                break;
            }
        }
        // A scan that produced nothing ran into the `rrule` loop limit (or year 9999), unless
        // an `UNTIL` inside the window ended a sparse rule first: the rule without `UNTIL`
        // then produces a date.
        out.runaway = !produced
            && (has_count || until.is_none() || {
                let open = Self {
                    rule: self
                        .rule
                        .split(';')
                        .filter(|p| !p.starts_with("UNTIL="))
                        .collect::<Vec<_>>()
                        .join(";"),
                    ..self.reanchored(self.expansion_anchor(start))
                }
                .build_set()?
                .limit();
                (&open).into_iter().next().is_none()
            });
        Ok(out)
    }

    /// Latest anchor on or before `start` that yields the same occurrences from there on.
    ///
    /// Rules with `COUNT` keep their anchor (the count runs from it). Daily and weekly rules
    /// move by whole `INTERVAL` periods (weeks keep their weekday and `WKST` alignment; a weekly
    /// anchor stays at least one whole period before `start`, so its partial first week does
    /// not reach the window); monthly
    /// and yearly rules move by whole years that are a multiple of `INTERVAL` periods, so the
    /// month and day the rule defaults to are unchanged (a 29 February anchor only lands on
    /// leap years).
    fn expansion_anchor(&self, start: Date) -> Date {
        if self.anchor >= start {
            return self.anchor;
        }
        let mut freq = "";
        let mut interval: i64 = 1;
        for part in self.rule.split(';') {
            match part.split_once('=') {
                Some(("COUNT", _)) => return self.anchor,
                Some(("FREQ", v)) => freq = v,
                Some(("INTERVAL", v)) => match v.parse::<i64>() {
                    Ok(n) if n > 0 => interval = n,
                    _ => return self.anchor,
                },
                _ => {}
            }
        }
        match freq {
            "DAILY" | "WEEKLY" => {
                let step = if freq == "WEEKLY" {
                    interval * 7
                } else {
                    interval
                };
                let Ok(span) = self.anchor.until(start) else {
                    return self.anchor;
                };
                let days = i64::from(span.get_days());
                // One whole period less for weekly rules: the `rrule` crate's first week starts
                // at `DTSTART` (a partial week), where `BYSETPOS` would pick another day, so
                // that partial week must fall before `start`.
                let back = if freq == "WEEKLY" { step } else { 0 };
                let shift = days - days % step - back;
                if shift <= 0 {
                    return self.anchor;
                }
                self.anchor
                    .checked_add(Span::new().days(shift))
                    .unwrap_or(self.anchor)
            }
            "MONTHLY" | "YEARLY" => {
                let step_years = if freq == "MONTHLY" {
                    // lcm(interval, 12) months, in years.
                    let (mut a, mut b) = (interval, 12_i64);
                    while b != 0 {
                        (a, b) = (b, a % b);
                    }
                    interval / a
                } else {
                    interval
                };
                let years = i64::from(start.year()) - i64::from(self.anchor.year());
                let mut k = years / step_years;
                // A few steps back at most: the same year past `start`, or 29 February on a
                // non-leap year (at most seven years in a row, around 2100).
                while k > 0 {
                    let year = i64::from(self.anchor.year()) + k * step_years;
                    if let Ok(year) = i16::try_from(year)
                        && let Ok(d) = Date::new(year, self.anchor.month(), self.anchor.day())
                        && d <= start
                    {
                        return d;
                    }
                    k -= 1;
                }
                self.anchor
            }
            _ => self.anchor,
        }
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
            evaluation_rule(&self.rule)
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

/// The form of a canonical rule that the `rrule` crate evaluates as RFC 5545 means it. The
/// crate gets `BYDAY` with ordinals wrong in two cases:
///
/// - Outside `MONTHLY` and `YEARLY` (and in `YEARLY` with `BYWEEKNO`), RFC 5545 forbids
///   ordinals, and the crate ignores the ordinal days (`WEEKLY;BYDAY=1MO` matches every day).
///   The ordinals are dropped: `1MO,TU` becomes `MO,TU`.
/// - In `MONTHLY` and `YEARLY`, a mix of ordinal and plain days (`1MO,TU`: the first Monday
///   and every Tuesday) matches nothing, because the crate requires both. Each plain day is
///   written as all of its ordinals in the period (`1TU..5TU` in a month, `1TU..53TU` in a
///   year), which the crate evaluates as one rule, so `BYSETPOS` and `COUNT` keep their
///   meaning.
///
/// Every other rule is returned unchanged.
fn evaluation_rule(rule: &str) -> String {
    let parts: Vec<&str> = rule.split(';').collect();
    let value = |key: &str| {
        parts
            .iter()
            .find_map(|p| p.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
    };
    let Some(byday) = value("BYDAY") else {
        return rule.to_owned();
    };
    let days: Vec<&str> = byday.split(',').filter(|d| !d.is_empty()).collect();
    fn weekday(d: &str) -> &str {
        d.trim_start_matches(|c: char| c == '+' || c == '-' || c.is_ascii_digit())
    }
    let ordinal = |d: &str| weekday(d).len() != d.len();
    if !days.iter().any(|d| ordinal(d)) {
        return rule.to_owned();
    }
    let freq = value("FREQ").unwrap_or("");
    let yearly_by_month = freq == "YEARLY" && value("BYMONTH").is_some();
    let rewritten: Vec<String> = match freq {
        "MONTHLY" | "YEARLY" if value("BYWEEKNO").is_none() => {
            if days.iter().all(|d| ordinal(d)) {
                return rule.to_owned();
            }
            let last = if freq == "MONTHLY" || yearly_by_month {
                5
            } else {
                53
            };
            days.iter()
                .flat_map(|d| {
                    if ordinal(d) {
                        vec![(*d).to_owned()]
                    } else {
                        (1..=last).map(|n| format!("{n}{d}")).collect()
                    }
                })
                .collect()
        }
        _ => {
            let mut plain: Vec<String> = Vec::new();
            for d in &days {
                let day = weekday(d).to_owned();
                if !plain.contains(&day) {
                    plain.push(day);
                }
            }
            plain
        }
    };
    parts
        .iter()
        .map(|p| {
            if p.starts_with("BYDAY=") {
                format!("BYDAY={}", rewritten.join(","))
            } else {
                (*p).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(";")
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
    // Describe a weekly or daily rule as the evaluator runs it (ordinals dropped,
    // `WEEKLY;BYDAY=1MO` is every Monday); the fallback still shows the rule as written.
    if rule.contains("FREQ=WEEKLY") || rule.contains("FREQ=DAILY") {
        let evaluated = evaluation_rule(&rule);
        let described = describe_canonical(&evaluated);
        if described != evaluated {
            return described;
        }
    }
    describe_canonical(&rule)
}

/// [`describe_rrule`] for a rule that is already canonical; returns `rule` itself when the
/// pattern is outside the §6.1 vocabulary.
fn describe_canonical(rule: &str) -> String {
    let rule = rule.to_owned();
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
        ("MONTHLY", Some(days), None) => {
            // `1MO` → "the 1st Mon"; a plain day in a mix (`1MO,TU`) → "every Tue".
            let mut labels = Vec::new();
            let mut any_ordinal = false;
            for pos in days.split(',') {
                if pos.len() < 2 {
                    return rule;
                }
                let (ord, day) = pos.split_at(pos.len() - 2);
                let ord_label = match ord {
                    "" => {
                        labels.push(format!("every {}", weekday_name(day)));
                        continue;
                    }
                    "1" | "+1" => "1st",
                    "2" | "+2" => "2nd",
                    "3" | "+3" => "3rd",
                    "4" | "+4" => "4th",
                    "5" | "+5" => "5th",
                    "-1" => "last",
                    _ => return rule,
                };
                any_ordinal = true;
                labels.push(format!("the {ord_label} {}", weekday_name(day)));
            }
            if !any_ordinal {
                return rule;
            }
            let _ = write!(out, " on {}", labels.join(" and "));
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
    #[test]
    fn recurrence_token_label_strips_every_prefix() {
        use super::{RecurrenceMode, recurrence_token_label};
        let weekday = "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR";
        assert_eq!(
            recurrence_token_label(RecurrenceMode::Fixed, weekday),
            "every:weekday"
        );
        assert_eq!(
            recurrence_token_label(RecurrenceMode::AfterCompletion, "FREQ=WEEKLY;INTERVAL=2"),
            "every!:2 weeks"
        );
        assert_eq!(
            recurrence_token_label(RecurrenceMode::Fixed, "FREQ=DAILY"),
            "every:daily"
        );
    }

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

    /// Expanding a window from a re-anchored start gives exactly the dates a scan from
    /// the original anchor gives, for every frequency and interval.
    #[test]
    fn p77_window_expansion_matches_a_scan_from_the_anchor() {
        let rules = [
            "FREQ=DAILY",
            "FREQ=DAILY;INTERVAL=3",
            "FREQ=WEEKLY;BYDAY=MO,WE,FR",
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,TH;WKST=SU",
            "FREQ=WEEKLY;INTERVAL=3",
            "FREQ=MONTHLY",
            "FREQ=MONTHLY;INTERVAL=5",
            "FREQ=MONTHLY;BYDAY=-1FR",
            "FREQ=MONTHLY;INTERVAL=2;BYMONTHDAY=31",
            "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1",
            "FREQ=YEARLY",
            "FREQ=YEARLY;INTERVAL=3;BYMONTH=3;BYDAY=2SU",
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=MO",
            "FREQ=DAILY;COUNT=9000",
            "FREQ=WEEKLY;UNTIL=20270115T235959Z",
            // `BYSETPOS` in a weekly rule, from a mid-week anchor.
            "FREQ=WEEKLY;BYDAY=MO,WE,FR;BYSETPOS=2",
            "FREQ=WEEKLY;BYDAY=MO,WE,FR;BYSETPOS=1",
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE,FR;BYSETPOS=-1;WKST=SU",
            // Mixed ordinal and plain `BYDAY`.
            "FREQ=MONTHLY;BYDAY=1MO,TU",
            "FREQ=YEARLY;BYMONTH=1;BYDAY=1MO,FR",
            "FREQ=WEEKLY;BYDAY=1MO,TU",
        ];
        let anchors = [
            Date::constant(1999, 3, 31),
            Date::constant(2014, 3, 12),
            Date::constant(2014, 3, 14),
            Date::constant(2000, 2, 29),
            Date::constant(2011, 1, 31),
            Date::constant(2024, 2, 29),
            Date::constant(2026, 11, 3),
        ];
        let (start, end) = (Date::constant(2026, 11, 19), Date::constant(2027, 6, 18));
        for rule in rules {
            for anchor in anchors {
                let r = rec(rule, anchor);
                let mut want: Vec<Date> = r
                    .occurrences_from(start, 401)
                    .unwrap()
                    .into_iter()
                    .filter(|d| *d <= end)
                    .collect();
                want.truncate(400);
                let got = r.occurrences_between(start, end, 400).unwrap();
                assert!(!got.runaway, "{rule} @ {anchor}");
                assert_eq!(got.dates, want, "{rule} @ {anchor}");
            }
        }
    }

    /// A daily series anchored past the old scan limit still expands, and the scan from
    /// the anchor (kept for `COUNT` rules) is never needed for open-ended ones.
    #[test]
    fn p77_series_anchored_centuries_ago_expand_in_the_window() {
        let r = rec("FREQ=DAILY", Date::constant(1850, 1, 1));
        let (start, end) = (Date::constant(2026, 12, 1), Date::constant(2026, 12, 10));
        assert!(r.occurrences_from(start, 10).unwrap().is_empty(), "base");
        let got = r.occurrences_between(start, end, 100).unwrap();
        assert_eq!(got.dates.len(), 10);
        assert_eq!(got.dates[0], start);
    }

    /// A valid rule that never matches stops at the `rrule` loop limit and says so; a
    /// rule that simply has no date in the window does not.
    #[test]
    fn p77_a_never_matching_rule_is_reported_as_runaway() {
        let (start, end) = (Date::constant(2026, 12, 1), Date::constant(2027, 6, 1));
        let never = rec(
            "FREQ=MONTHLY;BYMONTHDAY=31;BYMONTH=2,4,6,9,11",
            Date::constant(2026, 12, 31),
        );
        let got = never.occurrences_between(start, end, 100).unwrap();
        assert!(got.runaway && got.dates.is_empty());
        let outside = rec("FREQ=YEARLY;BYMONTH=9", Date::constant(2020, 9, 1));
        let got = outside.occurrences_between(start, end, 100).unwrap();
        assert!(!got.runaway && got.dates.is_empty());
        let sparse = rec(
            "FREQ=YEARLY;BYMONTH=9;UNTIL=20270301",
            Date::constant(2020, 9, 1),
        );
        let got = sparse.occurrences_between(start, end, 100).unwrap();
        assert!(!got.runaway && got.dates.is_empty());
        let never_until = rec(
            "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30;UNTIL=20991231",
            Date::constant(2020, 1, 1),
        );
        let got = never_until.occurrences_between(start, end, 100).unwrap();
        assert!(got.runaway && got.dates.is_empty());
        let ended = rec("FREQ=DAILY;COUNT=3", Date::constant(2001, 1, 1));
        let got = ended.occurrences_between(start, end, 100).unwrap();
        assert!(!got.runaway && got.dates.is_empty());
        let capped = rec("FREQ=DAILY", Date::constant(2026, 1, 1));
        let got = capped.occurrences_between(start, end, 5).unwrap();
        assert!(!got.runaway);
        assert_eq!(got.dates.len(), 5);
    }

    /// A weekly `BYSETPOS` rule picks the same day of each week in the window as a scan
    /// from its anchor; the re-anchored partial first week stays before the window.
    #[test]
    fn r2_2_weekly_bysetpos_has_no_wrong_day_at_the_window_start() {
        // The 2nd of Mon/Wed/Fri is the Wednesday, from Wed 12 March 2014.
        let r = rec(
            "FREQ=WEEKLY;BYDAY=MO,WE,FR;BYSETPOS=2",
            Date::constant(2014, 3, 12),
        );
        let (start, end) = (Date::constant(2026, 11, 19), Date::constant(2026, 12, 10));
        let got = r.occurrences_between(start, end, 100).unwrap();
        assert_eq!(
            got.dates,
            [
                Date::constant(2026, 11, 25),
                Date::constant(2026, 12, 2),
                Date::constant(2026, 12, 9),
            ]
        );
        assert!(!got.runaway);
    }

    /// `BYDAY` that mixes ordinal and plain days is evaluated as RFC 5545 means it, so
    /// it is never a runaway scan; ordinals outside monthly and yearly rules are
    /// dropped.
    #[test]
    fn r2_1_mixed_ordinal_and_plain_byday_expands() {
        let (start, end) = (Date::constant(2026, 12, 1), Date::constant(2027, 1, 31));
        let dates = |rule: &str, anchor: Date| {
            let got = rec(rule, anchor)
                .occurrences_between(start, end, 100)
                .unwrap();
            assert!(!got.runaway, "{rule}");
            got.dates
        };
        let d = |m: i8, day: i8| Date::constant(if m == 12 { 2026 } else { 2027 }, m, day);
        // First Monday and every Tuesday of each month.
        assert_eq!(
            dates("FREQ=MONTHLY;BYDAY=1MO,TU", Date::constant(2015, 6, 1)),
            [
                d(12, 1),
                d(12, 7),
                d(12, 8),
                d(12, 15),
                d(12, 22),
                d(12, 29),
                d(1, 4),
                d(1, 5),
                d(1, 12),
                d(1, 19),
                d(1, 26),
            ]
        );
        // The first Monday and every Friday of January.
        assert_eq!(
            dates(
                "FREQ=YEARLY;BYMONTH=1;BYDAY=1MO,FR",
                Date::constant(2010, 1, 1)
            ),
            [d(1, 1), d(1, 4), d(1, 8), d(1, 15), d(1, 22), d(1, 29)]
        );
        // `BYSETPOS` and `COUNT` apply to the union: the last of them each month.
        assert_eq!(
            dates(
                "FREQ=MONTHLY;BYDAY=1MO,FR;BYSETPOS=-1;COUNT=200",
                Date::constant(2015, 1, 1)
            ),
            [d(12, 25), d(1, 29)]
        );
        // Weekly: the ordinal is dropped (RFC 5545 allows ordinals only in monthly and
        // yearly rules).
        let weekly = dates("FREQ=WEEKLY;BYDAY=1MO,TU", Date::constant(2026, 11, 30));
        assert_eq!(&weekly[..4], [d(12, 1), d(12, 7), d(12, 8), d(12, 14)]);
        assert_eq!(
            dates("FREQ=WEEKLY;BYDAY=1MO", Date::constant(2026, 11, 30))[..2],
            [d(12, 7), d(12, 14)]
        );
        assert_eq!(
            evaluation_rule("FREQ=MONTHLY;BYDAY=-1FR"),
            "FREQ=MONTHLY;BYDAY=-1FR"
        );
        assert_eq!(
            evaluation_rule("FREQ=WEEKLY;BYDAY=MO,WE"),
            "FREQ=WEEKLY;BYDAY=MO,WE"
        );
        assert_eq!(
            evaluation_rule("FREQ=WEEKLY;BYDAY=1MO,-1MO,TU;WKST=SU"),
            "FREQ=WEEKLY;BYDAY=MO,TU;WKST=SU"
        );
        assert_eq!(
            evaluation_rule("FREQ=MONTHLY;BYDAY=1MO,TU;COUNT=5"),
            "FREQ=MONTHLY;BYDAY=1MO,1TU,2TU,3TU,4TU,5TU;COUNT=5"
        );
        assert!(evaluation_rule("FREQ=YEARLY;BYDAY=1MO,TU").ends_with(",52TU,53TU"));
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

    /// Rules the evaluator normalises (ordinals in weekly rules, mixed ordinal and plain days
    /// in monthly rules) are described as they repeat, not printed raw.
    #[test]
    fn p125_describe_uses_the_normalised_rule() {
        assert_eq!(describe_rrule("FREQ=WEEKLY;BYDAY=1MO"), "weekly on Mon");
        assert_eq!(
            describe_rrule("FREQ=WEEKLY;INTERVAL=2;BYDAY=1MO,-1FR"),
            "every 2 weeks on Mon,Fri"
        );
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYDAY=1MO,TU"),
            "monthly on the 1st Mon and every Tue"
        );
        assert_eq!(
            describe_rrule("FREQ=MONTHLY;BYDAY=1MO,-1FR"),
            "monthly on the 1st Mon and the last Fri"
        );
        // Each description matches what the evaluator produces.
        let weekly = RRuleRecurrence::new(
            "FREQ=WEEKLY;BYDAY=1MO",
            RecurrenceMode::Fixed,
            jiff::civil::date(2026, 12, 1),
            Vec::new(),
        )
        .unwrap();
        let dates = weekly
            .preview(jiff::civil::date(2026, 12, 1), 3, &TimeZone::UTC)
            .unwrap();
        assert!(
            dates
                .iter()
                .all(|d| d.weekday() == jiff::civil::Weekday::Monday),
            "{dates:?}"
        );
    }
}
