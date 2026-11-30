//! `overview`, `search` and `evidence` commands (spec section 10.3).
//!
//! Every output goes through `logscope_core::render`: same byte cap, token estimate and
//! redaction as MCP, since Claude may read it through Bash.

use std::io::Read;
use std::path::PathBuf;

use clap::Args;
use logscope_core::engine::display::{decoded_message, event_item, event_line};
use logscope_core::engine::evidence::evidence;
use logscope_core::engine::overview::overview;
use logscope_core::engine::query::{
    Around, AttributeFilter, ComponentFilter, MatchMode, QuerySpec, SearchTarget, TermOperator,
    cursor_after,
};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::{FormatRegistry, ParserConfig};
use logscope_core::ingest::IngestOptions;
use logscope_core::render::{
    Limits, Page, Redactions, bounded_warnings, format_time, json_page, text_page, truncate,
};
use logscope_core::store::persist::IndexCache;
use logscope_model::{CancelToken, Error, EventRef, Result, Severity};
use serde_json::{Map, Value, json};

/// Version of the CLI JSON output.
pub const OUTPUT_SCHEMA_VERSION: u32 = 1;
const MAX_EVIDENCE_REFS: usize = 20;
const MAX_EVIDENCE_RAW_BYTES: usize = 4_000;

#[derive(Debug, Args)]
pub struct SourceArgs {
    /// Log file to analyse.
    pub file: PathBuf,
    /// Format id (text, logcat, jsonl); detected from the content when omitted.
    #[arg(long)]
    pub format: Option<String>,
    /// Parser option as KEY=VALUE (repeatable), for example `--option group=none`.
    #[arg(long = "option", value_name = "KEY=VALUE")]
    pub options: Vec<String>,
    /// Neither read nor write the persistent index cache.
    #[arg(long)]
    pub no_cache: bool,
}

#[derive(Debug, Args)]
pub struct OutputArgs {
    /// Print the versioned JSON envelope instead of text.
    #[arg(long)]
    pub json: bool,
    /// Lower the output byte cap (it can never exceed the policy cap).
    #[arg(long)]
    pub max_bytes: Option<usize>,
    /// Lower or set the output token budget (capped by policy).
    #[arg(long)]
    pub max_tokens: Option<u64>,
}

impl OutputArgs {
    fn limits(&self) -> Limits {
        Limits::resolve(self.max_bytes, self.max_tokens)
    }
}

#[derive(Debug, Args)]
pub struct OverviewArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Number of components listed.
    #[arg(long, default_value_t = 20)]
    pub top: usize,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Term to search for (repeatable; any term matches unless --all).
    #[arg(long = "term", short = 't')]
    pub terms: Vec<String>,
    /// Require every term.
    #[arg(long)]
    pub all: bool,
    /// Treat terms as regular expressions.
    #[arg(long)]
    pub regex: bool,
    #[arg(long)]
    pub case_sensitive: bool,
    /// Match terms against the whole raw record instead of the message.
    #[arg(long)]
    pub raw: bool,
    /// Only these components (repeatable, exact name).
    #[arg(long = "component", short = 'c')]
    pub components: Vec<String>,
    #[arg(long = "exclude-component")]
    pub exclude_components: Vec<String>,
    /// Minimum severity: trace, debug, info, warn, error, fatal.
    #[arg(long)]
    pub severity_min: Option<String>,
    #[arg(long = "pid")]
    pub pids: Vec<u32>,
    #[arg(long = "tid")]
    pub tids: Vec<u32>,
    /// Attribute filter KEY=VALUE (repeatable, exact match).
    #[arg(long = "attr", value_name = "KEY=VALUE")]
    pub attributes: Vec<String>,
    /// Anchor event for a time window (`<snapshot>:<offset>`).
    #[arg(long)]
    pub around: Option<String>,
    /// Window before the anchor (`500ms`, `10s`, `2m`).
    #[arg(long, default_value = "0")]
    pub before: String,
    /// Window after the anchor.
    #[arg(long, default_value = "0")]
    pub after: String,
    /// Page size (1 to 100).
    #[arg(long, default_value_t = 30)]
    pub limit: u32,
    /// Cursor returned by the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
    /// Read the whole QuerySpec as JSON from this file (`-` for stdin) instead of flags.
    #[arg(long, value_name = "FILE")]
    pub query: Option<String>,
}

#[derive(Debug, Args)]
pub struct EvidenceArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Event id (repeatable, at most 20).
    #[arg(long = "event", short = 'e', required = true)]
    pub events: Vec<String>,
    /// Context lines before and after each event (at most 50).
    #[arg(long = "context-lines", default_value_t = 3)]
    pub context: usize,
}

fn parse_kv(text: &str, what: &str) -> Result<(String, String)> {
    text.split_once('=')
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| Error::InvalidQuery(format!("{what} must look like KEY=VALUE")))
}

/// `500ms`, `10s`, `2m` or a plain number of milliseconds.
pub fn parse_duration_ms(text: &str) -> Result<u64> {
    let bad = || Error::InvalidQuery(format!("invalid duration `{text}` (use 500ms, 10s or 2m)"));
    let (number, factor) = if let Some(n) = text.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = text.strip_suffix('s') {
        (n, 1_000)
    } else if let Some(n) = text.strip_suffix('m') {
        (n, 60_000)
    } else {
        (text, 1)
    };
    number
        .trim()
        .parse::<u64>()
        .map_err(|_| bad())?
        .checked_mul(factor)
        .ok_or_else(bad)
}

fn parse_severity(text: &str) -> Result<Severity> {
    serde_json::from_value(json!(text.to_ascii_lowercase()))
        .map_err(|_| Error::InvalidQuery(format!("unknown severity `{text}`")))
}

fn open(
    source: &SourceArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<OpenedIndex> {
    let mut config = ParserConfig::default();
    for option in &source.options {
        let (k, v) = parse_kv(option, "--option")?;
        config = config.with(&k, &v);
    }
    let cache = if source.no_cache {
        None
    } else {
        Some(IndexCache::new(
            logscope_registry::default_state_dir()?.join("index"),
        ))
    };
    let options = OpenOptions {
        format: source.format.clone(),
        config,
        ingest: IngestOptions::default(),
        cache,
    };
    open_index(&source.file, registry, &options, cancel)
}

/// Common header fields: source, index and cache information. The file is shown by name
/// only, never by full path.
fn envelope(kind: &str, source: &SourceArgs, opened: &OpenedIndex) -> Map<String, Value> {
    let report = &opened.meta.ingest_report;
    let name = source
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut e = Map::new();
    e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
    e.insert("kind".into(), json!(kind));
    e.insert(
        "source".into(),
        json!({
            "file": name,
            "snapshot": opened.snapshot.id.short(),
            "bytes": opened.snapshot.len,
            "format": opened.meta.backend_id,
            "selection": report.get("selection_mode"),
            "events": opened.index.len(),
        }),
    );
    // Timings and memory details are diagnostics: only the overview carries them, so that
    // search and evidence pages spend their budget on results.
    let index = if kind == "overview" {
        let heap = opened.index.heap_bytes();
        json!({
            "cache": opened.cache.lookup,
            "stored": opened.cache.stored,
            "fingerprint_ms": opened.fingerprint_ms,
            "build_ms": opened.build_ms,
            "load_ms": opened.load_ms,
            "heap_bytes": heap,
            "bytes_per_event": if opened.index.is_empty() { 0.0 } else { (heap as f64 / opened.index.len() as f64 * 10.0).round() / 10.0 },
        })
    } else {
        json!({"cache": opened.cache.lookup, "build_ms": opened.build_ms})
    };
    e.insert("index".into(), index);
    e
}

fn source_warnings(opened: &OpenedIndex) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(w) = opened
        .meta
        .ingest_report
        .get("warning")
        .and_then(Value::as_str)
    {
        warnings.push(w.to_owned());
    }
    if let Some(e) = &opened.cache.store_error {
        warnings.push(format!("index cache not written: {e}"));
    }
    warnings
}

fn finish(
    mut e: Map<String, Value>,
    redactions: &Redactions,
    warnings: Vec<String>,
) -> Map<String, Value> {
    e.insert("redactions".into(), json!(redactions.0));
    e.insert("warnings".into(), json!(warnings));
    e
}

fn header_line(opened: &OpenedIndex, source: &SourceArgs) -> String {
    let name = source
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cache = match &opened.cache.lookup {
        Some(logscope_core::store::persist::CacheLookup::Hit) => "cached index",
        _ if opened.build_ms.is_some() => "index built",
        _ => "index",
    };
    format!(
        "{name}  snapshot {}  {} bytes  format {}  {} events  ({cache})",
        opened.snapshot.id.short(),
        opened.snapshot.len,
        opened.meta.backend_id,
        opened.index.len()
    )
}

pub fn run_overview(
    args: &OverviewArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    let opened = open(&args.source, registry, cancel)?;
    let ov = overview(&opened.index, args.top.clamp(1, 200));
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let components: Vec<Value> = ov
        .top_components
        .iter()
        .map(|c| json!({"name": redactions.clean(&c.name), "events": c.events, "warn": c.warn, "error": c.error, "fatal": c.fatal}))
        .collect();
    let warnings = bounded_warnings(&source_warnings(&opened), &mut redactions);
    let report = &opened.meta.ingest_report;
    if args.output.json {
        let mut e = envelope("overview", &args.source, &opened);
        e.insert(
            "overview".into(),
            json!({
                "events": ov.events,
                "events_without_time": ov.events_without_time,
                "time_coverage": ov.time_coverage,
                "severity": ov.severity,
                "components_total": ov.components_total,
                "events_without_component": ov.events_without_component,
                "other_components_events": ov.other_components_events,
                "processes": ov.processes,
                "attribute_keys": ov.attribute_keys,
                "quality": report.get("quality"),
                "framing": report.get("framing"),
            }),
        );
        return Ok(json_page(
            finish(e, &redactions, warnings),
            components,
            &limits,
        ));
    }
    let mut header = vec![header_line(&opened, &args.source)];
    for t in &ov.time_coverage {
        header.push(format!(
            "time ({:?}, clock {}): {} → {}  ({} events{})",
            t.kind,
            t.clock,
            t.first.as_deref().unwrap_or("?"),
            t.last.as_deref().unwrap_or("?"),
            t.events,
            if t.rollovers > 0 {
                format!(", {} year rollover(s)", t.rollovers)
            } else {
                String::new()
            }
        ));
    }
    if ov.events_without_time > 0 {
        header.push(format!("events without time: {}", ov.events_without_time));
    }
    header.push(format!(
        "severity: {}",
        ov.severity
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    if let Some(q) = report.get("quality") {
        header.push(format!("parse quality: {q}"));
    }
    header.push(format!(
        "components: {} ({} events without component), processes: {}",
        ov.components_total, ov.events_without_component, ov.processes
    ));
    header.push("top components (events, warn/error/fatal):".into());
    let items: Vec<String> = components
        .iter()
        .map(|c| {
            format!(
                "  {:<32} {:>9}  {}/{}/{}",
                c["name"].as_str().unwrap_or(""),
                c["events"],
                c["warn"],
                c["error"],
                c["fatal"]
            )
        })
        .collect();
    let mut footer = Vec::new();
    if ov.other_components_events > 0 {
        footer.push(format!(
            "  (other components: {} events)",
            ov.other_components_events
        ));
    }
    if !ov.attribute_keys.is_empty() {
        footer.push(format!(
            "attributes: {}",
            ov.attribute_keys
                .iter()
                .map(|(k, n)| format!("{k}={n}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    footer.extend(warnings.into_iter().map(|w| format!("warning: {w}")));
    Ok(text_page(&header, &items, &footer, &limits))
}

fn query_from_args(args: &SearchArgs) -> Result<QuerySpec> {
    if let Some(path) = &args.query {
        let mut text = String::new();
        if path == "-" {
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| Error::io("<stdin>", e))?;
        } else {
            text = std::fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
        }
        return serde_json::from_str(&text)
            .map_err(|e| Error::InvalidQuery(format!("query JSON: {e}")));
    }
    let attributes = args
        .attributes
        .iter()
        .map(|a| parse_kv(a, "--attr").map(|(key, value)| AttributeFilter { key, value }))
        .collect::<Result<_>>()?;
    let around = match &args.around {
        Some(event) => Some(Around {
            event: event.clone(),
            before_ms: parse_duration_ms(&args.before)?,
            after_ms: parse_duration_ms(&args.after)?,
        }),
        None => None,
    };
    Ok(QuerySpec {
        components: ComponentFilter {
            include: args.components.clone(),
            exclude: args.exclude_components.clone(),
        },
        severity_min: args
            .severity_min
            .as_deref()
            .map(parse_severity)
            .transpose()?,
        terms: args.terms.clone(),
        term_operator: if args.all {
            TermOperator::All
        } else {
            TermOperator::Any
        },
        match_mode: if args.regex {
            MatchMode::Regex
        } else {
            MatchMode::Literal
        },
        case_sensitive: args.case_sensitive,
        target: if args.raw {
            SearchTarget::Raw
        } else {
            SearchTarget::Message
        },
        attributes,
        pids: args.pids.clone(),
        tids: args.tids.clone(),
        around,
        limit: args.limit,
        cursor: args.cursor.clone(),
        ..QuerySpec::default()
    })
}

pub fn run_search(
    args: &SearchArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    let spec = query_from_args(args)?;
    let opened = open(&args.source, registry, cancel)?;
    let outcome = search(&opened.snapshot, &opened.index, &spec, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let mut items = Vec::with_capacity(outcome.rows.len());
    for row in &outcome.rows {
        let view = opened.index.event(*row);
        let raw = opened
            .snapshot
            .read_range(view.byte_start(), u64::from(view.byte_len()))?;
        let message = decoded_message(registry, &opened.meta, &view, &raw);
        items.push(event_item(&view, &raw, &message, &mut redactions));
    }
    let mut warnings = source_warnings(&opened);
    warnings.extend(outcome.warnings.iter().cloned());

    // The page actually shown may be shorter than the query page (byte cap): the cursor then
    // continues right after the last item shown. If not even one item fits, the cursor stays
    // where it was, so nothing is skipped, and a warning says why.
    let render = |items: Vec<Value>,
                  cursor: Option<String>,
                  complete: bool,
                  warnings: &[String],
                  redactions: &mut Redactions|
     -> Page {
        let warnings = bounded_warnings(warnings, redactions);
        if args.output.json {
            let mut e = envelope("search", &args.source, &opened);
            e.insert(
                "query_id".into(),
                json!(format!("q-{}", outcome.query_hash)),
            );
            e.insert(
                "stats".into(),
                json!({"matched": outcome.matched, "candidates": outcome.candidates, "indexed": opened.index.len()}),
            );
            e.insert("next_cursor".into(), json!(cursor));
            e.insert("complete".into(), json!(complete));
            json_page(finish(e, redactions, warnings), items, &limits)
        } else {
            let header = vec![
                header_line(&opened, &args.source),
                format!(
                    "matched {} of {} candidate events (showing up to {})",
                    outcome.matched,
                    outcome.candidates,
                    items.len()
                ),
            ];
            let lines: Vec<String> = items.iter().map(event_line).collect();
            let mut footer = Vec::new();
            if let Some(c) = &cursor {
                footer.push(format!("next page: --cursor {c}"));
            }
            footer.extend(warnings.iter().map(|w| format!("warning: {w}")));
            text_page(&header, &lines, &footer, &limits)
        }
    };
    let complete = outcome.next_cursor.is_none();
    let page = render(
        items.clone(),
        outcome.next_cursor.clone(),
        complete,
        &warnings,
        &mut redactions,
    );
    if page.omitted == 0 {
        return Ok(page);
    }
    if page.included == 0 {
        warnings.push(format!(
            "the output budget ({} bytes) is too small for a single result; raise --max-bytes or --max-tokens",
            limits.byte_cap()
        ));
        return Ok(render(
            Vec::new(),
            spec.cursor.clone(),
            false,
            &warnings,
            &mut redactions,
        ));
    }
    let shown = page.included;
    let cursor = Some(cursor_after(&outcome.query_hash, outcome.rows[shown - 1]));
    items.truncate(shown);
    Ok(render(items, cursor, false, &warnings, &mut redactions))
}

pub fn run_evidence(
    args: &EvidenceArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    if args.events.len() > MAX_EVIDENCE_REFS {
        return Err(Error::InvalidQuery(format!(
            "at most {MAX_EVIDENCE_REFS} events per call"
        )));
    }
    let refs: Vec<EventRef> = args
        .events
        .iter()
        .map(|e| e.parse())
        .collect::<Result<_>>()?;
    let opened = open(&args.source, registry, cancel)?;
    let found = evidence(&opened.snapshot, &opened.index, &refs, args.context)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let mut items = Vec::with_capacity(found.len());
    for ev in &found {
        let view = opened.index.event(ev.row);
        let lines = view.lines(&ev.raw);
        let raw_text = redactions.clean(&String::from_utf8_lossy(&ev.raw));
        let (raw_text, truncated) = truncate(&raw_text, MAX_EVIDENCE_RAW_BYTES);
        let mut context = |lines: &[logscope_core::engine::evidence::ContextLine]| -> Vec<Value> {
            lines
                .iter()
                .map(|l| {
                    let text = redactions.clean(&String::from_utf8_lossy(&l.text));
                    json!({"line": l.line, "text": truncate(&text, 1_000).0})
                })
                .collect()
        };
        let before = context(&ev.before);
        let after = context(&ev.after);
        items.push(json!({
            "id": view.id().to_string(),
            "lines": [lines.start, lines.end],
            "time": format_time(&view.time()),
            "severity": view.severity().map(|s| s.as_str()),
            "component": view.component().map(|c| redactions.clean(c)),
            "raw": raw_text,
            "truncated": truncated,
            "before": before,
            "after": after,
        }));
    }
    let warnings = bounded_warnings(&source_warnings(&opened), &mut redactions);
    if args.output.json {
        let e = envelope("evidence", &args.source, &opened);
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let header = vec![header_line(&opened, &args.source)];
    let blocks: Vec<String> = items
        .iter()
        .map(|item| {
            let mut block = format!(
                "== {} (lines {}-{})",
                item["id"].as_str().unwrap_or(""),
                item["lines"][0],
                item["lines"][1]
            );
            for l in item["before"].as_array().into_iter().flatten() {
                block.push_str(&format!(
                    "\n  {:>7}  {}",
                    l["line"].as_u64().unwrap_or(0),
                    l["text"].as_str().unwrap_or("")
                ));
            }
            let first = item["lines"][0].as_u64().unwrap_or(0);
            for (i, line) in item["raw"].as_str().unwrap_or("").split('\n').enumerate() {
                block.push_str(&format!(
                    "\n> {:>7}  {}",
                    first + i as u64,
                    line.trim_end_matches('\r')
                ));
            }
            for l in item["after"].as_array().into_iter().flatten() {
                block.push_str(&format!(
                    "\n  {:>7}  {}",
                    l["line"].as_u64().unwrap_or(0),
                    l["text"].as_str().unwrap_or("")
                ));
            }
            block
        })
        .collect();
    let footer: Vec<String> = warnings
        .into_iter()
        .map(|w| format!("warning: {w}"))
        .collect();
    Ok(text_page(&header, &blocks, &footer, &limits))
}

/// Exit codes of the analysis commands (spec section 10.3).
pub fn exit_code(error: &Error) -> u8 {
    match error {
        Error::InvalidQuery(_)
        | Error::InvalidId(_)
        | Error::EventNotFound(_)
        | Error::StaleCursor => 1,
        Error::UnsupportedFormat(_)
        | Error::SourceChanged(_)
        | Error::Io { .. }
        | Error::NotFound(_) => 2,
        Error::ResourceLimit(_) | Error::BudgetExhausted { .. } => 3,
        Error::PermissionDenied(_) => 4,
        Error::Cancelled => 5,
        _ => 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_kv() {
        assert_eq!(parse_duration_ms("500ms").unwrap(), 500);
        assert_eq!(parse_duration_ms("10s").unwrap(), 10_000);
        assert_eq!(parse_duration_ms("2m").unwrap(), 120_000);
        assert_eq!(parse_duration_ms("42").unwrap(), 42);
        assert!(parse_duration_ms("ten").is_err());
        assert_eq!(parse_kv("a=b=c", "x").unwrap(), ("a".into(), "b=c".into()));
        assert!(parse_kv("=b", "x").is_err());
        assert_eq!(parse_severity("WARN").unwrap(), Severity::Warn);
    }
}
