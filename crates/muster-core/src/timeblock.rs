//! Pure time-block helpers for the Today timeline and local Calendar views (§6.3, §6.6 `S`, §8.1).
//!
//! Everything here is zero-I/O: callers pass the [`TimeZone`] explicitly (the TUI uses the
//! configured/local zone, never UTC, for display), and all intervals are half-open
//! `[start, end)` [`Timestamp`] ranges so DST days (23 h / 25 h) are handled by jiff.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};

use crate::error::DomainError;
use crate::workspace::WorkHours;

/// Keyboard move / resize granularity for time blocks (`m` + `hjkl`, `+` / `-`).
pub const BLOCK_STEP_MIN: i64 = 15;

/// Smallest allowed time block length; resizing below this is rejected (`end <= start` guard).
pub const MIN_BLOCK_MIN: i64 = 15;

/// Default length of a block created with `a` at the cursor slot.
pub const DEFAULT_NEW_BLOCK_MIN: i64 = 30;

/// Start-time alignment grid for `S` (schedule at next free slot), matching the planner (§6.6).
pub const SLOT_ALIGN_MIN: i64 = 5;

/// Padding applied before and after `blocks_planner` events when searching free slots (§6.6).
pub const EVENT_BUFFER_MIN: i64 = 10;

/// A half-open `[start, end)` time interval with `start < end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Interval {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Interval {
    /// Construct a validated interval; rejects `end <= start`.
    pub fn new(start: Timestamp, end: Timestamp) -> Result<Self, DomainError> {
        if end <= start {
            return Err(DomainError::InvalidTimeBlock {
                reason: format!("end ({end}) must be after start ({start})"),
            });
        }
        Ok(Self { start, end })
    }

    /// Length in whole minutes.
    #[must_use]
    pub fn duration_min(&self) -> i64 {
        self.end.duration_since(self.start).as_mins()
    }

    /// Whether two half-open intervals overlap (touching endpoints do not overlap).
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// Intersection of two intervals, if non-empty.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start < end).then_some(Self { start, end })
    }
}

/// Add `mins` minutes to a timestamp, mapping overflow to a domain error.
pub fn add_minutes(ts: Timestamp, mins: i64) -> Result<Timestamp, DomainError> {
    ts.checked_add(SignedDuration::from_mins(mins))
        .map_err(|err| DomainError::InvalidTimeBlock {
            reason: err.to_string(),
        })
}

/// Move a block by `delta_min` minutes, keeping its length (`m` + `j`/`k`).
pub fn shift_block(block: Interval, delta_min: i64) -> Result<Interval, DomainError> {
    Interval::new(
        add_minutes(block.start, delta_min)?,
        add_minutes(block.end, delta_min)?,
    )
}

/// Move a block by whole local days, keeping its local wall-clock start time and length.
pub fn shift_block_days(
    block: Interval,
    days: i64,
    tz: &TimeZone,
) -> Result<Interval, DomainError> {
    let local = block.start.to_zoned_datetime(tz.clone());
    let date =
        local
            .date()
            .checked_add(days.days())
            .map_err(|err| DomainError::InvalidTimeBlock {
                reason: err.to_string(),
            })?;
    let start = local_ts(date, local.time(), tz)?;
    let len = block.duration_min();
    Interval::new(start, add_minutes(start, len)?)
}

/// Grow (`+`) or shrink (`-`) a block by moving its end; rejects results shorter than
/// [`MIN_BLOCK_MIN`] so `end <= start` can never be persisted.
pub fn resize_block(block: Interval, delta_min: i64) -> Result<Interval, DomainError> {
    let end = add_minutes(block.end, delta_min)?;
    if end.duration_since(block.start).as_mins() < MIN_BLOCK_MIN {
        return Err(DomainError::InvalidTimeBlock {
            reason: format!("blocks must be at least {MIN_BLOCK_MIN} minutes long"),
        });
    }
    Interval::new(block.start, end)
}

/// Resolve a local civil `date` + `time` in `tz` (DST gaps resolve forward, folds to the earlier).
pub fn local_ts(date: Date, time: Time, tz: &TimeZone) -> Result<Timestamp, DomainError> {
    tz.to_ambiguous_zoned_datetime(DateTime::from_parts(date, time))
        .compatible()
        .map(|z| z.timestamp())
        .map_err(|err| DomainError::InvalidTimeBlock {
            reason: err.to_string(),
        })
}

/// Local day bounds `[00:00, next 00:00)` in `tz` (23 h or 25 h on DST transition days).
pub fn day_bounds(date: Date, tz: &TimeZone) -> Result<Interval, DomainError> {
    let next = date
        .tomorrow()
        .map_err(|err| DomainError::InvalidTimeBlock {
            reason: err.to_string(),
        })?;
    Interval::new(
        local_ts(date, Time::midnight(), tz)?,
        local_ts(next, Time::midnight(), tz)?,
    )
}

/// Local calendar date of `ts` in `tz`.
#[must_use]
pub fn local_date(ts: Timestamp, tz: &TimeZone) -> Date {
    ts.to_zoned_datetime(tz.clone()).date()
}

/// Civil `[first, end)` dates covered by an all-day event spanning `[start, end)`.
///
/// All-day events have two stored shapes: local midnight (created in Muster, ticket 09) and
/// UTC midnight (provider date-only values: Google `start.date`, ICS `VALUE=DATE`). A start that
/// falls on local midnight in `tz` uses local dates; anything else is read as UTC dates, so a
/// provider holiday stays on its own civil day in every zone. The span is at least one day.
#[must_use]
pub fn all_day_dates(start: Timestamp, end: Timestamp, tz: &TimeZone) -> (Date, Date) {
    let local = start.to_zoned_datetime(tz.clone());
    let zone = if local.time() == Time::midnight() {
        tz
    } else {
        &TimeZone::UTC
    };
    let first = local_date(start, zone);
    let last = local_date(end, zone);
    (first, last.max(first.tomorrow().unwrap_or(last)))
}

/// Whether an all-day event spanning `[start, end)` covers civil `date` (see [`all_day_dates`]).
#[must_use]
pub fn all_day_covers(start: Timestamp, end: Timestamp, tz: &TimeZone, date: Date) -> bool {
    let (first, end) = all_day_dates(start, end, tz);
    first <= date && date < end
}

/// Minutes since local midnight of `ts` in `tz` (wall clock, `0..1440`).
#[must_use]
pub fn local_minute_of_day(ts: Timestamp, tz: &TimeZone) -> i64 {
    let t = ts.to_zoned_datetime(tz.clone()).time();
    i64::from(t.hour()) * 60 + i64::from(t.minute())
}

/// Round `ts` up to the next multiple of `step_min` minutes (UTC-aligned; exact multiples stay).
pub fn ceil_to_minutes(ts: Timestamp, step_min: i64) -> Result<Timestamp, DomainError> {
    let step = step_min.max(1) * 60;
    let secs = ts.as_second();
    let has_frac = ts.subsec_nanosecond() != 0;
    let rem = secs.rem_euclid(step);
    let rounded = if rem == 0 && !has_frac {
        secs
    } else {
        secs - rem + step
    };
    Timestamp::from_second(rounded).map_err(|err| DomainError::InvalidTimeBlock {
        reason: err.to_string(),
    })
}

/// Side-by-side placement for one interval within its overlap cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneSlot {
    /// Zero-based column inside the cluster.
    pub column: usize,
    /// Total columns used by the cluster this interval belongs to (`>= 1`).
    pub columns: usize,
}

/// Assign side-by-side columns to overlapping intervals (interval-graph colouring per cluster).
///
/// Guarantees: overlapping intervals never share a column, `column < columns`, and intervals in
/// different (non-overlapping) clusters each get the full width. Results are in input order.
#[must_use]
pub fn layout_overlap_columns(intervals: &[Interval]) -> Vec<LaneSlot> {
    let mut order: Vec<usize> = (0..intervals.len()).collect();
    order.sort_by(|&a, &b| {
        intervals[a]
            .start
            .cmp(&intervals[b].start)
            .then_with(|| intervals[b].end.cmp(&intervals[a].end))
            .then_with(|| a.cmp(&b))
    });

    let mut out = vec![
        LaneSlot {
            column: 0,
            columns: 1,
        };
        intervals.len()
    ];
    let mut cluster: Vec<usize> = Vec::new();
    let mut column_ends: Vec<Timestamp> = Vec::new();
    let mut cluster_end: Option<Timestamp> = None;

    let flush =
        |cluster: &mut Vec<usize>, column_ends: &mut Vec<Timestamp>, out: &mut [LaneSlot]| {
            let cols = column_ends.len().max(1);
            for &idx in cluster.iter() {
                out[idx].columns = cols;
            }
            cluster.clear();
            column_ends.clear();
        };

    for idx in order {
        let iv = intervals[idx];
        if let Some(end) = cluster_end
            && iv.start >= end
        {
            flush(&mut cluster, &mut column_ends, &mut out);
            cluster_end = None;
        }
        let col = column_ends
            .iter()
            .position(|&end| end <= iv.start)
            .unwrap_or(column_ends.len());
        if col == column_ends.len() {
            column_ends.push(iv.end);
        } else {
            column_ends[col] = iv.end;
        }
        out[idx].column = col;
        cluster.push(idx);
        cluster_end = Some(cluster_end.map_or(iv.end, |e| e.max(iv.end)));
    }
    flush(&mut cluster, &mut column_ends, &mut out);
    out
}

/// Merge overlapping or touching intervals into a sorted, disjoint list.
#[must_use]
pub fn merge_intervals(mut intervals: Vec<Interval>) -> Vec<Interval> {
    intervals.sort();
    let mut out: Vec<Interval> = Vec::with_capacity(intervals.len());
    for iv in intervals {
        if let Some(last) = out.last_mut()
            && iv.start <= last.end
        {
            last.end = last.end.max(iv.end);
            continue;
        }
        out.push(iv);
    }
    out
}

/// Subtract `busy` from `windows`, returning the sorted free intervals.
#[must_use]
pub fn subtract_busy(windows: &[Interval], busy: &[Interval]) -> Vec<Interval> {
    let busy = merge_intervals(busy.to_vec());
    let mut free = Vec::new();
    for window in merge_intervals(windows.to_vec()) {
        let mut cursor = window.start;
        for b in &busy {
            if b.end <= cursor || b.start >= window.end {
                continue;
            }
            if b.start > cursor {
                free.push(Interval {
                    start: cursor,
                    end: b.start,
                });
            }
            cursor = cursor.max(b.end);
            if cursor >= window.end {
                break;
            }
        }
        if cursor < window.end {
            free.push(Interval {
                start: cursor,
                end: window.end,
            });
        }
    }
    free
}

/// Sum of interval lengths in minutes.
#[must_use]
pub fn total_minutes(intervals: &[Interval]) -> i64 {
    intervals.iter().map(Interval::duration_min).sum()
}

/// Work-hour windows of `work_hours` on local `date` in `tz` (empty on days off).
#[must_use]
pub fn work_windows_for_day(work_hours: &WorkHours, date: Date, tz: &TimeZone) -> Vec<Interval> {
    let Some(schedule) = work_hours.for_weekday(date.weekday()) else {
        return Vec::new();
    };
    schedule
        .windows
        .iter()
        .filter_map(|w| {
            let start = local_ts(date, w.start, tz).ok()?;
            let end = local_ts(date, w.end, tz).ok()?;
            Interval::new(start, end).ok()
        })
        .collect()
}

/// Earliest free slot of `duration_min` within `free`, starting no earlier than `not_before`
/// and aligned to [`SLOT_ALIGN_MIN`] (§6.6 `S`: earliest free slot, `now` cutoff, no splitting).
#[must_use]
pub fn next_free_slot(
    free: &[Interval],
    duration_min: i64,
    not_before: Option<Timestamp>,
) -> Option<Interval> {
    if duration_min <= 0 {
        return None;
    }
    for slot in free {
        let mut start = slot.start;
        if let Some(nb) = not_before
            && nb > start
        {
            start = nb;
        }
        let start = ceil_to_minutes(start, SLOT_ALIGN_MIN).ok()?;
        let end = add_minutes(start, duration_min).ok()?;
        if end <= slot.end {
            return Some(Interval { start, end });
        }
    }
    None
}

/// Pad an interval by `before` / `after` minutes (used for event buffers).
#[must_use]
pub fn pad_interval(iv: Interval, before_min: i64, after_min: i64) -> Interval {
    let start = add_minutes(iv.start, -before_min).unwrap_or(iv.start);
    let end = add_minutes(iv.end, after_min).unwrap_or(iv.end);
    Interval { start, end }
}

/// Today capacity bar figures (§6.3): planned estimate vs. free work hours, meetings, focus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capacity {
    /// Sum of planned task estimates (minutes).
    pub planned_min: i64,
    /// Free minutes inside work hours after subtracting busy events.
    pub available_min: i64,
    /// Number of timed (non all-day, non-cancelled) meetings on the day.
    pub meetings: usize,
    /// Logged focus / time-entry minutes on the day.
    pub focus_min: i64,
}

impl Capacity {
    /// Whether planned work exceeds the available free time.
    #[must_use]
    pub const fn is_over(&self) -> bool {
        self.planned_min > self.available_min
    }
}

/// Compact `1h20m` / `45m` / `0m` duration label.
#[must_use]
pub fn format_duration_min(mins: i64) -> String {
    let mins = mins.max(0);
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h{m}m"),
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;
    use crate::workspace::WorkHours;

    fn ts(h: i8, m: i8) -> Timestamp {
        local_ts(
            date(2026, 12, 15),
            Time::constant(h, m, 0, 0),
            &TimeZone::UTC,
        )
        .unwrap()
    }

    fn iv(h1: i8, m1: i8, h2: i8, m2: i8) -> Interval {
        Interval::new(ts(h1, m1), ts(h2, m2)).unwrap()
    }

    #[test]
    fn interval_rejects_end_before_or_equal_start() {
        assert!(Interval::new(ts(10, 0), ts(10, 0)).is_err());
        assert!(Interval::new(ts(10, 0), ts(9, 0)).is_err());
        assert_eq!(iv(9, 0, 10, 30).duration_min(), 90);
    }

    #[test]
    fn shift_and_resize_in_15_minute_steps() {
        let b = iv(9, 0, 9, 30);
        assert_eq!(shift_block(b, 15).unwrap(), iv(9, 15, 9, 45));
        assert_eq!(shift_block(b, -15).unwrap(), iv(8, 45, 9, 15));
        assert_eq!(resize_block(b, 15).unwrap(), iv(9, 0, 9, 45));
        assert_eq!(resize_block(b, -15).unwrap(), iv(9, 0, 9, 15));
        // Shrinking below the 15-minute minimum (or to zero length) is prevented.
        assert!(resize_block(iv(9, 0, 9, 15), -15).is_err());
        assert!(resize_block(iv(9, 0, 9, 15), -60).is_err());
    }

    #[test]
    fn shift_days_keeps_wall_clock_across_dst() {
        let tz = TimeZone::get("America/New_York").unwrap();
        // Sat 2026-03-07 09:00 local -> Sun 2026-03-08 (spring forward) 09:00 local.
        let start = local_ts(date(2026, 3, 7), Time::constant(9, 0, 0, 0), &tz).unwrap();
        let b = Interval::new(start, add_minutes(start, 60).unwrap()).unwrap();
        let moved = shift_block_days(b, 1, &tz).unwrap();
        assert_eq!(local_date(moved.start, &tz), date(2026, 3, 8));
        assert_eq!(local_minute_of_day(moved.start, &tz), 9 * 60);
        assert_eq!(moved.duration_min(), 60);
    }

    #[test]
    fn dst_day_bounds_are_23_and_25_hours() {
        let tz = TimeZone::get("America/New_York").unwrap();
        assert_eq!(
            day_bounds(date(2026, 3, 8), &tz).unwrap().duration_min(),
            23 * 60
        );
        assert_eq!(
            day_bounds(date(2026, 11, 1), &tz).unwrap().duration_min(),
            25 * 60
        );
        assert_eq!(
            day_bounds(date(2026, 12, 15), &tz).unwrap().duration_min(),
            24 * 60
        );
    }

    #[test]
    fn overlap_columns_side_by_side() {
        // A 9-10, B 9:30-10:30, C 10-11, D 12-13 (separate cluster).
        let ivs = [
            iv(9, 0, 10, 0),
            iv(9, 30, 10, 30),
            iv(10, 0, 11, 0),
            iv(12, 0, 13, 0),
        ];
        let lanes = layout_overlap_columns(&ivs);
        assert_eq!(
            lanes[0],
            LaneSlot {
                column: 0,
                columns: 2
            }
        );
        assert_eq!(
            lanes[1],
            LaneSlot {
                column: 1,
                columns: 2
            }
        );
        // C reuses column 0 (A ended at 10:00).
        assert_eq!(
            lanes[2],
            LaneSlot {
                column: 0,
                columns: 2
            }
        );
        assert_eq!(
            lanes[3],
            LaneSlot {
                column: 0,
                columns: 1
            }
        );
        assert!(layout_overlap_columns(&[]).is_empty());
    }

    #[test]
    fn free_slots_and_next_free_slot() {
        let windows = [iv(9, 0, 18, 0)];
        let busy = [iv(9, 0, 10, 0), iv(9, 30, 11, 0), iv(13, 0, 14, 0)];
        let free = subtract_busy(&windows, &busy);
        assert_eq!(free, vec![iv(11, 0, 13, 0), iv(14, 0, 18, 0)]);
        assert_eq!(total_minutes(&free), 360);

        // 45m fits at 11:00.
        assert_eq!(next_free_slot(&free, 45, None), Some(iv(11, 0, 11, 45)));
        // now cutoff 12:31 -> aligned to 12:35; 30m fits before 13:00.
        assert_eq!(
            next_free_slot(&free, 25, Some(ts(12, 31))),
            Some(iv(12, 35, 13, 0))
        );
        // 3h only fits in the afternoon slot.
        assert_eq!(next_free_slot(&free, 180, None), Some(iv(14, 0, 17, 0)));
        // 5h never fits.
        assert_eq!(next_free_slot(&free, 300, None), None);
        assert_eq!(next_free_slot(&free, 0, None), None);
    }

    #[test]
    fn work_windows_follow_weekday_schedule() {
        let wh = WorkHours::default_work();
        // 2026-12-15 is a Tuesday, 2026-12-19 a Saturday.
        let tue = work_windows_for_day(&wh, date(2026, 12, 15), &TimeZone::UTC);
        assert_eq!(tue, vec![iv(9, 0, 18, 0)]);
        assert!(work_windows_for_day(&wh, date(2026, 12, 19), &TimeZone::UTC).is_empty());
    }

    #[test]
    fn ceil_and_format_helpers() {
        assert_eq!(ceil_to_minutes(ts(9, 0), 5).unwrap(), ts(9, 0));
        assert_eq!(ceil_to_minutes(ts(9, 1), 5).unwrap(), ts(9, 5));
        assert_eq!(format_duration_min(0), "0m");
        assert_eq!(format_duration_min(45), "45m");
        assert_eq!(format_duration_min(120), "2h");
        assert_eq!(format_duration_min(310), "5h10m");
        let cap = Capacity {
            planned_min: 310,
            available_min: 300,
            meetings: 2,
            focus_min: 80,
        };
        assert!(cap.is_over());
    }

    #[test]
    fn merge_and_pad() {
        let merged = merge_intervals(vec![iv(10, 0, 11, 0), iv(9, 0, 10, 0), iv(12, 0, 13, 0)]);
        assert_eq!(merged, vec![iv(9, 0, 11, 0), iv(12, 0, 13, 0)]);
        assert_eq!(pad_interval(iv(10, 0, 11, 0), 10, 10), iv(9, 50, 11, 10));
        assert_eq!(
            iv(9, 0, 10, 0).intersect(&iv(9, 30, 11, 0)),
            Some(iv(9, 30, 10, 0))
        );
        assert_eq!(iv(9, 0, 10, 0).intersect(&iv(10, 0, 11, 0)), None);
    }

    #[test]
    fn all_day_dates_are_date_only_in_every_zone() {
        let d = date(2026, 12, 19);
        let utc_start = local_ts(d, Time::midnight(), &TimeZone::UTC).unwrap();
        let utc_end = local_ts(d.tomorrow().unwrap(), Time::midnight(), &TimeZone::UTC).unwrap();
        for zone in [
            "America/New_York",
            "Asia/Tokyo",
            "UTC",
            "Pacific/Kiritimati",
        ] {
            let tz = TimeZone::get(zone).unwrap();
            // Provider shape (UTC midnight).
            assert_eq!(
                all_day_dates(utc_start, utc_end, &tz),
                (d, d.tomorrow().unwrap()),
                "{zone}"
            );
            assert!(!all_day_covers(
                utc_start,
                utc_end,
                &tz,
                d.yesterday().unwrap()
            ));
            assert!(all_day_covers(utc_start, utc_end, &tz, d));
            assert!(!all_day_covers(
                utc_start,
                utc_end,
                &tz,
                d.tomorrow().unwrap()
            ));
            // Local shape (ticket 09), two days long.
            let ls = local_ts(d, Time::midnight(), &tz).unwrap();
            let le = local_ts(date(2026, 12, 21), Time::midnight(), &tz).unwrap();
            assert_eq!(
                all_day_dates(ls, le, &tz),
                (d, date(2026, 12, 21)),
                "{zone}"
            );
            // A zero-length span still covers its first day.
            assert_eq!(all_day_dates(ls, ls, &tz), (d, d.tomorrow().unwrap()));
        }
    }
}
