//! Turning index rows into displayable items: decoded message, fields, redaction.
//!
//! The index does not store messages. For display, the event's raw bytes are re-read and
//! parsed again with the backend and configuration that built the index, which recovers the
//! decoded message (JSON string escapes, multi-line logcat groups) without any
//! format-specific code here.

use std::path::Path;

use logscope_model::{CancelToken, ParsedEvent, Result};
use serde_json::{Map, Value, json};

use crate::formats::{EventSink, FormatRegistry, ParserConfig};
use crate::ingest::{FramingOptions, frame};
use crate::render::{MAX_ITEM_MESSAGE_BYTES, Redactions, format_time, truncate};
use crate::store::index::{EventView, StoredAttr};
use crate::store::persist::IndexMeta;

struct FirstMessage(Option<Vec<u8>>);

impl EventSink for FirstMessage {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        if self.0.is_none() {
            self.0 = Some(event.message_bytes().to_vec());
        }
        Ok(())
    }
}

/// Re-parses one event's raw bytes to recover its decoded message. Falls back to the raw
/// message slice if the backend is unavailable or produces nothing.
pub fn decoded_message(
    registry: &FormatRegistry,
    meta: &IndexMeta,
    view: &EventView<'_>,
    raw: &[u8],
) -> Vec<u8> {
    let fallback = || raw[view.message_offset().min(raw.len())..].to_vec();
    let Some(backend) = registry.get(&meta.backend_id) else {
        return fallback();
    };
    let config = ParserConfig {
        options: meta.parser_config.clone(),
    };
    let Ok(mut parser) = backend.create_parser(&config) else {
        return fallback();
    };
    let mut sink = FirstMessage(None);
    let options = FramingOptions {
        chunk_size: 64 * 1024,
        max_record_len: raw.len().max(1),
    };
    let ok = frame(
        raw,
        options,
        &CancelToken::new(),
        Path::new("<event>"),
        |record| parser.push(&record, &mut sink),
    )
    .and_then(|_| parser.finish(&mut sink));
    match (ok, sink.0) {
        (Ok(()), Some(message)) => message,
        _ => fallback(),
    }
}

/// Redacts a string attribute value in the context of its key.
pub fn redact_attribute(key: &str, value: &str, redactions: &mut Redactions) -> String {
    let combined = format!("{key}={value}");
    let cleaned = redactions.clean(&combined);
    match cleaned.strip_prefix(&format!("{key}=")) {
        Some(rest) if cleaned != combined => rest.to_owned(),
        // Unchanged in context: still apply the value-only rules (JWT, query strings...).
        _ => redactions.clean(value),
    }
}

/// JSON item for a search result or a timeline row.
pub fn event_item(
    view: &EventView<'_>,
    raw: &[u8],
    message: &[u8],
    redactions: &mut Redactions,
) -> Value {
    let lines = view.lines(raw);
    let mut item = Map::new();
    item.insert("id".into(), json!(view.id().to_string()));
    item.insert("lines".into(), json!([lines.start, lines.end]));
    item.insert("time".into(), json!(format_time(&view.time())));
    item.insert(
        "severity".into(),
        json!(view.severity().map(|s| s.as_str())),
    );
    item.insert(
        "component".into(),
        json!(view.component().map(|c| redactions.clean(c))),
    );
    if let Some(pid) = view.pid() {
        item.insert("pid".into(), json!(pid));
    }
    if let Some(tid) = view.tid() {
        item.insert("tid".into(), json!(tid));
    }
    let text = redactions.clean(&String::from_utf8_lossy(message));
    let (text, truncated) = truncate(&text, MAX_ITEM_MESSAGE_BYTES);
    item.insert("message".into(), json!(text));
    if truncated {
        item.insert("truncated".into(), json!(true));
    }
    let quality = view.quality();
    if quality != logscope_model::ParseQuality::Full {
        item.insert(
            "quality".into(),
            serde_json::to_value(quality).unwrap_or(Value::Null),
        );
    }
    let attributes: Map<String, Value> = view
        .attributes()
        .map(|(k, v)| {
            let value = match v {
                // Redacted together with its key: `api_key` + `abc` is a credential even
                // though `abc` alone looks harmless.
                StoredAttr::Str(s) => json!(redact_attribute(k, s, redactions)),
                StoredAttr::Int(i) => json!(i),
                StoredAttr::Float(f) => json!(f),
                StoredAttr::Bool(b) => json!(b),
                StoredAttr::Null => Value::Null,
            };
            (k.to_owned(), value)
        })
        .collect();
    if !attributes.is_empty() {
        item.insert("attributes".into(), Value::Object(attributes));
    }
    Value::Object(item)
}

/// One-line text form of an item: `id  L12  time  sev component[pid/tid]: message`.
pub fn event_line(item: &Value) -> String {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    let lines = &item["lines"];
    let line = match (lines[0].as_u64(), lines[1].as_u64()) {
        (Some(a), Some(b)) if a != b => format!("L{a}-{b}"),
        (Some(a), _) => format!("L{a}"),
        _ => String::new(),
    };
    let ids = match (
        item.get("pid").and_then(Value::as_u64),
        item.get("tid").and_then(Value::as_u64),
    ) {
        (Some(p), Some(t)) => format!("[{p}/{t}]"),
        (Some(p), None) => format!("[{p}]"),
        _ => String::new(),
    };
    let sev = item
        .get("severity")
        .and_then(Value::as_str)
        .map_or("-", |s| s);
    let message = s("message").replace('\n', "\n    ");
    format!(
        "{}  {line}  {}  {sev} {}{ids}: {message}",
        s("id"),
        item.get("time").and_then(Value::as_str).unwrap_or("-"),
        s("component"),
    )
}
