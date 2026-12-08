//! Payload enrichment (spec section 5.5, ADR-0070): a deterministic recogniser run on the
//! decoded message of events whose transport carries another program's log line.
//!
//! The outer parser keeps framing, offsets, transport time and metadata. A recognised payload
//! adds the `payload.format` attribute. Its logger and level fill the event's component and
//! severity where the transport has none; otherwise they are the `payload.logger` and
//! `payload.level` attributes. A payload timestamp stays in the message: it is never the
//! event's clock. The raw bytes and the message are unchanged. The backends that run it
//! carry its version in theirs (cache key).
//!
//! - In containers (Docker json-file, CRI): a JSON logger object (`level`, `logger`, `msg`,
//!   `ts`, as zap, pino, bunyan and logrus write them), a JVM unified logging line
//!   (`[uptime][info][gc] ...`) and a Spring Boot / Logback default line
//!   (`INFO 1 --- [main] c.e.App : ...`).
//! - In logcat, under the `chromium` tag: Chromium's `[...:SEVERITY:file(line)]` prefix.

use std::borrow::Cow;

use logscope_model::{AttrValue, ParsedEvent, Result, Severity};
use serde_json::{Map, Value};

use super::header::severity_word;
use super::{EventParser, EventSink};
use crate::ingest::InputRecord;

/// Payloads longer than this are not examined.
const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
/// JVM unified logging decorations examined.
const MAX_DECORATIONS: usize = 8;

/// Which recognisers a transport runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Payloads {
    /// Docker and CRI: JSON loggers, JVM unified logging, Spring Boot.
    Container,
    /// Logcat: Chromium's prefix under the `chromium` tag.
    Chromium,
}

/// A recognised payload.
#[derive(Debug, Clone, PartialEq)]
pub struct Inner<'t> {
    pub format: &'static str,
    pub logger: Option<Cow<'t, str>>,
    pub level: Option<Cow<'t, str>>,
    pub severity: Option<Severity>,
}

/// Recognises the payload of an event's message, or `None`.
pub fn recognise<'t>(
    payloads: Payloads,
    component: Option<&str>,
    message: &'t str,
) -> Option<Inner<'t>> {
    if message.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let first = message.split('\n').next().unwrap_or("");
    match payloads {
        Payloads::Container => {
            json_logger(message.trim()).or_else(|| jvm(first).or_else(|| spring(first)))
        }
        Payloads::Chromium => (component == Some("chromium"))
            .then(|| chromium(first))
            .flatten(),
    }
}

fn json_logger(text: &str) -> Option<Inner<'_>> {
    if !(text.starts_with('{') && text.ends_with('}')) {
        return None;
    }
    let object: Map<String, Value> = serde_json::from_str(text).ok()?;
    let field = |keys: &[&str]| keys.iter().find_map(|k| object.get(*k));
    let text_of = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    field(&["msg", "message"])?;
    let level = field(&["level", "lvl", "severity", "log.level"]).and_then(text_of);
    let logger = field(&["logger", "logger_name", "name", "component", "module"])
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_owned);
    if level.is_none() && logger.is_none() {
        return None;
    }
    let severity = level.as_deref().and_then(|l| match l.parse::<u32>() {
        // pino and bunyan numeric levels.
        Ok(n) => Some(match n {
            0..=10 => Severity::Trace,
            11..=20 => Severity::Debug,
            21..=30 => Severity::Info,
            31..=40 => Severity::Warn,
            41..=50 => Severity::Error,
            _ => Severity::Fatal,
        }),
        Err(_) => severity_word(l),
    });
    Some(Inner {
        format: "json",
        logger: logger.map(Cow::Owned),
        level: level.map(Cow::Owned),
        severity,
    })
}

/// JVM unified logging (`-Xlog`): decorations in brackets, one of them the level and the
/// next the tag set, then the message: `[2026-11-20T12:59:00.400+0000][1144.600s][info][gc] GC(419) ...`.
fn jvm(line: &str) -> Option<Inner<'_>> {
    let mut decorations: Vec<&str> = Vec::new();
    let mut rest = line;
    while let Some(after) = rest.strip_prefix('[') {
        let close = after.find(']')?;
        decorations.push(&after[..close]);
        rest = &after[close + 1..];
        if decorations.len() > MAX_DECORATIONS {
            return None;
        }
    }
    if !rest.starts_with(' ') {
        return None;
    }
    let at = decorations
        .iter()
        .position(|d| matches!(d.trim(), "trace" | "debug" | "info" | "warning" | "error"))?;
    let tags = decorations.get(at + 1)?.trim();
    if tags.is_empty()
        || !tags
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b',' || b == b'_')
    {
        return None;
    }
    let level = decorations[at].trim();
    Some(Inner {
        format: "jvm",
        logger: Some(Cow::Borrowed(tags)),
        level: Some(Cow::Borrowed(level)),
        severity: severity_word(level),
    })
}

/// Spring Boot's default Logback line: `[time] LEVEL PID --- [app] [thread] logger : message`.
fn spring(line: &str) -> Option<Inner<'_>> {
    let marker = line.find(" --- [")?;
    let mut head = line[..marker].split_whitespace().rev();
    let pid = head.next()?;
    let level = head.next()?;
    if !pid.bytes().all(|b| b.is_ascii_digit())
        || !matches!(
            level,
            "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR" | "FATAL"
        )
    {
        return None;
    }
    let mut rest = &line[marker + 5..];
    while let Some(after) = rest.strip_prefix('[') {
        rest = after[after.find(']')? + 1..].trim_start();
    }
    let colon = rest.find(" : ")?;
    let logger = rest[..colon].trim();
    if logger.is_empty() || logger.contains(' ') {
        return None;
    }
    Some(Inner {
        format: "spring",
        logger: Some(Cow::Borrowed(logger)),
        level: Some(Cow::Borrowed(level)),
        severity: severity_word(level),
    })
}

/// Chromium's prefix inside a logcat message: the file's base name is the logger.
fn chromium(line: &str) -> Option<Inner<'_>> {
    let prefix = super::chromium::parse_prefix(line.as_bytes())?;
    let file = &line[prefix.file.clone()];
    let level = &line[prefix.severity.clone()];
    Some(Inner {
        format: "chromium",
        logger: Some(Cow::Borrowed(
            file.rsplit(['/', '\\']).next().unwrap_or(file),
        )),
        level: Some(Cow::Borrowed(level)),
        severity: super::chromium::severity_of(level.as_bytes()),
    })
}

/// Runs a parser and enriches the payload of the events it emits.
pub struct EnrichedParser {
    inner: Box<dyn EventParser>,
    payloads: Payloads,
}

impl EnrichedParser {
    pub fn boxed(inner: Box<dyn EventParser>, payloads: Payloads) -> Box<dyn EventParser> {
        Box::new(Self { inner, payloads })
    }
}

impl EventParser for EnrichedParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        self.inner.push(
            record,
            &mut EnrichSink {
                out,
                payloads: self.payloads,
            },
        )
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.inner.finish(&mut EnrichSink {
            out,
            payloads: self.payloads,
        })
    }
}

struct EnrichSink<'o> {
    out: &'o mut dyn EventSink,
    payloads: Payloads,
}

impl EventSink for EnrichSink<'_> {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        let message: Cow<'_, str> = match event.decoded_message {
            Some(m) => Cow::Borrowed(m),
            None => {
                let range = event.message.start as usize..event.message.end as usize;
                String::from_utf8_lossy(event.raw_bytes.get(range).unwrap_or_default())
            }
        };
        let Some(inner) = recognise(self.payloads, event.component, &message) else {
            return self.out.accept(event);
        };
        let mut attributes: Vec<(&str, AttrValue<'_>)> = event.attributes.to_vec();
        attributes.push(("payload.format", AttrValue::Str(inner.format)));
        let mut enriched = event.clone();
        // The payload's logger and level fill the transport's empty fields; where the
        // transport has its own, they are kept apart as attributes.
        match (enriched.component, inner.logger.as_deref()) {
            (None, logger) => enriched.component = logger,
            (Some(_), Some(logger)) => attributes.push(("payload.logger", AttrValue::Str(logger))),
            (Some(_), None) => {}
        }
        match (enriched.severity, inner.level.as_deref()) {
            (None, level) if inner.severity.is_some() => {
                enriched.severity = inner.severity;
                enriched.native_severity = level;
            }
            (_, Some(level)) => attributes.push(("payload.level", AttrValue::Str(level))),
            _ => {}
        }
        enriched.attributes = &attributes;
        self.out.accept(&enriched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Summary = (
        &'static str,
        Option<String>,
        Option<String>,
        Option<Severity>,
    );

    fn summary(payloads: Payloads, component: Option<&str>, message: &str) -> Option<Summary> {
        recognise(payloads, component, message).map(|i| {
            (
                i.format,
                i.logger.map(Cow::into_owned),
                i.level.map(Cow::into_owned),
                i.severity,
            )
        })
    }

    fn some(
        format: &'static str,
        logger: &str,
        level: &str,
        severity: Severity,
    ) -> Option<Summary> {
        Some((
            format,
            Some(logger.into()),
            Some(level.into()),
            Some(severity),
        ))
    }

    #[test]
    fn container_payloads() {
        let s = |m: &str| summary(Payloads::Container, None, m);
        assert_eq!(
            s(
                " INFO 1 --- [   scheduling-1] c.e.pricing.cache.PriceCache             : price cache refreshed"
            ),
            some(
                "spring",
                "c.e.pricing.cache.PriceCache",
                "INFO",
                Severity::Info
            )
        );
        assert_eq!(
            s(
                "2026-11-20T12:40:00.000Z  WARN 1 --- [app] [main] o.h.Init : HHH000342: no connection"
            ),
            some("spring", "o.h.Init", "WARN", Severity::Warn)
        );
        assert_eq!(
            s(
                "[1144.600s][info][gc] GC(419) Pause Full (G1 Compaction Pause) 2990M->2960M(3072M) 8407.403ms"
            ),
            some("jvm", "gc", "info", Severity::Info)
        );
        assert_eq!(
            s("[2026-11-20T12:59:00.400+0000][1144.600s][warning][gc,heap   ] Heap almost full"),
            some("jvm", "gc,heap", "warning", Severity::Warn)
        );
        assert_eq!(
            s(
                r#"{"level":"info","ts":"2026-11-20T11:00:01.109Z","logger":"http","msg":"request","status":200}"#
            ),
            some("json", "http", "info", Severity::Info)
        );
        assert_eq!(
            s(r#"{"level":50,"time":1795168800000,"name":"api","msg":"boom"}"#),
            some("json", "api", "50", Severity::Error)
        );
        // Not a logger record, malformed, or an unknown vendor line: nothing.
        for m in [
            r#"{"config":{"feature_flags":{"a":true}}}"#,
            r#"{"level":"info","msg":"cut"#,
            "[1144.600s][verbose][gc] unknown level",
            "INFO 1 --- [main] logger without separator",
            "VENDOR|warn|module x|something happened",
            "info: notifications v4.8.0 starting",
        ] {
            assert_eq!(s(m), None, "{m}");
        }
        let long = format!(
            r#"{{"level":"info","msg":"{}"}}"#,
            "x".repeat(MAX_PAYLOAD_BYTES)
        );
        assert_eq!(s(&long), None);
    }

    #[test]
    fn chromium_in_logcat() {
        let s = |c: &str, m: &str| summary(Payloads::Chromium, Some(c), m);
        assert_eq!(
            s(
                "chromium",
                "[WARNING:render_frame_host_impl.cc(949)] Ignoring duplicate frame"
            ),
            some(
                "chromium",
                "render_frame_host_impl.cc",
                "WARNING",
                Severity::Warn
            )
        );
        assert_eq!(
            s(
                "chromium",
                "[1874:1902:1120/104131.200000:ERROR:content/browser/gpu/gpu_process_host.cc:1066] GPU process exited"
            ),
            some("chromium", "gpu_process_host.cc", "ERROR", Severity::Error)
        );
        assert_eq!(s("cr_Ime", "[WARNING:a.cc(1)] other tag"), None);
        assert_eq!(s("chromium", "no prefix"), None);
    }
}
