//! Captures produced by `logscope run` (spec sections 10.1 `manage_captures` and 11.4),
//! shared by the CLI and the MCP server: summaries without local paths, attachment of the
//! streams to an investigation, and purge.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use logscope_core::engine::display::redact_attribute;
use logscope_core::ingest::Snapshot;
use logscope_core::render::{Redactions, redact, truncate};
use logscope_model::process::{CaptureCompleteness, ProcessOutcome, StreamKind};
use logscope_model::{CancelToken, CaptureId, Error, InvestigationId, Result};
use logscope_registry::{CaptureRecord, Registry};
use serde_json::{Value, json};

use crate::state::{SourceRequest, captures_dir, source_record};

/// `KEY=VALUE` run conditions: plain keys of at most 40 characters, values redacted and
/// truncated to 200 bytes, at most 20.
pub fn parse_conditions(items: &[String]) -> Result<BTreeMap<String, String>> {
    if items.len() > 20 {
        return Err(Error::InvalidQuery("at most 20 conditions".into()));
    }
    let mut out = BTreeMap::new();
    for item in items {
        let (key, value) = item
            .split_once('=')
            .filter(|(k, _)| {
                !k.is_empty()
                    && k.len() <= 40
                    && k.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
            })
            .ok_or_else(|| {
                Error::InvalidQuery(format!(
                    "condition `{item}`: use KEY=VALUE with a key of letters, digits, `_`, `-` or `.`"
                ))
            })?;
        out.insert(key.to_owned(), truncate(&redact(value).0, 200).0);
    }
    Ok(out)
}

/// Spool directory of a capture.
pub fn spool_dir(state_dir: &Path, id: &CaptureId) -> PathBuf {
    captures_dir(state_dir).join(id.as_str())
}

/// Spool file of one stream of a capture.
pub fn stream_path(state_dir: &Path, id: &CaptureId, stream: StreamKind) -> PathBuf {
    spool_dir(state_dir, id).join(match stream {
        StreamKind::Stdout => "stdout.log",
        StreamKind::Stderr => "stderr.log",
    })
}

fn completeness_json(c: &CaptureCompleteness) -> Value {
    match c {
        CaptureCompleteness::Complete => json!("complete"),
        CaptureCompleteness::Partial { reasons, .. } => json!({"partial": reasons}),
        CaptureCompleteness::Unknown => json!("unknown"),
        CaptureCompleteness::Unavailable { reason } => json!({"unavailable": reason}),
    }
}

/// Run conditions, each value redacted in the context of its key.
pub fn redacted_conditions(
    conditions: &BTreeMap<String, String>,
    redactions: &mut Redactions,
) -> BTreeMap<String, String> {
    conditions
        .iter()
        .map(|(k, v)| (k.clone(), redact_attribute(k, v, redactions)))
        .collect()
}

/// Compact, redacted description of a capture, without any local path.
pub fn summary(record: &CaptureRecord, redactions: &mut Redactions) -> Value {
    let m = &record.manifest;
    let mut command = vec![m.invocation.program.clone()];
    command.extend(m.invocation.args.iter().cloned());
    let command = redactions.clean(&command.join(" "));
    let streams: Vec<Value> = m
        .streams
        .iter()
        .map(|s| {
            json!({
                "stream": s.stream,
                "bytes": s.bytes,
                "classification": s.classification,
                "backend": s.backend,
                "events": s.events,
                "index_status": s.index_status,
                "completeness": completeness_json(&s.completeness),
            })
        })
        .collect();
    let finished = m.finished_at_unix_ms.is_some();
    json!({
        "capture_id": m.capture_id.as_str(),
        "created_at": jiff::Timestamp::from_millisecond(record.created_at_ms)
            .map(|t| t.to_string())
            .unwrap_or_default(),
        "command": logscope_core::render::truncate(&command, 200).0,
        "cwd": redactions.clean(&m.invocation.cwd),
        "outcome": if finished { serde_json::to_value(&m.outcome).unwrap_or(Value::Null) } else { json!({"kind": "interrupted", "detail": "the wrapper stopped before writing the final manifest"}) },
        "exit_code": (finished && !matches!(m.outcome, ProcessOutcome::Unknown))
            .then(|| logscope_process::exit_code(&m.outcome)),
        "completeness": completeness_json(&m.completeness),
        "investigation_id": record.investigation_id.as_ref().map(|i| i.as_str().to_owned()),
        "conditions": redacted_conditions(&m.conditions, redactions),
        "streams": streams,
    })
}

/// Attaches a capture to an investigation of the same project and registers its indexed
/// streams as sources of the investigation. Returns the streams attached.
pub fn attach_streams(
    registry: &mut Registry,
    state_dir: &Path,
    project_key: &str,
    investigation: &InvestigationId,
    capture: &CaptureId,
    cancel: &CancelToken,
) -> Result<Vec<StreamKind>> {
    let record = registry.capture(capture)?;
    if record.project_root != project_key {
        return Err(Error::PermissionDenied(format!(
            "capture {capture} belongs to another project"
        )));
    }
    if record.manifest.finished_at_unix_ms.is_none() {
        return Err(Error::Conflict(format!(
            "capture {capture} has no final manifest (still running or interrupted)"
        )));
    }
    registry.attach_capture(capture, investigation)?;
    let mut attached = Vec::new();
    for stream in &record.manifest.streams {
        if stream.index_status.as_deref() != Some("ready") {
            continue;
        }
        let path = stream_path(state_dir, capture, stream.stream);
        let snapshot = Snapshot::from_file(&path, cancel)?;
        if Some(snapshot.id) != stream.snapshot {
            return Err(Error::SourceChanged(format!(
                "the {:?} spool of {capture} no longer matches its manifest",
                stream.stream
            )));
        }
        let request = SourceRequest {
            format: stream.backend.clone(),
            options: Default::default(),
        };
        registry.register_snapshot(&source_record(&snapshot, &request, "capture")?)?;
        registry.attach_snapshot(investigation, &snapshot.id)?;
        attached.push(stream.stream);
    }
    Ok(attached)
}

/// Deletes the captures of a project created before `cutoff_ms`: spool files, then
/// registry records. Returns how many were purged.
pub fn purge(
    registry: &mut Registry,
    state_dir: &Path,
    project_key: &str,
    cutoff_ms: i64,
) -> Result<usize> {
    let ids = registry.captures_created_before(project_key, cutoff_ms)?;
    let mut purged = 0;
    for id in ids {
        let dir = spool_dir(state_dir, &id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(&dir, e)),
        }
        if registry.delete_capture(&id)? {
            purged += 1;
        }
    }
    Ok(purged)
}
