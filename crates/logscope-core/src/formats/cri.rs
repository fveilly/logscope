//! Kubernetes CRI backend (M10c, ADR-0029): the container log files written by containerd
//! and CRI-O (`/var/log/pods/...`), one entry per line:
//!
//! `2016-10-06T00:17:09.669794202Z stdout F The content of the log entry 1`
//!
//! - an RFC 3339 timestamp with nanoseconds and an offset (UTC);
//! - the stream, `stdout` or `stderr` (attribute `stream`);
//! - the tags, separated by `:`; the first is `P` (partial: the entry continues on the next
//!   line) or `F` (full: a whole entry, or the last line of one);
//! - the content.
//!
//! The lines of a partial entry are joined into one event: its message is their contents
//! concatenated (the runtime split one long line), its time the first line's. A group stops at
//! an `F` line, an unparsed line or 1 MiB. Lines that match nothing stay `Unparsed` events.

use logscope_model::{
    AttrValue, Error, EventTime, LineRange, ParseQuality, ParsedEvent, RawSpan, Result,
};

use super::payload::{EnrichedParser, Payloads};
use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const CRI_FORMAT_ID: &str = "cri";
const MAX_GROUP_LEN: usize = 1024 * 1024;

/// A recognised line. Ranges are relative to the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub unix_nanos: i64,
    pub stream: &'static str,
    pub partial: bool,
    /// Tags after the first, if any (`:`-separated, as written).
    pub extra_tags: Option<std::ops::Range<usize>>,
    pub content_start: usize,
}

/// Parses one line, or `None`.
pub fn parse_entry(line: &[u8]) -> Option<Entry> {
    let sp1 = line.iter().take(40).position(|b| *b == b' ')?;
    let ts: jiff::Timestamp = std::str::from_utf8(&line[..sp1]).ok()?.parse().ok()?;
    if line[..sp1].get(10) != Some(&b'T') {
        return None;
    }
    let rest = &line[sp1 + 1..];
    let stream = if rest.starts_with(b"stdout ") {
        "stdout"
    } else if rest.starts_with(b"stderr ") {
        "stderr"
    } else {
        return None;
    };
    let tags_start = sp1 + 1 + stream.len() + 1;
    let tags_end = line[tags_start..]
        .iter()
        .position(|b| *b == b' ')
        .map_or(line.len(), |p| tags_start + p);
    let tags = &line[tags_start..tags_end];
    let first_end = tags.iter().position(|b| *b == b':').unwrap_or(tags.len());
    let partial = match &tags[..first_end] {
        b"P" => true,
        b"F" => false,
        _ => return None,
    };
    let extra_tags = (first_end < tags.len()).then(|| tags_start + first_end + 1..tags_end);
    Some(Entry {
        unix_nanos: i64::try_from(ts.as_nanosecond()).ok()?,
        stream,
        partial,
        extra_tags,
        content_start: (tags_end + 1).min(line.len()),
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CriBackend;

impl FormatBackend for CriBackend {
    fn id(&self) -> &'static str {
        CRI_FORMAT_ID
    }

    // 2: payload enrichment (ADR-0070).
    fn version(&self) -> &'static str {
        "2"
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
            if parse_entry(line).is_some() {
                matched += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        DetectionResult::new(
            0.97 * matched as f32 / total as f32,
            format!("{matched}/{total} lines are CRI container log entries"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(CRI_FORMAT_ID, &[])?;
        Ok(EnrichedParser::boxed(
            Box::new(CriParser { pending: None }),
            Payloads::Container,
        ))
    }
}

/// A partial entry waiting for its last line.
struct Pending {
    start: u64,
    bytes: Vec<u8>,
    lines: LineRange,
    last_terminator: u8,
    unix_nanos: i64,
    stream: &'static str,
    extra_tags: Option<String>,
    content: Vec<u8>,
    /// Message range of the first line, used when the group has a single line.
    first_content_start: usize,
    grouped: bool,
}

struct CriParser {
    pending: Option<Pending>,
}

impl CriParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: p.start,
            byte_len: u32::try_from(p.bytes.len())
                .map_err(|_| Error::ResourceLimit("CRI entry too large".into()))?,
            segment: 0,
        };
        let mut event = ParsedEvent::text(raw, p.lines, &p.bytes, ParseQuality::Full);
        event.time = EventTime::Absolute {
            unix_nanos: p.unix_nanos,
        };
        event.message = p.first_content_start as u32..raw.byte_len;
        let joined = p.grouped.then(|| String::from_utf8_lossy(&p.content));
        if let Some(text) = &joined {
            event.decoded_message = Some(text);
        }
        let mut attributes: Vec<(&str, AttrValue<'_>)> = vec![("stream", AttrValue::Str(p.stream))];
        if let Some(tags) = &p.extra_tags {
            attributes.push(("cri.tags", AttrValue::Str(tags)));
        }
        event.attributes = &attributes;
        out.accept(&event)
    }
}

impl EventParser for CriParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let parsed = (record.span.segment == 0)
            .then(|| parse_entry(line))
            .flatten();
        // A line continues the group if the previous line was partial.
        if let (Some(e), Some(p)) = (&parsed, self.pending.as_mut())
            && p.bytes.len() + line.len() + 2 <= MAX_GROUP_LEN
        {
            match p.last_terminator {
                2 => p.bytes.extend_from_slice(b"\r\n"),
                1 => p.bytes.push(b'\n'),
                _ => {}
            }
            p.bytes.extend_from_slice(line);
            p.lines.end = record.line;
            p.last_terminator = record.terminator_len;
            p.content.extend_from_slice(&line[e.content_start..]);
            p.grouped = true;
            if !e.partial {
                self.flush(out)?;
            }
            return Ok(());
        }
        self.flush(out)?;
        let Some(e) = parsed else {
            let quality = if record.span.segment > 0 {
                ParseQuality::Partial
            } else {
                ParseQuality::Unparsed
            };
            return out.accept(&ParsedEvent::text(
                record.span,
                LineRange::single(record.line),
                line,
                quality,
            ));
        };
        let pending = Pending {
            start: record.span.byte_start,
            bytes: line.to_vec(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
            unix_nanos: e.unix_nanos,
            stream: e.stream,
            extra_tags: e
                .extra_tags
                .map(|r| String::from_utf8_lossy(&line[r]).into_owned()),
            content: line[e.content_start..].to_vec(),
            first_content_start: e.content_start,
            grouped: false,
        };
        self.pending = Some(pending);
        if !e.partial {
            self.flush(out)?;
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_and_tags() {
        let line = b"2016-10-06T00:17:09.669794202Z stdout F The content of the log entry 1";
        let e = parse_entry(line).unwrap();
        assert_eq!(e.unix_nanos, 1_475_713_029_669_794_202);
        assert_eq!((e.stream, e.partial), ("stdout", false));
        assert_eq!(&line[e.content_start..], b"The content of the log entry 1");
        let line = b"2026-11-20T11:00:00.5+01:00 stderr P:x:y first half";
        let e = parse_entry(line).unwrap();
        assert!(e.partial);
        assert_eq!(&line[e.extra_tags.clone().unwrap()], b"x:y");
        assert_eq!(e.unix_nanos, 1_795_168_800_500_000_000);
        let e = parse_entry(b"2026-11-20T10:00:00Z stdout F").unwrap();
        assert_eq!(e.content_start, 29);
        for bad in [
            &b"2026-11-20T10:00:00Z stdin F x"[..],
            b"2026-11-20T10:00:00Z stdout X x",
            b"2026-11-20 10:00:00Z stdout F x",
            b"{\"log\":\"x\"}",
        ] {
            assert!(
                parse_entry(bad).is_none(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
