//! Compiler diagnostics backend (M10e, ADR-0032, ADR-0034): rustc and Cargo, GCC and Clang,
//! MSVC, javac, CMake, Ninja, Gradle and Kotlin.
//!
//! - rustc: `error[E0425]: message`, then ` --> file:line:col`, source excerpts with a `|`
//!   gutter, `help:` and `note:` sub-diagnostics, up to a blank line.
//! - GCC and Clang: `file:line[:col]: error|warning|note|fatal error: message [-Woption]`,
//!   then source and caret lines; context lines (`file: In function 'f':`, `In file included
//!   from ...`) open the diagnostic that follows.
//! - MSVC (and Clang's `-fdiagnostics-format=msvc`): `file(line[,col]): error C2065: message`;
//!   the message is in the system's language, the code is not.
//! - javac: `Main.java:7: error: message` (the GCC form without column), then the source,
//!   caret and indented detail lines.
//! - CMake: `CMake Error at CMakeLists.txt:8 (find_package):` (also `Warning`, `Warning
//!   (dev)`, `Deprecation Warning`, `Error in file:`, `Error: message`), then the indented
//!   message and its blank lines.
//! - Ninja: `FAILED: <outputs>` joined with the command line that follows, `ninja: error:`,
//!   `ninja: warning:` and `ninja: build stopped:` lines; `[3/10]` progress lines are unparsed.
//! - Gradle: `> Task :app:compileJava FAILED` (the task path as code), and the failure report
//!   from `FAILURE:` to `BUILD FAILED`, one event per numbered failure (`1: Task failed with an
//!   exception.`), its message the `* What went wrong:` text and its location the `* Where:`
//!   line (`Build file '<path>' line: 6`).
//! - Kotlin (Gradle's Kotlin DSL): `e: file:///C:/app/build.gradle.kts:7:17: message`, `w:`.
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
    Javac,
    Cmake,
    Ninja,
    Gradle,
    Kotlin,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Rustc => "rustc",
            Tool::Gcc => "gcc",
            Tool::Msvc => "msvc",
            Tool::Javac => "javac",
            Tool::Cmake => "cmake",
            Tool::Ninja => "ninja",
            Tool::Gradle => "gradle",
            Tool::Kotlin => "kotlin",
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
        let tool = if file.ends_with(b".java") {
            Tool::Javac
        } else {
            Tool::Gcc
        };
        let message_start = at + needle.len();
        let code = (line.last() == Some(&b']'))
            .then(|| memchr::memrchr(b'[', &line[message_start..]).map(|p| message_start + p))
            .flatten()
            .filter(|p| line.get(p + 1) == Some(&b'-'))
            .map(|p| p + 1..line.len() - 1);
        return Some(Header {
            tool,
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

/// CMake: `CMake <label> at <file>:<line> (<command>):`, `CMake <label> in <file>:` or
/// `CMake <label>: message`, the label containing `Error` or `Warning`.
fn cmake_header(line: &[u8]) -> Option<Header> {
    let rest = line.strip_prefix(b"CMake ")?;
    let label_end = [&b" at "[..], b" in ", b":"]
        .iter()
        .filter_map(|n| memchr::memmem::find(rest, n))
        .min()?;
    let label = &rest[..label_end];
    let kind = if memchr::memmem::find(label, b"Error").is_some() {
        "error"
    } else if memchr::memmem::find(label, b"Warning").is_some() {
        "warning"
    } else {
        return None;
    };
    let after = 6 + label_end;
    let mut header = Header {
        tool: Tool::Cmake,
        kind,
        file: None,
        line: None,
        column: None,
        code: None,
        message_start: 0,
    };
    if line[after..].starts_with(b" at ") {
        // `file:line (command):` or `file:line:`.
        let loc_start = after + 4;
        let loc_end = memchr::memmem::find(&line[loc_start..], b" (")
            .map(|p| loc_start + p)
            .unwrap_or(line.len().saturating_sub(1));
        let loc = &line[loc_start..loc_end];
        let colon = memchr::memrchr(b':', loc)?;
        header.line = Some(number(&loc[colon + 1..])?);
        header.file = Some(loc_start..loc_start + colon);
        if line[loc_end..].starts_with(b" (") {
            let close = memchr::memchr(b')', &line[loc_end..])? + loc_end;
            header.code = Some(loc_end + 2..close);
        }
    } else if line[after..].starts_with(b" in ") {
        let end = line.len() - usize::from(line.ends_with(b":"));
        header.file = Some(after + 4..end);
    }
    Some(header)
}

/// Ninja: `FAILED: <outputs>`, `ninja: error: ...`, `ninja: warning: ...`, `ninja: build
/// stopped: ...`.
fn ninja_header(line: &[u8]) -> Option<Header> {
    let (kind, message_start) = if line.starts_with(b"FAILED: ") {
        ("error", 8)
    } else {
        let rest = line.strip_prefix(b"ninja: ")?;
        if rest.starts_with(b"error: ") {
            ("error", 14)
        } else if rest.starts_with(b"warning: ") {
            ("warning", 16)
        } else if rest.starts_with(b"build stopped: ") {
            ("error", 7)
        } else {
            return None;
        }
    };
    Some(Header {
        tool: Tool::Ninja,
        kind,
        file: None,
        line: None,
        column: None,
        code: None,
        message_start,
    })
}

/// Gradle: `FAILURE: ...` opens a failure report; `> Task :path FAILED` is a failed task.
fn gradle_header(line: &[u8]) -> Option<Header> {
    let mut header = Header {
        tool: Tool::Gradle,
        kind: "error",
        file: None,
        line: None,
        column: None,
        code: None,
        message_start: 9,
    };
    if !line.starts_with(b"FAILURE: ") {
        let path = line.strip_prefix(b"> Task ")?.strip_suffix(b" FAILED")?;
        if !path.starts_with(b":") || path.contains(&b' ') {
            return None;
        }
        header.code = Some(7..7 + path.len());
        header.message_start = 2;
    }
    Some(header)
}

/// A numbered failure of a Gradle report: `1: Task failed with an exception.`
fn gradle_failure(line: &[u8]) -> Option<Header> {
    let digits = line.iter().position(|b| !b.is_ascii_digit())?;
    (digits > 0 && line[digits..].starts_with(b": ")).then_some(Header {
        tool: Tool::Gradle,
        kind: "error",
        file: None,
        line: None,
        column: None,
        code: None,
        message_start: digits + 2,
    })
}

/// A Gradle failure report (not a failed task line).
fn is_report(header: &Header) -> bool {
    header.tool == Tool::Gradle && header.code.is_none()
}

/// The text under `* What went wrong:` in a Gradle report, up to the next section.
fn gradle_what_went_wrong(bytes: &[u8]) -> Option<Range<usize>> {
    let at = memchr::memmem::find(bytes, b"* What went wrong:")?;
    let start = memchr::memchr(b'\n', &bytes[at..])? + at + 1;
    let end = [&b"\n* "[..], b"\n=====", b"\nBUILD "]
        .iter()
        .filter_map(|n| memchr::memmem::find(&bytes[start..], n))
        .min()
        .map_or(bytes.len(), |e| start + e);
    Some(start..start + bytes[start..end].trim_ascii_end().len())
}

/// The line after `* Where:` in a Gradle report: `Build file '<path>' line: 6`.
fn gradle_where(bytes: &[u8]) -> Option<(Range<usize>, u32, Option<u32>)> {
    let at = memchr::memmem::find(bytes, b"* Where:")?;
    let start = memchr::memchr(b'\n', &bytes[at..])? + at + 1;
    let line = &bytes[start..];
    let line = &line[..memchr::memchr(b'\n', line).unwrap_or(line.len())];
    let open = memchr::memchr(b'\'', line)?;
    let close = memchr::memrchr(b'\'', line)?;
    let n = line[close + 1..].trim_ascii().strip_prefix(b"line: ")?;
    (close > open + 1).then_some((start + open + 1..start + close, number(n)?, None))
}

/// Kotlin: `e: file:///C:/x/build.gradle.kts:7:17: message` (or a plain path), `w:` warnings.
fn kotlin_header(line: &[u8]) -> Option<Header> {
    let kind = match line.get(..3)? {
        b"e: " => "error",
        b"w: " => "warning",
        _ => return None,
    };
    let mut start = 3;
    if line[start..].starts_with(b"file:///") {
        let drive = line.get(start + 8).is_some_and(u8::is_ascii_alphabetic)
            && line.get(start + 9) == Some(&b':');
        start += if drive { 8 } else { 7 };
    }
    for at in memchr::memmem::find_iter(&line[start..], b": ") {
        let mut parts = line[start..start + at].rsplitn(3, |b| *b == b':');
        let column = parts.next().and_then(number);
        let line_no = parts.next().and_then(number);
        if let (Some(c), Some(l), Some(f)) = (column, line_no, parts.next())
            && !f.is_empty()
        {
            return Some(Header {
                tool: Tool::Kotlin,
                kind,
                file: Some(start..start + f.len()),
                line: Some(l),
                column: Some(c),
                code: None,
                message_start: start + at + 2,
            });
        }
    }
    None
}

/// Build progress: Ninja's `[3/10] ` prefix, Gradle's `> Task :` and `BUILD ` result lines.
fn is_progress(line: &[u8]) -> bool {
    line.starts_with(b"> Task :")
        || line.starts_with(b"BUILD SUCCESSFUL")
        || line.starts_with(b"BUILD FAILED")
        || line
            .strip_prefix(b"[")
            .and_then(|r| memchr::memchr(b']', r).map(|e| &r[..e]))
            .is_some_and(|inner| {
                inner.split(|b| *b == b'/').count() == 2
                    && inner.split(|b| *b == b'/').all(|n| number(n).is_some())
            })
}

/// Section and cause lines of a Gradle failure report.
fn is_report_line(line: &[u8]) -> bool {
    line.starts_with(b"* What went wrong:")
        || line.starts_with(b"* Where:")
        || line.starts_with(b"* Try:")
        || line.starts_with(b"> ")
}

/// Parses a diagnostic header, or `None`.
pub fn parse_header(line: &[u8]) -> Option<Header> {
    cmake_header(line)
        .or_else(|| ninja_header(line))
        .or_else(|| gradle_header(line))
        .or_else(|| kotlin_header(line))
        .or_else(|| msvc_header(line))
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
            if rustc_location(line).is_some()
                || header
                    .as_ref()
                    .is_some_and(|h| h.file.is_some() || h.tool == Tool::Gradle)
            {
                located += 1;
            }
            if header.is_some()
                || is_excerpt(line)
                || is_context(line)
                || is_progress(line)
                || is_report_line(line)
            {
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
    /// A Gradle report that reached its `BUILD` line.
    closed: bool,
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
        let report = is_report(h);
        let location = match &p.location {
            None if report => gradle_where(&p.bytes),
            l => l.clone(),
        };
        let (file, line, column) = match (&h.file, &location) {
            (Some(f), _) => (text(f), h.line, h.column),
            (None, Some((f, l, c))) => {
                (std::str::from_utf8(&p.bytes[f.clone()]).ok(), Some(*l), *c)
            }
            (None, None) => (None, None, None),
        };
        event.severity = Some(severity_of(h.kind));
        event.native_severity = Some(h.kind);
        event.component = file;
        let start = (at + h.message_start).min(p.bytes.len());
        let end = start + p.bytes[start..].trim_ascii_end().len();
        let message = report
            .then(|| gradle_what_went_wrong(&p.bytes))
            .flatten()
            .unwrap_or(start..end);
        event.message = message.start as u32..message.end as u32;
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
            closed: false,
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
        let in_report = self
            .pending
            .as_ref()
            .is_some_and(|p| !p.closed && p.header.as_ref().is_some_and(is_report));
        let header =
            parse_header(line).or_else(|| in_report.then(|| gradle_failure(line)).flatten());
        if let Some(p) = &self.pending
            && p.bytes.len() + line.len() + 2 <= MAX_GROUP_LEN
        {
            let rustc = p.header.as_ref().is_some_and(|h| h.tool == Tool::Rustc);
            let joins = match &p.header {
                // A Gradle report runs to its `BUILD` line; a numbered failure opens the next.
                Some(_) if in_report => !header.as_ref().is_some_and(|h| h.tool == Tool::Gradle),
                Some(h) if h.tool == Tool::Gradle => false,
                // Context lines wait for their diagnostic.
                None => header.as_ref().is_some_and(|h| h.tool == Tool::Gcc) || is_context(line),
                // A rustc block runs to the blank line.
                Some(_) if rustc => !line.trim_ascii().is_empty(),
                // A CMake message is indented and has blank lines.
                Some(h) if h.tool == Tool::Cmake => {
                    header.is_none() && (line.trim_ascii().is_empty() || is_excerpt(line))
                }
                // Ninja prints the failed command on the line after `FAILED:`.
                Some(h) if h.tool == Tool::Ninja => {
                    header.is_none()
                        && p.lines.start == p.lines.end
                        && p.bytes.starts_with(b"FAILED: ")
                        && !line.trim_ascii().is_empty()
                        && !is_progress(line)
                }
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
                } else if in_report && line.starts_with(b"BUILD ") {
                    p.closed = true;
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

        let l = b"Main.java:7: error: cannot find symbol";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.tool, h.line, part(l, &h.file)),
            (Tool::Javac, Some(7), Some("Main.java"))
        );

        let l = b"CMake Error at CMakeLists.txt:8 (find_package):";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.tool, h.kind, part(l, &h.file), h.line, part(l, &h.code)),
            (
                Tool::Cmake,
                "error",
                Some("CMakeLists.txt"),
                Some(8),
                Some("find_package")
            )
        );
        let l = b"CMake Warning (dev) at cmake/deps.cmake:12 (message):";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.kind, part(l, &h.file), h.line),
            ("warning", Some("cmake/deps.cmake"), Some(12))
        );
        let l = b"CMake Error in CMakeLists.txt:";
        assert_eq!(
            part(l, &parse_header(l).unwrap().file),
            Some("CMakeLists.txt")
        );
        let l = b"CMake Error: The source directory \"C:/x\" does not exist.";
        assert_eq!(parse_header(l).unwrap().file, None);

        for (l, kind) in [
            (&b"FAILED: CMakeFiles/core.dir/core.cpp.obj "[..], "error"),
            (b"ninja: build stopped: subcommand failed.", "error"),
            (b"ninja: warning: multiple rules generate out.o", "warning"),
        ] {
            let h = parse_header(l).unwrap();
            assert_eq!((h.tool, h.kind), (Tool::Ninja, kind));
        }
        assert!(is_progress(
            b"[1/4] Building CXX object CMakeFiles\\core.dir\\core.cpp.obj"
        ));
        assert!(!is_progress(b"[INFO] Building"));

        let l = b"> Task :app:compileJava FAILED";
        let h = parse_header(l).unwrap();
        assert_eq!(
            (h.tool, h.kind, part(l, &h.code)),
            (Tool::Gradle, "error", Some(":app:compileJava"))
        );
        assert!(is_report(
            &parse_header(b"FAILURE: Build failed with an exception.").unwrap()
        ));
        assert_eq!(
            gradle_failure(b"2: Task failed with an exception.").map(|h| h.message_start),
            Some(3)
        );
        let report = b"FAILURE: Build failed with an exception.\r\n\r\n* Where:\r\nBuild file 'C:\\work\\build.gradle' line: 6\r\n\r\n* What went wrong:\r\nA problem occurred.\r\n> Could not find method lib().\r\n\r\n* Try:\r\n> Run with --stacktrace.\r\n\r\nBUILD FAILED in 1s";
        let w = gradle_where(report).unwrap();
        assert_eq!((&report[w.0], w.1), (&b"C:\\work\\build.gradle"[..], 6));
        assert_eq!(
            &report[gradle_what_went_wrong(report).unwrap()],
            b"A problem occurred.\r\n> Could not find method lib()."
        );

        for (l, file) in [
            (
                &b"e: file:///C:/work/build.gradle.kts:7:17: Unresolved reference 'greeting'."[..],
                "C:/work/build.gradle.kts",
            ),
            (
                b"w: file:///home/x/A.kt:3:5: Parameter 'a' is never used",
                "/home/x/A.kt",
            ),
        ] {
            let h = parse_header(l).unwrap();
            assert_eq!(
                (
                    h.tool,
                    part(l, &h.file),
                    h.line.is_some(),
                    h.column.is_some()
                ),
                (Tool::Kotlin, Some(file), true, true)
            );
        }
        let l = b"e: file:///C:/work/build.gradle.kts:7:17: Unresolved reference 'greeting'.";
        assert_eq!(
            &l[parse_header(l).unwrap().message_start..],
            b"Unresolved reference 'greeting'."
        );
    }

    #[test]
    fn not_diagnostics() {
        for l in [
            &b"   Compiling demo v0.1.0"[..],
            b"test result: ok. 3 passed",
            b"errors: none",
            b"2026-11-20 error: something happened",
            b"make: *** [Makefile:3: all] Error 1",
            b"CMake is configuring: the build",
            b"-- Configuring incomplete, errors occurred!",
            b"Note: Main.java uses unchecked or unsafe operations.",
            b"> Task :app:compileJava",
            b"> Task :a:processResources NO-SOURCE",
            b"1: Task failed with an exception.",
            b"e: something went wrong",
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
