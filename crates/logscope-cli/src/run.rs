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
    Limits, Page, Redactions, bounded_warnings, estimate_tokens, estimate_tokens_for_len,
    json_page, redact, text_page, truncate,
};
use logscope_core::store::persist::IndexCache;
use logscope_mcp::captures::{attach_streams, parse_conditions, purge, spool_dir, summary};
use logscope_mcp::state::project_root_from_env;
use logscope_model::process::StreamKind;
use logscope_model::process::{
    ByteRange, CaptureCompleteness, CaptureManifest, MANIFEST_SCHEMA_VERSION, Printed,
    ProcessOutcome, RedactedInvocation, StreamCapture,
};
use logscope_model::{CancelToken, CaptureId, Error, InvestigationId, Result};
use logscope_process::{EXIT_WRAPPER, RunOptions, RunResult, StreamResult, now_unix_ms};
use logscope_registry::{
    CallMetrics, LedgerCounts, Registry, default_state_dir, ensure_private_dir,
};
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
    /// Run condition recorded with the capture (`version=1.3`, `device=pixel8`; repeatable,
    /// at most 20), shown when captures are compared. Values are redacted.
    #[arg(long = "condition", value_name = "KEY=VALUE")]
    pub conditions: Vec<String>,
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

#[derive(Debug, Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub action: CacheAction,
}

#[derive(Debug, Subcommand)]
pub enum CacheAction {
    /// Size of the index cache, its quota and retention (`[index]` in config.toml).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Deletes index files not used for a duration (`7d`, `12h`, `30m`; `0d` for all). They
    /// are rebuilt on demand; captures and their evidence are not touched.
    Purge {
        #[arg(long)]
        older_than: String,
        #[arg(long)]
        json: bool,
    },
}

impl CacheAction {
    pub fn json(&self) -> bool {
        match self {
            CacheAction::Status { json } | CacheAction::Purge { json, .. } => *json,
        }
    }
}

/// `logscope cache`: the persisted index files shared by every project.
pub fn run_cache(args: &CacheArgs) -> Result<Page> {
    let cache = IndexCache::new(logscope_registry::default_state_dir()?.join("index"));
    let limits = Limits::resolve(None, Some(config::current().budget.call_target_tokens));
    let mut e = Map::new();
    e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
    let line = match &args.action {
        CacheAction::Status { .. } => {
            let usage = cache.usage();
            e.insert("kind".into(), json!("cache"));
            e.insert("usage".into(), json!(usage));
            format!(
                "{} index file(s), {} bytes of {} allowed; retention {}",
                usage.files,
                usage.bytes,
                usage.max_bytes,
                usage
                    .retention_days
                    .map_or("none".to_owned(), |d| format!("{d} day(s)"))
            )
        }
        CacheAction::Purge { older_than, .. } => {
            let age = Duration::from_millis(parse_age_ms(older_than)?);
            let evicted = cache.purge(age);
            e.insert("kind".into(), json!("cache_purge"));
            e.insert("purged".into(), json!(evicted));
            format!(
                "{} index file(s) removed, {} bytes freed{}",
                evicted.removed,
                evicted.freed_bytes,
                if evicted.kept_in_use > 0 {
                    format!("; {} in use, kept", evicted.kept_in_use)
                } else {
                    String::new()
                }
            )
        }
    };
    if args.action.json() {
        return Ok(json_page(e, Vec::new(), &limits));
    }
    Ok(text_page(&[line], &[], &[], &limits))
}

#[derive(Debug, Args)]
pub struct StatsArgs {
    /// Only captures and budget debits younger than this (`7d`, `12h`, `30m`).
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub json: bool,
}

/// Captures counted by `logscope stats`; bytes only for those whose printed size is recorded.
#[derive(Debug, Default)]
struct Totals {
    captures: u64,
    measured: u64,
    captured_bytes: u64,
    printed_bytes: u64,
    full_outputs: u64,
}

impl Totals {
    fn add(&mut self, manifest: &CaptureManifest) {
        self.captures += 1;
        if let Some(printed) = manifest.printed {
            self.measured += 1;
            self.captured_bytes += manifest.streams.iter().map(|s| s.bytes).sum::<u64>();
            self.printed_bytes += printed.bytes;
            self.full_outputs += u64::from(printed.full_output);
        }
    }

    fn change(&self) -> String {
        if self.captured_bytes == 0 {
            return "no captured bytes".into();
        }
        let ratio = self.printed_bytes as f64 / self.captured_bytes as f64;
        if ratio <= 1.0 {
            format!("{:.1} % fewer", (1.0 - ratio) * 100.0)
        } else {
            format!("{:.1} % more", (ratio - 1.0) * 100.0)
        }
    }

    fn json(&self) -> Value {
        json!({
            "captures": self.captures,
            "measured_captures": self.measured,
            "captured_bytes": self.captured_bytes,
            "printed_bytes": self.printed_bytes,
            "captured_estimated_tokens": estimate_tokens_for_len(self.captured_bytes as usize),
            "printed_estimated_tokens": estimate_tokens_for_len(self.printed_bytes as usize),
            "full_outputs": self.full_outputs,
        })
    }
}

const STATS_NOTE: &str = "estimated tokens use the conservative estimator (bytes / 3); the change compares with printing the whole output (raw gain), not with a realistic baseline such as grep or head (spec section 15.2.1); purged captures are not counted; investigation figures are what LogScope rendered, never the model's actual input, cache or output tokens, which only the client reports";

/// Delivery figures of a group of ledger rows (spec section 9.4).
fn delivery(c: &LedgerCounts) -> String {
    format!(
        "{} call(s) ({} follow-up page(s), {} bytes), {} bytes delivered (~{} tokens), {} ms; {} item(s) shown, {} cut for budget; evidence {} new, {} sent again",
        c.calls,
        c.follow_up_calls,
        c.follow_up_bytes,
        c.bytes,
        c.estimated_tokens,
        c.elapsed_ms,
        c.items,
        c.cut,
        c.new_refs,
        c.repeated_refs
    )
}

/// `logscope stats`: what the wrapper and the hooks captured and printed for the project, and
/// what its investigations delivered (budget ledger). Local only.
pub fn run_stats(args: &StatsArgs) -> Result<Page> {
    let (registry, _, project_key) = open_registry()?;
    let since_ms = match &args.since {
        Some(age) => now_unix_ms() - parse_age_ms(age)? as i64,
        None => 0,
    };
    let limits = Limits::resolve(None, Some(config::current().budget.call_target_tokens));
    let mut redactions = Redactions::default();
    let mut total = Totals::default();
    let mut programs: Vec<(String, Totals)> = Vec::new();
    for id in registry.captures_since(&project_key, since_ms)? {
        let Ok(record) = registry.capture(&id) else {
            continue;
        };
        let m = &record.manifest;
        let program = Path::new(&m.invocation.program)
            .file_stem()
            .map(|s| redactions.clean(&s.to_string_lossy()))
            .unwrap_or_default();
        total.add(m);
        match programs.iter_mut().find(|(p, _)| *p == program) {
            Some((_, t)) => t.add(m),
            None => {
                let mut t = Totals::default();
                t.add(m);
                programs.push((program, t));
            }
        }
    }
    programs.sort_by_key(|p| std::cmp::Reverse(p.1.captured_bytes));
    let ledger = registry.ledger_totals(&project_key, since_ms)?;
    let tools = registry.ledger_by_tool(&project_key, since_ms)?;

    if args.json {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("stats"));
        e.insert("since_unix_ms".into(), json!(since_ms));
        e.insert("captures".into(), total.json());
        e.insert("investigations".into(), json!(ledger));
        e.insert("tools".into(), json!(tools));
        e.insert("actual_model_usage".into(), Value::Null);
        e.insert("note".into(), json!(STATS_NOTE));
        let items: Vec<Value> = programs
            .iter()
            .map(|(p, t)| {
                let mut v = t.json();
                v["program"] = json!(p);
                v
            })
            .collect();
        return Ok(json_page(e, items, &limits));
    }
    let header = vec![
        format!(
            "{} capture(s){}, {} with a recorded printed size",
            total.captures,
            args.since
                .as_deref()
                .map_or(String::new(), |s| format!(" in the last {s}")),
            total.measured
        ),
        format!(
            "captured {} bytes (~{} tokens), printed {} bytes (~{} tokens): {}; {} printed in full (shorter than a preview)",
            total.captured_bytes,
            estimate_tokens_for_len(total.captured_bytes as usize),
            total.printed_bytes,
            estimate_tokens_for_len(total.printed_bytes as usize),
            total.change(),
            total.full_outputs
        ),
    ];
    let mut lines: Vec<String> = programs
        .iter()
        .map(|(p, t)| {
            format!(
                "{p}: {} capture(s), {} bytes captured, {} printed ({})",
                t.captures,
                t.captured_bytes,
                t.printed_bytes,
                t.change()
            )
        })
        .collect();
    lines.extend(tools.iter().map(|t| {
        let tool = if t.tool.is_empty() {
            "unrecorded"
        } else {
            &t.tool
        };
        format!("tool {tool}: {}", delivery(&t.counts))
    }));
    lines.extend(ledger.iter().map(|l| {
        format!(
            "investigation {}: {}",
            l.investigation_id,
            delivery(&l.counts)
        )
    }));
    Ok(text_page(
        &header,
        &lines,
        &[STATS_NOTE.to_owned()],
        &limits,
    ))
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
    // A secret can span arguments (`--token X`, `Authorization: Bearer X`): each argument
    // is redacted after the two before it, and keeps its own part of the result.
    let text: Vec<String> = command
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let in_context = |i: usize| {
        let before = text[i.saturating_sub(2)..i].join(" ");
        if before.is_empty() {
            return redact(&text[i]).0.into_owned();
        }
        let prefix = format!("{before} ");
        let joined = format!("{prefix}{}", text[i]);
        let (whole, _) = redact(&joined);
        match whole.strip_prefix(&prefix) {
            Some(own) => own.to_owned(),
            None => redact(&text[i]).0.into_owned(),
        }
    };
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
        args: (1..command.len()).map(in_context).collect(),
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
    conditions: std::collections::BTreeMap<String, String>,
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
        printed: None,
        conditions,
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
        parse_conditions(&args.conditions)?,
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

/// The full stdout Claude Code saved to a file of its own for a large Bash output, of
/// which the hook only receives the beginning.
pub struct SavedOutput {
    /// Size declared by the host (`persistedOutputSize`).
    pub size: u64,
    /// The file, once checked, or why it is not imported.
    pub file: std::result::Result<std::path::PathBuf, String>,
}

/// Copies at most `cap` bytes of `from` to `to`; returns the bytes copied.
fn copy_prefix(from: &Path, to: &Path, cap: u64) -> Result<u64> {
    use std::io::Read;
    let src = std::fs::File::open(from).map_err(|e| Error::io(from, e))?;
    let mut dst = std::fs::File::create(to).map_err(|e| Error::io(to, e))?;
    std::io::copy(&mut src.take(cap), &mut dst).map_err(|e| Error::io(to, e))
}

/// Records an output the wrapper did not run (the Bash tool's, through a hook) as a
/// capture: the outcome stays unknown and the capture is never called complete, since the
/// host may have truncated it. With `saved`, stdout comes from the host's saved copy when
/// it was checked, and is otherwise marked partial with the missing range. Returns the
/// capture id, the text to show and whether that text is the full output (then the host's
/// own output is no larger and should be kept).
pub fn import_output(
    command: &str,
    stdout: &str,
    stderr: &str,
    saved: Option<&SavedOutput>,
    interrupted: bool,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<(CaptureId, String, bool)> {
    let words: Vec<OsString> = command.split_whitespace().map(OsString::from).collect();
    let words = if words.is_empty() {
        vec![OsString::from("<empty>")]
    } else {
        words
    };
    let mut p = begin(&words, None, None, Default::default())?;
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
    let mut out = stream(StreamKind::Stdout, "stdout.log", stdout, 0)?;
    if let Some(saved) = saved {
        let (kept, reason) = match &saved.file {
            Ok(file) => {
                let cap = config::current().capture.max_stream_bytes;
                let copied = copy_prefix(file, &out.path, cap)?;
                out.captured = copied;
                out.chunks = u64::from(copied > 0);
                out.first_receive_seq = (copied > 0).then_some(0);
                out.last_receive_seq = out.first_receive_seq;
                (copied, "max_stream_bytes reached".to_owned())
            }
            Err(why) => (
                out.captured,
                format!(
                    "the host passed only the beginning and its saved copy was not imported: {why}"
                ),
            ),
        };
        out.emitted = saved.size.max(kept);
        if kept < saved.size {
            out.problems
                .push(format!("{kept} of {} bytes kept: {reason}", saved.size));
            out.missing.push(ByteRange {
                start: kept,
                end: saved.size,
            });
        }
    }
    let result = RunResult {
        outcome: ProcessOutcome::Unknown,
        started_at_unix_ms: now,
        finished_at_unix_ms: now,
        stdout: out,
        stderr: stream(StreamKind::Stderr, "stderr.log", stderr, 1)?,
    };
    let (page, full_output) = finish(&mut p, &result, true, false, None, formats, cancel);
    Ok((p.capture_id, page.text, full_output))
}

/// The redacted output itself (stderr after stdout, labelled), when every non-empty stream
/// is text and the whole output is at most `cap` bytes.
fn full_output(result: &RunResult, indexed: &[Indexed], cap: usize) -> Option<String> {
    if indexed.is_empty() || indexed.iter().map(|i| i.capture.bytes).sum::<u64>() > cap as u64 {
        return None;
    }
    let mut redactions = Redactions::default();
    let mut out = String::new();
    for (stream, i) in [&result.stdout, &result.stderr].into_iter().zip(indexed) {
        match i.capture.classification.as_deref() {
            Some("empty") => continue,
            Some("text") => {}
            _ => return None,
        }
        let bytes = std::fs::read(&stream.path).ok()?;
        if stream.stream == StreamKind::Stderr && !out.is_empty() {
            out.push_str("stderr:\n");
        }
        out.push_str(&redactions.clean(&String::from_utf8_lossy(&bytes)));
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    Some(out)
}

/// After the run: indexes the streams, records the final manifest, attaches if asked, and
/// renders the preview, or the output itself in text mode when it is shorter than the
/// preview (never worse, M8.1). Returns the page and whether it holds the full output.
/// Every failure is reported; none replaces the command's exit code.
#[allow(clippy::too_many_arguments)]
fn finish(
    p: &mut Prepared,
    result: &RunResult,
    imported: bool,
    as_json: bool,
    max_tokens: Option<u64>,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> (Page, bool) {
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
    let command = redactions.clean(&truncate(&command.join(" "), 200).0);
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let duration_ms = result.finished_at_unix_ms - result.started_at_unix_ms;
    let outcome_line = if indexed.is_empty() {
        None
    } else {
        crate::outcome::summarize(
            &m.invocation.program,
            &m.invocation.args,
            &[&result.stdout.path, &result.stderr.path],
        )
        .map(|l| redactions.clean(&truncate(&l, 600).0))
    };
    let (page, full): (Page, bool) = if as_json {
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
        if let Some(line) = &outcome_line {
            e.insert("outcome_summary".into(), json!(line));
        }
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
        (json_page(e, streams, &limits), false)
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
        // The full output only needs the capture id and the outcome: the caller knows the
        // command it ran.
        let mut full_header = header.clone();
        full_header[0] = format!(
            "logscope capture {}: {}",
            p.capture_id,
            outcome_text(&m.outcome)
        );
        if let Some(line) = &outcome_line {
            header.push(format!("outcome: {line}"));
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
        let preview = text_page(&header, &lines, &footer, &limits);
        let full = full_output(result, &indexed, preview.text.len())
            .map(|body| {
                let mut text = full_header.join("\n");
                text.push('\n');
                text.push_str(&body);
                for w in &warnings {
                    text.push_str(&format!("warning: {w}\n"));
                }
                text
            })
            .filter(|text| text.len() < preview.text.len());
        match full {
            Some(text) => (
                Page {
                    estimated_tokens: estimate_tokens(&text),
                    text,
                    included: 1,
                    omitted: 0,
                },
                true,
            ),
            None => (preview, false),
        }
    };
    p.manifest.printed = Some(Printed {
        bytes: page.text.len() as u64,
        full_output: full,
    });
    // Best effort: the manifest is already recorded without it.
    let _ = p.registry.record_capture(&p.manifest, &p.project_key);
    // The preview is debited from the investigation it was attached to.
    if attached && let Some(inv) = &p.investigation {
        let call = format!("run-{}", p.capture_id);
        let metrics = CallMetrics {
            tool: "run".into(),
            items: 1,
            ..CallMetrics::default()
        };
        let _ = p.registry.debit_call(
            inv,
            &call,
            page.estimated_tokens,
            page.text.len() as u64,
            &metrics,
        );
    }
    (page, full)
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
    let (page, _) = finish(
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

/// `cap_<id>` (its stdout) or `cap_<id>:stderr` as the spool file of a capture of this
/// project, with its manifest; `None` when `spec` does not name a capture.
pub fn capture_stream(spec: &str) -> Result<Option<(std::path::PathBuf, CaptureManifest)>> {
    if !spec.starts_with("cap_") {
        return Ok(None);
    }
    let (id, stream) = match spec.split_once(':') {
        Some((id, "stdout")) => (id, StreamKind::Stdout),
        Some((id, "stderr")) => (id, StreamKind::Stderr),
        Some(_) => {
            return Err(Error::InvalidQuery(format!(
                "`{spec}`: use cap_<id>, cap_<id>:stdout or cap_<id>:stderr"
            )));
        }
        None => (spec, StreamKind::Stdout),
    };
    let id: CaptureId = id.parse()?;
    let (registry, state_dir, project_key) = open_registry()?;
    let record = registry.capture(&id)?;
    if record.project_root != project_key {
        return Err(Error::PermissionDenied(format!(
            "capture {id} belongs to another project"
        )));
    }
    let file = match stream {
        StreamKind::Stdout => "stdout.log",
        StreamKind::Stderr => "stderr.log",
    };
    Ok(Some((
        spool_dir(&state_dir, &id).join(file),
        record.manifest,
    )))
}

/// One line on a capture: id, command, outcome, completeness, and the outcome line of a
/// recognised test or build command.
pub fn capture_line(manifest: &CaptureManifest, spool: &Path) -> String {
    let mut command = vec![manifest.invocation.program.clone()];
    command.extend(manifest.invocation.args.iter().cloned());
    let mut line = format!(
        "capture {}: `{}` {}",
        manifest.capture_id,
        truncate(&command.join(" "), 120).0,
        outcome_text(&manifest.outcome)
    );
    if !matches!(manifest.completeness, CaptureCompleteness::Complete) {
        line.push_str(" (capture not complete)");
    }
    if !manifest.conditions.is_empty() {
        let conditions: Vec<String> = manifest
            .conditions
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        line.push_str(&format!("; conditions: {}", conditions.join(", ")));
    }
    let streams = [spool.join("stdout.log"), spool.join("stderr.log")];
    let paths: Vec<&Path> = streams.iter().map(|p| p.as_path()).collect();
    if let Some(outcome) = crate::outcome::summarize(
        &manifest.invocation.program,
        &manifest.invocation.args,
        &paths,
    ) {
        line.push_str(&format!("; outcome: {}", truncate(&outcome, 300).0));
    }
    redact(&line).0.into_owned()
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
                        i["exit_code"]
                            .as_i64()
                            .map_or_else(|| "unknown".to_owned(), |c| c.to_string()),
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
