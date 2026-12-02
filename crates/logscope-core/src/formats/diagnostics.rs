//! Compiler diagnostics backend (M10e, ADR-0032): rustc and Cargo, GCC and Clang, MSVC.
//!
//! - rustc: `error[E0425]: message`, then ` --> file:line:col`, source excerpts with a `|`
//!   gutter, `help:` and `note:` sub-diagnostics, up to a blank line.
//! - GCC and Clang: `file:line[:col]: error|warning|note|fatal error: message [-Woption]`,
//!   then source and caret lines; context lines (`file: In function 'f':`, `In file included
//!   from ...`) open the diagnostic that follows.
//! - MSVC (and Clang's `-fdiagnostics-format=msvc`): `file(line[,col]): error C2065: message`;
//!   the message is in the system's language, the code is not.
//!
//! One event per diagnostic, its continuation lines and following `note:` lines included (the
//! cause chain stays with its error). Severity from the kind (error, fatal error, warning; note
//! and help as information); the file is the component; `diag.file`, `diag.line`,
//! `diag.column`, `diag.code` (`E0425`, `C2065`, `-Wformat=`) and `diag.tool` are attributes.
//! Other lines (`Compiling ...`, summaries, build tool output) are kept as unparsed events.

use std::ops::Range;

use logscope_model::{
    AttrValue, Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const DIAGNOSTICS_FORMAT_ID: &str = "diagnostics";
const MAX_GROUP_LEN: usize = 256 * 1024;
const KINDS: [&str; 6] = ["fatal error", "error", "warning", "note", "help", "remark"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Rustc,
    Gcc,
    Msvc,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Rustc => "rustc",
            Tool::Gcc => "gcc",
            Tool::Msvc => "msvc",
        }
    }
}

/// A diagnostic header. Ranges are relative to the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub tool: Tool,
    pub kind: &'static str,
    pub file: Option<Range<usize>>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub code: Option<Range<usize>>,
    pub message_start: usize,
}

fn number(s: &[u8]) -> Option<u32> {
    (!s.is_empty() && s.len() <= 9 && s.iter().all(u8::is_ascii_digit))
        .then(|| std::str::from_utf8(s).ok()?.parse().ok())
        .flatten()
}

fn kind_at(s: &[u8]) -> Option<&'static str> {
    KINDS.into_iter().find(|k| s.starts_with(k.as_bytes()))
}

/// rustc: `kind[CODE]: message` at the start of the line.
fn rustc_header(line: &[u8]) -> Option<Header> {
    let kind = kind_at(line)?;
    let mut i = kind.len();
    let mut code = None;
    if line.get(i) == Some(&b'[') {
        let close = line[i..].iter().position(|b| *b == b']')? + i;
        code = Some(i + 1..close);
        i = close + 1;
    }
    (line.get(i..i + 2) == Some(b": ")).then_some(Header {
        tool: Tool::Rustc,
        kind,
        file: None,
        line: None,
        column: None,
        code,
        message_start: i + 2,
    })
}

/// GCC and Clang: `file:line[:col]: kind: message [-Wopt]`.
fn gcc_header(line: &[u8]) -> Option<Header> {
    for kind in KINDS {
        let needle = format!(": {kind}: ");
        let Some(at) = memchr::memmem::find(line, needle.as_bytes()) else {
            continue;
        };
        let loc = &line[..at];
        let mut parts = loc.rsplitn(3, |b| *b == b':');
        let last = parts.next()?;
        let mid = parts.next()?;
        let (file, line_no, column) = match (number(mid), number(last), parts.next()) {
            (Some(l), Some(c), Some(f)) if !f.is_empty() => (f, l, Some(c)),
            (None, Some(l), _) => (&loc[..loc.len() - last.len() - 1], l, None),
            _ => continue,
        };
        if file.is_empty() {
            continue;
        }
        let message_start = at + needle.len();
        let code = (line.last() == Some(&b']'))
            .then(|| memchr::memrchr(b'[', &line[message_start..]).map(|p| message_start + p))
            .flatten()
            .filter(|p| line.get(p + 1) == Some(&b'-'))
            .map(|p| p + 1..line.len() - 1);
        return Some(Header {
            tool: Tool::Gcc,
            kind,
            file: Some(0..file.len()),
            line: Some(line_no),
            column,
            code,
            message_start,
        });
    }
    None
}

/// MSVC: `file(line[,col]): kind [CODE]: message` (also `) : ` as written by Clang).
fn msvc_header(line: &[u8]) -> Option<Header> {
    let close =
        memchr::memmem::find(line, b"): ").or_else(|| memchr::memmem::find(line, b") : "))?;
    let open = line[..close].iter().rposition(|b| *b == b'(')?;
    if open == 0 {
        return None;
    }
    let inner = &line[open + 1..close];
    let (line_no, column) = match inner.iter().position(|b| *b == b',') {
        Some(c) => (number(&inner[..c])?, Some(number(&inner[c + 1..])?)),
        None => (number(inner)?, None),
    };
    let mut i = close + if line[close + 1] == b':' { 3 } else { 4 };
    let kind = kind_at(&line[i..])?;
    i += kind.len();
    let mut code = None;
    if line.get(i) == Some(&b' ') {
        let end = line[i + 1..]
            .iter()
            .position(|b| *b == b':')
            .map(|p| i + 1 + p)?;
        let token = &line[i + 1..end];
        if token.is_empty() || !token.iter().all(u8::is_ascii_alphanumeric) {
            return None;
        }
        code = Some(i + 1..end);
        i = end;
    }
    if line.get(i) != Some(&b':') {
        return None;
    }
    let message_start = (i + 2).min(line.len());
    Some(Header {
        tool: Tool::Msvc,
        kind,
        file: Some(0..open),
        line: Some(line_no),
        column,
        code,
        message_start,
    })
}

/// Parses a diagnostic header, or `None`.
pub fn parse_header(line: &[u8]) -> Option<Header> {
    msvc_header(line)
        .or_else(|| gcc_header(line))
        .or_else(|| rustc_header(line))
}

/// rustc's ` --> file:line:col`: the file range and position.
fn rustc_location(line: &[u8]) -> Option<(Range<usize>, u32, Option<u32>)> {
    let start = line.iter().position(|b| *b != b' ')?;
    let rest = line.get(start..)?.strip_prefix(b"--> ")?;
    let from = start + 4;
    let mut parts = rest.rsplitn(3, |b| *b == b':');
    let c = number(parts.next()?)?;
    let l = number(parts.next()?)?;
    let file = parts.next()?;
    (!file.is_empty()).then_some((from..from + file.len(), l, Some(c)))
}

/// GCC context lines that open the next diagnostic.
fn is_context(line: &[u8]) -> bool {
    line.starts_with(b"In file included from ")
        || (line.starts_with(b"                 from ") && line.ends_with(b","))
        || (line.ends_with(b":")
            && (memchr::memmem::find(line, b": In ").is_some()
                || memchr::memmem::find(line, b": At top level").is_some()))
}

/// Source, gutter and caret lines after a GCC/Clang/MSVC diagnostic.
fn is_excerpt(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii_start();
    line.first().is_some_and(|b| *b == b' ' || *b == b'\t')
        || trimmed.first() == Some(&b'|')
        || trimmed
            .iter()
            .position(|b| !b.is_ascii_digit())
            .is_some_and(|p| p > 0 && trimmed[p..].starts_with(b" |"))
}

fn severity_of(kind: &str) -> Severity {
    match kind {
        "fatal error" => Severity::Fatal,
        "error" => Severity::Error,
        "warning" => Severity::Warn,
        _ => Severity::Info,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DiagnosticsBackend;

impl FormatBackend for DiagnosticsBackend {
    fn id(&self) -> &'static str {
        DIAGNOSTICS_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut located = 0u32;
        let mut related = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            let header = parse_header(line);
            if rustc_location(line).is_some() || header.as_ref().is_some_and(|h| h.file.is_some()) {
                located += 1;
            }
            if header.is_some() || is_excerpt(line) || is_context(line) {
                related += 1;
            }
        }
        if total == 0 || located == 0 {
            return DetectionResult::new(0.0, "no located compiler diagnostic");
        }
        // Build output mixes diagnostics with progress lines: the share is boosted.
        let share = (1.5 * related as f32 / total as f32).min(1.0);
        DetectionResult::new(
            0.9 * share,
            format!("{located} located diagnostic(s), {related}/{total} diagnostic lines"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(DIAGNOSTICS_FORMAT_ID, &[])?;
        Ok(Box::new(DiagnosticsParser { pending: None }))
    }
}

struct Pending {
    start: u64,
    bytes: Vec<u8>,
    lines: LineRange,
    last_terminator: u8,
    /// Offset of the header line in `bytes` (after context lines), and the header.
    header_at: usize,
    header: Option<Header>,
    /// rustc's location, relative to `bytes`.
    location: Option<(Range<usize>, u32, Option<u32>)>,
}

struct DiagnosticsParser {
    pending: Option<Pending>,
}

impl DiagnosticsParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: p.start,
            byte_len: u32::try_from(p.bytes.len())
                .map_err(|_| Error::ResourceLimit("diagnostic too large".into()))?,
            segment: 0,
        };
        let Some(h) = &p.header else {
            // Context lines that no diagnostic followed.
            return out.accept(&ParsedEvent::text(
                raw,
                p.lines,
                &p.bytes,
                ParseQuality::Unparsed,
            ));
        };
        let mut event = ParsedEvent::text(raw, p.lines, &p.bytes, ParseQuality::Full);
        let at = p.header_at;
        let text = |r: &Range<usize>| std::str::from_utf8(&p.bytes[r.start + at..r.end + at]).ok();
        let (file, line, column) = match (&h.file, &p.location) {
            (Some(f), _) => (text(f), h.line, h.column),
            (None, Some((f, l, c))) => {
                (std::str::from_utf8(&p.bytes[f.clone()]).ok(), Some(*l), *c)
            }
            (None, None) => (None, None, None),
        };
        event.severity = Some(severity_of(h.kind));
        event.native_severity = Some(h.kind);
        event.component = file;
        event.message = (at + h.message_start).min(p.bytes.len()) as u32..raw.byte_len;
        let mut attributes: Vec<(&str, AttrValue<'_>)> =
            vec![("diag.tool", AttrValue::Str(h.tool.name()))];
        if let Some(f) = file {
            attributes.push(("diag.file", AttrValue::Str(f)));
        }
        if let Some(l) = line {
            attributes.push(("diag.line", AttrValue::Int(i64::from(l))));
        }
        if let Some(c) = column {
            attributes.push(("diag.column", AttrValue::Int(i64::from(c))));
        }
        if let Some(code) = h.code.as_ref().and_then(text) {
            attributes.push(("diag.code", AttrValue::Str(code)));
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn append(&mut self, record: &InputRecord<'_>) -> usize {
        let p = self.pending.as_mut().expect("pending group");
        match p.last_terminator {
            2 => p.bytes.extend_from_slice(b"\r\n"),
            1 => p.bytes.push(b'\n'),
            _ => {}
        }
        let at = p.bytes.len();
        p.bytes.extend_from_slice(record.bytes);
        p.lines.end = record.line;
        p.last_terminator = record.terminator_len;
        at
    }

    fn open(&mut self, record: &InputRecord<'_>, header: Option<Header>) {
        self.pending = Some(Pending {
            start: record.span.byte_start,
            bytes: record.bytes.to_vec(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
            header_at: 0,
            header,
            location: None,
        });
    }
}

impl EventParser for DiagnosticsParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        if record.span.segment > 0 {
            self.flush(out)?;
            return out.accept(&ParsedEvent::text(
                record.span,
                LineRange::single(record.line),
                line,
                ParseQuality::Partial,
            ));
        }
        let header = parse_header(line);
        if let Some(p) = &self.pending
            && p.bytes.len() + line.len() + 2 <= MAX_GROUP_LEN
        {
            let rustc = p.header.as_ref().is_some_and(|h| h.tool == Tool::Rustc);
            let joins = match &p.header {
                // Context lines wait for their diagnostic.
                None => header.as_ref().is_some_and(|h| h.tool == Tool::Gcc) || is_context(line),
                // A rustc block runs to the blank line.
                Some(_) if rustc => !line.trim_ascii().is_empty(),
                // A note continues the cause chain of a GCC or MSVC diagnostic.
                Some(_) => match &header {
                    Some(h) => h.kind == "note" && h.tool != Tool::Rustc,
                    None => is_excerpt(line),
                },
            };
            if joins {
                let opens_diagnostic = p.header.is_none() && header.is_some();
                let at = self.append(record);
                let p = self.pending.as_mut().expect("pending group");
                if opens_diagnostic {
                    p.header_at = at;
                    p.header = header;
                } else if rustc && p.location.is_none() {
                    p.location =
                        rustc_location(line).map(|(r, l, c)| (r.start + at..r.end + at, l, c));
                }
                return Ok(());
            }
        }
        self.flush(out)?;
        match header {
            Some(h) => self.open(record, Some(h)),
            None if is_context(line) => self.open(record, None),
            None => {
                return out.accept(&ParsedEvent::text(
                    record.span,
                    LineRange::single(record.line),
                    line,
                    ParseQuality::Unparsed,
                ));
            }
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

    fn part<'a>(line: &'a [u8], r: &Option<Range<usize>>) -> Option<&'a str> {
        r.as_ref()
            .map(|r| std::str::from_utf8(&line[r.clone()]).unwrap())
    }

    #[test]
    fn headers_of_each_tool() {
        let l = b"error[E0425]: cannot find value `c` in this scope";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.tool, h.kind, part(l, &h.code)),
            (Tool::Rustc, "error", Some("E0425"))
        );
        assert_eq!(
            &l[h.message_start..],
            b"cannot find value `c` in this scope"
        );
        assert_eq!(
            rustc_location(b" --> src\\lib.rs:3:9").map(|(_, l, c)| (l, c)),
            Some((3, Some(9)))
        );

        let l = b"../../src/demo.c:25:18: warning: format '%i' expects argument of type 'int' [-Wformat=]";
        let h = parse_header(l).unwrap();
        assert_eq!((h.tool, h.line, h.column), (Tool::Gcc, Some(25), Some(18)));
        assert_eq!(part(l, &h.file), Some("../../src/demo.c"));
        assert_eq!(part(l, &h.code), Some("-Wformat="));
        let l = b"C:\\src\\a.c:7: error: expected ';' before '}' token";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (part(l, &h.file), h.line, h.column),
            (Some("C:\\src\\a.c"), Some(7), None)
        );

        let l =
            "t.cpp(3,16): error C2065: 'missing' : identificateur non d\u{e9}clar\u{e9}".as_bytes();
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.tool, h.line, h.column, part(l, &h.code)),
            (Tool::Msvc, Some(3), Some(16), Some("C2065"))
        );
        let l = b"t.cpp(1): note: voir la declaration de 'f'";
        let h = parse_header(l).unwrap();
        assert_eq!((h.kind, h.code.is_none()), ("note", true));
        let l = b"t.c(3,11) : warning: conversion specifies type 'char *'";
        assert_eq!(parse_header(l).unwrap().tool, Tool::Msvc);
    }

    #[test]
    fn not_diagnostics() {
        for l in [
            &b"   Compiling demo v0.1.0"[..],
            b"test result: ok. 3 passed",
            b"errors: none",
            b"2026-11-20 error: something happened",
            b"make: *** [Makefile:3: all] Error 1",
        ] {
            assert!(parse_header(l).is_none(), "{}", String::from_utf8_lossy(l));
        }
        assert!(is_excerpt(b"   25 |   printf(\"hello %i\", msg);"));
        assert!(is_excerpt(b"      |                 ~^"));
        assert!(is_context(
            b"demo.c: In function 'test_bad_format_string_args':"
        ));
        assert!(
            DiagnosticsBackend
                .probe(b"error: something\nwarning: other\n")
                .score
                == 0.0
        );
    }
}
