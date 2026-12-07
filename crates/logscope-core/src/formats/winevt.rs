//! Windows event log XML backend (M10c, ADR-0030): `wevtutil qe <log> /f:xml` or
//! `/f:RenderedXml`.
//!
//! wevtutil writes the `<Event>` elements one after the other with no line break, so a whole
//! export is one line, cut into segments by the framing when it is long. The parser
//! reassembles the bytes of a line across its segments and emits one event per
//! `<Event>...</Event>` element, at its own byte offset (segment 0), so events tile the line.
//! An element larger than [`MAX_EVENT_LEN`] is emitted as an unparsed piece.
//!
//! From `<System>`: `Provider Name` (component), `EventID`, `Level` (1 critical, 2 error,
//! 3 warning, 4 information, 5 verbose; 0 has no severity), `TimeCreated SystemTime` (UTC),
//! `Execution ProcessID` and `ThreadID`, `EventRecordID`, `Channel`, `Computer`. The message is
//! `RenderingInfo/Message` when the export is rendered, otherwise the `EventData` values as
//! `name=value` pairs. `EventData` values are also attributes (`data.<Name>`, at most 16).

use logscope_model::{
    AttrValue, EventTime, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const WINEVT_FORMAT_ID: &str = "winevt";
/// Namespace of the event schema, present on every exported `<Event>`.
const EVENT_NS: &[u8] = b"http://schemas.microsoft.com/win/2004/08/events/event";
/// Largest element kept as one event.
pub const MAX_EVENT_LEN: usize = 1024 * 1024;
const MAX_DATA: usize = 16;
const END: &[u8] = b"</Event>";

/// XML text with the predefined and numeric character references decoded.
fn unescape(s: &[u8]) -> String {
    let text = String::from_utf8_lossy(s);
    if !text.contains('&') {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest: &str = &text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';').filter(|s| *s <= 10) else {
            out.push('&');
            rest = after;
            continue;
        };
        let name = &after[..semi];
        let decoded = match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n if n.starts_with("#x") => u32::from_str_radix(&n[2..], 16)
                .ok()
                .and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text of the first `<tag ...>text</tag>` in `s`.
fn element_text<'a>(s: &'a [u8], tag: &str) -> Option<&'a [u8]> {
    let open = format!("<{tag}");
    let mut from = 0;
    loop {
        let at = memchr::memmem::find(&s[from..], open.as_bytes())? + from;
        let after = at + open.len();
        match s.get(after) {
            Some(b'>') => {
                let start = after + 1;
                let close = format!("</{tag}>");
                let end = memchr::memmem::find(&s[start..], close.as_bytes())? + start;
                return Some(&s[start..end]);
            }
            Some(b' ') => {
                let gt = memchr::memchr(b'>', &s[after..])? + after;
                if s[gt - 1] == b'/' {
                    return None;
                }
                let start = gt + 1;
                let close = format!("</{tag}>");
                let end = memchr::memmem::find(&s[start..], close.as_bytes())? + start;
                return Some(&s[start..end]);
            }
            _ => from = after,
        }
    }
}

/// Value of `name='...'` (or `"..."`) in the first `<tag ...>` of `s`.
fn attribute<'a>(s: &'a [u8], tag: &str, name: &str) -> Option<&'a [u8]> {
    let open = format!("<{tag} ");
    let at = memchr::memmem::find(s, open.as_bytes())?;
    let gt = memchr::memchr(b'>', &s[at..])? + at;
    let head = &s[at..gt];
    let key = format!(" {name}=");
    let k = memchr::memmem::find(head, key.as_bytes())? + key.len();
    let quote = *head.get(k)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let end = memchr::memchr(quote, &head[k + 1..])? + k + 1;
    Some(&head[k + 1..end])
}

/// `<Data Name='x'>value</Data>` elements of `EventData`, in order (unnamed ones get `""`).
/// The message of an event: its rendered `<Message>`, else its data as `name=value; ...`.
fn message_of(bytes: &[u8], data: &[(String, String)]) -> String {
    let rendered = memchr::memmem::find(bytes, b"<RenderingInfo")
        .and_then(|at| element_text(&bytes[at..], "Message"));
    match rendered {
        Some(m) => unescape(m),
        None => data
            .iter()
            .map(|(k, v)| {
                if k.is_empty() {
                    v.clone()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("; "),
    }
}

fn event_data(s: &[u8]) -> Vec<(String, String)> {
    let Some(start) = memchr::memmem::find(s, b"<EventData") else {
        return Vec::new();
    };
    let end = memchr::memmem::find(&s[start..], b"</EventData>").map_or(s.len(), |e| start + e);
    let block = &s[start..end];
    let mut out = Vec::new();
    let mut from = 0;
    while out.len() < MAX_DATA
        && let Some(at) = memchr::memmem::find(&block[from..], b"<Data")
    {
        let at = from + at;
        let Some(gt) = memchr::memchr(b'>', &block[at..]).map(|g| at + g) else {
            break;
        };
        let head = &block[at..=gt];
        let name = attribute(head, "Data", "Name")
            .map(unescape)
            .unwrap_or_default();
        if block[gt - 1] == b'/' {
            out.push((name, String::new()));
            from = gt + 1;
            continue;
        }
        let Some(close) = memchr::memmem::find(&block[gt..], b"</Data>").map(|c| gt + c) else {
            break;
        };
        out.push((name, unescape(&block[gt + 1..close])));
        from = close + 7;
    }
    out
}

fn severity_of(level: &str) -> Option<Severity> {
    match level {
        "1" => Some(Severity::Fatal),
        "2" => Some(Severity::Error),
        "3" => Some(Severity::Warn),
        "4" => Some(Severity::Info),
        "5" => Some(Severity::Debug),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WinevtBackend;

impl FormatBackend for WinevtBackend {
    fn id(&self) -> &'static str {
        WINEVT_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn search_message(&self, raw: &[u8]) -> Option<Vec<u8>> {
        Some(message_of(raw, &event_data(raw)).into_bytes())
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let events = memchr::memmem::find_iter(sample, b"<Event ").count();
        let with_ns = memchr::memmem::find_iter(sample, EVENT_NS).count();
        let systems = memchr::memmem::find_iter(sample, b"<System>").count();
        if events == 0 || with_ns == 0 {
            return DetectionResult::new(0.0, "no <Event> element of the Windows event schema");
        }
        let share = (with_ns.min(systems) as f32 / events as f32).min(1.0);
        // Share of the sample inside `<Event>` elements, against non-blank bytes outside.
        let (mut inside, mut outside, mut i) = (0, 0, 0);
        let non_blank = |s: &[u8]| s.iter().filter(|b| !b.is_ascii_whitespace()).count();
        while let Some(p) = memchr::memmem::find(&sample[i..], b"<Event ") {
            let start = i + p;
            let end = memchr::memmem::find(&sample[start..], END)
                .map_or(sample.len(), |e| start + e + END.len());
            outside += non_blank(&sample[i..start]);
            inside += end - start;
            i = end;
        }
        outside += non_blank(&sample[i..]);
        let cover = inside as f32 / (inside + outside) as f32;
        DetectionResult::new(
            0.98 * share * cover,
            format!(
                "{events} <Event> element(s), {with_ns} with the Windows event namespace, \
                 {outside} byte(s) outside them"
            ),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(WINEVT_FORMAT_ID, &[])?;
        Ok(Box::new(WinevtParser {
            carry: Vec::new(),
            carry_start: 0,
            line: 0,
        }))
    }
}

struct WinevtParser {
    /// Bytes of the current line not yet emitted, starting at `carry_start`.
    carry: Vec<u8>,
    carry_start: u64,
    line: u64,
}

impl WinevtParser {
    fn emit(&self, start: u64, bytes: &[u8], out: &mut dyn EventSink) -> Result<()> {
        let span = RawSpan {
            byte_start: start,
            byte_len: bytes.len() as u32,
            segment: 0,
        };
        let lines = LineRange::single(self.line);
        let is_event = bytes.ends_with(END) && memchr::memmem::find(bytes, b"<Event").is_some();
        if !is_event {
            return out.accept(&ParsedEvent::text(
                span,
                lines,
                bytes,
                ParseQuality::Unparsed,
            ));
        }
        let mut event = ParsedEvent::text(span, lines, bytes, ParseQuality::Full);
        let text = |v: Option<&[u8]>| v.map(unescape);
        let provider = text(attribute(bytes, "Provider", "Name"));
        let event_id = text(element_text(bytes, "EventID"));
        let level = text(element_text(bytes, "Level"));
        let record_id = text(element_text(bytes, "EventRecordID"));
        let channel = text(element_text(bytes, "Channel"));
        let computer = text(element_text(bytes, "Computer"));
        let rendered_level = memchr::memmem::find(bytes, b"<RenderingInfo")
            .and_then(|at| element_text(&bytes[at..], "Level"))
            .map(unescape);
        match text(attribute(bytes, "TimeCreated", "SystemTime"))
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
            .and_then(|t| i64::try_from(t.as_nanosecond()).ok())
        {
            Some(nanos) => event.time = EventTime::Absolute { unix_nanos: nanos },
            None => event.parse_quality = ParseQuality::Partial,
        }
        event.severity = level.as_deref().and_then(severity_of);
        event.native_severity = rendered_level.as_deref().or(level.as_deref());
        event.component = provider.as_deref().filter(|p| !p.is_empty());
        event.process_id =
            text(attribute(bytes, "Execution", "ProcessID")).and_then(|p| p.parse().ok());
        event.thread_id =
            text(attribute(bytes, "Execution", "ThreadID")).and_then(|p| p.parse().ok());
        let data = event_data(bytes);
        let message = message_of(bytes, &data);
        event.search_fields = true;
        event.decoded_message = Some(&message);
        let data_keys: Vec<String> = data.iter().map(|(k, _)| format!("data.{k}")).collect();
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::with_capacity(5 + data.len());
        if let Some(id) = &event_id {
            match id.parse::<i64>() {
                Ok(n) => attributes.push(("winevt.event_id", AttrValue::Int(n))),
                Err(_) => attributes.push(("winevt.event_id", AttrValue::Str(id))),
            }
        }
        if let Some(c) = &channel {
            attributes.push(("winevt.channel", AttrValue::Str(c)));
        }
        if let Some(c) = &computer {
            attributes.push(("winevt.computer", AttrValue::Str(c)));
        }
        if let Some(r) = record_id.as_deref().and_then(|r| r.parse::<i64>().ok()) {
            attributes.push(("winevt.record_id", AttrValue::Int(r)));
        }
        for (key, (name, value)) in data_keys.iter().zip(&data) {
            if !name.is_empty() {
                attributes.push((key, AttrValue::Str(value)));
            }
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    /// Emits every complete `<Event>` element of the carry.
    fn drain(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let mut from = 0;
        while let Some(end) = memchr::memmem::find(&self.carry[from..], END) {
            let end = from + end + END.len();
            self.emit(self.carry_start + from as u64, &self.carry[from..end], out)?;
            from = end;
        }
        // An element too large to keep: emitted as an unparsed piece.
        if self.carry.len() - from > MAX_EVENT_LEN {
            self.emit(self.carry_start + from as u64, &self.carry[from..], out)?;
            from = self.carry.len();
        }
        self.carry.drain(..from);
        self.carry_start += from as u64;
        Ok(())
    }

    /// End of a line: what remains is not an event.
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        if !self.carry.is_empty() {
            let rest = std::mem::take(&mut self.carry);
            self.emit(self.carry_start, &rest, out)?;
        }
        Ok(())
    }
}

impl EventParser for WinevtParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if record.span.segment == 0 {
            self.flush(out)?;
            self.carry_start = record.span.byte_start;
            self.line = record.line;
        }
        self.carry.extend_from_slice(record.bytes);
        self.drain(out)?;
        // The last segment of a line carries the line's terminator (or ends the stream).
        if record.terminator_len > 0 {
            self.flush(out)?;
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

pub const WINEVT_JSON_FORMAT_ID: &str = "winevt-json";

/// Windows events as JSON lines (`Get-WinEvent | ForEach-Object { $_ | ConvertTo-Json
/// -Compress }`), read by the JSON Lines parser (see `jsonl::winevent_parser`).
#[derive(Debug, Clone, Copy, Default)]
pub struct WinevtJsonBackend;

impl FormatBackend for WinevtJsonBackend {
    fn id(&self) -> &'static str {
        WINEVT_JSON_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut entries = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if super::jsonl::is_winevent_entry(line) {
                entries += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        DetectionResult::new(
            0.99 * entries as f32 / total as f32,
            format!("{entries}/{total} lines are Windows events (ProviderName, TimeCreated, Id)"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(WINEVT_JSON_FORMAT_ID, &[])?;
        Ok(super::jsonl::winevent_parser())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &[u8] = b"<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Service Control Manager' Guid='{555908d1-a6d7-4695-8e1e-26931d2012f4}' EventSourceName='Service Control Manager'/><EventID Qualifiers='49152'>7000</EventID><Version>0</Version><Level>2</Level><Task>0</Task><Opcode>0</Opcode><Keywords>0x8080000000000000</Keywords><TimeCreated SystemTime='2026-11-20T10:00:01.1234567Z'/><EventRecordID>4242</EventRecordID><Correlation/><Execution ProcessID='812' ThreadID='4720'/><Channel>System</Channel><Computer>WS-01</Computer><Security/></System><EventData><Data Name='param1'>Orders &amp; Billing</Data><Data Name='param2'>%%1053</Data><Binary>4F00</Binary></EventData></Event>";

    #[test]
    fn fields_of_an_event() {
        assert_eq!(
            attribute(EVENT, "Provider", "Name"),
            Some(&b"Service Control Manager"[..])
        );
        assert_eq!(element_text(EVENT, "EventID"), Some(&b"7000"[..]));
        assert_eq!(element_text(EVENT, "Level"), Some(&b"2"[..]));
        assert_eq!(
            attribute(EVENT, "Execution", "ThreadID"),
            Some(&b"4720"[..])
        );
        assert_eq!(element_text(EVENT, "Correlation"), None);
        let data = event_data(EVENT);
        assert_eq!(data[0], ("param1".into(), "Orders & Billing".into()));
        assert_eq!(data[1], ("param2".into(), "%%1053".into()));
        assert_eq!(
            unescape(b"a &lt;b&gt; &#233; &#x41; &bogus; &"),
            "a <b> \u{e9} A &bogus; &"
        );
    }

    #[test]
    fn probe_needs_the_event_namespace() {
        assert!(WinevtBackend.probe(EVENT).score > 0.9);
        assert_eq!(WinevtBackend.probe(b"<Event><System/></Event>").score, 0.0);
        assert_eq!(WinevtBackend.probe(b"plain text\n").score, 0.0);
        let mut quoted = b"plain text\n".repeat(EVENT.len() / 3);
        quoted.extend_from_slice(EVENT);
        assert!(WinevtBackend.probe(&quoted).score < 0.3);
    }
}
