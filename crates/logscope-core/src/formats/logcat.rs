//! Android logcat backend (spec section 5.2).
//!
//! Variants are recognised line by line, so mixed files are accepted:
//! - `threadtime`: `MM-DD HH:MM:SS.mmm  PID  TID L TAG     : message`
//! - `time`:       `MM-DD HH:MM:SS.mmm L/TAG     (  PID): message`
//! - `brief`:      `L/TAG     (  PID): message`
//! - the `year` (`YYYY-MM-DD ...`) and `usec`/`nsec` (6 or 9 fractional digits) modifiers.
//! - `raw`: message only, on explicit request (`variant=raw`), because it cannot be told
//!   apart from generic text.
//!
//! `--------- beginning of <buffer>` separators are structural records; the current buffer
//! is attached to them and to the following events as the `android.buffer` attribute. Dates
//! without a year are `PartialTime` values tracked by a `RolloverTracker`: no year and no time
//! zone is ever invented.
//!
//! Grouping (`group=stack`, the default): logcat prints a multi-line message as several lines
//! sharing an identical header. A line joins the previous event when its header is identical
//! (timestamp, pid, tid, level, tag) and it looks like a continuation: indented text, a stack
//! frame (`\tat ...`, `Caused by: ...`) or a Java exception headline. Real logs hold many
//! distinct messages under identical headers (same millisecond, thread and tag), so a header
//! alone is not enough (ADR-0013); `group=header` restores header-only grouping,
//! `group=none` disables grouping. Indented header-less lines are attached to the previous
//! event. The decoded message of a group joins the per-line messages with `\n`, without the
//! repeated headers.
//! All Android knowledge stays inside this module.

use std::ops::Range;

use logscope_model::{
    AttrValue, ClockId, Error, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime,
    RawSpan, Result, RolloverTracker, Severity,
};

use super::payload::{EnrichedParser, Payloads};
use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const LOGCAT_FORMAT_ID: &str = "logcat";
const MAX_GROUP_LEN: usize = 1024 * 1024;
const LEVELS: &[u8] = b"VDIWEFAS";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Variant {
    ThreadTime,
    Time,
    Brief,
}

impl Variant {
    pub fn name(self) -> &'static str {
        match self {
            Variant::ThreadTime => "threadtime",
            Variant::Time => "time",
            Variant::Brief => "brief",
        }
    }
}

/// Date and time as written in the log, with no time zone interpretation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: Option<u16>,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub nanos: u32,
}

/// A recognised logcat header. Ranges are relative to the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub variant: Variant,
    pub date_time: Option<DateTime>,
    pub pid: Option<u32>,
    pub tid: Option<u32>,
    pub level_pos: usize,
    pub tag: Range<usize>,
    pub message_start: usize,
}

impl Header {
    /// True if both headers describe the same log entry (same time, ids, level and tag).
    fn same_entry(&self, other: &Header, line_a: &[u8], line_b: &[u8]) -> bool {
        self.variant == other.variant
            && self.date_time == other.date_time
            && self.pid == other.pid
            && self.tid == other.tid
            && line_a[self.level_pos] == line_b[other.level_pos]
            && line_a[self.tag.clone()] == line_b[other.tag.clone()]
    }
}

struct Cursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn byte(&mut self, expected: u8) -> Option<()> {
        (self.peek()? == expected).then(|| self.i += 1)
    }

    fn fixed_digits(&mut self, n: usize) -> Option<u32> {
        let slice = self.s.get(self.i..self.i + n)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.i += n;
        Some(
            slice
                .iter()
                .fold(0, |acc, d| acc * 10 + u32::from(d - b'0')),
        )
    }

    fn spaces(&mut self) -> usize {
        let start = self.i;
        while self.peek() == Some(b' ') {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.i;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) && self.i - start < 10 {
            self.i += 1;
        }
        if self.i == start {
            return None;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn level(&mut self) -> Option<usize> {
        let pos = self.i;
        LEVELS.contains(&self.peek()?).then(|| {
            self.i += 1;
            pos
        })
    }
}

fn parse_date_time(c: &mut Cursor<'_>) -> Option<DateTime> {
    let year = if c.s.get(c.i + 4) == Some(&b'-') && c.s.get(c.i + 7) == Some(&b'-') {
        let y = c.fixed_digits(4)?;
        c.byte(b'-')?;
        Some(y as u16)
    } else {
        None
    };
    let month = c.fixed_digits(2)? as u8;
    c.byte(b'-')?;
    let day = c.fixed_digits(2)? as u8;
    c.byte(b' ')?;
    let hour = c.fixed_digits(2)? as u8;
    c.byte(b':')?;
    let minute = c.fixed_digits(2)? as u8;
    c.byte(b':')?;
    let second = c.fixed_digits(2)? as u8;
    c.byte(b'.')?;
    let start = c.i;
    while c.peek().is_some_and(|b| b.is_ascii_digit()) {
        c.i += 1;
    }
    let digits = c.i - start;
    if !matches!(digits, 3 | 6 | 9) {
        return None;
    }
    let value: u32 = std::str::from_utf8(&c.s[start..c.i]).ok()?.parse().ok()?;
    let nanos = value * 10u32.pow(9 - digits as u32);
    Some(DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        nanos,
    })
}

/// `TAG: message` (threadtime). Also accepts `TAG:` at end of line (empty message).
fn tag_colon(line: &[u8], from: usize) -> Option<(Range<usize>, usize)> {
    let rest = &line[from..];
    let (pos, message_start) = match memchr::memmem::find(rest, b": ") {
        Some(p) => (p, from + p + 2),
        None if rest.last() == Some(&b':') => (rest.len() - 1, line.len()),
        None => return None,
    };
    let mut end = from + pos;
    while end > from && line[end - 1] == b' ' {
        end -= 1;
    }
    Some((from..end, message_start))
}

/// `TAG(  PID): message` (time, brief). The tag may itself contain parentheses.
fn tag_pid(line: &[u8], from: usize) -> Option<(Range<usize>, u32, usize)> {
    let rest = &line[from..];
    let (close, message_start) = match memchr::memmem::find(rest, b"): ") {
        Some(p) => (from + p, from + p + 3),
        None if rest.ends_with(b"):") => (line.len() - 2, line.len()),
        None => return None,
    };
    let open = from + memchr::memrchr(b'(', &line[from..close])?;
    let pid = std::str::from_utf8(&line[open + 1..close])
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let mut end = open;
    while end > from && line[end - 1] == b' ' {
        end -= 1;
    }
    Some((from..end, pid, message_start))
}

/// Recognises a logcat header. Never fails: returns `None` when the line has no header.
pub fn parse_header(line: &[u8]) -> Option<Header> {
    let mut c = Cursor { s: line, i: 0 };
    if line.first().is_some_and(u8::is_ascii_digit) {
        let date_time = parse_date_time(&mut c)?;
        let after_time = c.i;
        // threadtime: spaces, PID, spaces, TID, space, level, space, TAG: message
        if c.spaces() >= 1
            && let Some(pid) = c.number()
            && c.spaces() >= 1
            && let Some(tid) = c.number()
            && c.byte(b' ').is_some()
            && let Some(level_pos) = c.level()
            && c.byte(b' ').is_some()
            && let Some((tag, message_start)) = tag_colon(line, c.i)
        {
            return Some(Header {
                variant: Variant::ThreadTime,
                date_time: Some(date_time),
                pid: Some(pid),
                tid: Some(tid),
                level_pos,
                tag,
                message_start,
            });
        }
        // time: space, level, '/', TAG(PID): message
        c.i = after_time;
        c.byte(b' ')?;
        let level_pos = c.level()?;
        c.byte(b'/')?;
        let (tag, pid, message_start) = tag_pid(line, c.i)?;
        return Some(Header {
            variant: Variant::Time,
            date_time: Some(date_time),
            pid: Some(pid),
            tid: None,
            level_pos,
            tag,
            message_start,
        });
    }
    // brief: level, '/', TAG(PID): message
    let level_pos = c.level()?;
    c.byte(b'/')?;
    let (tag, pid, message_start) = tag_pid(line, c.i)?;
    Some(Header {
        variant: Variant::Brief,
        date_time: None,
        pid: Some(pid),
        tid: None,
        level_pos,
        tag,
        message_start,
    })
}

/// Buffer name if the line is a `--------- beginning of X` / `switch to X` separator.
pub fn separator_buffer(line: &[u8]) -> Option<&str> {
    let rest = line
        .strip_prefix(b"--------- beginning of ")
        .or_else(|| line.strip_prefix(b"--------- switch to "))?;
    std::str::from_utf8(rest).ok().map(str::trim)
}

/// Canonical severity of a logcat level letter.
pub fn severity_of(level: u8) -> Option<Severity> {
    match level {
        b'V' => Some(Severity::Trace),
        b'D' => Some(Severity::Debug),
        b'I' => Some(Severity::Info),
        b'W' => Some(Severity::Warn),
        b'E' => Some(Severity::Error),
        b'F' | b'A' => Some(Severity::Fatal),
        // 'S' (silent) and unknown letters: no canonical severity, the native one is kept.
        _ => None,
    }
}

fn is_stack_continuation(message: &[u8]) -> bool {
    message.starts_with(b"\tat ")
        || message.starts_with(b"\t... ")
        || message.starts_with(b"Caused by: ")
        || message.starts_with(b"\tSuppressed: ")
        || message.starts_with(b"    at ")
}

/// A line that continues a multi-line message under an identical header: indented text, a
/// stack frame, or a Java exception headline (`java.lang.IllegalStateException: ...`). Real
/// logs have many distinct messages sharing a millisecond, a thread and a tag: those are
/// not merged (loghub Android sample, ADR-0013).
fn is_continuation_line(message: &[u8]) -> bool {
    if matches!(message.first(), Some(b' ' | b'\t')) || is_stack_continuation(message) {
        return true;
    }
    // Exception headline: dotted Java name whose last part ends with Exception or Error.
    let name_end = message
        .iter()
        .position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'$' | b'_')))
        .unwrap_or(message.len());
    let name = &message[..name_end];
    let last = name.rsplit(|b| *b == b'.').next().unwrap_or(&[]);
    name.contains(&b'.')
        && (last.ends_with(b"Exception")
            || last.ends_with(b"Error")
            || last.ends_with(b"Throwable"))
        && matches!(message.get(name_end), None | Some(b':'))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LogcatBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Raw,
}

impl FormatBackend for LogcatBackend {
    fn id(&self) -> &'static str {
        LOGCAT_FORMAT_ID
    }

    // 2: payload enrichment of Chromium messages (ADR-0070).
    fn version(&self) -> &'static str {
        "2"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut separators = 0u32;
        let mut counts = [0u32; 3];
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            total += 1;
            if separator_buffer(line).is_some() {
                separators += 1;
            } else if let Some(h) = parse_header(line) {
                counts[h.variant as usize] += 1;
            }
        }
        let parsed: u32 = counts.iter().sum();
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        if parsed == 0 {
            let score = if separators > 0 { 0.3 } else { 0.0 };
            return DetectionResult::new(
                score,
                format!("0/{total} lines have a logcat header ({separators} buffer separators)"),
            );
        }
        let best = (0..3)
            .max_by_key(|i| (counts[*i], std::cmp::Reverse(*i)))
            .unwrap_or(0);
        let variant = [Variant::ThreadTime, Variant::Time, Variant::Brief][best];
        let fraction = f64::from(parsed + separators) / f64::from(total);
        let mut result = DetectionResult::new(
            (0.98 * fraction) as f32,
            format!(
                "{parsed}/{total} lines have a logcat header (threadtime {}, time {}, brief {}), {separators} buffer separators",
                counts[0], counts[1], counts[2]
            ),
        );
        result.variant = Some(variant.name().to_owned());
        result
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(LOGCAT_FORMAT_ID, &["variant", "group"])?;
        let mode = match config.get("variant") {
            None | Some("auto" | "threadtime" | "time" | "brief") => Mode::Auto,
            Some("raw") => Mode::Raw,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "logcat: variant must be auto, threadtime, time, brief or raw, got `{other}`"
                )));
            }
        };
        let group = match config.get("group") {
            None | Some("stack") => Grouping::Stack,
            Some("header") => Grouping::Header,
            Some("none") => Grouping::None,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "logcat: group must be `stack`, `header` or `none`, got `{other}`"
                )));
            }
        };
        Ok(EnrichedParser::boxed(
            Box::new(LogcatParser {
                mode,
                group,
                tracker: RolloverTracker::default(),
                buffer: None,
                pending: None,
                last_header: None,
            }),
            Payloads::Chromium,
        ))
    }
}

#[derive(Debug)]
enum Kind {
    Parsed { header: Header, time: EventTime },
    Separator,
    Unparsed,
}

/// Event held back until the next line tells whether it continues it.
#[derive(Debug)]
struct Pending {
    start: u64,
    /// Raw bytes of the group, inner line terminators included.
    bytes: Vec<u8>,
    first_line_len: usize,
    lines: LineRange,
    last_terminator: u8,
    kind: Kind,
    buffer: Option<String>,
    quality: ParseQuality,
    /// Per-line messages joined with `\n`; only used when the event groups several lines.
    message: Vec<u8>,
    grouped: bool,
}

/// Header of the last parsed line, copied onto later segments of an over-long line.
#[derive(Debug, Clone)]
struct LastHeader {
    tag: String,
    level: u8,
    pid: Option<u32>,
    tid: Option<u32>,
    time: EventTime,
}

/// How lines sharing an identical header are grouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grouping {
    /// Only continuation-looking lines (default).
    Stack,
    /// Every line with an identical timestamped header (before ADR-0013).
    Header,
    None,
}

struct LogcatParser {
    mode: Mode,
    group: Grouping,
    tracker: RolloverTracker,
    buffer: Option<String>,
    pending: Option<Pending>,
    last_header: Option<LastHeader>,
}

fn event_time(dt: &DateTime, tracker: &mut RolloverTracker) -> Option<EventTime> {
    let partial = PartialTime::from_date_time(
        ClockId::SOURCE_WALL,
        dt.month,
        dt.day,
        dt.hour,
        dt.minute,
        dt.second,
        dt.nanos,
    )
    .ok()?;
    Some(EventTime::Partial(tracker.apply(partial)))
}

impl LogcatParser {
    fn classify(&mut self, line: &[u8]) -> (Kind, ParseQuality) {
        if let Some(buffer) = separator_buffer(line) {
            self.buffer = Some(buffer.to_owned());
            return (Kind::Separator, ParseQuality::Full);
        }
        if self.mode == Mode::Raw {
            return (Kind::Unparsed, ParseQuality::Full);
        }
        match parse_header(line) {
            Some(header) => {
                let (time, mut quality) = match &header.date_time {
                    None => (EventTime::Unknown, ParseQuality::Full),
                    Some(dt) => match event_time(dt, &mut self.tracker) {
                        Some(t) => (t, ParseQuality::Full),
                        // Out-of-range date fields: header kept, time unknown.
                        None => (EventTime::Unknown, ParseQuality::Partial),
                    },
                };
                if std::str::from_utf8(&line[header.tag.clone()]).is_err() {
                    quality = ParseQuality::Partial;
                }
                (Kind::Parsed { header, time }, quality)
            }
            None => (Kind::Unparsed, ParseQuality::Unparsed),
        }
    }

    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: p.start,
            byte_len: u32::try_from(p.bytes.len())
                .map_err(|_| Error::ResourceLimit("logcat group too large".into()))?,
            segment: 0,
        };
        let mut event = ParsedEvent::text(raw, p.lines, &p.bytes, p.quality);
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::with_capacity(2);
        if let Some(buffer) = &p.buffer {
            attributes.push(("android.buffer", AttrValue::Str(buffer)));
        }
        if let Kind::Parsed { header, time } = &p.kind {
            let first = &p.bytes[..p.first_line_len];
            event.time = *time;
            event.native_severity =
                std::str::from_utf8(&first[header.level_pos..header.level_pos + 1]).ok();
            event.severity = severity_of(first[header.level_pos]);
            event.component = std::str::from_utf8(&first[header.tag.clone()])
                .ok()
                .filter(|t| !t.is_empty());
            event.process_id = header.pid;
            event.thread_id = header.tid;
            // The raw message range runs to the end of the group; a group also gets a decoded
            // message without the repeated headers (when it is valid UTF-8).
            event.message = header.message_start as u32..raw.byte_len;
            if p.grouped {
                event.decoded_message = std::str::from_utf8(&p.message).ok();
            }
            if let Some(year) = header.date_time.and_then(|d| d.year) {
                attributes.push(("time.year", AttrValue::Int(i64::from(year))));
            }
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    /// Segment > 0 of an over-long line: copies the header fields of segment 0.
    fn emit_segment(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let mut event = ParsedEvent::text(
            record.span,
            LineRange::single(record.line),
            record.bytes,
            ParseQuality::Partial,
        );
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        if let Some(buffer) = &self.buffer {
            attributes.push(("android.buffer", AttrValue::Str(buffer)));
        }
        let level;
        if let Some(h) = &self.last_header {
            level = [h.level];
            event.time = h.time;
            event.severity = severity_of(h.level);
            event.native_severity = std::str::from_utf8(&level).ok();
            event.component = Some(h.tag.as_str()).filter(|t| !t.is_empty());
            event.process_id = h.pid;
            event.thread_id = h.tid;
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn continues(&self, pending: &Pending, kind: &Kind, line: &[u8]) -> bool {
        if self.group == Grouping::None || pending.bytes.len() + line.len() + 2 > MAX_GROUP_LEN {
            return false;
        }
        let Kind::Parsed { header: first, .. } = &pending.kind else {
            return false;
        };
        match kind {
            Kind::Parsed { header, .. } => {
                let message = &line[header.message_start..];
                header.same_entry(first, line, &pending.bytes[..pending.first_line_len])
                    && match self.group {
                        Grouping::Header => {
                            header.date_time.is_some() || is_stack_continuation(message)
                        }
                        _ => is_continuation_line(message),
                    }
            }
            Kind::Unparsed => matches!(line.first(), Some(b' ' | b'\t')),
            Kind::Separator => false,
        }
    }
}

impl EventParser for LogcatParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if record.span.segment > 0 {
            self.flush(out)?;
            return self.emit_segment(record, out);
        }
        let line = record.bytes;
        let (kind, quality) = self.classify(line);
        if let Some(pending) = self.pending.as_ref()
            && self.continues(pending, &kind, line)
            && let Some(pending) = self.pending.as_mut()
        {
            match pending.last_terminator {
                2 => pending.bytes.extend_from_slice(b"\r\n"),
                1 => pending.bytes.push(b'\n'),
                _ => {}
            }
            pending.bytes.extend_from_slice(line);
            pending.lines.end = record.line;
            pending.last_terminator = record.terminator_len;
            pending.grouped = true;
            pending.message.push(b'\n');
            match &kind {
                Kind::Parsed { header, .. } => {
                    pending
                        .message
                        .extend_from_slice(&line[header.message_start..]);
                }
                _ => pending.message.extend_from_slice(line),
            }
            return Ok(());
        }
        self.flush(out)?;
        if let Kind::Parsed { header, time } = &kind {
            self.last_header = Some(LastHeader {
                tag: String::from_utf8_lossy(&line[header.tag.clone()]).into_owned(),
                level: line[header.level_pos],
                pid: header.pid,
                tid: header.tid,
                time: *time,
            });
        }
        // A separator carries the buffer it opens; other events the current buffer.
        let buffer = self.buffer.clone();
        let message = match &kind {
            Kind::Parsed { header, .. } => line[header.message_start..].to_vec(),
            _ => line.to_vec(),
        };
        self.pending = Some(Pending {
            message,
            grouped: false,
            start: record.span.byte_start,
            bytes: line.to_vec(),
            first_line_len: line.len(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
            kind,
            buffer,
            quality,
        });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(line: &str) -> Header {
        parse_header(line.as_bytes()).unwrap_or_else(|| panic!("no header: {line:?}"))
    }

    fn tag<'a>(line: &'a str, h: &Header) -> &'a str {
        &line[h.tag.clone()]
    }

    struct Lines(Vec<(u64, u64)>);

    impl EventSink for Lines {
        fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
            self.0.push((e.lines.start, e.lines.end));
            Ok(())
        }
    }

    fn event_lines(data: &str, config: ParserConfig) -> Vec<(u64, u64)> {
        let mut parser = LogcatBackend.create_parser(&config).unwrap();
        let mut sink = Lines(Vec::new());
        crate::ingest::frame(
            data.as_bytes(),
            crate::ingest::FramingOptions::default(),
            &logscope_model::CancelToken::new(),
            std::path::Path::new("t"),
            |r| parser.push(&r, &mut sink),
        )
        .unwrap();
        parser.finish(&mut sink).unwrap();
        sink.0
    }

    #[test]
    fn identical_headers_group_only_continuations() {
        let data = "\
03-17 16:13:38.819  1702  8671 D PowerManagerService: acquire lock=233570404, flags=0x1
03-17 16:13:38.819  1702  8671 D PowerManagerService: release lock=233570404, flags=0x1
03-17 16:13:40.000  2104  2104 E AndroidRuntime: FATAL EXCEPTION: main
03-17 16:13:40.000  2104  2104 E AndroidRuntime: java.lang.IllegalStateException: codec released
03-17 16:13:40.000  2104  2104 E AndroidRuntime: \tat android.media.MediaCodec.native_dequeue(Native Method)
03-17 16:13:40.000  2104  2104 E AndroidRuntime: Caused by: java.io.IOException: boom
";
        // Distinct messages under one header stay apart; a crash and its stack group.
        assert_eq!(
            event_lines(data, ParserConfig::default()),
            [(1, 1), (2, 2), (3, 6)]
        );
        assert_eq!(
            event_lines(data, ParserConfig::default().with("group", "header")),
            [(1, 2), (3, 6)]
        );
        assert_eq!(
            event_lines(data, ParserConfig::default().with("group", "none")).len(),
            6
        );
        assert!(!is_continuation_line(b"release lock=1"));
        assert!(is_continuation_line(b"java.lang.IllegalStateException: x"));
        assert!(is_continuation_line(b"  indented"));
        assert!(!is_continuation_line(b"ExceptionHandler: started"));
    }

    #[test]
    fn parses_threadtime_with_padding_and_empty_message() {
        let line = "11-20 10:42:15.220  2104  2131 W MediaDrmBridge: Waiting for key";
        let h = header(line);
        assert_eq!(h.variant, Variant::ThreadTime);
        assert_eq!((h.pid, h.tid), (Some(2104), Some(2131)));
        assert_eq!(tag(line, &h), "MediaDrmBridge");
        assert_eq!(&line[h.message_start..], "Waiting for key");
        let dt = h.date_time.unwrap();
        assert_eq!(
            (dt.month, dt.day, dt.hour, dt.nanos),
            (11, 20, 10, 220_000_000)
        );

        let padded = "11-20 10:42:15.220   301   333 I ORB     : ok";
        assert_eq!(tag(padded, &header(padded)), "ORB");

        let empty = "11-20 10:42:15.220   301   333 I ORB     :";
        assert_eq!(header(empty).message_start, empty.len());
    }

    #[test]
    fn parses_year_and_usec_modifiers() {
        let line = "2026-11-20 10:42:15.123456  1  2 E tag: m";
        let dt = header(line).date_time.unwrap();
        assert_eq!(dt.year, Some(2026));
        assert_eq!(dt.nanos, 123_456_000);
    }

    #[test]
    fn parses_time_and_brief() {
        let line = "11-20 10:42:15.220 W/MediaDrmBridge( 2104): Waiting for key";
        let h = header(line);
        assert_eq!(h.variant, Variant::Time);
        assert_eq!(tag(line, &h), "MediaDrmBridge");
        assert_eq!(h.pid, Some(2104));
        assert_eq!(&line[h.message_start..], "Waiting for key");

        let brief = "E/AndroidRuntime(12345): FATAL EXCEPTION: main";
        let h = header(brief);
        assert_eq!(h.variant, Variant::Brief);
        assert_eq!(tag(brief, &h), "AndroidRuntime");
        assert_eq!(&brief[h.message_start..], "FATAL EXCEPTION: main");

        let tag_with_parens = "I/Foo(bar)   (  42): x";
        let h = header(tag_with_parens);
        assert_eq!(tag(tag_with_parens, &h), "Foo(bar)");
        assert_eq!(h.pid, Some(42));
    }

    #[test]
    fn rejects_non_headers() {
        for line in [
            "",
            "hello world",
            "11-20 10:4",
            "11-20 10:42:15.22  1 2 I t: m",
            "11-20 10:42:15.220  1  2 X tag: m",
            "<6>[  123.456] kernel: something",
            "--------- beginning of main",
            "Z/Tag(1): m",
        ] {
            assert!(parse_header(line.as_bytes()).is_none(), "{line:?}");
        }
    }

    #[test]
    fn separators_and_levels() {
        assert_eq!(
            separator_buffer(b"--------- beginning of crash"),
            Some("crash")
        );
        assert_eq!(separator_buffer(b"--------- switch to main"), Some("main"));
        assert_eq!(severity_of(b'A'), Some(Severity::Fatal));
        assert_eq!(severity_of(b'V'), Some(Severity::Trace));
        assert_eq!(severity_of(b'S'), None);
    }

    #[test]
    fn probe_scores_logcat_high_and_text_low() {
        let logcat = b"--------- beginning of main\n11-20 10:42:15.220  1  2 I t: a\n11-20 10:42:15.221  1  2 I t: b\n";
        let r = LogcatBackend.probe(logcat);
        assert!(r.score > 0.9, "{r:?}");
        assert_eq!(r.variant.as_deref(), Some("threadtime"));
        assert!(LogcatBackend.probe(b"plain text\nmore text\n").score < 0.1);
        assert_eq!(LogcatBackend.probe(b"").score, 0.0);
    }
}
