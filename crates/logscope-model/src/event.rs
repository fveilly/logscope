//! Event produced by a parser (spec section 4.1).
//!
//! `ParsedEvent<'a>` borrows the bytes of the current chunk or of the parser's own buffer: it
//! does not outlive the `EventSink::accept` call. The interned columnar store (M3) copies what
//! it keeps.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::severity::Severity;
use crate::time::EventTime;

/// Byte range of a record in the decoded snapshot, line terminator excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawSpan {
    pub byte_start: u64,
    pub byte_len: u32,
    /// 0 when the record is not segmented; otherwise the rank of a segment of an over-long line.
    pub segment: u16,
}

impl RawSpan {
    pub fn byte_end(&self) -> u64 {
        self.byte_start + u64::from(self.byte_len)
    }
}

/// Original lines (numbered from 1, inclusive bounds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u64,
    pub end: u64,
}

impl LineRange {
    pub fn single(line: u64) -> Self {
        Self {
            start: line,
            end: line,
        }
    }
}

/// Typed, borrowed attribute value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AttrValue<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
}

/// How well a record was parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseQuality {
    /// Every field the format expects was recognised.
    Full,
    /// The format was recognised but some fields are missing or invalid.
    Partial,
    /// The record was not recognised by the format and is kept as text.
    Unparsed,
    /// Fallback backend (generic text): no structured field is expected.
    Fallback,
}

/// Normalised event produced by a parser.
#[derive(Debug, Clone)]
pub struct ParsedEvent<'a> {
    pub raw: RawSpan,
    pub lines: LineRange,
    /// Raw bytes covered by `raw` (inner line terminators included for a group).
    pub raw_bytes: &'a [u8],
    pub time: EventTime,
    pub severity: Option<Severity>,
    pub native_severity: Option<&'a str>,
    pub component: Option<&'a str>,
    pub process_id: Option<u32>,
    pub thread_id: Option<u32>,
    pub process_name: Option<&'a str>,
    pub thread_name: Option<&'a str>,
    /// Message, relative to `raw_bytes`.
    pub message: Range<u32>,
    /// Decoded message when it is not a verbatim slice of the raw bytes (for example a JSON
    /// string with escapes). When set, it takes precedence over `message`, which then covers
    /// the encoded form.
    pub decoded_message: Option<&'a str>,
    /// The raw record is a structured document (OTLP JSON, Windows event XML) whose field
    /// names and encoding are not part of the event: terms are matched on the decoded message
    /// and the attribute values instead of the raw bytes.
    pub search_fields: bool,
    pub attributes: &'a [(&'a str, AttrValue<'a>)],
    pub parse_quality: ParseQuality,
}

impl<'a> ParsedEvent<'a> {
    /// Minimal event: the whole record is the message, no structured field.
    pub fn text(
        raw: RawSpan,
        lines: LineRange,
        raw_bytes: &'a [u8],
        quality: ParseQuality,
    ) -> Self {
        Self {
            raw,
            lines,
            raw_bytes,
            time: EventTime::Unknown,
            severity: None,
            native_severity: None,
            component: None,
            process_id: None,
            thread_id: None,
            process_name: None,
            thread_name: None,
            message: 0..raw.byte_len,
            decoded_message: None,
            search_fields: false,
            attributes: &[],
            parse_quality: quality,
        }
    }

    /// Message bytes: the decoded message if any, otherwise the `message` slice of the raw bytes.
    pub fn message_bytes(&self) -> &'a [u8] {
        if let Some(decoded) = self.decoded_message {
            return decoded.as_bytes();
        }
        let start = self.message.start as usize;
        let end = (self.message.end as usize).min(self.raw_bytes.len());
        &self.raw_bytes[start.min(end)..end]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_event_covers_whole_record() {
        let bytes = b"hello world";
        let raw = RawSpan {
            byte_start: 7,
            byte_len: bytes.len() as u32,
            segment: 0,
        };
        let event = ParsedEvent::text(raw, LineRange::single(2), bytes, ParseQuality::Fallback);
        assert_eq!(event.message_bytes(), bytes);
        assert_eq!(event.raw.byte_end(), 18);
        assert_eq!(event.time, EventTime::Unknown);
    }

    #[test]
    fn decoded_message_takes_precedence() {
        let bytes = br#"{"msg":"a\"b"}"#;
        let raw = RawSpan {
            byte_start: 0,
            byte_len: bytes.len() as u32,
            segment: 0,
        };
        let mut event = ParsedEvent::text(raw, LineRange::single(1), bytes, ParseQuality::Full);
        event.decoded_message = Some("a\"b");
        assert_eq!(event.message_bytes(), b"a\"b");
    }
}
