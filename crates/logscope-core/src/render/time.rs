//! Human-readable times. Partial times are shown as written (`MM-DD HH:MM:SS.mmm`), never with
//! an invented year; a year rollover is shown as a suffix.

use logscope_model::EventTime;

const DAYS_IN_MONTH: [i64; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
const NANOS_PER_SEC: i64 = 1_000_000_000;

fn fraction(nanos: i64) -> String {
    if nanos % 1_000_000 == 0 {
        format!("{:03}", nanos / 1_000_000)
    } else if nanos % 1_000 == 0 {
        format!("{:06}", nanos / 1_000)
    } else {
        format!("{nanos:09}")
    }
}

fn time_of_day(nanos_in_day: i64) -> String {
    let secs = nanos_in_day / NANOS_PER_SEC;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    format!(
        "{h:02}:{m:02}:{s:02}.{}",
        fraction(nanos_in_day % NANOS_PER_SEC)
    )
}

/// Formats an event time, or `None` when it is unknown.
pub fn format_time(time: &EventTime) -> Option<String> {
    match time {
        EventTime::Unknown => None,
        EventTime::Absolute { unix_nanos } => Some(
            jiff::Timestamp::from_nanosecond(i128::from(*unix_nanos))
                .map(|ts| ts.to_string())
                .unwrap_or_else(|_| format!("@{unix_nanos}ns")),
        ),
        EventTime::Relative { nanos, clock } => Some(format!(
            "+{}.{}s (clock {})",
            nanos / NANOS_PER_SEC,
            fraction(nanos % NANOS_PER_SEC),
            clock.0
        )),
        EventTime::Partial(p) => {
            let day_nanos = 86_400 * NANOS_PER_SEC;
            let mut text = if p.has_date {
                let mut day_of_year = p.within_year_nanos / day_nanos;
                let mut month = 0;
                while month < 11 && day_of_year >= DAYS_IN_MONTH[month] {
                    day_of_year -= DAYS_IN_MONTH[month];
                    month += 1;
                }
                format!(
                    "{:02}-{:02} {}",
                    month + 1,
                    day_of_year + 1,
                    time_of_day(p.within_year_nanos % day_nanos)
                )
            } else {
                time_of_day(p.within_year_nanos)
            };
            if p.rollover > 0 {
                text.push_str(&format!(" (+{}y)", p.rollover));
            }
            Some(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logscope_model::{ClockId, PartialTime};

    #[test]
    fn formats_partial_and_absolute_times() {
        let p = PartialTime::from_date_time(ClockId::SOURCE_WALL, 11, 20, 10, 42, 15, 220_000_000)
            .unwrap();
        assert_eq!(
            format_time(&EventTime::Partial(p)).unwrap(),
            "11-20 10:42:15.220"
        );
        let feb29 =
            PartialTime::from_date_time(ClockId::SOURCE_WALL, 2, 29, 0, 0, 0, 123_456_000).unwrap();
        assert_eq!(
            format_time(&EventTime::Partial(feb29)).unwrap(),
            "02-29 00:00:00.123456"
        );
        let mut jan = PartialTime::from_date_time(ClockId::SOURCE_WALL, 1, 1, 0, 0, 0, 0).unwrap();
        jan.rollover = 1;
        assert_eq!(
            format_time(&EventTime::Partial(jan)).unwrap(),
            "01-01 00:00:00.000 (+1y)"
        );
        let abs = EventTime::Absolute {
            unix_nanos: 1_795_182_900_034_000_000,
        };
        assert_eq!(format_time(&abs).unwrap(), "2026-11-20T13:55:00.034Z");
        assert_eq!(format_time(&EventTime::Unknown), None);
    }
}
