//! JUnit XML backend (M10e, ADR-0033): test reports written by CTest (`--output-junit`),
//! Maven Surefire, Gradle, pytest and others: `<testsuites>` / `<testsuite>` holding
//! `<testcase>` elements with optional `<failure>`, `<error>` and `<skipped>` children.
//!
//! The whole report is collected (up to 64 MiB), then every `<testcase>` element
//! becomes one event at its byte range (CDATA sections and comments skipped while looking
//! for its end); the XML around the test cases joins the neighbouring one so that events tile
//! the file.
//!
//! Outcome: `error`, `failure` (errors), `skipped` (or CTest's `status="disabled"` /
//! `"notrun"`), otherwise `passed`. Component: `classname`, else the suite's name. Message:
//! the test name, the failure message and the failure text. Time: the enclosing suite's
//! `timestamp` (local, no zone: a partial time). Attributes: `test.name`, `test.outcome`,
//! `test.seconds`, `test.suite`, `test.file`, `test.line`.

use logscope_model::{
    AttrValue, ClockId, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime, RawSpan,
    Result, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const JUNIT_FORMAT_ID: &str = "junit";
const MAX_DOC_LEN: usize = 64 * 1024 * 1024;

/// XML text with the predefined and numeric references decoded.
fn unescape(s: &[u8]) -> String {
    let text = String::from_utf8_lossy(s);
    if !text.contains('&') {
        return text.into_owned();
    }
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#10;", "\n")
        .replace("&#13;", "\r")
        .replace("&#9;", "\t")
        .replace("&amp;", "&")
}

/// Value of `name="..."` or `name='...'` in a start tag.
fn attr<'a>(tag: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let mut from = 0;
    loop {
        let at = memchr::memmem::find(&tag[from..], name.as_bytes())? + from;
        let before_ok = at > 0 && tag[at - 1].is_ascii_whitespace();
        let after = at + name.len();
        if before_ok && tag.get(after) == Some(&b'=') {
            let q = *tag.get(after + 1)?;
            if q == b'"' || q == b'\'' {
                let end = memchr::memchr(q, &tag[after + 2..])? + after + 2;
                return Some(&tag[after + 2..end]);
            }
        }
        from = after;
    }
}

/// End of the markup starting at `i` if it is a comment or a CDATA section.
fn skip_special(doc: &[u8], i: usize) -> Option<usize> {
    if doc[i..].starts_with(b"<!--") {
        return Some(memchr::memmem::find(&doc[i..], b"-->").map_or(doc.len(), |e| i + e + 3));
    }
    if doc[i..].starts_with(b"<![CDATA[") {
        return Some(memchr::memmem::find(&doc[i..], b"]]>").map_or(doc.len(), |e| i + e + 3));
    }
    None
}

/// Byte ranges of the `<testcase>` elements, in order.
fn testcase_ranges(doc: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(lt) = memchr::memchr(b'<', &doc[i..]) {
        i += lt;
        if let Some(end) = skip_special(doc, i) {
            i = end;
            continue;
        }
        let is_case = doc[i..].starts_with(b"<testcase")
            && doc
                .get(i + 9)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !is_case {
            i += 1;
            continue;
        }
        let Some(gt) = memchr::memchr(b'>', &doc[i..]).map(|g| i + g) else {
            break;
        };
        if doc[gt - 1] == b'/' {
            out.push((i, gt + 1));
            i = gt + 1;
            continue;
        }
        // Find `</testcase>`, skipping CDATA and comments.
        let mut j = gt + 1;
        let mut end = None;
        while let Some(lt) = memchr::memchr(b'<', &doc[j..]) {
            j += lt;
            if let Some(e) = skip_special(doc, j) {
                j = e;
                continue;
            }
            if doc[j..].starts_with(b"</testcase>") {
                end = Some(j + 11);
                break;
            }
            j += 1;
        }
        match end {
            Some(e) => {
                out.push((i, e));
                i = e;
            }
            None => break,
        }
    }
    out
}

/// Start tag of the first `<name` element in `s` (up to its `>`).
fn start_tag<'a>(s: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let open = format!("<{name}");
    let mut from = 0;
    loop {
        let at = memchr::memmem::find(&s[from..], open.as_bytes())? + from;
        let next = s.get(at + open.len())?;
        if next.is_ascii_whitespace() || *next == b'>' || *next == b'/' {
            let gt = memchr::memchr(b'>', &s[at..])? + at;
            return Some(&s[at..=gt]);
        }
        from = at + 1;
    }
}

/// Text content of the first `<name>...</name>` (CDATA unwrapped), if any.
fn element_body(s: &[u8], name: &str) -> Option<String> {
    let tag = start_tag(s, name)?;
    if tag.ends_with(b"/>") {
        return None;
    }
    let start = memchr::memmem::find(s, tag)? + tag.len();
    let close = format!("</{name}>");
    let end = memchr::memmem::find(&s[start..], close.as_bytes())? + start;
    let body = &s[start..end];
    let text = match (
        memchr::memmem::find(body, b"<![CDATA["),
        memchr::memmem::rfind(body, b"]]>"),
    ) {
        (Some(a), Some(b)) if b > a => String::from_utf8_lossy(&body[a + 9..b]).into_owned(),
        _ => unescape(body),
    };
    Some(text.trim().to_owned())
}

/// `YYYY-MM-DDThh:mm:ss[.fff]` without a zone: a partial time and its year.
fn local_time(s: &str) -> Option<(PartialTime, i64)> {
    let dt: jiff::civil::DateTime = s.parse().ok()?;
    let t = PartialTime::from_date_time(
        ClockId::SOURCE_WALL,
        dt.month() as u8,
        dt.day() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
        dt.second() as u8,
        dt.subsec_nanosecond() as u32,
    )
    .ok()?;
    Some((t, i64::from(dt.year())))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct JunitBackend;

impl FormatBackend for JunitBackend {
    fn id(&self) -> &'static str {
        JUNIT_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let head = sample
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(sample)
            .trim_ascii_start();
        if head.first() != Some(&b'<') {
            return DetectionResult::new(0.0, "not XML");
        }
        let suites = memchr::memmem::find_iter(sample, b"<testsuite").count();
        let cases = memchr::memmem::find_iter(sample, b"<testcase").count();
        if suites == 0 || cases == 0 {
            return DetectionResult::new(0.0, "no testsuite/testcase element");
        }
        // Text after the root element's end tag is not part of the report. Text inside it is
        // character data of the document.
        let root_end = [&b"</testsuites>"[..], b"</testsuite>"]
            .iter()
            .filter_map(|t| memchr::memmem::rfind(head, t).map(|p| p + t.len()))
            .max()
            .unwrap_or(head.len());
        let after = head[root_end..]
            .iter()
            .filter(|b| !b.is_ascii_whitespace())
            .count();
        DetectionResult::new(
            0.98 * root_end as f32 / (root_end + after) as f32,
            format!("{cases} <testcase> element(s) in a JUnit report, {after} byte(s) after it"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(JUNIT_FORMAT_ID, &[])?;
        Ok(Box::new(JunitParser {
            doc: Vec::new(),
            start: 0,
            first_line: 0,
            last_terminator: 0,
        }))
    }
}

struct JunitParser {
    doc: Vec<u8>,
    start: u64,
    first_line: u64,
    last_terminator: u8,
}

impl JunitParser {
    fn piece(&self, a: usize, b: usize) -> (RawSpan, LineRange) {
        let first = self.first_line + memchr::memchr_iter(b'\n', &self.doc[..a]).count() as u64;
        let last = first + memchr::memchr_iter(b'\n', &self.doc[a..b]).count() as u64;
        (
            RawSpan {
                byte_start: self.start + a as u64,
                byte_len: (b - a) as u32,
                segment: 0,
            },
            LineRange {
                start: first,
                end: last,
            },
        )
    }
}

impl EventParser for JunitParser {
    fn push(&mut self, record: &InputRecord<'_>, _out: &mut dyn EventSink) -> Result<()> {
        if self.doc.is_empty() {
            self.start = record.span.byte_start;
            self.first_line = record.line;
        } else if record.span.segment == 0 {
            match self.last_terminator {
                2 => self.doc.extend_from_slice(b"\r\n"),
                1 => self.doc.push(b'\n'),
                _ => {}
            }
        }
        self.doc.extend_from_slice(record.bytes);
        self.last_terminator = record.terminator_len;
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        if self.doc.is_empty() {
            return Ok(());
        }
        let doc = &self.doc;
        let ranges = if doc.len() <= MAX_DOC_LEN {
            testcase_ranges(doc)
        } else {
            Vec::new()
        };
        if ranges.is_empty() {
            let (span, lines) = self.piece(0, doc.len());
            return out.accept(&ParsedEvent::text(span, lines, doc, ParseQuality::Unparsed));
        }
        let n = ranges.len();
        for (i, (a, b)) in ranges.iter().enumerate() {
            let start = if i == 0 { 0 } else { ranges[i - 1].1 };
            let stop = if i + 1 == n { doc.len() } else { *b };
            let (span, lines) = self.piece(start, stop);
            let raw = &doc[start..stop];
            let case = &doc[*a..*b];
            let mut event = ParsedEvent::text(span, lines, raw, ParseQuality::Full);
            let tag = start_tag(case, "testcase").unwrap_or(case);
            let text = |v: Option<&[u8]>| v.map(unescape);
            let name = text(attr(tag, "name"));
            let classname = text(attr(tag, "classname"));
            let status = text(attr(tag, "status"));
            // The suite enclosing this test case: the last `<testsuite` before it.
            let suite_tag = memchr::memmem::rfind_iter(&doc[..*a], b"<testsuite")
                .find(|s| {
                    doc.get(s + 10)
                        .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
                })
                .and_then(|s| start_tag(&doc[s..], "testsuite"));
            let suite = suite_tag.and_then(|t| attr(t, "name")).map(unescape);
            let failure = start_tag(case, "failure").map(|t| ("failure", t));
            let error = start_tag(case, "error").map(|t| ("error", t));
            let skipped = start_tag(case, "skipped").map(|t| ("skipped", t));
            let outcome = match (error, failure, skipped, status.as_deref()) {
                (Some(_), _, _, _) => "error",
                (_, Some(_), _, _) => "failure",
                (_, _, Some(_), _) | (_, _, _, Some("disabled" | "notrun")) => "skipped",
                _ => "passed",
            };
            let detail = error.or(failure).or(skipped);
            let reason = detail.and_then(|(_, t)| attr(t, "message")).map(unescape);
            let body = detail.and_then(|(kind, _)| element_body(case, kind));
            event.severity = Some(match outcome {
                "error" | "failure" => Severity::Error,
                _ => Severity::Info,
            });
            event.native_severity = Some(outcome);
            event.component = classname
                .as_deref()
                .filter(|c| !c.is_empty())
                .or(suite.as_deref());
            let mut message = name.clone().unwrap_or_default();
            if let Some(r) = &reason {
                message.push_str(": ");
                message.push_str(r);
            }
            if let Some(b) = body.as_deref().filter(|b| !b.is_empty()) {
                message.push('\n');
                message.push_str(b);
            }
            event.decoded_message = Some(&message);
            let mut attributes: Vec<(&str, AttrValue<'_>)> =
                vec![("test.outcome", AttrValue::Str(outcome))];
            if let Some(n) = &name {
                attributes.push(("test.name", AttrValue::Str(n)));
            }
            if let Some(s) = text(attr(tag, "time")).and_then(|t| t.parse::<f64>().ok()) {
                attributes.push(("test.seconds", AttrValue::Float(s)));
            }
            if let Some(s) = &suite {
                attributes.push(("test.suite", AttrValue::Str(s)));
            }
            let file = text(attr(tag, "file"));
            if let Some(f) = &file {
                attributes.push(("test.file", AttrValue::Str(f)));
            }
            if let Some(l) = text(attr(tag, "line")).and_then(|l| l.parse::<i64>().ok()) {
                attributes.push(("test.line", AttrValue::Int(l)));
            }
            if let Some((t, year)) = suite_tag
                .and_then(|t| attr(t, "timestamp"))
                .map(unescape)
                .and_then(|s| local_time(&s))
            {
                event.time = EventTime::Partial(t);
                attributes.push(("time.year", AttrValue::Int(year)));
            }
            event.attributes = &attributes;
            out.accept(&event)?;
        }
        self.doc.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testcases_skip_cdata_and_comments() {
        let doc = br#"<testsuite name="s"><!-- <testcase name="no"/> --><testcase name="a"/><testcase name="b"><failure><![CDATA[x </testcase> y]]></failure></testcase></testsuite>"#;
        let r = testcase_ranges(doc);
        assert_eq!(r.len(), 2);
        assert!(doc[r[1].0..r[1].1].ends_with(b"]]></failure></testcase>"));
        let case = &doc[r[1].0..r[1].1];
        assert_eq!(
            element_body(case, "failure").as_deref(),
            Some("x </testcase> y")
        );
        assert_eq!(
            attr(br#"<testcase classname='c' name="n &amp; m">"#, "name"),
            Some(&b"n &amp; m"[..])
        );
        assert_eq!(unescape(b"a &lt;b&gt; &amp;lt;"), "a <b> &lt;");
    }
}
