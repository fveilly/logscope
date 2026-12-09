//! Renders records to bytes and locates the evidence.

use crate::model::{Body, Evidence, Record};

/// Time context of the rendering.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    /// `MM-DD` date printed by logcat (no year, like the real format).
    pub month: u32,
    pub day: u32,
    pub year: u32,
    /// Start time of the incident, in milliseconds since midnight.
    pub start_ms_of_day: u64,
}

impl Clock {
    fn hms(&self, t_ms: u64) -> (u64, u64, u64, u64) {
        let ms = self.start_ms_of_day + t_ms;
        let (s, ms) = (ms / 1000, ms % 1000);
        let (m, s) = (s / 60, s % 60);
        let (h, m) = (m / 60, m % 60);
        (h % 24, m, s, ms)
    }

    pub fn logcat_time(&self, t_ms: u64) -> String {
        let (h, m, s, ms) = self.hms(t_ms);
        format!(
            "{:02}-{:02} {h:02}:{m:02}:{s:02}.{ms:03}",
            self.month, self.day
        )
    }

    pub fn iso_time(&self, t_ms: u64) -> String {
        let (h, m, s, ms) = self.hms(t_ms);
        format!(
            "{:04}-{:02}-{:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z",
            self.year, self.month, self.day
        )
    }

    /// Milliseconds since the Unix epoch (the clock is UTC).
    fn epoch_ms(&self, t_ms: u64) -> u64 {
        // Days from 1970-01-01 to the clock's date (proleptic Gregorian calendar).
        let (m, y) = if self.month <= 2 {
            (self.month + 9, self.year - 1)
        } else {
            (self.month - 3, self.year)
        };
        let (y, m, d) = (u64::from(y), u64::from(m), u64::from(self.day));
        let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
        days * 86_400_000 + self.start_ms_of_day + t_ms
    }

    /// Replaces the time placeholders of a line: `{syslog}` (`Nov 20 10:42:15`), `{nginx}`
    /// (`2026/11/20 10:42:15`), `{iso}` (`2026-11-20T10:42:15.220Z`), `{rfc3339_ns}`
    /// (`2026-11-20T10:42:15.220000000Z`), `{winevt}` (`2026-11-20T10:42:15.2200000Z`),
    /// `{chrome}` (`1120/104215.220000`), and `{epoch_ms}`, `{epoch_us}`, `{epoch_ns}` (since
    /// the epoch).
    pub fn fill(&self, text: &str, t_ms: u64) -> String {
        if !text.contains('{') {
            return text.to_owned();
        }
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let (h, m, s, ms) = self.hms(t_ms);
        let month = MONTHS[self.month as usize - 1];
        let (year, mon, day) = (self.year, self.month, self.day);
        text.replace(
            "{syslog}",
            &format!("{month} {day:>2} {h:02}:{m:02}:{s:02}"),
        )
        .replace(
            "{nginx}",
            &format!("{year:04}/{mon:02}/{day:02} {h:02}:{m:02}:{s:02}"),
        )
        .replace("{iso}", &self.iso_time(t_ms))
        .replace(
            "{rfc3339_ns}",
            &format!("{year:04}-{mon:02}-{day:02}T{h:02}:{m:02}:{s:02}.{ms:03}000000Z"),
        )
        .replace(
            "{chrome}",
            &format!("{mon:02}{day:02}/{h:02}{m:02}{s:02}.{ms:03}000"),
        )
        .replace(
            "{winevt}",
            &format!("{year:04}-{mon:02}-{day:02}T{h:02}:{m:02}:{s:02}.{ms:03}0000Z"),
        )
        .replace("{epoch_ms}", &self.epoch_ms(t_ms).to_string())
        .replace("{epoch_us}", &(self.epoch_ms(t_ms) * 1000).to_string())
        .replace("{epoch_ns}", &(self.epoch_ms(t_ms) * 1_000_000).to_string())
    }
}

/// Merges noise and injected events by time. At equal times the original order is kept
/// (stable sort), noise before injections.
pub fn merge(mut noise: Vec<Record>, mut injected: Vec<Record>) -> Vec<Record> {
    noise.append(&mut injected);
    noise.sort_by_key(|r| r.t_ms);
    noise
}

fn render_line(clock: &Clock, record: &Record) -> String {
    match &record.body {
        Body::Logcat {
            pid,
            tid,
            level,
            tag,
            msg,
        } => format!(
            "{} {pid:5} {tid:5} {level} {tag:<8}: {msg}",
            clock.logcat_time(record.t_ms)
        ),
        Body::Json(value) => {
            let mut object = value.clone();
            if let Some(map) = object.as_object_mut() {
                map.insert(
                    "ts".to_owned(),
                    serde_json::Value::String(clock.iso_time(record.t_ms)),
                );
            }
            object.to_string()
        }
        Body::Raw(text) => text.clone(),
        Body::Line { text, .. } | Body::Inline { text, .. } => clock.fill(text, record.t_ms),
    }
}

/// Renders the records (`\n` line endings, none after an inline record) and returns the
/// located evidence. Line numbers count the line breaks inside records too.
pub fn render(clock: &Clock, records: &[Record]) -> (Vec<u8>, Vec<Evidence>) {
    let mut out = Vec::with_capacity(records.len() * 120);
    let mut evidence = Vec::new();
    let mut line_number = 1;
    for record in records {
        let line = render_line(clock, record);
        if let Some((role, summary)) = &record.annotation {
            evidence.push(Evidence {
                line: line_number,
                byte_offset: out.len() as u64,
                byte_len: line.len() as u64,
                component: record.component(),
                role: *role,
                summary: summary.clone(),
                file: None,
            });
        }
        out.extend_from_slice(line.as_bytes());
        line_number += line.bytes().filter(|b| *b == b'\n').count() as u64;
        if !matches!(record.body, Body::Inline { .. }) {
            out.push(b'\n');
            line_number += 1;
        }
    }
    (out, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;

    #[test]
    fn threadtime_layout_matches_logcat() {
        let clock = Clock {
            month: 11,
            day: 20,
            year: 2026,
            start_ms_of_day: 10 * 3_600_000 + 42 * 60_000 + 15_220,
        };
        let record = Record {
            t_ms: 0,
            body: Body::Logcat {
                pid: 2104,
                tid: 2131,
                level: 'W',
                tag: "MediaDrmBridge".to_owned(),
                msg: "Waiting for key".to_owned(),
            },
            annotation: Some((Role::Essential, "x".to_owned())),
        };
        let (bytes, evidence) = render(&clock, &[record]);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "11-20 10:42:15.220  2104  2131 W MediaDrmBridge: Waiting for key\n"
        );
        assert_eq!(evidence[0].line, 1);
        assert_eq!(evidence[0].byte_offset, 0);
    }

    #[test]
    fn time_placeholders() {
        let clock = Clock {
            month: 11,
            day: 20,
            year: 2026,
            start_ms_of_day: 3_600_000,
        };
        assert_eq!(
            clock.fill(
                "{syslog}|{nginx}|{iso}|{rfc3339_ns}|{winevt}|{chrome}|{epoch_ms}|{epoch_ns}",
                1_250
            ),
            "Nov 20 01:00:01|2026/11/20 01:00:01|2026-11-20T01:00:01.250Z|\
             2026-11-20T01:00:01.250000000Z|2026-11-20T01:00:01.2500000Z|1120/010001.250000|\
             1795136401250|1795136401250000000"
        );
    }

    #[test]
    fn short_tags_are_padded_to_eight() {
        let clock = Clock {
            month: 1,
            day: 2,
            year: 2026,
            start_ms_of_day: 0,
        };
        let record = Record::noise(
            1,
            Body::Logcat {
                pid: 1,
                tid: 2,
                level: 'I',
                tag: "ORB".to_owned(),
                msg: "m".to_owned(),
            },
        );
        let (bytes, _) = render(&clock, &[record]);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "01-02 00:00:00.001     1     2 I ORB     : m\n"
        );
    }
}
