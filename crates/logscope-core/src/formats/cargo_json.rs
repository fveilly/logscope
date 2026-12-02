//! Cargo and rustc JSON messages (M10e, ADR-0034): what `cargo build --message-format=json`
//! writes on stdout (checked on Cargo 1.100), and rustc's `--error-format=json` diagnostics.
//!
//! One JSON object per line, each one event:
//! - `compiler-message` (or a bare rustc diagnostic with `"$message_type":"diagnostic"`): the
//!   rendered diagnostic as message, the level as severity (`error` is an error, `error:
//!   internal compiler error` is fatal, `warning` is a warning, `note`, `help` and
//!   `failure-note` are info), the primary span's file as component; `diag.file`,
//!   `diag.line`, `diag.column`, `diag.code`, `diag.tool` and `cargo.target` attributes.
//! - `compiler-artifact`, `build-script-executed`: info events naming the target or package.
//! - `build-finished`: an error when `success` is false.
//!
//! Other lines (a program's output under `cargo run`) are unparsed. A line cut into segments
//! is reassembled before it is read, so the events do not depend on the framing.

use logscope_model::{
    AttrValue, Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};
use serde_json::Value;

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const CARGO_JSON_FORMAT_ID: &str = "cargo-json";

const REASONS: [&str; 5] = [
    "compiler-message",
    "compiler-artifact",
    "build-script-executed",
    "build-finished",
    "timing-info",
];

fn is_cargo_value(v: &Value) -> bool {
    v.get("reason")
        .and_then(Value::as_str)
        .is_some_and(|r| REASONS.contains(&r))
        || v.get("$message_type").and_then(Value::as_str) == Some("diagnostic")
}

/// A Cargo message line or a rustc JSON diagnostic.
pub(super) fn is_cargo_message(line: &[u8]) -> bool {
    line.trim_ascii_start().first() == Some(&b'{')
        && (memchr::memmem::find(line, b"\"reason\"").is_some()
            || memchr::memmem::find(line, b"\"$message_type\"").is_some())
        && serde_json::from_slice::<Value>(line).is_ok_and(|v| is_cargo_value(&v))
}

/// Package name of a package id: `path+file:///work/demo#app@0.1.0` (the name is the last
/// path segment when the fragment is only a version) or the older `app 0.1.0 (source)`.
fn package_name(id: &str) -> &str {
    match id.rsplit_once('#') {
        Some((url, fragment)) => match fragment.split_once('@') {
            Some((name, _)) => name,
            None => url.rsplit('/').next().unwrap_or(url),
        },
        None => id.split(' ').next().unwrap_or(id),
    }
}

fn severity_of(level: &str) -> Severity {
    match level {
        "error: internal compiler error" => Severity::Fatal,
        "error" => Severity::Error,
        "warning" => Severity::Warn,
        _ => Severity::Info,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CargoJsonBackend;

impl FormatBackend for CargoJsonBackend {
    fn id(&self) -> &'static str {
        CARGO_JSON_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let (mut total, mut messages) = (0u32, 0u32);
        for line in sample.split(|b| *b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if is_cargo_message(line) {
                messages += 1;
            }
        }
        if messages == 0 {
            return DetectionResult::new(0.0, "no Cargo or rustc JSON message");
        }
        DetectionResult::new(
            0.99 * messages as f32 / total as f32,
            format!("{messages}/{total} lines are Cargo or rustc JSON messages"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(CARGO_JSON_FORMAT_ID, &[])?;
        Ok(Box::new(CargoJsonParser { line: None }))
    }
}

/// The line being read: its start, line number and bytes of every segment so far.
struct CargoJsonParser {
    line: Option<(u64, u64, Vec<u8>)>,
}

impl CargoJsonParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some((start, line_no, bytes)) = self.line.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: start,
            byte_len: u32::try_from(bytes.len())
                .map_err(|_| Error::ResourceLimit("Cargo message too large".into()))?,
            segment: 0,
        };
        let lines = LineRange::single(line_no);
        let value = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(is_cargo_value);
        let Some(v) = value else {
            return out.accept(&ParsedEvent::text(
                raw,
                lines,
                &bytes,
                ParseQuality::Unparsed,
            ));
        };
        let mut event = ParsedEvent::text(raw, lines, &bytes, ParseQuality::Full);
        let reason = v.get("reason").and_then(Value::as_str);
        let target = v.pointer("/target/name").and_then(Value::as_str);
        let kind = v.pointer("/target/kind/0").and_then(Value::as_str);
        let package = v
            .get("package_id")
            .and_then(Value::as_str)
            .map(package_name);
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        let message: String;
        let diagnostic = match reason {
            Some("compiler-message") => v.get("message"),
            None => Some(&v),
            _ => None,
        };
        if let Some(d) = diagnostic {
            let level = d.get("level").and_then(Value::as_str).unwrap_or("");
            event.severity = Some(severity_of(level));
            event.native_severity = Some(level);
            let text = d.get("message").and_then(Value::as_str).unwrap_or("");
            message = d
                .get("rendered")
                .and_then(Value::as_str)
                .map(str::trim_end)
                .filter(|r| !r.is_empty())
                .unwrap_or(text)
                .to_owned();
            let spans = d.get("spans").and_then(Value::as_array);
            let primary = spans.and_then(|s| {
                s.iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
            });
            if let Some(p) = primary {
                let file = p.get("file_name").and_then(Value::as_str);
                event.component = file;
                if let Some(f) = file {
                    attributes.push(("diag.file", AttrValue::Str(f)));
                }
                if let Some(l) = p.get("line_start").and_then(Value::as_i64) {
                    attributes.push(("diag.line", AttrValue::Int(l)));
                }
                if let Some(c) = p.get("column_start").and_then(Value::as_i64) {
                    attributes.push(("diag.column", AttrValue::Int(c)));
                }
            }
            if let Some(c) = d.pointer("/code/code").and_then(Value::as_str) {
                attributes.push(("diag.code", AttrValue::Str(c)));
            }
            attributes.push(("diag.tool", AttrValue::Str("rustc")));
        } else {
            match reason {
                Some("compiler-artifact") => {
                    event.severity = Some(Severity::Info);
                    let fresh = v.get("fresh").and_then(Value::as_bool) == Some(true);
                    message = format!(
                        "compiled {} ({}){}",
                        target.unwrap_or(""),
                        kind.unwrap_or(""),
                        if fresh { ", fresh" } else { "" }
                    );
                }
                Some("build-script-executed") => {
                    event.severity = Some(Severity::Info);
                    message = format!("build script of {} executed", package.unwrap_or(""));
                }
                Some("build-finished") => {
                    let success = v.get("success").and_then(Value::as_bool) == Some(true);
                    event.severity = Some(if success {
                        Severity::Info
                    } else {
                        Severity::Error
                    });
                    message = if success {
                        "build finished"
                    } else {
                        "build failed"
                    }
                    .to_owned();
                    attributes.push(("cargo.success", AttrValue::Bool(success)));
                }
                _ => {
                    event.severity = Some(Severity::Info);
                    message = reason.unwrap_or("").to_owned();
                }
            }
            event.component = target.or(package);
        }
        event.native_severity = event.native_severity.or(reason);
        if let Some(t) = target {
            attributes.push(("cargo.target", AttrValue::Str(t)));
        }
        if let Some(p) = package {
            attributes.push(("cargo.package", AttrValue::Str(p)));
        }
        event.decoded_message = Some(&message);
        event.attributes = &attributes;
        out.accept(&event)
    }
}

impl EventParser for CargoJsonParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        if record.span.segment == 0 {
            self.flush(out)?;
            self.line = Some((record.span.byte_start, record.line, Vec::new()));
        }
        if let Some((_, _, bytes)) = self.line.as_mut() {
            bytes.extend_from_slice(record.bytes);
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

    #[test]
    fn messages_and_package_ids() {
        assert!(is_cargo_message(
            br#"{"reason":"build-finished","success":false}"#
        ));
        assert!(is_cargo_message(
            br#"{"$message_type":"diagnostic","message":"m","level":"error","spans":[]}"#
        ));
        assert!(!is_cargo_message(br#"{"reason":"other"}"#));
        assert!(!is_cargo_message(b"plain"));
        assert_eq!(package_name("path+file:///C:/work/rsj#demo@0.1.0"), "demo");
        assert_eq!(package_name("path+file:///C:/work/util#0.2.0"), "util");
        assert_eq!(
            package_name("registry+https://github.com/rust-lang/crates.io-index#serde@1.0.219"),
            "serde"
        );
        assert_eq!(package_name("serde 1.0.219 (registry+https://x)"), "serde");
    }
}
