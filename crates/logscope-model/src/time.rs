//! Time representation (ADR-0003, spec section 4.2).
//!
//! No year and no time zone is ever invented. A partial time (logcat `MM-DD HH:MM:SS.mmm`)
//! is ordered within its clock domain by `(clock, rollover, within_year_nanos)`.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const NANOS_PER_SEC: i64 = 1_000_000_000;
const SECS_PER_DAY: i64 = 86_400;
/// Length of the reference leap year, in nanoseconds.
pub const REFERENCE_YEAR_NANOS: i64 = 366 * SECS_PER_DAY * NANOS_PER_SEC;
/// Days per month of the reference year (a leap year, so that February 29 is accepted).
const DAYS_IN_MONTH: [u8; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// Clock domain. Two different clocks are never compared implicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ClockId(pub u32);

impl ClockId {
    /// Wall clock declared by the source itself.
    pub const SOURCE_WALL: ClockId = ClockId(0);
}

/// Time of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventTime {
    /// Unix nanoseconds, UTC.
    Absolute {
        unix_nanos: i64,
    },
    /// Parsed incomplete date, ordered within its clock.
    Partial(PartialTime),
    /// Time relative to a clock (monotonic, PTS...).
    Relative {
        nanos: i64,
        clock: ClockId,
    },
    Unknown,
}

/// Partial date without a year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PartialTime {
    pub clock: ClockId,
    /// Nanoseconds since January 1st 00:00 of the reference leap year.
    pub within_year_nanos: i64,
    /// Number of December → January passes detected before this event.
    pub rollover: u16,
    /// False for a format that only carries the time of day.
    pub has_date: bool,
    /// UTC offset, only when present in the data or given by the user.
    pub utc_offset_secs: Option<i32>,
}

impl PartialTime {
    /// Builds a partial date from its fields; validates the bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn from_date_time(
        clock: ClockId,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
    ) -> Result<Self> {
        if !(1..=12).contains(&month) {
            return Err(Error::InvalidQuery(format!("month out of range: {month}")));
        }
        if day == 0 || day > DAYS_IN_MONTH[usize::from(month - 1)] {
            return Err(Error::InvalidQuery(format!(
                "day out of range: {month:02}-{day:02}"
            )));
        }
        let days_before: i64 = DAYS_IN_MONTH[..usize::from(month - 1)]
            .iter()
            .map(|d| i64::from(*d))
            .sum();
        let day_nanos = (days_before + i64::from(day) - 1) * SECS_PER_DAY * NANOS_PER_SEC;
        Ok(Self {
            clock,
            within_year_nanos: day_nanos + time_of_day_nanos(hour, minute, second, nanos)?,
            rollover: 0,
            has_date: true,
            utc_offset_secs: None,
        })
    }

    /// Builds a time of day only (no date).
    pub fn from_time(clock: ClockId, hour: u8, minute: u8, second: u8, nanos: u32) -> Result<Self> {
        Ok(Self {
            clock,
            within_year_nanos: time_of_day_nanos(hour, minute, second, nanos)?,
            rollover: 0,
            has_date: false,
            utc_offset_secs: None,
        })
    }

    /// Order key within the clock domain.
    pub fn order_key(&self) -> (ClockId, u16, i64) {
        (self.clock, self.rollover, self.within_year_nanos)
    }
}

fn time_of_day_nanos(hour: u8, minute: u8, second: u8, nanos: u32) -> Result<i64> {
    // A leap second (60) is tolerated, as some logs contain it.
    if hour > 23 || minute > 59 || second > 60 || nanos >= 1_000_000_000 {
        return Err(Error::InvalidQuery(format!(
            "time out of range: {hour:02}:{minute:02}:{second:02}"
        )));
    }
    Ok(
        (i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)) * NANOS_PER_SEC
            + i64::from(nanos),
    )
}

/// Detects year changes in a sequence of partial dates read in file order.
///
/// - A step back larger than the threshold, relative to the maximum seen, is a December →
///   January pass (`rollover` + 1).
/// - A small step back (interleaved logcat buffers) changes nothing.
/// - After a pass, a date far ahead (late December after early January) is attributed to
///   the previous year without changing the state.
#[derive(Debug, Clone)]
pub struct RolloverTracker {
    max_seen: Option<i64>,
    rollover: u16,
    threshold_nanos: i64,
}

impl RolloverTracker {
    /// Default threshold: 30 days.
    pub const DEFAULT_THRESHOLD_DAYS: i64 = 30;

    pub fn new(threshold_days: i64) -> Self {
        Self {
            max_seen: None,
            rollover: 0,
            threshold_nanos: threshold_days * SECS_PER_DAY * NANOS_PER_SEC,
        }
    }

    /// Observes a date and returns the rollover counter to assign to it.
    pub fn observe(&mut self, within_year_nanos: i64) -> u16 {
        let Some(max_seen) = self.max_seen else {
            self.max_seen = Some(within_year_nanos);
            return self.rollover;
        };
        if within_year_nanos + self.threshold_nanos < max_seen {
            self.rollover = self.rollover.saturating_add(1);
            self.max_seen = Some(within_year_nanos);
            self.rollover
        } else if self.rollover > 0
            && within_year_nanos > max_seen + (REFERENCE_YEAR_NANOS - self.threshold_nanos)
        {
            self.rollover - 1
        } else {
            self.max_seen = Some(max_seen.max(within_year_nanos));
            self.rollover
        }
    }

    /// Applies the tracking to a partial date.
    pub fn apply(&mut self, mut time: PartialTime) -> PartialTime {
        if time.has_date {
            time.rollover = self.observe(time.within_year_nanos);
        }
        time
    }
}

impl Default for RolloverTracker {
    fn default() -> Self {
        Self::new(Self::DEFAULT_THRESHOLD_DAYS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(month: u8, day: u8, hour: u8) -> PartialTime {
        PartialTime::from_date_time(ClockId::SOURCE_WALL, month, day, hour, 0, 0, 0).unwrap()
    }

    #[test]
    fn accepts_february_29_and_orders_within_year() {
        let feb29 = pt(2, 29, 0);
        let mar1 = pt(3, 1, 0);
        assert!(feb29.order_key() < mar1.order_key());
        assert_eq!(pt(1, 1, 0).within_year_nanos, 0);
        assert_eq!(
            pt(12, 31, 23).within_year_nanos,
            (365 * SECS_PER_DAY + 23 * 3600) * NANOS_PER_SEC
        );
    }

    #[test]
    fn rejects_out_of_range_fields() {
        assert!(PartialTime::from_date_time(ClockId::SOURCE_WALL, 13, 1, 0, 0, 0, 0).is_err());
        assert!(PartialTime::from_date_time(ClockId::SOURCE_WALL, 4, 31, 0, 0, 0, 0).is_err());
        assert!(PartialTime::from_date_time(ClockId::SOURCE_WALL, 1, 1, 24, 0, 0, 0).is_err());
        assert!(PartialTime::from_time(ClockId::SOURCE_WALL, 1, 60, 0, 0).is_err());
    }

    #[test]
    fn rollover_detects_new_year_but_not_local_disorder() {
        let mut tracker = RolloverTracker::default();
        let seq = [
            pt(12, 31, 22),
            pt(12, 31, 21),
            pt(12, 31, 23),
            pt(1, 1, 0),
            pt(1, 1, 1),
        ];
        let rollovers: Vec<u16> = seq.iter().map(|t| tracker.apply(*t).rollover).collect();
        assert_eq!(rollovers, [0, 0, 0, 1, 1]);
        let ordered: Vec<_> = seq
            .iter()
            .map(|t| {
                let mut t = *t;
                t.rollover = 0;
                t
            })
            .collect();
        // Without tracking, January 1st would sort before December 31st.
        assert!(ordered[3].order_key() < ordered[0].order_key());
    }

    #[test]
    fn straggler_after_rollover_belongs_to_previous_year() {
        let mut tracker = RolloverTracker::default();
        assert_eq!(tracker.observe(pt(12, 31, 23).within_year_nanos), 0);
        assert_eq!(tracker.observe(pt(1, 1, 0).within_year_nanos), 1);
        assert_eq!(tracker.observe(pt(12, 31, 23).within_year_nanos), 0);
        assert_eq!(tracker.observe(pt(1, 1, 2).within_year_nanos), 1);
    }

    #[test]
    fn time_only_is_not_tracked() {
        let mut tracker = RolloverTracker::default();
        let t = PartialTime::from_time(ClockId::SOURCE_WALL, 10, 0, 0, 0).unwrap();
        assert_eq!(tracker.apply(t).rollover, 0);
        assert!(!t.has_date);
    }
}
