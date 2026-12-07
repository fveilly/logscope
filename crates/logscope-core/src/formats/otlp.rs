//! OpenTelemetry logs backend (M10d, ADR-0031): OTLP JSON serialised locally, either one
//! export request per line (the Collector's file exporter, `format: json`) or a
//! pretty-printed document over several lines.
//!
//! `{"resourceLogs":[{"resource":{...},"scopeLogs":[{"scope":{...},"logRecords":[...]}]}]}`
//! with the OTLP/JSON rules: lowerCamelCase keys, 64-bit integers as decimal strings (numbers
//! accepted), enums as integers, `traceId` and `spanId` as hex.
//!
//! The parser collects a whole document (across lines and segments), then emits one event
//! per log record at the record's byte range; the JSON around the records (headers, commas,
//! closing brackets) joins the neighbouring record so that events tile the document.
//!
//! Each record: time from `timeUnixNano`, or `observedTimeUnixNano` when absent or zero (UTC);
//! severity from `severityNumber` (1-4 trace ... 21-24 fatal), `severityText` as native
//! severity; message from `body`; component from the scope name, else `service.name`;
//! process from the resource's `process.pid`, thread from `thread.id`. Attributes:
//! `trace_id`, `span_id` (lowercase hex), `trace_flags`, `event_name`, the record's
//! attributes and the resource's as `resource.<key>` (at most 16 each).

use logscope_model::{
    AttrValue, EventTime, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};
use serde_json::{Map, Value};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const OTLP_FORMAT_ID: &str = "otlp";
/// Largest document collected; beyond, its bytes are kept as unparsed pieces.
pub const MAX_DOC_LEN: usize = 64 * 1024 * 1024;
const MAX_ATTRS: usize = 16;

fn severity_of(n: u64) -> Option<Severity> {
    match n {
        1..=4 => Some(Severity::Trace),
        5..=8 => Some(Severity::Debug),
        9..=12 => Some(Severity::Info),
        13..=16 => Some(Severity::Warn),
        17..=20 => Some(Severity::Error),
        21..=24 => Some(Severity::Fatal),
        _ => None,
    }
}

/// A 64-bit integer written as a decimal string or a number.
fn u64_of(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

/// An `AnyValue` as an attribute: scalars typed, the rest as compact JSON of its content.
fn any_value(v: &Value) -> Option<AttrValue<'_>> {
    let o = v.as_object()?;
    let (kind, inner) = o.iter().next()?;
    Some(match kind.as_str() {
        "stringValue" => AttrValue::Str(inner.as_str()?),
        "boolValue" => AttrValue::Bool(inner.as_bool()?),
        "intValue" => AttrValue::Int(match inner {
            Value::String(s) => s.parse().ok()?,
            Value::Number(n) => n.as_i64()?,
            _ => return None,
        }),
        "doubleValue" => AttrValue::Float(inner.as_f64()?),
        _ => return None,
    })
}

/// The text of a body: a string as is, anything else as compact JSON.
fn body_text(v: &Value) -> Option<String> {
    let o = v.as_object()?;
    let (kind, inner) = o.iter().next()?;
    Some(match (kind.as_str(), inner) {
        ("stringValue", Value::String(s)) => s.clone(),
        (_, Value::String(s)) => s.clone(),
        (_, other) => other.to_string(),
    })
}

fn key_values(list: Option<&Value>) -> Vec<(&str, &Value)> {
    list.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|kv| Some((kv.get("key")?.as_str()?, kv.get("value")?)))
                .collect()
        })
        .unwrap_or_default()
}

/// Byte ranges of every element of every `logRecords` array, in document order (a scanner
/// aware of JSON strings, so `"logRecords"` inside a message is never taken as the key).
pub fn record_ranges(doc: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut stack: Vec<bool> = Vec::new();
    let mut pending = false;
    let mut element: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < doc.len() {
        match doc[i] {
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < doc.len() && doc[i] != b'"' {
                    i += if doc[i] == b'\\' { 2 } else { 1 };
                }
                let end = i.min(doc.len());
                let mut j = i + 1;
                while j < doc.len() && doc[j].is_ascii_whitespace() {
                    j += 1;
                }
                let is_key = doc.get(j) == Some(&b':');
                pending = is_key && &doc[start..end] == b"logRecords";
            }
            b'{' | b'[' => {
                if element.is_none() && stack.last() == Some(&true) {
                    element = Some((i, stack.len()));
                }
                stack.push(doc[i] == b'[' && pending);
                pending = false;
            }
            b'}' | b']' => {
                stack.pop();
                if let Some((start, depth)) = element
                    && stack.len() == depth
                {
                    out.push((start, i + 1));
                    element = None;
                }
            }
            b':' | b',' => {}
            b if !b.is_ascii_whitespace() => pending = false,
            _ => {}
        }
        i += 1;
    }
    out
}

/// Log records of a document with their resource and scope, in document order.
/// Length of the JSON value starting at `s[0]`, if it ends in `s`.
fn value_len(s: &[u8]) -> Option<usize> {
    let (mut depth, mut in_string, mut escape) = (0usize, false, false);
    for (i, b) in s.iter().enumerate() {
        if in_string {
            match (escape, b) {
                (true, _) => escape = false,
                (false, b'\\') => escape = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// End of the JSON string whose opening quote is `s[start]` (index of its closing quote).
fn string_end(s: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < s.len() {
        match s[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn skip_blanks(s: &[u8], mut i: usize) -> usize {
    while s.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// The body of the log record in the raw bytes of its event, as the parser decodes it. The
/// first `"body"` key of an event's bytes is its record's: the resource and scope objects
/// before the record have none, and attribute keys are values of `"key"`.
fn record_body(raw: &[u8]) -> Option<String> {
    let mut i = 0;
    let value = loop {
        let quote = i + memchr::memchr(b'"', &raw[i..])?;
        let end = string_end(raw, quote)?;
        let after = skip_blanks(raw, end + 1);
        if raw.get(after) == Some(&b':') && &raw[quote + 1..end] == b"body" {
            break skip_blanks(raw, after + 1);
        }
        i = end + 1;
    };
    let len = value_len(raw.get(value..)?)?;
    body_text(&serde_json::from_slice(&raw[value..value + len]).ok()?)
}

/// Bytes of the sample inside OTLP documents, and other non-blank bytes. A complete document
/// counts when it is valid JSON naming `resourceLogs`; one cut by the end of the sample when
/// it names `resourceLogs`.
fn coverage(sample: &[u8]) -> (usize, usize) {
    let is_otlp = |d: &[u8]| memchr::memmem::find(d, b"\"resourceLogs\"").is_some();
    let (mut inside, mut outside) = (0, 0);
    let mut i = 0;
    while i < sample.len() {
        if sample[i].is_ascii_whitespace() {
            i += 1;
        } else if sample[i] != b'{' {
            // Stray text, up to the next document or line end, as the parser cuts it.
            let n = sample[i..]
                .iter()
                .position(|b| matches!(b, b'{' | b'\n'))
                .unwrap_or(sample.len() - i);
            outside += n;
            i += n;
        } else if let Some(n) = value_len(&sample[i..]) {
            let doc = &sample[i..i + n];
            if is_otlp(doc) && serde_json::from_slice::<Value>(doc).is_ok() {
                inside += n;
            } else {
                outside += n;
            }
            i += n;
        } else {
            let rest = sample.len() - i;
            if is_otlp(&sample[i..]) {
                inside += rest;
            } else {
                outside += rest;
            }
            break;
        }
    }
    (inside, outside)
}

fn records(doc: &Value) -> Vec<(&Value, &Value, &Map<String, Value>)> {
    let mut out = Vec::new();
    for rl in doc
        .get("resourceLogs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let resource = rl.get("resource").unwrap_or(&Value::Null);
        for sl in rl
            .get("scopeLogs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let scope = sl.get("scope").unwrap_or(&Value::Null);
            for r in sl
                .get("logRecords")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(o) = r.as_object() {
                    out.push((resource, scope, o));
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OtlpBackend;

impl FormatBackend for OtlpBackend {
    fn id(&self) -> &'static str {
        OTLP_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let head = sample.trim_ascii_start();
        if head.first() != Some(&b'{') {
            return DetectionResult::new(0.0, "does not start with a JSON object");
        }
        let docs = memchr::memmem::find_iter(sample, b"\"resourceLogs\"").count();
        let records = memchr::memmem::find_iter(sample, b"\"logRecords\"").count();
        if docs == 0 || records == 0 {
            return DetectionResult::new(0.0, "no resourceLogs/logRecords");
        }
        let (inside, outside) = coverage(sample);
        DetectionResult::new(
            0.99 * inside as f32 / (inside + outside).max(1) as f32,
            format!(
                "{docs} OTLP logs document(s), {records} logRecords array(s), \
                 {outside} byte(s) outside valid documents"
            ),
        )
    }

    fn search_message(&self, raw: &[u8]) -> Option<Vec<u8>> {
        Some(record_body(raw).unwrap_or_default().into_bytes())
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(OTLP_FORMAT_ID, &[])?;
        Ok(Box::new(OtlpParser {
            doc: Vec::new(),
            doc_start: 0,
            first_line: 0,
            scanned: 0,
            depth: 0,
            in_string: false,
            escape: false,
        }))
    }
}

struct OtlpParser {
    /// Bytes of the document being collected (line terminators inside it included).
    doc: Vec<u8>,
    doc_start: u64,
    first_line: u64,
    /// Scanner state over `doc[..scanned]`.
    scanned: usize,
    depth: usize,
    in_string: bool,
    escape: bool,
}

impl OtlpParser {
    fn piece(&self, start: usize, end: usize) -> (RawSpan, LineRange) {
        let first = self.first_line + memchr::memchr_iter(b'\n', &self.doc[..start]).count() as u64;
        let last = first + memchr::memchr_iter(b'\n', &self.doc[start..end]).count() as u64;
        (
            RawSpan {
                byte_start: self.doc_start + start as u64,
                byte_len: (end - start) as u32,
                segment: 0,
            },
            LineRange {
                start: first,
                end: last,
            },
        )
    }

    fn unparsed(&self, start: usize, end: usize, out: &mut dyn EventSink) -> Result<()> {
        if start == end {
            return Ok(());
        }
        let (span, lines) = self.piece(start, end);
        out.accept(&ParsedEvent::text(
            span,
            lines,
            &self.doc[start..end],
            ParseQuality::Unparsed,
        ))
    }

    /// Emits the events of the complete document `doc[..end]`; the last event runs to `cut`.
    fn emit_document(&self, end: usize, cut: usize, out: &mut dyn EventSink) -> Result<()> {
        let bytes = &self.doc[..end];
        let value: Option<Value> = serde_json::from_slice(bytes).ok();
        let ranges = record_ranges(bytes);
        let recs = value.as_ref().map(records).unwrap_or_default();
        if recs.is_empty() || recs.len() != ranges.len() {
            return self.unparsed(0, cut, out);
        }
        let n = ranges.len();
        for (i, ((resource, scope, r), _)) in recs.iter().zip(&ranges).enumerate() {
            let start = if i == 0 { 0 } else { ranges[i - 1].1 };
            let stop = if i + 1 == n { cut } else { ranges[i].1 };
            let (span, lines) = self.piece(start, stop);
            let raw = &self.doc[start..stop];
            let mut event = ParsedEvent::text(span, lines, raw, ParseQuality::Full);
            let time = r
                .get("timeUnixNano")
                .and_then(u64_of)
                .filter(|t| *t > 0)
                .or_else(|| {
                    r.get("observedTimeUnixNano")
                        .and_then(u64_of)
                        .filter(|t| *t > 0)
                });
            match time.and_then(|t| i64::try_from(t).ok()) {
                Some(nanos) => event.time = EventTime::Absolute { unix_nanos: nanos },
                None => event.parse_quality = ParseQuality::Partial,
            }
            event.severity = r
                .get("severityNumber")
                .and_then(u64_of)
                .and_then(severity_of);
            let number = r
                .get("severityNumber")
                .and_then(u64_of)
                .map(|n| n.to_string());
            event.native_severity = r
                .get("severityText")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or(number.as_deref());
            let resource_attrs = key_values(resource.get("attributes"));
            let service = resource_attrs
                .iter()
                .find(|(k, _)| *k == "service.name")
                .and_then(|(_, v)| v.get("stringValue")?.as_str());
            event.component = scope
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or(service);
            let pid = resource_attrs
                .iter()
                .find(|(k, _)| *k == "process.pid")
                .and_then(|(_, v)| any_value(v));
            if let Some(AttrValue::Int(p)) = pid {
                event.process_id = u32::try_from(p).ok();
            }
            let record_attrs = key_values(r.get("attributes"));
            if let Some(AttrValue::Int(t)) = record_attrs
                .iter()
                .find(|(k, _)| *k == "thread.id")
                .and_then(|(_, v)| any_value(v))
            {
                event.thread_id = u32::try_from(t).ok();
            }
            let body = r.get("body").and_then(body_text);
            event.decoded_message = Some(body.as_deref().unwrap_or(""));
            event.search_fields = true;
            let lower = |k: &str| {
                r.get(k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_ascii_lowercase)
            };
            let trace = lower("traceId");
            let span_id = lower("spanId");
            let resource_keys: Vec<String> = resource_attrs
                .iter()
                .take(MAX_ATTRS)
                .map(|(k, _)| format!("resource.{k}"))
                .collect();
            let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
            if let Some(t) = &trace {
                attributes.push(("trace_id", AttrValue::Str(t)));
            }
            if let Some(s) = &span_id {
                attributes.push(("span_id", AttrValue::Str(s)));
            }
            if let Some(f) = r
                .get("flags")
                .and_then(u64_of)
                .and_then(|f| i64::try_from(f).ok())
            {
                attributes.push(("trace_flags", AttrValue::Int(f)));
            }
            if let Some(name) = r
                .get("eventName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                attributes.push(("event_name", AttrValue::Str(name)));
            }
            for (k, v) in record_attrs.iter().take(MAX_ATTRS) {
                if let Some(a) = any_value(v) {
                    attributes.push((k, a));
                }
            }
            for (key, (_, v)) in resource_keys.iter().zip(&resource_attrs) {
                if let Some(a) = any_value(v) {
                    attributes.push((key, a));
                }
            }
            event.attributes = &attributes;
            out.accept(&event)?;
        }
        Ok(())
    }

    /// Removes `doc[..n]`, keeping offsets and line numbers of what remains.
    fn consume(&mut self, n: usize) {
        self.first_line += memchr::memchr_iter(b'\n', &self.doc[..n]).count() as u64;
        self.doc_start += n as u64;
        self.doc.drain(..n);
        self.scanned = 0;
        self.depth = 0;
        self.in_string = false;
        self.escape = false;
    }

    /// End of the document starting at `doc[0]`, if it is complete.
    fn scan(&mut self) -> Option<usize> {
        while self.scanned < self.doc.len() {
            let b = self.doc[self.scanned];
            self.scanned += 1;
            if self.in_string {
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == b'"' {
                    self.in_string = false;
                }
                continue;
            }
            match b {
                b'"' => self.in_string = true,
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        return Some(self.scanned);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

impl EventParser for OtlpParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if self.doc.is_empty() {
            self.doc_start = record.span.byte_start;
            self.first_line = record.line;
        }
        self.doc.extend_from_slice(record.bytes);
        loop {
            // Leading text that does not open a document is not OTLP.
            let start = self.doc.iter().position(|b| !b.is_ascii_whitespace());
            match start {
                None => {
                    if record.terminator_len > 0 {
                        // Blank: belongs to nothing (only whitespace, tolerated as a gap
                        // when empty; otherwise an unparsed piece).
                        let all = self.doc.len();
                        self.unparsed(0, all, out)?;
                        self.doc.clear();
                    }
                    return Ok(());
                }
                Some(s) if self.doc[s] != b'{' => {
                    match memchr::memchr(b'{', &self.doc[s..]) {
                        Some(p) => {
                            self.unparsed(0, s + p, out)?;
                            self.consume(s + p);
                            continue;
                        }
                        // Stray text: kept whole until its line ends.
                        None if record.terminator_len > 0 => {
                            let all = self.doc.len();
                            self.unparsed(0, all, out)?;
                            self.doc.clear();
                            self.consume(0);
                            return Ok(());
                        }
                        None => return Ok(()),
                    }
                }
                Some(_) => {}
            }
            let Some(end) = self.scan() else { break };
            // Whitespace after a document belongs to its last event.
            let mut cut = end;
            while cut < self.doc.len() && self.doc[cut].is_ascii_whitespace() {
                cut += 1;
            }
            self.emit_document(end, cut, out)?;
            self.consume(cut);
            if self.doc.is_empty() {
                return Ok(());
            }
        }
        if self.doc.len() > MAX_DOC_LEN {
            let all = self.doc.len();
            self.unparsed(0, all, out)?;
            self.doc.clear();
            self.consume(0);
            return Ok(());
        }
        // The document continues on the next line: its terminator is inside it.
        match record.terminator_len {
            2 => self.doc.extend_from_slice(b"\r\n"),
            1 => self.doc.push(b'\n'),
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        if !self.doc.is_empty() {
            // An unterminated document; terminators added by `push` after the file's last
            // line are not in the file.
            let mut end = self.doc.len();
            while end > 0 && matches!(self.doc[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            self.unparsed(0, end, out)?;
            self.doc.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_skip_keys_inside_strings() {
        let doc = br#"{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"body":{"stringValue":"\"logRecords\":[1]"}},{"a":[1,{"b":2}]}]}]}]}"#;
        let r = record_ranges(doc);
        assert_eq!(r.len(), 2);
        assert_eq!(&doc[r[1].0..r[1].1], br#"{"a":[1,{"b":2}]}"#);
        assert!(record_ranges(br#"{"logRecords":null,"x":[{}]}"#).is_empty());
    }

    #[test]
    fn coverage_counts_valid_documents_only() {
        let doc = br#"{"resourceLogs":[{"scopeLogs":[{"logRecords":[]}]}]}"#;
        assert_eq!(coverage(doc), (doc.len(), 0));
        let mut mixed = doc.to_vec();
        mixed.extend_from_slice(b"\nplain text\n");
        assert_eq!(coverage(&mixed), (doc.len(), 10));
        // Text inside a document makes it invalid; a cut document still counts.
        let broken = br#"{"resourceLogs":[ plain text ]}"#;
        assert_eq!(coverage(broken), (0, broken.len()));
        assert_eq!(coverage(&doc[..20]), (20, 0));
    }

    #[test]
    fn severities_and_values() {
        assert_eq!(severity_of(9), Some(Severity::Info));
        assert_eq!(severity_of(17), Some(Severity::Error));
        assert_eq!(severity_of(0), None);
        let v: Value = serde_json::from_str(r#"{"intValue":"10"}"#).unwrap();
        assert_eq!(any_value(&v), Some(AttrValue::Int(10)));
        let b: Value = serde_json::from_str(r#"{"kvlistValue":{"values":[]}}"#).unwrap();
        assert_eq!(body_text(&b).as_deref(), Some(r#"{"values":[]}"#));
    }

    #[test]
    fn the_body_is_found_in_the_bytes_of_its_event() {
        // A later record's piece: the end of the previous scope, then the record.
        let piece = br#"]},{"scope":{"name":"s"},"logRecords":[{"attributes":[{"key":"body","value":{"stringValue":"no"}}],"body":{"stringValue":"a \"b\" body:"},"timeUnixNano":"1"}"#;
        assert_eq!(record_body(piece).as_deref(), Some(r#"a "b" body:"#));
        assert_eq!(
            record_body(br#"{"body":{"intValue":"3"}}"#).as_deref(),
            Some("3")
        );
        assert_eq!(record_body(br#"{"severityText":"body"}"#), None);
    }
}
