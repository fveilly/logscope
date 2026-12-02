//! CTest backend (M10e, ADR-0033): what `ctest` prints, checked on CTest 4.1.
//!
//! - `2/4 Test #2: integration_fail .................***Failed    0.02 sec`: one event, the
//!   test name as component; outcome `Passed`, `Failed`, `Timeout`, `Not Run (Disabled)`,
//!   `Exception: ...` as `test.outcome`; failures, timeouts and exceptions are errors.
//!   `test.number` and `test.seconds` are attributes.
//! - `33% tests passed, 2 tests failed out of 3`: one event with the counts, an error when
//!   any test failed.
//!
//! With ten tests or more, CTest pads the counts and the test number (` 1/12 Test  #1:`).
//!
//! `Start` lines, the project line and the lists after the summary are unparsed.

use std::ops::Range;

use logscope_model::{AttrValue, LineRange, ParseQuality, ParsedEvent, Result, Severity};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const CTEST_FORMAT_ID: &str = "ctest";

/// Test number, name range, outcome range (without `***`), seconds.
type ResultLine = (i64, Range<usize>, Range<usize>, Option<f64>);

/// A result line of one test.
fn result_line(line: &[u8]) -> Option<ResultLine> {
    let s = std::str::from_utf8(line).ok()?;
    let slash = s.find('/')?;
    if slash == 0 || !s[..slash].trim_start().bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // `Test #2:`, or `Test  #2:` when the largest test number has more digits.
    let rest = s[s.find(" Test ")? + 6..].trim_start_matches(' ');
    let hash = s.len() - rest.strip_prefix('#')?.len();
    let colon = s[hash..].find(": ")? + hash;
    let number: i64 = s[hash..colon].parse().ok()?;
    let name_start = colon + 2;
    let name_end = s[name_start..].find(' ')? + name_start;
    // A run of dots, then optional `***`, the outcome and the time.
    let after = &s[name_end..];
    let dots = after.trim_start_matches(' ');
    if !dots.starts_with('.') {
        return None;
    }
    let outcome_at = name_end + (after.len() - dots.len()) + dots.find(|c: char| c != '.')?;
    let outcome_at = outcome_at + (s[outcome_at..].len() - s[outcome_at..].trim_start().len());
    let outcome_at = outcome_at
        + if s[outcome_at..].starts_with("***") {
            3
        } else {
            0
        };
    let sec = s.rfind(" sec")?;
    let before_sec = s[..sec].trim_end();
    let time_at = before_sec.rfind(' ')? + 1;
    let seconds = before_sec[time_at..].parse().ok();
    let outcome_end = s[..time_at].trim_end().len();
    (outcome_end > outcome_at).then_some((
        number,
        name_start..name_end,
        outcome_at..outcome_end,
        seconds,
    ))
}

/// `33% tests passed, 2 tests failed out of 3`: failed and total.
fn summary_line(line: &[u8]) -> Option<(i64, i64)> {
    let s = std::str::from_utf8(line).ok()?;
    let rest = s.split_once("% tests passed, ")?.1;
    let (failed, total) = rest.split_once(" tests failed out of ")?;
    Some((failed.trim().parse().ok()?, total.trim().parse().ok()?))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CtestBackend;

impl FormatBackend for CtestBackend {
    fn id(&self) -> &'static str {
        CTEST_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "2"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let (mut total, mut matched, mut strong) = (0u32, 0u32, false);
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if result_line(line).is_some() || summary_line(line).is_some() {
                matched += 1;
                strong = true;
            } else if line.starts_with(b"Test project ")
                || line.trim_ascii_start().starts_with(b"Start ")
            {
                matched += 1;
            }
        }
        if total == 0 || !strong {
            return DetectionResult::new(0.0, "no CTest result line");
        }
        DetectionResult::new(
            0.9 * (1.5 * matched as f32 / total as f32).min(1.0),
            format!("{matched}/{total} lines of CTest output"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(CTEST_FORMAT_ID, &[])?;
        Ok(Box::new(CtestParser))
    }
}

struct CtestParser;

impl EventParser for CtestParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let lines = LineRange::single(record.line);
        if record.span.segment == 0
            && let Some((number, name, outcome, seconds)) = result_line(line)
        {
            let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
            let o = std::str::from_utf8(&line[outcome.clone()]).unwrap_or("");
            let failed =
                o.starts_with("Failed") || o.starts_with("Timeout") || o.starts_with("Exception");
            event.severity = Some(if failed {
                Severity::Error
            } else {
                Severity::Info
            });
            event.native_severity = Some(o);
            let component = std::str::from_utf8(&line[name]).ok();
            let message = match seconds {
                Some(s) => format!("{} {o} ({s} sec)", component.unwrap_or("")),
                None => format!("{} {o}", component.unwrap_or("")),
            };
            event.component = component;
            event.decoded_message = Some(&message);
            let mut attributes = vec![
                ("test.outcome", AttrValue::Str(o)),
                ("test.number", AttrValue::Int(number)),
            ];
            if let Some(s) = seconds {
                attributes.push(("test.seconds", AttrValue::Float(s)));
            }
            event.attributes = &attributes;
            return out.accept(&event);
        }
        if record.span.segment == 0
            && let Some((failed, total)) = summary_line(line)
        {
            let mut event = ParsedEvent::text(record.span, lines, line, ParseQuality::Full);
            event.severity = Some(if failed > 0 {
                Severity::Error
            } else {
                Severity::Info
            });
            let attributes = [
                ("tests.failed", AttrValue::Int(failed)),
                ("tests.total", AttrValue::Int(total)),
            ];
            event.attributes = &attributes;
            return out.accept(&event);
        }
        let quality = if record.span.segment > 0 {
            ParseQuality::Partial
        } else {
            ParseQuality::Unparsed
        };
        out.accept(&ParsedEvent::text(record.span, lines, line, quality))
    }

    fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_and_summary_lines() {
        let l = b"2/4 Test #2: integration_fail .................***Failed    0.02 sec";
        let (n, name, outcome, secs) = result_line(l).unwrap();
        assert_eq!(
            (n, &l[name], &l[outcome], secs),
            (2, &b"integration_fail"[..], &b"Failed"[..], Some(0.02))
        );
        let l = b"1/4 Test #1: unit_ok ..........................   Passed    0.02 sec";
        assert_eq!(&l[result_line(l).unwrap().2], b"Passed");
        let l = b"4/4 Test #4: disabled_one .....................***Not Run (Disabled)   0.00 sec";
        assert_eq!(&l[result_line(l).unwrap().2], b"Not Run (Disabled)");
        assert_eq!(
            summary_line(b"33% tests passed, 2 tests failed out of 3"),
            Some((2, 3))
        );
        let l = b" 1/12 Test  #1: parser_unit ......................   Passed    0.01 sec";
        let (n, name, _, _) = result_line(l).unwrap();
        assert_eq!((n, &l[name]), (1, &b"parser_unit"[..]));
        assert!(result_line(b"    Start 1: unit_ok").is_none());
        assert!(result_line(b"Test project C:/x/build").is_none());
    }
}
