//! Recurrence domain types and `jiff`-only `Recurrence` trait boundary (§6.7, ADR-0006).
//!
//! The `rrule` adapter (which converts internally between `jiff` and `chrono`) is isolated
//! behind [`Recurrence`] and implemented in Ticket 08, keeping `chrono` completely out of
//! Muster's public domain model.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::SeriesId;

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
        })
    }

    /// Record an `EXDATE` exception for a skipped or deleted instance without ending the series.
    pub fn add_exception(&mut self, date: Date) {
        if !self.exdates.contains(&date) {
            self.exdates.push(date);
            self.exdates.sort();
        }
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
}
