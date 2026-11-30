//! Generic text backend (spec section 5.3): always available as the fallback.
//!
//! Each line (or segment) becomes an event. Option `header=auto` (default): a recognised
//! line header (timestamp, then level, process id, component; see [`super::header`]) fills
//! those fields and the message starts after it (quality `partial`); otherwise the message
//! is the whole line and no field is invented (quality `fallback`). `header=none` disables
//! the recognition. Option `continuation=indented`: lines starting with a space or a tab are
//! attached to the previous event (stack traces) without changing any byte (inner line
//! terminators are kept).

use logscope_model::time::{ClockId, PartialTime, RolloverTracker};
use logscope_model::{
    AttrValue, Error, EventTime, LineRange, ParseQuality, ParsedEvent, RawSpan, Result,
};

use super::header::{HeaderTime, parse_header};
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
        "2"
    }

    fn probe(&self, _sample: &[u8]) -> DetectionResult {
        DetectionResult::new(0.1, "generic text fallback accepts any input")
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(TEXT_FORMAT_ID, &["continuation", "header"])?;
        let continuation = match config.get("continuation") {
            None | Some("none") => Continuation::None,
            Some("indented") => Continuation::Indented,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "text: continuation must be `none` or `indented`, got `{other}`"
                )));
            }
        };
        let header = match config.get("header") {
            None | Some("auto") => true,
            Some("none") => false,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "text: header must be `auto` or `none`, got `{other}`"
                )));
            }
        };
        Ok(Box::new(TextParser {
            continuation,
            header,
            tracker: RolloverTracker::default(),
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
    header: bool,
    tracker: RolloverTracker,
    group: Option<Group>,
}

fn is_continuation(record: &InputRecord<'_>) -> bool {
    record.span.segment == 0 && matches!(record.bytes.first(), Some(b' ' | b'\t'))
}

impl TextParser {
    /// Emits one event, with the fields of its header when one is recognised (only at the
    /// start of a record: a later segment of a long line has no header).
    fn emit(
        &mut self,
        raw: RawSpan,
        lines: LineRange,
        bytes: &[u8],
        out: &mut dyn EventSink,
    ) -> Result<()> {
        let mut event = ParsedEvent::text(raw, lines, bytes, ParseQuality::Fallback);
        let header = if self.header && raw.segment == 0 {
            parse_header(bytes)
        } else {
            None
        };
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        if let Some(h) = &header {
            event.time = match h.time {
                HeaderTime::Absolute { unix_nanos } => EventTime::Absolute { unix_nanos },
                HeaderTime::Local {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                    nanos,
                } => {
                    if let Some(year) = year {
                        attributes.push(("time.year", AttrValue::Int(i64::from(year))));
                    }
                    match PartialTime::from_date_time(
                        ClockId::SOURCE_WALL,
                        month,
                        day,
                        hour,
                        minute,
                        second,
                        nanos,
                    ) {
                        Ok(p) => EventTime::Partial(self.tracker.apply(p)),
                        Err(_) => EventTime::Unknown,
                    }
                }
            };
            event.severity = h.severity;
            event.native_severity = h.native_severity;
            event.component = h.component;
            event.process_id = h.pid;
            event.message =
                u32::try_from(h.message_start.min(bytes.len())).unwrap_or(0)..raw.byte_len;
            event.parse_quality = ParseQuality::Partial;
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        if let Some(group) = self.group.take() {
            let raw = RawSpan {
                byte_start: group.start,
                byte_len: u32::try_from(group.bytes.len())
                    .map_err(|_| Error::ResourceLimit("grouped event too large".into()))?,
                segment: 0,
            };
            self.emit(raw, group.lines, &group.bytes, out)?;
        }
        Ok(())
    }
}

impl EventParser for TextParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if self.continuation == Continuation::None || record.span.segment > 0 {
            self.flush(out)?;
            return self.emit(
                record.span,
                LineRange::single(record.line),
                record.bytes,
                out,
            );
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

    /// severity, component, pid, has a time, message, quality.
    type FieldRow = (
        Option<logscope_model::Severity>,
        Option<String>,
        Option<u32>,
        bool,
        Vec<u8>,
        ParseQuality,
    );

    #[derive(Default)]
    struct Fields(Vec<FieldRow>);

    impl EventSink for Fields {
        fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
            self.0.push((
                e.severity,
                e.component.map(str::to_owned),
                e.process_id,
                e.time != EventTime::Unknown,
                e.message_bytes().to_vec(),
                e.parse_quality,
            ));
            Ok(())
        }
    }

    fn fields(data: &[u8], config: ParserConfig) -> Fields {
        let mut parser = TextBackend.create_parser(&config).unwrap();
        let mut sink = Fields::default();
        frame(
            data,
            FramingOptions::default(),
            &CancelToken::new(),
            Path::new("t"),
            |r| parser.push(&r, &mut sink),
        )
        .unwrap();
        parser.finish(&mut sink).unwrap();
        sink
    }

    #[test]
    fn recognised_headers_fill_fields_and_keep_bytes() {
        let data = b"081109 203615 148 INFO dfs.DataNode$PacketResponder: PacketResponder 1 terminating\nplain line\n";
        let f = fields(data, ParserConfig::default());
        let (sev, comp, pid, timed, message, quality) = &f.0[0];
        assert_eq!(*sev, Some(logscope_model::Severity::Info));
        assert_eq!(comp.as_deref(), Some("dfs.DataNode$PacketResponder"));
        assert_eq!(*pid, Some(148));
        assert!(*timed);
        assert_eq!(message, b"PacketResponder 1 terminating");
        assert_eq!(*quality, ParseQuality::Partial);
        let plain = &f.0[1];
        assert_eq!(plain.4, b"plain line");
        assert_eq!(plain.5, ParseQuality::Fallback);
        // Disabled on request: whole line, no field.
        let off = fields(data, ParserConfig::default().with("header", "none"));
        assert_eq!(
            off.0[0].4,
            &data[..data.iter().position(|b| *b == b'\n').unwrap()]
        );
        assert!(off.0[0].0.is_none() && !off.0[0].3);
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
        assert!(
            TextBackend
                .create_parser(&ParserConfig::default().with("header", "x"))
                .is_err()
        );
    }
}
