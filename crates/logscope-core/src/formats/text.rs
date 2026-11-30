//! Generic text backend (spec section 5.3): always available as the fallback.
//!
//! Each line (or segment) becomes an event whose message is the whole line; no structured
//! field is invented. Option `continuation=indented`: lines starting with a space or a tab
//! are attached to the previous event (stack traces) without changing any byte (inner
//! line terminators are kept).

use logscope_model::{Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const TEXT_FORMAT_ID: &str = "text";

/// Maximum size of a grouped event; beyond it, the group is emitted and a new one starts.
pub const MAX_GROUPED_EVENT_LEN: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct TextBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Continuation {
    None,
    Indented,
}

impl FormatBackend for TextBackend {
    fn id(&self) -> &'static str {
        TEXT_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, _sample: &[u8]) -> DetectionResult {
        DetectionResult::new(0.1, "generic text fallback accepts any input")
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(TEXT_FORMAT_ID, &["continuation"])?;
        let continuation = match config.get("continuation") {
            None | Some("none") => Continuation::None,
            Some("indented") => Continuation::Indented,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "text: continuation must be `none` or `indented`, got `{other}`"
                )));
            }
        };
        Ok(Box::new(TextParser {
            continuation,
            group: None,
        }))
    }
}

/// Event being grouped (copy of the raw bytes, terminators included).
#[derive(Debug)]
struct Group {
    start: u64,
    bytes: Vec<u8>,
    lines: LineRange,
    /// Terminator of the last record of the group, re-inserted before a continuation.
    last_terminator: u8,
}

struct TextParser {
    continuation: Continuation,
    group: Option<Group>,
}

fn record_event<'a>(record: &InputRecord<'a>) -> ParsedEvent<'a> {
    ParsedEvent::text(
        record.span,
        LineRange::single(record.line),
        record.bytes,
        ParseQuality::Fallback,
    )
}

fn is_continuation(record: &InputRecord<'_>) -> bool {
    record.span.segment == 0 && matches!(record.bytes.first(), Some(b' ' | b'\t'))
}

impl TextParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        if let Some(group) = self.group.take() {
            let raw = RawSpan {
                byte_start: group.start,
                byte_len: u32::try_from(group.bytes.len())
                    .map_err(|_| Error::ResourceLimit("grouped event too large".into()))?,
                segment: 0,
            };
            out.accept(&ParsedEvent::text(
                raw,
                group.lines,
                &group.bytes,
                ParseQuality::Fallback,
            ))?;
        }
        Ok(())
    }
}

impl EventParser for TextParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if self.continuation == Continuation::None || record.span.segment > 0 {
            self.flush(out)?;
            return out.accept(&record_event(record));
        }
        if is_continuation(record)
            && let Some(group) = self.group.as_mut()
            && group.bytes.len() + record.bytes.len() + 2 <= MAX_GROUPED_EVENT_LEN
        {
            match group.last_terminator {
                2 => group.bytes.extend_from_slice(b"\r\n"),
                1 => group.bytes.push(b'\n'),
                _ => {}
            }
            group.bytes.extend_from_slice(record.bytes);
            group.lines.end = record.line;
            group.last_terminator = record.terminator_len;
            return Ok(());
        }
        self.flush(out)?;
        self.group = Some(Group {
            start: record.span.byte_start,
            bytes: record.bytes.to_vec(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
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
    use crate::ingest::{FramingOptions, frame};
    use logscope_model::CancelToken;
    use std::path::Path;

    #[derive(Default)]
    struct Collect(Vec<(u64, u32, LineRange, Vec<u8>)>);

    impl EventSink for Collect {
        fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
            self.0.push((
                e.raw.byte_start,
                e.raw.byte_len,
                e.lines,
                e.raw_bytes.to_vec(),
            ));
            Ok(())
        }
    }

    fn parse(data: &[u8], config: ParserConfig) -> Vec<(u64, u32, LineRange, Vec<u8>)> {
        let mut parser = TextBackend.create_parser(&config).unwrap();
        let mut sink = Collect::default();
        frame(
            data,
            FramingOptions::default(),
            &CancelToken::new(),
            Path::new("t"),
            |r| parser.push(&r, &mut sink),
        )
        .unwrap();
        parser.finish(&mut sink).unwrap();
        sink.0
    }

    #[test]
    fn one_event_per_line_by_default() {
        let events = parse(b"a\n  b\nc", ParserConfig::default());
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].0, 2);
        assert_eq!(events[1].3, b"  b");
    }

    #[test]
    fn indented_continuations_are_grouped_byte_exactly() {
        let data = b"Exception: boom\r\n\tat a.b(C.java:1)\r\n\tat d.e(F.java:2)\r\nnext\n";
        let events = parse(
            data,
            ParserConfig::default().with("continuation", "indented"),
        );
        assert_eq!(events.len(), 2);
        let (start, len, lines, bytes) = &events[0];
        assert_eq!(*start, 0);
        assert_eq!(*lines, LineRange { start: 1, end: 3 });
        assert_eq!(&data[..*len as usize], &bytes[..]);
        assert_eq!(events[1].3, b"next");
    }

    #[test]
    fn rejects_bad_options() {
        assert!(
            TextBackend
                .create_parser(&ParserConfig::default().with("continuation", "x"))
                .is_err()
        );
        assert!(
            TextBackend
                .create_parser(&ParserConfig::default().with("other", "x"))
                .is_err()
        );
    }
}
