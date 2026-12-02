//! JSON Lines backend (spec section 5.3): one JSON object per line.
//!
//! Well-known fields are mapped to the canonical event (time, severity, component, message,
//! pid, tid); the field names can be overridden with parser options. Every other top-level
//! field becomes a typed attribute; nested objects and arrays are kept as compact JSON text.
//! Invalid lines (not JSON, not an object, empty) are never dropped: they become `Unparsed`
//! events covering the whole line. Nothing in a configuration can execute code.
//!
//! Time values:
//! - RFC 3339 strings with an offset (`Z`, `+01:00`) become absolute UTC times;
//! - date-times without an offset become partial times (no time zone is invented) with a
//!   `time.year` attribute;
//! - numbers are Unix epochs; the unit is the `time_unit` option, or inferred from the
//!   magnitude in `auto` mode (s, ms, us, ns).

use logscope_model::{
    AttrValue, ClockId, Error, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime,
    Result, RolloverTracker, Severity,
};
use serde_json::{Map, Value};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const JSONL_FORMAT_ID: &str = "jsonl";

const TIME_FIELDS: &[&str] = &["ts", "timestamp", "time", "@timestamp", "datetime"];
const SEVERITY_FIELDS: &[&str] = &["level", "severity", "lvl", "loglevel"];
const COMPONENT_FIELDS: &[&str] = &["logger", "component", "source", "module", "name"];
const MESSAGE_FIELDS: &[&str] = &["msg", "message", "MESSAGE", "text"];
const PID_FIELDS: &[&str] = &["pid", "_PID"];
const TID_FIELDS: &[&str] = &["tid", "thread_id"];

const OPTIONS: &[&str] = &[
    "time_field",
    "severity_field",
    "component_field",
    "message_field",
    "pid_field",
    "tid_field",
    "time_unit",
    "severity_scale",
];

/// How numeric severities are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeverityScale {
    /// Level names, plus bunyan/pino numbers (10..60).
    Names,
    /// Syslog priorities 0 (emergency) to 7 (debug), as numbers or digit strings (journald).
    Syslog,
    /// Windows event levels: 1 critical, 2 error, 3 warning, 4 information, 5 verbose.
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeUnit {
    Auto,
    Seconds,
    Millis,
    Micros,
    Nanos,
}

/// Field names to look up, in order of preference.
#[derive(Debug, Clone)]
struct Mapping {
    time: Vec<String>,
    severity: Vec<String>,
    component: Vec<String>,
    message: Vec<String>,
    pid: Vec<String>,
    tid: Vec<String>,
    time_unit: TimeUnit,
    severity_scale: SeverityScale,
    /// Fields left out of the attributes (unique per event, of no use for an investigation).
    skip: Vec<String>,
    /// Remove one trailing line terminator from the message (Docker keeps it in `log`).
    trim_newline: bool,
}

fn field_list(config: &ParserConfig, option: &str, defaults: &[&str]) -> Vec<String> {
    match config.get(option) {
        Some(name) => vec![name.to_owned()],
        None => defaults.iter().map(|s| (*s).to_owned()).collect(),
    }
}

impl Mapping {
    fn from_config(config: &ParserConfig) -> Result<Self> {
        let time_unit = match config.get("time_unit") {
            None | Some("auto") => TimeUnit::Auto,
            Some("s") => TimeUnit::Seconds,
            Some("ms") => TimeUnit::Millis,
            Some("us") => TimeUnit::Micros,
            Some("ns") => TimeUnit::Nanos,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "jsonl: time_unit must be auto, s, ms, us or ns, got `{other}`"
                )));
            }
        };
        let severity_scale = match config.get("severity_scale") {
            None | Some("names") => SeverityScale::Names,
            Some("syslog") => SeverityScale::Syslog,
            Some(other) => {
                return Err(Error::InvalidQuery(format!(
                    "jsonl: severity_scale must be names or syslog, got `{other}`"
                )));
            }
        };
        Ok(Self {
            severity_scale,
            time: field_list(config, "time_field", TIME_FIELDS),
            severity: field_list(config, "severity_field", SEVERITY_FIELDS),
            component: field_list(config, "component_field", COMPONENT_FIELDS),
            message: field_list(config, "message_field", MESSAGE_FIELDS),
            pid: field_list(config, "pid_field", PID_FIELDS),
            tid: field_list(config, "tid_field", TID_FIELDS),
            time_unit,
            skip: Vec::new(),
            trim_newline: false,
        })
    }

    /// Fields of `journalctl -o json` (ADR-0027): the source's own realtime timestamp when
    /// present, otherwise the journal's (microseconds), syslog priorities, the syslog
    /// identifier (or the command, or the unit) as component. Cursors, sequence numbers and the
    /// monotonic timestamp are unique per entry and left out.
    fn journald() -> Self {
        let names = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        Self {
            time: names(&["_SOURCE_REALTIME_TIMESTAMP", "__REALTIME_TIMESTAMP"]),
            severity: names(&["PRIORITY"]),
            component: names(&["SYSLOG_IDENTIFIER", "_COMM", "_SYSTEMD_UNIT"]),
            message: names(&["MESSAGE"]),
            pid: names(&["_PID", "SYSLOG_PID"]),
            tid: names(&["TID"]),
            time_unit: TimeUnit::Micros,
            severity_scale: SeverityScale::Syslog,
            skip: names(&[
                "__CURSOR",
                "__SEQNUM",
                "__SEQNUM_ID",
                "__MONOTONIC_TIMESTAMP",
            ]),
            trim_newline: false,
        }
    }

    /// Docker's json-file driver (ADR-0029): `log` (with its line terminator), `stream`,
    /// `time` (RFC 3339 UTC, nanoseconds). No severity, component or process.
    fn docker() -> Self {
        let names = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        Self {
            time: names(&["time"]),
            severity: Vec::new(),
            component: Vec::new(),
            message: names(&["log"]),
            pid: Vec::new(),
            tid: Vec::new(),
            time_unit: TimeUnit::Auto,
            severity_scale: SeverityScale::Names,
            skip: Vec::new(),
            trim_newline: true,
        }
    }
}

/// Parser of Windows events serialised one per line by PowerShell (`ConvertTo-Json
/// -Compress`): `TimeCreated`, `Level` (Windows scale; the display name is localised),
/// `ProviderName`, `Message`, `ProcessId`, `ThreadId`.
pub(super) fn winevent_parser() -> Box<dyn EventParser> {
    let names = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    Box::new(JsonlParser {
        mapping: Mapping {
            time: names(&["TimeCreated"]),
            severity: names(&["Level"]),
            component: names(&["ProviderName"]),
            message: names(&["Message"]),
            pid: names(&["ProcessId"]),
            tid: names(&["ThreadId"]),
            time_unit: TimeUnit::Millis,
            severity_scale: SeverityScale::Windows,
            skip: Vec::new(),
            trim_newline: false,
        },
        tracker: RolloverTracker::default(),
    })
}

/// True if a JSON object line is a Windows event (`ProviderName`, `TimeCreated` and `Id`).
pub(super) fn is_winevent_entry(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii_start();
    trimmed.first() == Some(&b'{')
        && memchr::memmem::find(line, b"\"ProviderName\"").is_some()
        && serde_json::from_slice::<Value>(line).is_ok_and(|v| {
            v.get("ProviderName").is_some()
                && v.get("TimeCreated").is_some()
                && v.get("Id").is_some()
        })
}

/// Parser of Docker json-file lines.
pub(super) fn docker_parser() -> Box<dyn EventParser> {
    Box::new(JsonlParser {
        mapping: Mapping::docker(),
        tracker: RolloverTracker::default(),
    })
}

/// True if a JSON object line is a Docker json-file entry (`log`, `stream` and `time`).
pub(super) fn is_docker_entry(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii_start();
    trimmed.first() == Some(&b'{')
        && memchr::memmem::find(line, b"\"log\"").is_some()
        && serde_json::from_slice::<Value>(line).is_ok_and(|v| {
            v.get("log").is_some_and(Value::is_string)
                && v.get("stream").is_some_and(Value::is_string)
                && v.get("time").is_some_and(Value::is_string)
        })
}

/// Parser of `journalctl -o json` lines.
pub(super) fn journald_parser() -> Box<dyn EventParser> {
    Box::new(JsonlParser {
        mapping: Mapping::journald(),
        tracker: RolloverTracker::default(),
    })
}

/// True if a JSON object line is a journal entry (`journalctl -o json`).
pub(super) fn is_journal_entry(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii_start();
    trimmed.first() == Some(&b'{')
        && memchr::memmem::find(line, b"\"__REALTIME_TIMESTAMP\"").is_some()
        && serde_json::from_slice::<Value>(line)
            .is_ok_and(|v| v.get("__REALTIME_TIMESTAMP").is_some() && v.get("MESSAGE").is_some())
}

fn first_key<'m>(object: &'m Map<String, Value>, names: &[String]) -> Option<&'m str> {
    names
        .iter()
        .find(|n| object.contains_key(n.as_str()))
        .and_then(|n| object.get_key_value(n.as_str()).map(|(k, _)| k.as_str()))
}

/// Canonical severity of a textual or numeric level.
pub fn severity_of(value: &Value) -> Option<Severity> {
    match value {
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "trace" | "verbose" | "v" => Some(Severity::Trace),
            "debug" | "d" => Some(Severity::Debug),
            "info" | "information" | "notice" | "i" => Some(Severity::Info),
            "warn" | "warning" | "w" => Some(Severity::Warn),
            "error" | "err" | "e" => Some(Severity::Error),
            "fatal" | "critical" | "crit" | "alert" | "emerg" | "emergency" | "panic" | "f" => {
                Some(Severity::Fatal)
            }
            _ => None,
        },
        // Bunyan/pino style numeric levels.
        Value::Number(n) => match n.as_u64()? {
            10 => Some(Severity::Trace),
            20 => Some(Severity::Debug),
            30 => Some(Severity::Info),
            40 => Some(Severity::Warn),
            50 => Some(Severity::Error),
            60 => Some(Severity::Fatal),
            _ => None,
        },
        _ => None,
    }
}

/// Canonical severity of a syslog priority (0 = emergency ... 7 = debug).
pub fn syslog_severity_of(value: &Value) -> Option<Severity> {
    let priority = match value {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    match priority {
        0..=2 => Some(Severity::Fatal),
        3 => Some(Severity::Error),
        4 => Some(Severity::Warn),
        5 | 6 => Some(Severity::Info),
        7 => Some(Severity::Debug),
        _ => None,
    }
}

/// Canonical severity of a Windows event level (0, "log always", has none).
pub fn windows_severity_of(value: &Value) -> Option<Severity> {
    let level = match value {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    match level {
        1 => Some(Severity::Fatal),
        2 => Some(Severity::Error),
        3 => Some(Severity::Warn),
        4 => Some(Severity::Info),
        5 => Some(Severity::Debug),
        _ => None,
    }
}

/// Nanoseconds per unit; `Auto` infers the unit from the magnitude of the value.
fn nanos_per_unit(magnitude: f64, unit: TimeUnit) -> i64 {
    match unit {
        TimeUnit::Seconds => 1_000_000_000,
        TimeUnit::Millis => 1_000_000,
        TimeUnit::Micros => 1_000,
        TimeUnit::Nanos => 1,
        TimeUnit::Auto if magnitude < 1e11 => 1_000_000_000,
        TimeUnit::Auto if magnitude < 1e14 => 1_000_000,
        TimeUnit::Auto if magnitude < 1e17 => 1_000,
        TimeUnit::Auto => 1,
    }
}

/// Floating-point epoch (fractional seconds, for example).
fn epoch_to_nanos(value: f64, unit: TimeUnit) -> Option<i64> {
    let nanos = value * nanos_per_unit(value.abs(), unit) as f64;
    (nanos.is_finite() && nanos.abs() < 9.2e18).then_some(nanos as i64)
}

/// Integer epoch, converted exactly.
fn int_epoch_to_nanos(value: i64, unit: TimeUnit) -> Option<i64> {
    value.checked_mul(nanos_per_unit(value.unsigned_abs() as f64, unit))
}

/// Parsed time plus, for an offset-less date-time, the year it carried.
fn parse_time(
    value: &Value,
    unit: TimeUnit,
    tracker: &mut RolloverTracker,
) -> Option<(EventTime, Option<i16>)> {
    match value {
        Value::String(s) => {
            // `/Date(1796211446433)/`: milliseconds since the epoch, UTC (Windows PowerShell
            // 5.1 `ConvertTo-Json`); an offset suffix (`+0100`) does not change the instant.
            if let Some(inner) = s.strip_prefix("/Date(").and_then(|r| r.strip_suffix(")/")) {
                let end = inner[1..].find(['+', '-']).map_or(inner.len(), |p| p + 1);
                let ms: i64 = inner[..end].parse().ok()?;
                return Some((
                    EventTime::Absolute {
                        unix_nanos: ms.checked_mul(1_000_000)?,
                    },
                    None,
                ));
            }
            // Digit strings are epochs (journald's __REALTIME_TIMESTAMP is microseconds).
            if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
                let nanos = int_epoch_to_nanos(s.parse().ok()?, unit)?;
                return Some((EventTime::Absolute { unix_nanos: nanos }, None));
            }
            if let Ok(ts) = s.parse::<jiff::Timestamp>() {
                let nanos = i64::try_from(ts.as_nanosecond()).ok()?;
                return Some((EventTime::Absolute { unix_nanos: nanos }, None));
            }
            let dt = s.parse::<jiff::civil::DateTime>().ok()?;
            let partial = PartialTime::from_date_time(
                ClockId::SOURCE_WALL,
                dt.month() as u8,
                dt.day() as u8,
                dt.hour() as u8,
                dt.minute() as u8,
                dt.second() as u8,
                dt.subsec_nanosecond() as u32,
            )
            .ok()?;
            Some((EventTime::Partial(tracker.apply(partial)), Some(dt.year())))
        }
        Value::Number(n) => {
            let nanos = match n.as_i64() {
                Some(i) => int_epoch_to_nanos(i, unit)?,
                None => epoch_to_nanos(n.as_f64()?, unit)?,
            };
            Some((EventTime::Absolute { unix_nanos: nanos }, None))
        }
        _ => None,
    }
}

fn small_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// True if the line (after leading whitespace) parses as a JSON object.
fn is_json_object_line(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii_start();
    trimmed.first() == Some(&b'{')
        && serde_json::from_slice::<Value>(line).is_ok_and(|v| v.is_object())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct JsonlBackend;

impl FormatBackend for JsonlBackend {
    fn id(&self) -> &'static str {
        JSONL_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut objects = 0u32;
        let mut journal = 0u32;
        let mut specialised = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if is_json_object_line(line) {
                objects += 1;
                if is_journal_entry(line) {
                    journal += 1;
                } else if is_docker_entry(line)
                    || is_winevent_entry(line)
                    || memchr::memmem::find(line, b"\"resourceLogs\"").is_some()
                    || super::cargo_json::is_cargo_message(line)
                {
                    specialised += 1;
                }
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        // Journal, Docker, Windows event, OTLP and Cargo entries are JSON objects too, but
        // their own backends read them better.
        let factor = if objects > 0 && (journal == objects || specialised == objects) {
            0.75
        } else {
            0.97
        };
        DetectionResult::new(
            factor * objects as f32 / total as f32,
            format!("{objects}/{total} lines are JSON objects ({journal} journal entries)"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(JSONL_FORMAT_ID, OPTIONS)?;
        Ok(Box::new(JsonlParser {
            mapping: Mapping::from_config(config)?,
            tracker: RolloverTracker::default(),
        }))
    }
}

struct JsonlParser {
    mapping: Mapping,
    tracker: RolloverTracker,
}

impl EventParser for JsonlParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line_range = LineRange::single(record.line);
        // A segment of an over-long line is never a complete JSON document.
        let parsed = if record.span.segment == 0 {
            serde_json::from_slice::<Value>(record.bytes).ok()
        } else {
            None
        };
        let Some(Value::Object(object)) = parsed else {
            // Not JSON, not an object, empty, or a segment of an over-long line.
            return out.accept(&ParsedEvent::text(
                record.span,
                line_range,
                record.bytes,
                ParseQuality::Unparsed,
            ));
        };
        let m = &self.mapping;
        let mut event =
            ParsedEvent::text(record.span, line_range, record.bytes, ParseQuality::Full);
        let mut partial = false;
        let mut consumed: Vec<&str> = Vec::with_capacity(6);

        // Native severity as written; numbers (bunyan, syslog) are kept as their JSON text.
        let numeric_level = first_key(&object, &m.severity)
            .filter(|k| object[*k].is_number())
            .map(|k| object[k].to_string());
        let mut year = None;
        if let Some(key) = first_key(&object, &m.time) {
            consumed.push(key);
            match parse_time(&object[key], m.time_unit, &mut self.tracker) {
                Some((time, y)) => {
                    event.time = time;
                    year = y;
                }
                None => partial = true,
            }
        }
        if let Some(key) = first_key(&object, &m.severity) {
            consumed.push(key);
            event.severity = match m.severity_scale {
                SeverityScale::Names => severity_of(&object[key]),
                SeverityScale::Syslog => syslog_severity_of(&object[key]),
                SeverityScale::Windows => windows_severity_of(&object[key]),
            };
            event.native_severity = object[key].as_str().or(numeric_level.as_deref());
        }
        if let Some(key) = first_key(&object, &m.component) {
            consumed.push(key);
            event.component = object[key].as_str().filter(|s| !s.is_empty());
        }
        // A non-UTF-8 journal field is an array of byte values (decoded lossily).
        let bytes_message: Option<String>;
        match first_key(&object, &m.message) {
            Some(key) => {
                consumed.push(key);
                match &object[key] {
                    Value::String(s) if m.trim_newline => {
                        let s = s.strip_suffix('\n').unwrap_or(s);
                        event.decoded_message = Some(s.strip_suffix('\r').unwrap_or(s));
                    }
                    Value::String(s) => event.decoded_message = Some(s),
                    Value::Array(items) => {
                        let bytes: Option<Vec<u8>> = items
                            .iter()
                            .map(|v| v.as_u64().and_then(|b| u8::try_from(b).ok()))
                            .collect();
                        bytes_message = bytes.map(|b| String::from_utf8_lossy(&b).into_owned());
                        match &bytes_message {
                            Some(text) => event.decoded_message = Some(text),
                            None => partial = true,
                        }
                    }
                    _ => partial = true,
                }
            }
            None => partial = true,
        }
        if let Some(key) = first_key(&object, &m.pid) {
            consumed.push(key);
            event.process_id = small_u32(&object[key]);
        }
        if let Some(key) = first_key(&object, &m.tid) {
            consumed.push(key);
            event.thread_id = small_u32(&object[key]);
        }

        // Remaining fields become typed attributes; nested values are kept as compact JSON.
        consumed.extend(m.skip.iter().map(String::as_str));
        let nested: Vec<(&str, String)> = object
            .iter()
            .filter(|(k, v)| !consumed.contains(&k.as_str()) && (v.is_object() || v.is_array()))
            .map(|(k, v)| (k.as_str(), v.to_string()))
            .collect();
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::with_capacity(object.len());
        for (key, value) in &object {
            if consumed.contains(&key.as_str()) {
                continue;
            }
            let attr = match value {
                Value::String(s) => AttrValue::Str(s),
                Value::Bool(b) => AttrValue::Bool(*b),
                Value::Null => AttrValue::Null,
                Value::Number(n) => match n.as_i64() {
                    Some(i) => AttrValue::Int(i),
                    None => n.as_f64().map_or(AttrValue::Null, AttrValue::Float),
                },
                Value::Object(_) | Value::Array(_) => {
                    let text = nested
                        .iter()
                        .find(|(k, _)| *k == key.as_str())
                        .map(|(_, t)| t.as_str())
                        .unwrap_or_default();
                    AttrValue::Str(text)
                }
            };
            attributes.push((key.as_str(), attr));
        }
        if let Some(y) = year {
            attributes.push(("time.year", AttrValue::Int(i64::from(y))));
        }
        if partial {
            event.parse_quality = ParseQuality::Partial;
        }
        event.attributes = &attributes;
        out.accept(&event)
    }

    fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_textual_and_numeric_levels() {
        assert_eq!(severity_of(&json!("WARNING")), Some(Severity::Warn));
        assert_eq!(severity_of(&json!("crit")), Some(Severity::Fatal));
        assert_eq!(severity_of(&json!(30)), Some(Severity::Info));
        assert_eq!(severity_of(&json!("chatty")), None);
        assert_eq!(severity_of(&json!(31)), None);
        assert_eq!(syslog_severity_of(&json!("6")), Some(Severity::Info));
        assert_eq!(syslog_severity_of(&json!(3)), Some(Severity::Error));
        assert_eq!(syslog_severity_of(&json!("x")), None);
        assert_eq!(syslog_severity_of(&json!(9)), None);
    }

    #[test]
    fn digit_strings_are_epochs() {
        let mut tracker = RolloverTracker::default();
        let (t, _) =
            parse_time(&json!("1795182900034000"), TimeUnit::Micros, &mut tracker).unwrap();
        assert_eq!(
            t,
            EventTime::Absolute {
                unix_nanos: 1_795_182_900_034_000_000
            }
        );
    }

    #[test]
    fn parses_times_without_inventing_zones() {
        let mut tracker = RolloverTracker::default();
        let (abs, year) = parse_time(
            &json!("2026-11-20T13:55:00.034Z"),
            TimeUnit::Auto,
            &mut tracker,
        )
        .unwrap();
        // 2026-11-20T13:55:00.034Z
        assert_eq!(
            abs,
            EventTime::Absolute {
                unix_nanos: 1_795_182_900_034_000_000
            }
        );
        assert_eq!(year, None);
        let (offset, _) = parse_time(
            &json!("2026-11-20T14:55:00.034+01:00"),
            TimeUnit::Auto,
            &mut tracker,
        )
        .unwrap();
        assert_eq!(offset, abs);
        let (naive, year) = parse_time(
            &json!("2026-11-20T13:55:00.034"),
            TimeUnit::Auto,
            &mut tracker,
        )
        .unwrap();
        assert!(matches!(naive, EventTime::Partial(_)));
        assert_eq!(year, Some(2026));
        assert!(parse_time(&json!("yesterday"), TimeUnit::Auto, &mut tracker).is_none());
    }

    #[test]
    fn infers_epoch_units() {
        let expected = Some(1_795_182_900_000_000_000);
        assert_eq!(epoch_to_nanos(1_795_182_900.0, TimeUnit::Auto), expected);
        assert_eq!(
            epoch_to_nanos(1_795_182_900_000.0, TimeUnit::Auto),
            expected
        );
        assert_eq!(
            epoch_to_nanos(1_795_182_900_000_000.0, TimeUnit::Auto),
            expected
        );
        assert_eq!(
            epoch_to_nanos(1_795_182_900.0, TimeUnit::Millis),
            Some(1_795_182_900_000_000)
        );
        assert_eq!(epoch_to_nanos(f64::INFINITY, TimeUnit::Auto), None);
        assert_eq!(
            int_epoch_to_nanos(1_795_182_900_123_456_789, TimeUnit::Auto),
            Some(1_795_182_900_123_456_789)
        );
        assert_eq!(
            int_epoch_to_nanos(1_795_182_900_123, TimeUnit::Auto),
            Some(1_795_182_900_123_000_000)
        );
        assert_eq!(int_epoch_to_nanos(i64::MAX / 10, TimeUnit::Seconds), None);
    }

    #[test]
    fn probe_counts_object_lines() {
        assert!(JsonlBackend.probe(b"{\"a\":1}\n{\"b\":2}\n").score > 0.9);
        assert!(JsonlBackend.probe(b"[1,2]\nplain\n").score < 0.1);
        assert!(JsonlBackend.probe(b"{\"a\":1}\nnot json\n").score < 0.5);
    }

    #[test]
    fn rejects_unknown_options() {
        let config = ParserConfig::default().with("time_unit", "days");
        assert!(JsonlBackend.create_parser(&config).is_err());
        let config = ParserConfig::default().with("timefield", "ts");
        assert!(JsonlBackend.create_parser(&config).is_err());
    }
}
