//! Rust test harness backend (M10e, ADR-0033): what `cargo test` prints (libtest, human
//! format), checked on rustc 1.100.
//!
//! - `test tests::broken ... FAILED` (also `ok`, `ignored`, `ignored, <reason>`): one event,
//!   the test name as component, `test.outcome` attribute; FAILED is an error.
//! - `---- tests::broken stdout ----` opens the test's captured output, up to the next block,
//!   `failures:` or `test result:`: one error event, the test name then the panic
//!   (`thread '...' (id) panicked at src\lib.rs:17:9:` and its message), the location as
//!   `test.panic_file`, `test.panic_line`, `test.panic_column`.
//! - `test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out;
//!   finished in 0.00s`: one event with the counts as attributes, an error when FAILED.
//!
//! Every other line (`running 4 tests`, `Compiling`, the `failures:` list) is unparsed.

use std::ops::Range;

use logscope_model::{
    AttrValue, Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const LIBTEST_FORMAT_ID: &str = "libtest";
const MAX_GROUP_LEN: usize = 256 * 1024;

/// `test <name> ... <outcome>`: the name and outcome ranges.
fn test_line(line: &[u8]) -> Option<(Range<usize>, Range<usize>)> {
    let rest = line.strip_prefix(b"test ")?;
    let sep = memchr::memmem::rfind(rest, b" ... ")?;
    let outcome = 5 + sep + 5..line.len();
    let o = &line[outcome.clone()];
    let known =
        o == b"ok" || o == b"FAILED" || o.starts_with(b"ignored") || o.starts_with(b"bench:");
    (sep > 0 && known).then_some((5..5 + sep, outcome))
}

/// `---- <name> stdout ----` (or `stderr`): the name range.
fn block_header(line: &[u8]) -> Option<Range<usize>> {
    let rest = line.strip_prefix(b"---- ")?;
    let end = memchr::memmem::rfind(rest, b" stdout ----")
        .or_else(|| memchr::memmem::rfind(rest, b" stderr ----"))?;
    (end > 0 && end + 12 == rest.len()).then_some(5..5 + end)
}

/// Whether the run failed, the counts in order of appearance, the duration in seconds.
type ResultCounts = (bool, Vec<(&'static str, i64)>, Option<f64>);

/// Counts of a `test result:` line.
fn result_counts(line: &[u8]) -> Option<ResultCounts> {
    let rest = std::str::from_utf8(line.strip_prefix(b"test result: ")?).ok()?;
    let failed = rest.starts_with("FAILED.");
    if !failed && !rest.starts_with("ok.") {
        return None;
    }
    let mut counts = Vec::new();
    let mut seconds = None;
    for part in rest.split(';') {
        let words: Vec<&str> = part.split_whitespace().collect();
        if let [.., "finished", "in", t] = words.as_slice() {
            seconds = t.strip_suffix('s').and_then(|v| v.parse().ok());
            continue;
        }
        let (n, what) = match words.as_slice() {
            [.., n, "filtered", "out"] => (n, "filtered_out"),
            [.., n, what] => (n, *what),
            _ => continue,
        };
        let key = match what {
            "passed" => "tests.passed",
            "failed" => "tests.failed",
            "ignored" => "tests.ignored",
            "measured" => "tests.measured",
            "filtered_out" => "tests.filtered_out",
            _ => continue,
        };
        if let Ok(v) = n.parse() {
            counts.push((key, v));
        }
    }
    Some((failed, counts, seconds))
}

/// `thread '<name>' (<id>) panicked at <file>:<line>:<col>:`: file range, line, column.
fn panic_location(line: &[u8]) -> Option<(Range<usize>, i64, i64)> {
    if !line.starts_with(b"thread '") {
        return None;
    }
    let at = memchr::memmem::find(line, b" panicked at ")? + 13;
    let rest = line.get(at..)?.strip_suffix(b":")?;
    let mut parts = rest.rsplitn(3, |b| *b == b':');
    let col = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let ln = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let file = parts.next()?;
    (!file.is_empty()).then_some((at..at + file.len(), ln, col))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LibtestBackend;

impl FormatBackend for LibtestBackend {
    fn id(&self) -> &'static str {
        LIBTEST_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let (mut total, mut tests, mut results, mut blocks) = (0u32, 0u32, 0u32, 0u32);
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if test_line(line).is_some() {
                tests += 1;
            } else if result_counts(line).is_some() {
                results += 1;
            } else if block_header(line).is_some()
                || panic_location(line).is_some()
                || line == b"failures:"
                || (line.starts_with(b"running ")
                    && (line.ends_with(b" test") || line.ends_with(b" tests")))
                || line.trim_ascii_start().starts_with(b"Running ")
                || line.trim_ascii_start().starts_with(b"Doc-tests ")
            {
                blocks += 1;
            }
        }
        if total == 0 || results + tests == 0 || (results == 0 && tests < 2) {
            return DetectionResult::new(0.0, "no test result line");
        }
        let share = (1.5 * (tests + results + blocks) as f32 / total as f32).min(1.0);
        DetectionResult::new(
            0.9 * share,
            format!("{tests} test line(s), {results} result line(s) of the Rust test harness"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(LIBTEST_FORMAT_ID, &[])?;
        Ok(Box::new(LibtestParser { block: None }))
    }
}

/// The captured output of one test, up to the next block or section.
struct Block {
    start: u64,
    bytes: Vec<u8>,
    lines: LineRange,
    last_terminator: u8,
    name: Range<usize>,
    body_start: usize,
    panic: Option<(Range<usize>, i64, i64)>,
}

struct LibtestParser {
    block: Option<Block>,
}

impl LibtestParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(b) = self.block.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: b.start,
            byte_len: u32::try_from(b.bytes.len())
                .map_err(|_| Error::ResourceLimit("test output too large".into()))?,
            segment: 0,
        };
        let mut event = ParsedEvent::text(raw, b.lines, &b.bytes, ParseQuality::Full);
        event.severity = Some(Severity::Error);
        event.component = std::str::from_utf8(&b.bytes[b.name.clone()]).ok();
        let body = String::from_utf8_lossy(b.bytes[b.body_start.min(b.bytes.len())..].trim_ascii());
        let message = format!("{}: {body}", event.component.unwrap_or(""));
        event.decoded_message = Some(&message);
        let mut attributes: Vec<(&str, AttrValue<'_>)> =
            vec![("test.outcome", AttrValue::Str("failed"))];
        if let Some((file, line, col)) = &b.panic
            && let Ok(f) = std::str::from_utf8(&b.bytes[file.clone()])
        {
            attributes.push(("test.panic_file", AttrValue::Str(f)));
            attributes.push(("test.panic_line", AttrValue::Int(*line)));
            attributes.push(("test.panic_column", AttrValue::Int(*col)));
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn single(&self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let lines = LineRange::single(record.line);
        if record.span.segment > 0 {
            return out.accept(&ParsedEvent::text(
                record.span,
                lines,
                line,
                ParseQuality::Partial,
            ));
        }
        if let Some((name, outcome)) = test_line(line) {
            let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
            let o = std::str::from_utf8(&line[outcome.clone()]).unwrap_or("");
            event.severity = Some(if o == "FAILED" {
                Severity::Error
            } else {
                Severity::Info
            });
            event.native_severity = Some(o);
            event.message = name.start as u32..record.span.byte_len;
            event.component = std::str::from_utf8(&line[name]).ok();
            let word = if o == "FAILED" {
                "failed"
            } else if o.starts_with("ignored") {
                "ignored"
            } else if o.starts_with("bench") {
                "bench"
            } else {
                "passed"
            };
            let attributes = [("test.outcome", AttrValue::Str(word))];
            event.attributes = &attributes;
            return out.accept(&event);
        }
        if let Some((failed, counts, seconds)) = result_counts(line) {
            let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
            event.severity = Some(if failed {
                Severity::Error
            } else {
                Severity::Info
            });
            event.native_severity = Some(if failed { "FAILED" } else { "ok" });
            event.message = 13..record.span.byte_len;
            let mut attributes: Vec<(&str, AttrValue<'_>)> = counts
                .iter()
                .map(|(k, v)| (*k, AttrValue::Int(*v)))
                .collect();
            if let Some(s) = seconds {
                attributes.push(("tests.seconds", AttrValue::Float(s)));
            }
            event.attributes = &attributes;
            return out.accept(&event);
        }
        out.accept(&ParsedEvent::text(
            record.span,
            lines,
            line,
            ParseQuality::Unparsed,
        ))
    }
}

impl EventParser for LibtestParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let header = (record.span.segment == 0)
            .then(|| block_header(line))
            .flatten();
        let ends_block = header.is_some()
            || line == b"failures:"
            || line.starts_with(b"test result: ")
            || record.span.segment > 0;
        if let Some(b) = self.block.as_mut()
            && !ends_block
            && b.bytes.len() + line.len() + 2 <= MAX_GROUP_LEN
        {
            match b.last_terminator {
                2 => b.bytes.extend_from_slice(b"\r\n"),
                1 => b.bytes.push(b'\n'),
                _ => {}
            }
            let at = b.bytes.len();
            b.bytes.extend_from_slice(line);
            b.lines.end = record.line;
            b.last_terminator = record.terminator_len;
            if b.panic.is_none() {
                b.panic = panic_location(line).map(|(r, l, c)| (r.start + at..r.end + at, l, c));
            }
            return Ok(());
        }
        self.flush(out)?;
        match header {
            Some(name) => {
                self.block = Some(Block {
                    start: record.span.byte_start,
                    bytes: line.to_vec(),
                    lines: LineRange::single(record.line),
                    last_terminator: record.terminator_len,
                    name,
                    body_start: line.len(),
                    panic: None,
                });
                Ok(())
            }
            None => self.single(record, out),
        }
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_the_harness() {
        let l = b"test tests::broken ... FAILED";
        let (n, o) = test_line(l).unwrap();
        assert_eq!((&l[n], &l[o]), (&b"tests::broken"[..], &b"FAILED"[..]));
        let l = b"test src\\lib.rs - add (line 1) ... ok";
        assert_eq!(&l[test_line(l).unwrap().0], b"src\\lib.rs - add (line 1)");
        assert!(test_line(b"test result: ok. 1 passed").is_none());
        assert!(test_line(b"test case ... maybe").is_none());
        assert_eq!(
            &b"---- tests::panics stdout ----"
                [block_header(b"---- tests::panics stdout ----").unwrap()],
            b"tests::panics"
        );
        let (failed, counts, secs) = result_counts(
            b"test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s",
        )
        .unwrap();
        assert!(failed);
        assert_eq!(
            counts,
            [
                ("tests.passed", 1),
                ("tests.failed", 2),
                ("tests.ignored", 1),
                ("tests.measured", 0),
                ("tests.filtered_out", 0)
            ]
        );
        assert_eq!(secs, Some(0.0));
        let l = b"thread 'tests::broken' (44708) panicked at src\\lib.rs:17:9:";
        let (f, line, col) = panic_location(l).unwrap();
        assert_eq!((&l[f], line, col), (&b"src\\lib.rs"[..], 17, 9));
    }
}
