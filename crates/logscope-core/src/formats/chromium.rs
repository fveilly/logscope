//! Chromium backend (M10b, ADR-0028): the native log of Chrome and Chromium-based programs
//! (`chrome_debug.log`, `--enable-logging=stderr`).
//!
//! Prefix written by `LogMessage::Init` in `base/logging.cc`, every field but the severity
//! and the location optional (only the timestamp is on by default):
//!
//! `[prefix:pid:tid:MMDD/HHMMSS.fff:tickcount:SEVERITY:file:line] message`
//!
//! - the timestamp is local time, milliseconds (Windows) or microseconds (POSIX): a partial
//!   time, no year or zone invented;
//! - severities are `INFO`, `WARNING`, `ERROR`, `FATAL`, and `VERBOSEn` for verbose levels;
//! - the location is `file:line`; the earlier `file(line)` form is accepted too.
//!
//! Numbers before the timestamp are the process then the thread id; a number after it is the
//! tick count (attribute). Without a timestamp, numbers are read as process id, thread id and
//! tick count, in that order. The file's base name is the component; the path and the line
//! are attributes. Lines without a prefix (stack frames, output of other code) are kept as
//! `Unparsed` events.

use std::ops::Range;

use logscope_model::{
    AttrValue, ClockId, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime, Result,
    RolloverTracker, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const CHROMIUM_FORMAT_ID: &str = "chromium";

/// A recognised prefix. Ranges are relative to the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefix {
    pub pid: Option<u32>,
    pub tid: Option<u32>,
    /// Month, day, hour, minute, second, nanoseconds.
    pub time: Option<(u8, u8, u8, u8, u8, u32)>,
    pub tick: Option<u64>,
    pub severity: Range<usize>,
    pub file: Range<usize>,
    pub line: u32,
    pub message_start: usize,
}

pub(super) fn severity_of(name: &[u8]) -> Option<Severity> {
    match name {
        b"INFO" => Some(Severity::Info),
        b"WARNING" => Some(Severity::Warn),
        b"ERROR" => Some(Severity::Error),
        b"FATAL" => Some(Severity::Fatal),
        v if v.len() > 7 && v.starts_with(b"VERBOSE") && v[7..].iter().all(u8::is_ascii_digit) => {
            Some(Severity::Debug)
        }
        _ => None,
    }
}

fn two(s: &[u8]) -> Option<u8> {
    (s.len() == 2 && s.iter().all(u8::is_ascii_digit)).then(|| (s[0] - b'0') * 10 + (s[1] - b'0'))
}

/// `MMDD/HHMMSS.fff` or `.ffffff`.
fn timestamp(t: &[u8]) -> Option<(u8, u8, u8, u8, u8, u32)> {
    if !(t.len() == 15 || t.len() == 18) || t[4] != b'/' || t[11] != b'.' {
        return None;
    }
    let frac = &t[12..];
    if !frac.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value: u32 = std::str::from_utf8(frac).ok()?.parse().ok()?;
    let nanos = value * 10u32.pow(9 - frac.len() as u32);
    Some((
        two(&t[0..2])?,
        two(&t[2..4])?,
        two(&t[5..7])?,
        two(&t[7..9])?,
        two(&t[9..11])?,
        nanos,
    ))
}

/// `file:line` or `file(line)`: the file range and the line number.
fn location(line: &[u8], range: Range<usize>) -> Option<(Range<usize>, u32)> {
    let s = &line[range.clone()];
    let parse = |d: &[u8]| -> Option<u32> {
        (!d.is_empty() && d.iter().all(u8::is_ascii_digit))
            .then(|| std::str::from_utf8(d).ok()?.parse().ok())
            .flatten()
    };
    if s.last() == Some(&b')') {
        let open = s.iter().rposition(|b| *b == b'(')?;
        let n = parse(&s[open + 1..s.len() - 1])?;
        return (open > 0).then(|| (range.start..range.start + open, n));
    }
    let colon = s.iter().rposition(|b| *b == b':')?;
    let n = parse(&s[colon + 1..])?;
    (colon > 0).then(|| (range.start..range.start + colon, n))
}

/// Parses the prefix of a line, or `None`.
pub fn parse_prefix(line: &[u8]) -> Option<Prefix> {
    if line.first() != Some(&b'[') {
        return None;
    }
    let close = line.iter().take(512).position(|b| *b == b']')?;
    if line.get(close + 1).is_some_and(|b| *b != b' ') {
        return None;
    }
    let inner = 1..close;
    // Fields up to the severity are `:`-separated tokens without `:` of their own.
    let mut fields: Vec<Range<usize>> = Vec::new();
    let mut start = inner.start;
    let mut severity = None;
    for i in inner.clone() {
        if line[i] == b':' {
            let token = start..i;
            if severity_of(&line[token.clone()]).is_some() {
                severity = Some((token, i + 1));
                break;
            }
            fields.push(token);
            start = i + 1;
        }
    }
    let (severity, after) = severity?;
    let (file, line_number) = location(line, after..close)?;
    let mut prefix = Prefix {
        pid: None,
        tid: None,
        time: None,
        tick: None,
        severity,
        file,
        line: line_number,
        message_start: (close + 2).min(line.len()),
    };
    let mut numbers_before = Vec::new();
    let mut seen_time = false;
    for (i, f) in fields.iter().enumerate() {
        let s = &line[f.clone()];
        if let Some(t) = timestamp(s) {
            if seen_time {
                return None;
            }
            prefix.time = Some(t);
            seen_time = true;
        } else if !s.is_empty() && s.iter().all(u8::is_ascii_digit) {
            let n: u64 = std::str::from_utf8(s).ok()?.parse().ok()?;
            if seen_time {
                prefix.tick = Some(n);
            } else {
                numbers_before.push(n);
            }
        } else if i == 0 && !s.is_empty() && s.iter().all(u8::is_ascii_lowercase) {
            // SetLogPrefix: lowercase letters only.
        } else {
            return None;
        }
    }
    let mut numbers = numbers_before.into_iter();
    prefix.pid = numbers.next().and_then(|n| u32::try_from(n).ok());
    prefix.tid = numbers.next().and_then(|n| u32::try_from(n).ok());
    if let Some(n) = numbers.next() {
        if seen_time {
            return None;
        }
        prefix.tick = Some(n);
    }
    if numbers.next().is_some() {
        return None;
    }
    Some(prefix)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChromiumBackend;

impl FormatBackend for ChromiumBackend {
    fn id(&self) -> &'static str {
        CHROMIUM_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut matched = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if parse_prefix(line).is_some() {
                matched += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        DetectionResult::new(
            0.95 * matched as f32 / total as f32,
            format!("{matched}/{total} lines have a Chromium log prefix"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(CHROMIUM_FORMAT_ID, &[])?;
        Ok(Box::new(ChromiumParser {
            tracker: RolloverTracker::default(),
        }))
    }
}

struct ChromiumParser {
    tracker: RolloverTracker,
}

impl EventParser for ChromiumParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let lines = LineRange::single(record.line);
        let Some(p) = (record.span.segment == 0)
            .then(|| parse_prefix(line))
            .flatten()
        else {
            return out.accept(&ParsedEvent::text(
                record.span,
                lines,
                line,
                ParseQuality::Unparsed,
            ));
        };
        let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
        if let Some((month, day, h, m, s, nanos)) = p.time {
            match PartialTime::from_date_time(ClockId::SOURCE_WALL, month, day, h, m, s, nanos) {
                Ok(t) => event.time = EventTime::Partial(self.tracker.apply(t)),
                Err(_) => event.parse_quality = ParseQuality::Partial,
            }
        }
        let text = |r: &Range<usize>| std::str::from_utf8(&line[r.clone()]).ok();
        event.native_severity = text(&p.severity);
        event.severity = severity_of(&line[p.severity.clone()]);
        let path = text(&p.file);
        event.component = path
            .map(|f| f.rsplit(['/', '\\']).next().unwrap_or(f))
            .filter(|f| !f.is_empty());
        event.process_id = p.pid;
        event.thread_id = p.tid;
        event.message = p.message_start as u32..record.span.byte_len;
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::with_capacity(3);
        if let Some(path) = path {
            attributes.push(("chromium.file", AttrValue::Str(path)));
        }
        attributes.push(("chromium.line", AttrValue::Int(i64::from(p.line))));
        if let Some(tick) = p.tick.and_then(|t| i64::try_from(t).ok()) {
            attributes.push(("chromium.tick", AttrValue::Int(tick)));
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

    #[test]
    fn default_and_full_prefixes() {
        let line = b"[1120/100001.123456:ERROR:gpu/command_buffer/service/gles2_cmd_decoder.cc:4521] [.WebGL]GL_INVALID_OPERATION";
        let p = parse_prefix(line).unwrap();
        assert_eq!(p.time, Some((11, 20, 10, 0, 1, 123_456_000)));
        assert_eq!((p.pid, p.tid, p.tick), (None, None, None));
        assert_eq!(&line[p.severity.clone()], b"ERROR");
        assert_eq!(
            &line[p.file.clone()],
            b"gpu/command_buffer/service/gles2_cmd_decoder.cc"
        );
        assert_eq!(p.line, 4521);
        assert_eq!(&line[p.message_start..], b"[.WebGL]GL_INVALID_OPERATION");

        let line = b"[4242:4255:1120/100001.123:9876543:WARNING:media_foundation.cc(88)] slow";
        let p = parse_prefix(line).unwrap();
        assert_eq!(
            (p.pid, p.tid, p.tick),
            (Some(4242), Some(4255), Some(9_876_543))
        );
        assert_eq!(p.time, Some((11, 20, 10, 0, 1, 123_000_000)));
        assert_eq!(p.line, 88);

        let line = b"[chrome:7:VERBOSE2:render_frame_impl.cc:301] navigation";
        let p = parse_prefix(line).unwrap();
        assert_eq!((p.pid, p.time), (Some(7), None));
        assert_eq!(
            severity_of(&line[p.severity.clone()]),
            Some(Severity::Debug)
        );
    }

    #[test]
    fn rejects_other_brackets() {
        for bad in [
            &b"[INFO] plain level"[..],
            b"[1120/100001.123:NOTICE:a.cc:1] unknown severity",
            b"[1120/100001.123:INFO:a.cc] no line",
            b"[h264 @ 0x55d0c] non-existing PPS 0 referenced",
            b"#0 0x7f00 base::debug::StackTrace",
            b"[1120/100001.123:INFO:a.cc:1]no space",
        ] {
            assert!(
                parse_prefix(bad).is_none(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
