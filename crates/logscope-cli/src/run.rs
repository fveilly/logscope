//! `logscope run -- <program> <args>` and `logscope captures` (spec section 11.4, ADR-0014).
//!
//! The wrapper writes the capture manifest before the launch (a crash leaves a visible,
//! unfinished capture), runs the program with its native argv, snapshots and indexes each
//! stream, records the final manifest in the registry, then prints a bounded, redacted
//! preview. Its exit code is the command's (128 + N for signal N, 124 on timeout, 130 when
//! cancelled); 125/126/127 are reserved for the wrapper's own failures, a program that cannot
//! be executed, and a missing program. A failure after the command ran never replaces the
//! command's code: it is reported in the preview and the manifest.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use clap::{Args, Subcommand};
use logscope_core::config;
use logscope_core::engine::overview::overview;
use logscope_core::engine::query::{QuerySpec, SortOrder};
use logscope_core::engine::views::search_item;
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::formats::hints::format_hint;
use logscope_core::ingest::{IngestOptions, Snapshot};
use logscope_core::render::{
    Limits, Page, Redactions, bounded_warnings, json_page, redact, text_page, truncate,
};
use logscope_core::store::persist::IndexCache;
use logscope_mcp::captures::{attach_streams, purge, spool_dir, summary};
use logscope_mcp::state::project_root_from_env;
use logscope_model::process::StreamKind;
use logscope_model::process::{
    CaptureCompleteness, CaptureManifest, MANIFEST_SCHEMA_VERSION, ProcessOutcome,
    RedactedInvocation, StreamCapture,
};
use logscope_model::{CancelToken, CaptureId, Error, InvestigationId, Result};
use logscope_process::{EXIT_WRAPPER, RunOptions, RunResult, StreamResult, now_unix_ms};
use logscope_registry::{Registry, default_state_dir, ensure_private_dir};
use serde_json::{Map, Value, json};

use crate::analysis::{OUTPUT_SCHEMA_VERSION, parse_duration_ms};

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Attach the capture to this investigation (manual use and scripts; Claude attaches
    /// through `manage_captures`).
    #[arg(long)]
    pub investigation: Option<String>,
    /// Format of the outputs (text, logcat, jsonl); hinted from the command otherwise.
    #[arg(long)]
    pub format: Option<String>,
    /// Stop the command after this duration (`30s`, `10m`).
    #[arg(long)]
    pub timeout: Option<String>,
    /// Print the preview as JSON.
    #[arg(long)]
    pub json: bool,
    /// Output target of the preview in estimated tokens.
    #[arg(long)]
    pub max_tokens: Option<u64>,
    /// The program and its arguments, after `--`.
    #[arg(last = true, required = true, value_parser = clap::value_parser!(OsString))]
    pub command: Vec<OsString>,
}

#[derive(Debug, Args)]
pub struct CapturesArgs {
    #[command(subcommand)]
    pub action: CapturesAction,
}

#[derive(Debug, Subcommand)]
pub enum CapturesAction {
    /// Recent captures of the project.
    List {
        #[arg(long, default_value_t = 20)]
        limit: u32,
        #[arg(long)]
        json: bool,
    },
    /// State of one capture, with the paths of its spool files.
    Status {
        capture_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Deletes the project's captures older than a duration (`7d`, `12h`, `30m`).
    Purge {
        #[arg(long)]
        older_than: String,
        #[arg(long)]
        json: bool,
    },
}

/// `7d`, `12h`, or any duration accepted by the other commands.
fn parse_age_ms(text: &str) -> Result<u64> {
    let bad = || Error::InvalidQuery(format!("invalid age `{text}` (use 7d, 12h or 30m)"));
    if let Some(d) = text.strip_suffix('d') {
        return d
            .trim()
            .parse::<u64>()
            .map_err(|_| bad())?
            .checked_mul(86_400_000)
            .ok_or_else(bad);
    }
    if let Some(h) = text.strip_suffix('h') {
        return h
            .trim()
            .parse::<u64>()
            .map_err(|_| bad())?
            .checked_mul(3_600_000)
            .ok_or_else(bad);
    }
    parse_duration_ms(text)
}

/// Program and arguments as stored: redacted, never the environment.
fn invocation(command: &[OsString], project: &Path) -> RedactedInvocation {
    let clean = |s: &OsString| redact(&s.to_string_lossy()).0.into_owned();
    let cwd = match std::env::current_dir()
        .ok()
        .and_then(|d| std::fs::canonicalize(d).ok())
    {
        Some(dir) => match dir.strip_prefix(project) {
            Ok(rel) if rel.as_os_str().is_empty() => "<project>".to_owned(),
            Ok(rel) => format!("<project>/{}", rel.to_string_lossy().replace('\\', "/")),
            Err(_) => "<outside the project>".to_owned(),
        },
        None => "<unknown>".to_owned(),
    };
    RedactedInvocation {
        program: clean(&command[0]),
        args: command[1..].iter().map(clean).collect(),
        cwd,
    }
}

/// `text`, `binary` (NUL bytes or mostly invalid UTF-8 in the first 64 KiB) or `empty`.
fn classify(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return "unreadable".into();
    };
    if bytes.is_empty() {
        return "empty".into();
    }
    let head = &bytes[..bytes.len().min(64 * 1024)];
    let invalid = String::from_utf8_lossy(head).matches('\u{FFFD}').count();
    if head.contains(&0) || invalid * 10 > head.len() / 4 {
        "binary".into()
    } else {
        "text".into()
    }
}

struct Indexed {
    capture: StreamCapture,
    opened: Option<OpenedIndex>,
}

fn stream_capture(
    result: &StreamResult,
    format: Option<&str>,
    hint: Option<&'static str>,
    formats: &FormatRegistry,
    state_dir: &Path,
    cancel: &CancelToken,
) -> Indexed {
    let mut capture = StreamCapture {
        stream: result.stream,
        snapshot: None,
        bytes: result.captured,
        chunks: result.chunks,
        first_receive_seq: result.first_receive_seq,
        last_receive_seq: result.last_receive_seq,
        completeness: if result.complete() {
            CaptureCompleteness::Complete
        } else {
            CaptureCompleteness::Partial {
                reasons: result.problems.clone(),
                missing_ranges: result.missing.clone(),
            }
        },
        classification: None,
        backend: None,
        events: None,
        index_status: None,
    };
    let classification = classify(&result.path);
    capture.classification = Some(classification.clone());
    if let Ok(snapshot) = Snapshot::from_file(&result.path, cancel) {
        capture.snapshot = Some(snapshot.id);
    }
    if classification != "text" {
        capture.index_status = Some(format!("skipped: {classification}"));
        return Indexed {
            capture,
            opened: None,
        };
    }
    let options = OpenOptions {
        format: format.map(str::to_owned),
        ingest: IngestOptions {
            hint,
            ..IngestOptions::default()
        },
        cache: Some(IndexCache::new(state_dir.join("index"))),
        ..OpenOptions::default()
    };
    match open_index(&result.path, formats, &options, cancel) {
        Ok(opened) => {
            capture.backend = Some(opened.meta.backend_id.clone());
            capture.events = Some(opened.index.len() as u64);
            capture.index_status = Some("ready".into());
            Indexed {
                capture,
                opened: Some(opened),
            }
        }
        Err(e) => {
            capture.index_status = Some(format!("failed: {}", e.code()));
            Indexed {
                capture,
                opened: None,
            }
        }
    }
}

/// Preview of one stream: size, format, severities, main components, first errors, tail.
fn stream_preview(
    indexed: &Indexed,
    formats: &FormatRegistry,
    redactions: &mut Redactions,
    cancel: &CancelToken,
) -> Value {
    let c = &indexed.capture;
    let mut item = Map::new();
    item.insert("stream".into(), json!(c.stream));
    item.insert("bytes".into(), json!(c.bytes));
    item.insert("classification".into(), json!(c.classification));
    item.insert("index_status".into(), json!(c.index_status));
    if let CaptureCompleteness::Partial { reasons, .. } = &c.completeness {
        item.insert("incomplete".into(), json!(reasons));
    }
    let Some(opened) = &indexed.opened else {
        return Value::Object(item);
    };
    item.insert("backend".into(), json!(c.backend));
    item.insert("events".into(), json!(c.events));
    let ov = overview(&opened.index, 5);
    item.insert("severity".into(), json!(ov.severity));
    let components: Vec<Value> = ov
        .top_components
        .iter()
        .map(|s| json!([redactions.clean(&s.name), s.events]))
        .collect();
    if !components.is_empty() {
        item.insert("components".into(), json!(components));
    }
    let short = |v: Value| -> Value {
        let mut v = v;
        if let Some(m) = v.get("message").and_then(Value::as_str) {
            v["message"] = json!(truncate(m, 200).0);
        }
        if let Some(obj) = v.as_object_mut() {
            obj.remove("attributes");
        }
        v
    };
    let errors = QuerySpec {
        severity_min: Some(logscope_model::Severity::Error),
        sort: SortOrder::Relevance,
        limit: 3,
        ..QuerySpec::default()
    };
    if let Ok(found) = search(&opened.snapshot, &opened.index, &errors, cancel) {
        let rows: Vec<Value> = found
            .rows
            .iter()
            .filter_map(|r| search_item(formats, opened, *r, redactions).ok())
            .map(short)
            .collect();
        if !rows.is_empty() {
            item.insert("errors".into(), json!(rows));
        }
    }
    let n = opened.index.len();
    let tail: Vec<Value> = (n.saturating_sub(5)..n)
        .filter_map(|r| search_item(formats, opened, r, redactions).ok())
        .map(short)
        .collect();
    if !tail.is_empty() {
        item.insert("tail".into(), json!(tail));
    }
    Value::Object(item)
}

fn outcome_text(outcome: &ProcessOutcome) -> String {
    match outcome {
        ProcessOutcome::Exited { code } => match logscope_process::windows_status_name(*code) {
            Some(name) if cfg!(windows) => {
                format!("exited with code {code} (0x{:08X}, {name})", *code as u32)
            }
            _ => format!("exited with code {code}"),
        },
        ProcessOutcome::Signaled {
            signal,
            description,
        } => format!("killed by {description} ({signal})"),
        ProcessOutcome::TimedOut { after_ms } => format!("timed out after {after_ms} ms"),
        ProcessOutcome::Cancelled => "cancelled".into(),
        ProcessOutcome::FailedToStart { reason } => format!("failed to start: {reason}"),
        ProcessOutcome::Unknown => "unknown".into(),
    }
}

/// Everything before the launch; any failure here means exit code 125 and no launch.
struct Prepared {
    registry: Registry,
    state_dir: std::path::PathBuf,
    project_key: String,
    capture_id: CaptureId,
    manifest: CaptureManifest,
    investigation: Option<InvestigationId>,
    format: Option<String>,
    hint: Option<&'static str>,
}

/// Opens the registry, applies retention and records a new, unfinished capture.
fn begin(
    command: &[OsString],
    format: Option<String>,
    investigation: Option<&str>,
) -> Result<Prepared> {
    let project = project_root_from_env()?;
    let project_key = project.key();
    let state_dir = default_state_dir()?;
    let mut registry = Registry::open_in(&state_dir)?;
    let cfg = config::current().capture.clone();
    let investigation = match investigation {
        Some(id) => {
            let id: InvestigationId = id.parse()?;
            let inv = registry.investigation(&id)?;
            if inv.project_root != project_key {
                return Err(Error::PermissionDenied(format!(
                    "investigation {id} belongs to another project"
                )));
            }
            Some(id)
        }
        None => None,
    };
    if cfg.retention_days > 0 {
        let cutoff = now_unix_ms() - (cfg.retention_days as i64) * 86_400_000;
        // Best effort: an old capture that cannot be purged never blocks a new run.
        let _ = purge(&mut registry, &state_dir, &project_key, cutoff);
    }
    let capture_id = registry.new_capture_id()?;
    ensure_private_dir(&spool_dir(&state_dir, &capture_id))?;
    let argv: Vec<String> = command
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let hint = format_hint(&argv_refs);
    let manifest = CaptureManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        capture_id: capture_id.clone(),
        investigation_id: None,
        invocation: invocation(command, &project.canonical),
        started_at_unix_ms: now_unix_ms(),
        finished_at_unix_ms: None,
        outcome: ProcessOutcome::Unknown,
        streams: Vec::new(),
        completeness: CaptureCompleteness::Unknown,
        format_hint: format.clone().or(hint.map(str::to_owned)),
    };
    // Recorded before the launch: a crashed wrapper leaves an unfinished capture behind.
    registry.record_capture(&manifest, &project_key)?;
    Ok(Prepared {
        registry,
        state_dir,
        project_key,
        capture_id,
        manifest,
        investigation,
        format,
        hint,
    })
}

fn prepare(args: &RunArgs) -> Result<(Prepared, RunOptions)> {
    let p = begin(
        &args.command,
        args.format.clone(),
        args.investigation.as_deref(),
    )?;
    let cfg = &config::current().capture;
    let timeout = match &args.timeout {
        Some(t) => Some(Duration::from_millis(parse_duration_ms(t)?)),
        None => cfg.timeout_secs.map(Duration::from_secs),
    };
    let options = RunOptions {
        program: args.command[0].clone(),
        args: args.command[1..].to_vec(),
        spool_dir: spool_dir(&p.state_dir, &p.capture_id),
        timeout,
        max_stream_bytes: cfg.max_stream_bytes,
        grace: Duration::from_millis(cfg.grace_ms),
    };
    Ok((p, options))
}

/// Records an output the wrapper did not run (the Bash tool's, through a hook) as a
/// capture: the outcome stays unknown and the capture is never called complete, since the
/// host may have truncated it. Returns the capture id and the text preview.
pub fn import_output(
    command: &str,
    stdout: &str,
    stderr: &str,
    interrupted: bool,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<(CaptureId, String)> {
    let words: Vec<OsString> = command.split_whitespace().map(OsString::from).collect();
    let words = if words.is_empty() {
        vec![OsString::from("<empty>")]
    } else {
        words
    };
    let mut p = begin(&words, None, None)?;
    let dir = spool_dir(&p.state_dir, &p.capture_id);
    let now = now_unix_ms();
    let stream = |kind: StreamKind, name: &str, text: &str, seq: u64| -> Result<StreamResult> {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| Error::io(&path, e))?;
        let len = text.len() as u64;
        Ok(StreamResult {
            stream: kind,
            path,
            captured: len,
            emitted: len,
            chunks: u64::from(len > 0),
            first_receive_seq: (len > 0).then_some(seq),
            last_receive_seq: (len > 0).then_some(seq),
            problems: if interrupted {
                vec!["the host reported the command as interrupted".into()]
            } else {
                Vec::new()
            },
            missing: Vec::new(),
        })
    };
    let result = RunResult {
        outcome: ProcessOutcome::Unknown,
        started_at_unix_ms: now,
        finished_at_unix_ms: now,
        stdout: stream(StreamKind::Stdout, "stdout.log", stdout, 0)?,
        stderr: stream(StreamKind::Stderr, "stderr.log", stderr, 1)?,
    };
    let page = finish(&mut p, &result, true, false, None, formats, cancel);
    Ok((p.capture_id, page.text))
}

/// After the run: indexes the streams, records the final manifest, attaches if asked, and
/// renders the preview. Every failure is reported; none replaces the command's exit code.
#[allow(clippy::too_many_arguments)]
fn finish(
    p: &mut Prepared,
    result: &RunResult,
    imported: bool,
    as_json: bool,
    max_tokens: Option<u64>,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Page {
    let exit_code = result.exit_code();
    let mut warnings = Vec::new();
    if imported {
        warnings.push(
            "imported from the Bash tool output by the LogScope hook: exit status and completeness not proven"
                .to_owned(),
        );
    }
    let indexed: Vec<Indexed> = if matches!(result.outcome, ProcessOutcome::FailedToStart { .. }) {
        Vec::new()
    } else {
        [&result.stdout, &result.stderr]
            .into_iter()
            .map(|s| {
                stream_capture(
                    s,
                    p.format.as_deref(),
                    p.hint,
                    formats,
                    &p.state_dir,
                    cancel,
                )
            })
            .collect()
    };
    let m = &mut p.manifest;
    m.finished_at_unix_ms = Some(result.finished_at_unix_ms);
    m.outcome = result.outcome.clone();
    m.streams = indexed.iter().map(|i| i.capture.clone()).collect();
    let reasons: Vec<String> = indexed
        .iter()
        .flat_map(|i| match &i.capture.completeness {
            CaptureCompleteness::Partial { reasons, .. } => reasons
                .iter()
                .map(|r| format!("{:?}: {r}", i.capture.stream).to_lowercase())
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    m.completeness = if let ProcessOutcome::FailedToStart { reason } = &result.outcome {
        CaptureCompleteness::Unavailable {
            reason: reason.clone(),
        }
    } else if !reasons.is_empty() {
        CaptureCompleteness::Partial {
            reasons,
            missing_ranges: Vec::new(),
        }
    } else if imported {
        CaptureCompleteness::Unknown
    } else {
        CaptureCompleteness::Complete
    };
    if let Err(e) = p.registry.record_capture(m, &p.project_key) {
        warnings.push(format!("the final manifest could not be recorded: {e}"));
    }
    let _ = std::fs::write(
        spool_dir(&p.state_dir, &p.capture_id).join("manifest.json"),
        serde_json::to_vec_pretty(&*m).unwrap_or_default(),
    );

    let mut attached = false;
    if let Some(inv) = &p.investigation {
        match attach_streams(
            &mut p.registry,
            &p.state_dir,
            &p.project_key,
            inv,
            &p.capture_id,
            cancel,
        ) {
            Ok(_) => attached = true,
            Err(e) => warnings.push(format!("not attached to {inv}: {e}")),
        }
    }

    let limits = Limits::resolve(
        None,
        Some(max_tokens.unwrap_or(config::current().budget.call_target_tokens)),
    );
    let mut redactions = Redactions::default();
    let streams: Vec<Value> = indexed
        .iter()
        .map(|i| stream_preview(i, formats, &mut redactions, cancel))
        .collect();
    let m = &p.manifest;
    let mut command = vec![m.invocation.program.clone()];
    command.extend(m.invocation.args.iter().cloned());
    let command = truncate(&command.join(" "), 200).0;
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let duration_ms = result.finished_at_unix_ms - result.started_at_unix_ms;
    let page: Page = if as_json {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("capture"));
        e.insert("capture_id".into(), json!(p.capture_id.as_str()));
        e.insert(
            "investigation_id".into(),
            json!(attached.then(|| p.investigation.as_ref().map(|i| i.as_str().to_owned()))),
        );
        e.insert("command".into(), json!(command));
        e.insert("outcome".into(), json!(m.outcome));
        e.insert("exit_code".into(), json!(exit_code));
        e.insert(
            "capture_completeness".into(),
            serde_json::to_value(&m.completeness).unwrap_or(Value::Null),
        );
        e.insert("duration_ms".into(), json!(duration_ms));
        e.insert("raw_available".into(), json!(true));
        e.insert("redactions".into(), json!(redactions.0));
        e.insert("warnings".into(), json!(warnings));
        e.insert(
            "next".into(),
            json!(format!(
                "manage_captures attach {} (MCP), or `logscope captures status {}`",
                p.capture_id, p.capture_id
            )),
        );
        json_page(e, streams, &limits)
    } else {
        let mut header = vec![format!(
            "logscope capture {}: `{}` {} in {} ms",
            p.capture_id,
            command,
            outcome_text(&m.outcome),
            duration_ms
        )];
        match &m.completeness {
            CaptureCompleteness::Complete => {}
            CaptureCompleteness::Partial { reasons, .. } => {
                header.push(format!("capture INCOMPLETE: {}", reasons.join("; ")));
            }
            CaptureCompleteness::Unavailable { reason } => {
                header.push(format!("no capture: {reason}"));
            }
            CaptureCompleteness::Unknown => {}
        }
        let lines: Vec<String> = streams
            .iter()
            .map(|s| {
                let mut line = format!(
                    "{}: {} bytes, {}",
                    s["stream"].as_str().unwrap_or("?"),
                    s["bytes"],
                    s["index_status"].as_str().unwrap_or("not indexed")
                );
                if let Some(backend) = s["backend"].as_str() {
                    line.push_str(&format!(", {backend}, {} events", s["events"]));
                }
                if let Some(sev) = s["severity"].as_object() {
                    let parts: Vec<String> = sev.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    line.push_str(&format!(" ({})", parts.join(" ")));
                }
                for (label, key) in [("first errors", "errors"), ("last lines", "tail")] {
                    if let Some(rows) = s[key].as_array() {
                        line.push_str(&format!("\n  {label}:"));
                        for r in rows {
                            line.push_str(&format!(
                                "\n    L{} {}",
                                r["lines"][0],
                                r["message"].as_str().unwrap_or("").replace('\n', " | ")
                            ));
                        }
                    }
                }
                line
            })
            .collect();
        let mut footer = Vec::new();
        if !indexed.is_empty() {
            footer.push(format!(
                "next: attach with MCP manage_captures (attach {}), or `logscope captures status {}`{}",
                p.capture_id,
                p.capture_id,
                if attached { " (attached to the investigation)" } else { "" }
            ));
        }
        footer.extend(warnings.iter().map(|w| format!("warning: {w}")));
        text_page(&header, &lines, &footer, &limits)
    };
    // The preview is debited from the investigation it was attached to.
    if attached && let Some(inv) = &p.investigation {
        let call = format!("run-{}", p.capture_id);
        let _ = p
            .registry
            .debit_budget(inv, &call, page.estimated_tokens, page.text.len() as u64);
    }
    page
}

/// Runs the command; returns the preview to print and the wrapper's exit code.
pub fn run_command(
    args: &RunArgs,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> (String, i32) {
    let wrapper_error = |e: &Error| -> (String, i32) {
        let raw = e.to_string();
        let (message, _) = redact(&raw);
        let text = if args.json {
            json!({"schema_version": OUTPUT_SCHEMA_VERSION, "error": {"code": e.code(), "message": message, "stage": "before launch"}}).to_string()
        } else {
            format!(
                "logscope run: error before launch [{}]: {message}; the command was not run",
                e.code()
            )
        };
        (text, EXIT_WRAPPER)
    };
    let (mut p, options) = match prepare(args) {
        Ok(p) => p,
        Err(e) => return wrapper_error(&e),
    };
    let result = match logscope_process::run(&options, cancel) {
        Ok(r) => r,
        Err(e) => {
            p.manifest.outcome = ProcessOutcome::FailedToStart {
                reason: format!("spool: {e}"),
            };
            p.manifest.finished_at_unix_ms = Some(now_unix_ms());
            p.manifest.completeness = CaptureCompleteness::Unavailable {
                reason: "spool failure".into(),
            };
            let _ = p.registry.record_capture(&p.manifest, &p.project_key);
            return wrapper_error(&e);
        }
    };
    let page = finish(
        &mut p,
        &result,
        false,
        args.json,
        args.max_tokens,
        formats,
        cancel,
    );
    (page.text, result.exit_code())
}

fn open_registry() -> Result<(Registry, std::path::PathBuf, String)> {
    let project = project_root_from_env()?;
    let state_dir = default_state_dir()?;
    Ok((Registry::open_in(&state_dir)?, state_dir, project.key()))
}

/// `logscope captures ...`.
pub fn run_captures(args: &CapturesArgs) -> Result<Page> {
    let (mut registry, state_dir, project_key) = open_registry()?;
    let limits = Limits::resolve(None, Some(config::current().budget.call_target_tokens));
    let mut redactions = Redactions::default();
    let envelope = |kind: &str| {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!(kind));
        e
    };
    match &args.action {
        CapturesAction::List { limit, json } => {
            let ids = registry.recent_captures(&project_key, (*limit).clamp(1, 200))?;
            let items: Vec<Value> = ids
                .iter()
                .filter_map(|id| registry.capture(id).ok())
                .map(|r| summary(&r, &mut redactions))
                .collect();
            if *json {
                return Ok(json_page(envelope("captures"), items, &limits));
            }
            let lines: Vec<String> = items
                .iter()
                .map(|i| {
                    format!(
                        "{}  {}  exit {}  {}  `{}`",
                        i["capture_id"].as_str().unwrap_or(""),
                        i["created_at"].as_str().unwrap_or(""),
                        i["exit_code"],
                        i["outcome"]["kind"].as_str().unwrap_or("?"),
                        i["command"].as_str().unwrap_or("")
                    )
                })
                .collect();
            Ok(text_page(
                &[format!("{} capture(s)", items.len())],
                &lines,
                &[],
                &limits,
            ))
        }
        CapturesAction::Status { capture_id, json } => {
            let id: CaptureId = capture_id.parse()?;
            let record = registry.capture(&id)?;
            if record.project_root != project_key {
                return Err(Error::PermissionDenied(format!(
                    "capture {id} belongs to another project"
                )));
            }
            let mut item = summary(&record, &mut redactions);
            // The CLI user owns the spool: local paths are shown here (never over MCP).
            item["spool"] = json!(spool_dir(&state_dir, &id).to_string_lossy());
            if *json {
                return Ok(json_page(envelope("capture"), vec![item], &limits));
            }
            Ok(text_page(
                &[],
                &[serde_json::to_string_pretty(&item).unwrap_or_default()],
                &[],
                &limits,
            ))
        }
        CapturesAction::Purge { older_than, json } => {
            let cutoff = now_unix_ms() - parse_age_ms(older_than)? as i64;
            let purged = purge(&mut registry, &state_dir, &project_key, cutoff)?;
            if *json {
                let mut e = envelope("purge");
                e.insert("purged".into(), json!(purged));
                return Ok(json_page(e, Vec::new(), &limits));
            }
            Ok(text_page(
                &[format!("{purged} capture(s) purged")],
                &[],
                &[],
                &limits,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(parse_age_ms("7d").unwrap(), 7 * 86_400_000);
        assert_eq!(parse_age_ms("12h").unwrap(), 12 * 3_600_000);
        assert_eq!(parse_age_ms("30m").unwrap(), 30 * 60_000);
        assert!(parse_age_ms("soon").is_err());
    }
}
