//! syslog backend (M10a, ADR-0027). Recognised line by line, so mixed files are accepted:
//!
//! - `rfc5424`: `<PRI>VERSION TIMESTAMP HOSTNAME APP-NAME PROCID MSGID STRUCTURED-DATA [MSG]`,
//!   `-` for an absent field (RFC 5424 section 6). The timestamp carries its offset: UTC.
//! - `rfc3164`: `[<PRI>]Mmm dd hh:mm:ss HOSTNAME TAG[pid]: MSG`, the day padded with a space
//!   below 10 (RFC 3164 section 4.1.2). Without the PRI, this is the traditional file written
//!   by syslog daemons. No year and no zone: a partial time.
//! - `iso`: `YYYY-MM-DDThh:mm:ss[.frac](Z|+hh:mm) HOSTNAME TAG[pid]: MSG`, the
//!   high-precision file format of rsyslog. UTC.
//!
//! The severity comes from the PRI only (`PRI % 8`); a file without PRI has no severity,
//! none is guessed. The tag (or APP-NAME) is the component; the hostname, facility, MSGID and
//! the structured-data parameters are attributes. A line that matches no variant is kept as an
//! `Unparsed` event.

use std::ops::Range;

use logscope_model::{
    AttrValue, ClockId, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime, Result,
    RolloverTracker, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const SYSLOG_FORMAT_ID: &str = "syslog";
const MONTHS: [&[u8; 3]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];
const SEVERITY_NAMES: [&str; 8] = [
    "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];
/// Structured-data parameters kept per event.
const MAX_SD_PARAMS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Variant {
    Rfc5424,
    Rfc3164,
    Iso,
}

impl Variant {
    pub fn name(self) -> &'static str {
        match self {
            Variant::Rfc5424 => "rfc5424",
            Variant::Rfc3164 => "rfc3164",
            Variant::Iso => "iso",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Time {
    Absolute(i64),
    /// Month, day, hour, minute, second.
    Partial(u8, u8, u8, u8, u8),
    Nil,
}

/// A recognised line. Ranges are relative to the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub variant: Variant,
    pri: Option<u8>,
    time: Time,
    hostname: Option<Range<usize>>,
    tag: Option<Range<usize>>,
    pid: Option<u32>,
    msgid: Option<Range<usize>>,
    /// (SD-ID, PARAM-NAME, PARAM-VALUE) with escapes removed.
    sd: Vec<(String, String, String)>,
    message_start: usize,
}

/// `<PRIVAL>` at the start of the line: the value (0 to 191) and the position after it.
fn pri(line: &[u8]) -> Option<(u8, usize)> {
    if line.first() != Some(&b'<') {
        return None;
    }
    let end = line.iter().take(5).position(|b| *b == b'>')?;
    let digits = &line[1..end];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value: u16 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    (value <= 191).then_some((value as u8, end + 1))
}

/// Next space-delimited token from `from`: its range and the position after the space.
fn token(line: &[u8], from: usize) -> Option<(Range<usize>, usize)> {
    if from >= line.len() {
        return None;
    }
    let end = line[from..]
        .iter()
        .position(|b| *b == b' ')
        .map_or(line.len(), |p| from + p);
    (end > from).then(|| (from..end, (end + 1).min(line.len())))
}

fn digits(s: &[u8]) -> Option<u8> {
    (s.len() == 2 && s.iter().all(u8::is_ascii_digit)).then(|| (s[0] - b'0') * 10 + (s[1] - b'0'))
}

/// `Mmm dd hh:mm:ss` (day padded with a space or a zero): the time and the position after it.
fn bsd_time(line: &[u8], from: usize) -> Option<(Time, usize)> {
    let s = line.get(from..from + 15)?;
    let month = MONTHS.iter().position(|m| &s[..3] == *m)? as u8 + 1;
    if s[3] != b' ' || s[6] != b' ' || s[9] != b':' || s[12] != b':' {
        return None;
    }
    let day = match s[4] {
        b' ' if s[5].is_ascii_digit() => s[5] - b'0',
        _ => digits(&s[4..6])?,
    };
    let (h, m, sec) = (digits(&s[7..9])?, digits(&s[10..12])?, digits(&s[13..15])?);
    if line.get(from + 15).is_some_and(|b| *b != b' ') {
        return None;
    }
    Some((Time::Partial(month, day, h, m, sec), from + 16))
}

/// RFC 3339 timestamp with an offset (`Z` or `+hh:mm`), as Unix nanoseconds.
fn rfc3339(s: &[u8]) -> Option<i64> {
    if s.len() < 20 || s[4] != b'-' || s[10] != b'T' {
        return None;
    }
    let ts: jiff::Timestamp = std::str::from_utf8(s).ok()?.parse().ok()?;
    i64::try_from(ts.as_nanosecond()).ok()
}

/// `TAG[pid]: ` or `TAG: ` at `from`: tag range, pid, message start. The tag is any run of
/// characters other than space, `[` and `:` (real tags hold `-`, `_`, `.` and `/`).
fn tag(line: &[u8], from: usize) -> Option<(Range<usize>, Option<u32>, usize)> {
    let rest = line.get(from..)?;
    let end = rest.iter().position(|b| matches!(b, b' ' | b'[' | b':'))?;
    if end == 0 || end > 48 {
        return None;
    }
    let tag = from..from + end;
    let mut i = from + end;
    let mut pid = None;
    if line[i] == b'[' {
        let close = line[i..].iter().position(|b| *b == b']')? + i;
        pid = std::str::from_utf8(&line[i + 1..close]).ok()?.parse().ok();
        pid?;
        i = close + 1;
    }
    if line.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    if line.get(i) == Some(&b' ') {
        i += 1;
    }
    Some((tag, pid, i))
}

/// Host, then `TAG[pid]:`, then the message. Only a message with a PRI may have no tag (a
/// relayed message): without both, an application log with a time and a level word would
/// pass for syslog.
fn host_tag_message(line: &[u8], from: usize, require_tag: bool, out: &mut Line) -> Option<()> {
    let (host, next) = token(line, from)?;
    out.hostname = Some(host);
    match tag(line, next) {
        Some((t, pid, start)) => {
            out.tag = Some(t);
            out.pid = pid;
            out.message_start = start;
        }
        None if require_tag => return None,
        None => out.message_start = next,
    }
    Some(())
}

/// STRUCTURED-DATA at `from`: `-` or one or more `[SD-ID param="value" ...]` elements.
fn structured_data(line: &[u8], from: usize, out: &mut Line) -> Option<usize> {
    if line.get(from) == Some(&b'-') {
        return Some(from + 1);
    }
    let mut i = from;
    if line.get(i) != Some(&b'[') {
        return None;
    }
    while line.get(i) == Some(&b'[') {
        i += 1;
        let id_end = line[i..].iter().position(|b| matches!(b, b' ' | b']'))? + i;
        let id = String::from_utf8_lossy(&line[i..id_end]).into_owned();
        i = id_end;
        while line.get(i) == Some(&b' ') {
            i += 1;
            let eq = line[i..].iter().position(|b| *b == b'=')? + i;
            let name = String::from_utf8_lossy(&line[i..eq]).into_owned();
            i = eq + 1;
            if line.get(i) != Some(&b'"') {
                return None;
            }
            i += 1;
            let mut value = Vec::new();
            loop {
                match *line.get(i)? {
                    b'\\' if matches!(line.get(i + 1), Some(b'"' | b'\\' | b']')) => {
                        value.push(line[i + 1]);
                        i += 2;
                    }
                    b'"' => {
                        i += 1;
                        break;
                    }
                    b => {
                        value.push(b);
                        i += 1;
                    }
                }
            }
            if out.sd.len() < MAX_SD_PARAMS {
                out.sd.push((
                    id.clone(),
                    name,
                    String::from_utf8_lossy(&value).into_owned(),
                ));
            }
        }
        if line.get(i) != Some(&b']') {
            return None;
        }
        i += 1;
    }
    Some(i)
}

fn nil_or(line: &[u8], r: Range<usize>) -> Option<Range<usize>> {
    (line[r.clone()] != *b"-").then_some(r)
}

fn rfc5424(line: &[u8], prival: u8, after_pri: usize) -> Option<Line> {
    let (version, next) = token(line, after_pri)?;
    if !line[version].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let (ts, next) = token(line, next)?;
    let time = if line[ts.clone()] == *b"-" {
        Time::Nil
    } else {
        Time::Absolute(rfc3339(&line[ts])?)
    };
    let (host, next) = token(line, next)?;
    let (app, next) = token(line, next)?;
    let (procid, next) = token(line, next)?;
    let (msgid, next) = token(line, next)?;
    let mut out = Line {
        variant: Variant::Rfc5424,
        pri: Some(prival),
        time,
        hostname: nil_or(line, host),
        tag: nil_or(line, app),
        pid: std::str::from_utf8(&line[procid]).ok()?.parse().ok(),
        msgid: nil_or(line, msgid),
        sd: Vec::new(),
        message_start: line.len(),
    };
    let after_sd = structured_data(line, next, &mut out)?;
    out.message_start = match line.get(after_sd) {
        None => line.len(),
        Some(b' ') => {
            let start = after_sd + 1;
            // MSG-UTF8 starts with a byte order mark.
            if line[start..].starts_with(&[0xEF, 0xBB, 0xBF]) {
                start + 3
            } else {
                start
            }
        }
        Some(_) => return None,
    };
    Some(out)
}

/// Parses one line, or `None` if it matches no variant.
pub fn parse_line(line: &[u8]) -> Option<Line> {
    let empty = |variant, pri, time| Line {
        variant,
        pri,
        time,
        hostname: None,
        tag: None,
        pid: None,
        msgid: None,
        sd: Vec::new(),
        message_start: 0,
    };
    let (prival, after_pri) = match pri(line) {
        Some((v, i)) => (Some(v), i),
        None => (None, 0),
    };
    if let Some(v) = prival
        && line.get(after_pri).is_some_and(u8::is_ascii_digit)
        && let Some(parsed) = rfc5424(line, v, after_pri)
    {
        return Some(parsed);
    }
    if let Some((time, next)) = bsd_time(line, after_pri) {
        let mut out = empty(Variant::Rfc3164, prival, time);
        host_tag_message(line, next, prival.is_none(), &mut out)?;
        return Some(out);
    }
    if prival.is_none()
        && let Some((ts, next)) = token(line, 0)
        && let Some(nanos) = rfc3339(&line[ts])
    {
        let mut out = empty(Variant::Iso, None, Time::Absolute(nanos));
        host_tag_message(line, next, true, &mut out)?;
        return Some(out);
    }
    None
}

/// Canonical severity of a syslog severity (0 emergency to 7 debug).
fn severity_of(code: u8) -> Severity {
    match code {
        0..=2 => Severity::Fatal,
        3 => Severity::Error,
        4 => Severity::Warn,
        5 | 6 => Severity::Info,
        _ => Severity::Debug,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SyslogBackend;

impl FormatBackend for SyslogBackend {
    fn id(&self) -> &'static str {
        SYSLOG_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut counts = [0u32; 3];
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if let Some(l) = parse_line(line) {
                counts[l.variant as usize] += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        let matched: u32 = counts.iter().sum();
        let best = [Variant::Rfc5424, Variant::Rfc3164, Variant::Iso]
            .into_iter()
            .max_by_key(|v| (counts[*v as usize], std::cmp::Reverse(*v)))
            .expect("three variants");
        let mut result = DetectionResult::new(
            0.95 * matched as f32 / total as f32,
            format!("{matched}/{total} lines are syslog messages"),
        );
        if matched > 0 {
            result.variant = Some(best.name().to_owned());
        }
        result
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(SYSLOG_FORMAT_ID, &[])?;
        Ok(Box::new(SyslogParser {
            tracker: RolloverTracker::default(),
        }))
    }
}

struct SyslogParser {
    tracker: RolloverTracker,
}

impl EventParser for SyslogParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let lines = LineRange::single(record.line);
        let parsed = (record.span.segment == 0)
            .then(|| parse_line(line))
            .flatten();
        let Some(p) = parsed else {
            return out.accept(&ParsedEvent::text(
                record.span,
                lines,
                line,
                ParseQuality::Unparsed,
            ));
        };
        let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
        match p.time {
            Time::Absolute(nanos) => event.time = EventTime::Absolute { unix_nanos: nanos },
            Time::Partial(month, day, h, m, s) => {
                match PartialTime::from_date_time(ClockId::SOURCE_WALL, month, day, h, m, s, 0) {
                    Ok(t) => event.time = EventTime::Partial(self.tracker.apply(t)),
                    Err(_) => event.parse_quality = ParseQuality::Partial,
                }
            }
            Time::Nil => {}
        }
        if let Some(code) = p.pri {
            event.severity = Some(severity_of(code % 8));
            event.native_severity = Some(SEVERITY_NAMES[usize::from(code % 8)]);
        }
        let text = |r: &Option<Range<usize>>| {
            r.as_ref()
                .and_then(|r| std::str::from_utf8(&line[r.clone()]).ok())
        };
        event.component = text(&p.tag);
        event.process_id = p.pid;
        event.message = p.message_start as u32..record.span.byte_len;
        let sd_keys: Vec<String> =
            p.sd.iter()
                .map(|(id, name, _)| format!("sd.{id}.{name}"))
                .collect();
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::with_capacity(4 + p.sd.len());
        if let Some(host) = text(&p.hostname) {
            attributes.push(("syslog.hostname", AttrValue::Str(host)));
        }
        if let Some(code) = p.pri {
            attributes.push(("syslog.facility", AttrValue::Int(i64::from(code / 8))));
        }
        if let Some(msgid) = text(&p.msgid) {
            attributes.push(("syslog.msgid", AttrValue::Str(msgid)));
        }
        for (key, (_, _, value)) in sd_keys.iter().zip(&p.sd) {
            attributes.push((key, AttrValue::Str(value)));
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s<'a>(line: &'a [u8], r: &Option<Range<usize>>) -> Option<&'a str> {
        r.as_ref()
            .map(|r| std::str::from_utf8(&line[r.clone()]).unwrap())
    }

    #[test]
    fn rfc3164_with_and_without_pri() {
        let line = b"<34>Oct 11 22:14:15 mymachine su: 'su root' failed for lonvick on /dev/pts/8";
        let p = parse_line(line).unwrap();
        assert_eq!(p.variant, Variant::Rfc3164);
        assert_eq!(p.pri, Some(34));
        assert_eq!(p.time, Time::Partial(10, 11, 22, 14, 15));
        assert_eq!(s(line, &p.hostname), Some("mymachine"));
        assert_eq!(s(line, &p.tag), Some("su"));
        assert_eq!(
            &line[p.message_start..],
            b"'su root' failed for lonvick on /dev/pts/8"
        );

        let line = b"Nov  2 07:01:09 host sshd[4242]: Accepted publickey for bob";
        let p = parse_line(line).unwrap();
        assert_eq!(p.pri, None);
        assert_eq!(p.time, Time::Partial(11, 2, 7, 1, 9));
        assert_eq!(s(line, &p.tag), Some("sshd"));
        assert_eq!(p.pid, Some(4242));
        let line = b"Nov 20 10:00:01 host postfix/smtpd[77]: connect from x";
        assert_eq!(
            s(line, &parse_line(line).unwrap().tag),
            Some("postfix/smtpd")
        );
        // A relayed message without tag.
        let line = b"<13>Feb  5 17:32:18 10.0.0.99 Use the BFG!";
        let p = parse_line(line).unwrap();
        assert_eq!(s(line, &p.hostname), Some("10.0.0.99"));
        assert_eq!(p.tag, None);
        assert_eq!(&line[p.message_start..], b"Use the BFG!");
    }

    #[test]
    fn rfc5424_with_structured_data_and_nil_values() {
        let line = br#"<165>1 2003-10-11T22:14:15.003Z mymachine.example.com evntslog - ID47 [exampleSDID@32473 iut="3" eventSource="Application" eventID="1011"][examplePriority@32473 class="high"] An application event"#;
        let p = parse_line(line).unwrap();
        assert_eq!(p.variant, Variant::Rfc5424);
        assert_eq!(p.pri, Some(165));
        assert_eq!(p.time, Time::Absolute(1_065_910_455_003_000_000));
        assert_eq!(s(line, &p.tag), Some("evntslog"));
        assert_eq!(p.pid, None);
        assert_eq!(s(line, &p.msgid), Some("ID47"));
        assert_eq!(p.sd.len(), 4);
        assert_eq!(
            p.sd[3],
            (
                "examplePriority@32473".into(),
                "class".into(),
                "high".into()
            )
        );
        assert_eq!(&line[p.message_start..], b"An application event");

        let line = b"<165>1 2003-08-24T05:14:15.000003-07:00 192.0.2.1 myproc 8710 - - %% It's time to make the do-nuts.";
        let p = parse_line(line).unwrap();
        assert_eq!(p.pid, Some(8710));
        assert_eq!(p.time, Time::Absolute(1_061_727_255_000_003_000));
        assert_eq!(
            &line[p.message_start..],
            b"%% It's time to make the do-nuts."
        );

        // Escapes, BOM, no message, nil timestamp.
        let line = b"<14>1 - host app - - [x@1 v=\"a\\\"b\\]c\"] \xEF\xBB\xBFhello";
        let p = parse_line(line).unwrap();
        assert_eq!(p.time, Time::Nil);
        assert_eq!(p.sd[0].2, "a\"b]c");
        assert_eq!(&line[p.message_start..], b"hello");
        let p = parse_line(b"<14>1 2026-11-20T10:00:00Z host app 1 - -").unwrap();
        assert_eq!(p.message_start, 41);
    }

    #[test]
    fn iso_file_format_and_rejections() {
        let line = b"2026-11-20T10:00:01.123456+01:00 host kernel: usb 1-1: new device";
        let p = parse_line(line).unwrap();
        assert_eq!(p.variant, Variant::Iso);
        assert_eq!(p.time, Time::Absolute(1_795_165_201_123_456_000));
        assert_eq!(s(line, &p.tag), Some("kernel"));
        assert_eq!(&line[p.message_start..], b"usb 1-1: new device");
        for bad in [
            &b"hello world"[..],
            b"11-20 10:00:01.000  100  200 I Tag: logcat",
            b"<999>Oct 11 22:14:15 host su: x",
            b"Foo 11 22:14:15 host su: x",
            b"2026-11-20T10:00:01 host app: no offset",
            b"2026-11-20T10:00:01.123Z INFO Server started on port 8080",
            b"Nov 20 10:00:01 host just words without a tag",
        ] {
            assert!(
                parse_line(bad).is_none(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn probe_scores_syslog_files() {
        let sample = b"Nov 20 10:00:01 host cron[1]: job\nNov 20 10:00:02 host cron[1]: done\n";
        let r = SyslogBackend.probe(sample);
        assert!(r.score > 0.9, "{r:?}");
        assert_eq!(r.variant.as_deref(), Some("rfc3164"));
        assert!(SyslogBackend.probe(b"plain text\nmore\n").score < 0.1);
    }
}
