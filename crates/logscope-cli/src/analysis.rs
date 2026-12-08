//! `overview`, `search` and `evidence` commands (spec section 10.3).
//!
//! Every output goes through `logscope_core::render`: same byte cap, token estimate and
//! redaction as MCP, since Claude may read it through Bash.

use std::io::Read;
use std::path::PathBuf;

use clap::Args;
use logscope_core::engine::display::event_line;
use logscope_core::engine::evidence::evidence;
use logscope_core::engine::overview::overview;
use logscope_core::engine::query::{
    Around, AttributeFilter, ComponentFilter, MatchMode, QuerySpec, SearchTarget, SortOrder,
    TermOperator,
};
use logscope_core::engine::rank::{GroupBy, RankSpec, rank};
use logscope_core::engine::views::{
    PageState, evidence_item, fit_search_page, remaining_line, remaining_summary, search_item,
};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::{FormatRegistry, ParserConfig};
use logscope_core::ingest::IngestOptions;
use logscope_core::profiles::{ProfileSet, default_profiles_dir};
use logscope_core::render::{Limits, Page, Redactions, bounded_warnings, json_page, text_page};
use logscope_core::store::persist::IndexCache;
use logscope_model::{CancelToken, Error, EventRef, Result, Severity};
use serde_json::{Map, Value, json};

/// Version of the CLI JSON output.
pub const OUTPUT_SCHEMA_VERSION: u32 = 1;
const MAX_EVIDENCE_REFS: usize = 20;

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
    /// Requested limits; without `--max-tokens`, the configured call target.
    pub(crate) fn limits(&self) -> Limits {
        let target = self
            .max_tokens
            .unwrap_or(logscope_core::config::current().budget.call_target_tokens);
        Limits::resolve(self.max_bytes, Some(target))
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
    /// Match terms against the whole raw record (same as `--target raw`).
    #[arg(long)]
    pub raw: bool,
    /// What terms match: message_or_component (default), message, component or raw.
    #[arg(long, value_parser = ["message_or_component", "message", "component", "raw"])]
    pub target: Option<String>,
    /// Result order: file (default) or relevance.
    #[arg(long, value_parser = ["file", "relevance"], default_value = "file")]
    pub sort: String,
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

pub(crate) fn parse_severity(text: &str) -> Result<Severity> {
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
        // Cached indexes hold the log's text: the state directory is private before any is
        // written, even when no other command created it.
        let state_dir = logscope_registry::default_state_dir()?;
        logscope_registry::ensure_private_dir(&state_dir)?;
        Some(IndexCache::new(state_dir.join("index")))
    };
    // A frozen live segment is read in its session's format: the same as its incremental
    // indexing, so the same cached index.
    let (path, format) = match crate::adb::live_source(&source.file)? {
        Some((path, session_format)) => (path, source.format.clone().or(session_format)),
        None => (source.file.clone(), source.format.clone()),
    };
    let options = OpenOptions {
        format,
        config,
        ingest: IngestOptions::default(),
        cache,
    };
    open_index(&path, registry, &options, cancel)
}

/// Opens a live segment in its session's format, through the index cache.
pub(crate) fn open_segment(
    path: &std::path::Path,
    format: Option<String>,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<OpenedIndex> {
    let source = SourceArgs {
        file: path.to_path_buf(),
        format,
        options: Vec::new(),
        no_cache: false,
    };
    open(&source, registry, cancel)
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
        let mapped = opened.index.mapped_bytes();
        json!({
            "cache": opened.cache.lookup,
            "stored": opened.cache.stored,
            "store_error": opened.cache.store_error,
            "fingerprint_ms": opened.fingerprint_ms,
            "build_ms": opened.build_ms,
            "load_ms": opened.load_ms,
            "heap_bytes": heap,
            "mapped_bytes": mapped,
            "bytes_per_event": if opened.index.is_empty() { 0.0 } else { ((heap + mapped) as f64 / opened.index.len() as f64 * 10.0).round() / 10.0 },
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
        target: match (args.raw, args.target.as_deref()) {
            (true, Some(t)) if t != "raw" => {
                return Err(Error::InvalidQuery("--raw conflicts with --target".into()));
            }
            (true, _) => SearchTarget::Raw,
            (false, Some(t)) => serde_json::from_value(json!(t))
                .map_err(|_| Error::InvalidQuery(format!("unknown target `{t}`")))?,
            (false, None) => SearchTarget::default(),
        },
        sort: if args.sort == "relevance" {
            SortOrder::Relevance
        } else {
            SortOrder::File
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
    let items = outcome
        .rows
        .iter()
        .map(|row| search_item(registry, &opened, *row, &mut redactions))
        .collect::<Result<Vec<_>>>()?;
    let mut warnings = source_warnings(&opened);
    warnings.extend(outcome.warnings.iter().cloned());

    // The page shown may be cut by the byte cap; `fit_search_page` keeps the cursor exact.
    let render = |items: Vec<Value>, state: &PageState| -> Page {
        let remaining = remaining_summary(&opened.index, &outcome, items.len(), &mut redactions);
        let mut warnings = warnings.clone();
        warnings.extend(state.warning.clone());
        let warnings = bounded_warnings(&warnings, &mut redactions);
        let cursor = state.next_cursor.clone();
        let complete = state.complete;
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
            if let Some(remaining) = remaining {
                e.insert("remaining".into(), remaining);
            }
            e.insert("complete".into(), json!(complete));
            json_page(finish(e, &redactions, warnings), items, &limits)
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
            if let Some(remaining) = &remaining {
                footer.push(remaining_line(remaining));
            }
            if let Some(c) = &cursor {
                footer.push(format!("next page: --cursor {c}"));
            }
            footer.extend(warnings.iter().map(|w| format!("warning: {w}")));
            text_page(&header, &lines, &footer, &limits)
        }
    };
    let (page, _) = fit_search_page(
        &outcome,
        spec.cursor.as_deref(),
        items,
        limits.byte_cap(),
        render,
    );
    Ok(page)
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
    let items: Vec<Value> = found
        .iter()
        .map(|ev| evidence_item(&opened, ev, &mut redactions))
        .collect();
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

#[derive(Debug, Args)]
pub struct RankArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Symptom or keyword (repeatable or comma-separated; literal, case-insensitive).
    #[arg(long = "terms", short = 't', value_delimiter = ',')]
    pub terms: Vec<String>,
    /// Profile id (repeatable or comma-separated); see `logscope profiles`.
    #[arg(long = "profile", short = 'p', value_delimiter = ',')]
    pub profiles: Vec<String>,
    /// Event id known to be part of the incident (repeatable).
    #[arg(long = "anchor")]
    pub anchors: Vec<String>,
    /// Half-width of the window around each anchor (`500ms`, `10s`, `2m`).
    #[arg(long, default_value = "30s")]
    pub window: String,
    /// Rank components or processes.
    #[arg(long = "by", value_parser = ["component", "pid"], default_value = "component")]
    pub group_by: String,
    /// Number of groups returned (1 to 50).
    #[arg(long, default_value_t = 12)]
    pub top: usize,
    /// No exploratory reserve for candidates unknown to the profiles.
    #[arg(long)]
    pub no_explore: bool,
}

fn profile_set() -> ProfileSet {
    ProfileSet::load(default_profiles_dir().as_deref())
}

pub fn run_rank(args: &RankArgs, registry: &FormatRegistry, cancel: &CancelToken) -> Result<Page> {
    let spec = RankSpec {
        terms: args
            .terms
            .iter()
            .filter(|t| !t.trim().is_empty())
            .cloned()
            .collect(),
        profiles: args.profiles.clone(),
        anchors: args.anchors.clone(),
        window_ms: parse_duration_ms(&args.window)?,
        group_by: if args.group_by == "pid" {
            GroupBy::Pid
        } else {
            GroupBy::Component
        },
        top_k: args.top,
        include_unknown: !args.no_explore,
    };
    let profiles = profile_set();
    let opened = open(&args.source, registry, cancel)?;
    let outcome = rank(&opened.snapshot, &opened.index, &profiles, &spec, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let items: Vec<Value> = outcome
        .groups
        .iter()
        .map(|g| {
            let refs: Vec<String> = g
                .refs
                .iter()
                .map(|r| opened.index.event(*r).id().to_string())
                .collect();
            let reasons: Vec<String> = g.reasons.iter().map(|r| redactions.clean(r)).collect();
            json!({
                "key": redactions.clean(&g.key),
                "score": g.score,
                "features": g.features,
                "matched_events": g.matched_events,
                "total_events": g.total_events,
                "warn": g.warn, "error": g.error, "fatal": g.fatal,
                "profiles": g.profiles,
                "components": g.components.iter().map(|c| redactions.clean(c)).collect::<Vec<_>>(),
                "refs": refs,
                "reasons": reasons,
                "exploratory": g.exploratory,
            })
        })
        .collect();
    let mut warnings = source_warnings(&opened);
    warnings.extend(outcome.warnings.iter().cloned());
    warnings.extend(profiles.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    if args.output.json {
        let mut e = envelope("rank", &args.source, &opened);
        e.insert(
            "stats".into(),
            json!({"groups_total": outcome.groups_total, "complete": true, "profiles_used": outcome.profiles_used, "terms_used": outcome.terms_used}),
        );
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let header = vec![
        header_line(&opened, &args.source),
        format!(
            "{} group(s) scored; profiles: {}; {} term(s)",
            outcome.groups_total,
            if outcome.profiles_used.is_empty() {
                "none".to_owned()
            } else {
                outcome.profiles_used.join(", ")
            },
            outcome.terms_used
        ),
    ];
    let lines: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let refs: Vec<&str> = g["refs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let reasons: Vec<&str> = g["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            format!(
                "{:>2}. {:.3} {}{}  matched {}/{}  refs {}\n    {}",
                i + 1,
                g["score"].as_f64().unwrap_or(0.0),
                g["key"].as_str().unwrap_or(""),
                if g["exploratory"] == json!(true) {
                    " [exploratory]"
                } else {
                    ""
                },
                g["matched_events"],
                g["total_events"],
                refs.join(" "),
                reasons.join("; ")
            )
        })
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&header, &lines, &footer, &limits))
}

/// `logscope profiles`: available profiles, with their origin.
pub fn run_profiles(output: &OutputArgs) -> Result<Page> {
    let set = profile_set();
    let limits = output.limits();
    let items: Vec<Value> = set
        .iter()
        .map(|p| {
            json!({
                "id": p.id(),
                "name": p.spec.name,
                "origin": p.origin,
                "overrides_builtin": p.overrides_builtin,
                "related": p.spec.related_profiles,
                "terms": p.spec.terms.len(),
                "component_patterns": p.spec.component_patterns.len(),
            })
        })
        .collect();
    let mut redactions = Redactions::default();
    let warnings = bounded_warnings(&set.warnings, &mut redactions);
    if output.json {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("profiles"));
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let lines: Vec<String> = set
        .iter()
        .map(|p| {
            format!(
                "{:<18} {:<8} {}{}",
                p.id(),
                format!("{:?}", p.origin).to_lowercase(),
                p.spec.name,
                if p.overrides_builtin {
                    " (overrides built-in)"
                } else {
                    ""
                }
            )
        })
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&[], &lines, &footer, &limits))
}

#[derive(Debug, Args)]
pub struct TimelineArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Anchor event id (repeatable, 1 to 10, same clock).
    #[arg(long = "anchor", required = true)]
    pub anchors: Vec<String>,
    /// Window before the earliest anchor (`500ms`, `10s`, `2m`).
    #[arg(long, default_value = "30s")]
    pub before: String,
    /// Window after the latest anchor.
    #[arg(long, default_value = "10s")]
    pub after: String,
    /// Record-order window for sources without timestamps: events before the earliest
    /// anchor, in file order (default 30 with `--after-events`).
    #[arg(long, conflicts_with_all = ["before", "after", "max_gap"])]
    pub before_events: Option<u32>,
    /// Record-order window: events after the latest anchor (default 20 with
    /// `--before-events`).
    #[arg(long, conflicts_with_all = ["before", "after", "max_gap"])]
    pub after_events: Option<u32>,
    /// raw (every event), compact (repetitions grouped) or summary (aggregates).
    #[arg(long, value_parser = ["raw", "compact", "summary"], default_value = "compact")]
    pub mode: String,
    /// Only events matching one of these terms (message or component).
    #[arg(long = "term", short = 't')]
    pub terms: Vec<String>,
    #[arg(long)]
    pub regex: bool,
    #[arg(long = "component", short = 'c')]
    pub components: Vec<String>,
    #[arg(long = "exclude-component")]
    pub exclude_components: Vec<String>,
    #[arg(long)]
    pub severity_min: Option<String>,
    /// Profiles whose metrics and transitions the summary extracts (all by default).
    #[arg(long = "profile", short = 'p', value_delimiter = ',')]
    pub profiles: Vec<String>,
    /// Largest gap between two grouped occurrences.
    #[arg(long, default_value = "10s")]
    pub max_gap: String,
    /// Entries per page (1 to 100).
    #[arg(long, default_value_t = 30)]
    pub limit: u32,
    #[arg(long)]
    pub cursor: Option<String>,
}

fn timeline_line(row: &Value) -> String {
    let s = |i: usize| row[i].as_str().unwrap_or("");
    let ids = match (row[5].as_u64(), row[6].as_u64()) {
        (Some(p), Some(t)) => format!("[{p}/{t}]"),
        (Some(p), None) => format!("[{p}]"),
        _ => String::new(),
    };
    let mut line = format!(
        "{}  L{}  {} {}{ids}: {}",
        row[2].as_str().unwrap_or("-"),
        row[1],
        row[3].as_str().unwrap_or("-"),
        s(4),
        s(7).replace('\n', "\n    ")
    );
    let extra = &row[8];
    if extra["anchor"] == json!(true) {
        line.insert_str(0, ">> ");
    }
    if let Some(n) = extra["n"].as_u64() {
        line.push_str(&format!(
            "  (x{n}{} until {}",
            if extra["similar"] == json!(true) {
                ", similar"
            } else {
                ""
            },
            extra["last"][2].as_str().unwrap_or("?")
        ));
        if let Some(every) = extra["every_ms"].as_array() {
            line.push_str(&format!(", every {}..{} ms", every[0], every[2]));
        }
        line.push(')');
        for c in extra["codes"].as_array().into_iter().flatten() {
            let values: Vec<String> = c["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| v[0].as_str().unwrap_or("").to_owned())
                .collect();
            line.push_str(&format!(
                "\n    #{} values: {}{}",
                c["i"],
                values.join(", "),
                c["more"]
                    .as_u64()
                    .map_or(String::new(), |m| format!(" (+{m} more)"))
            ));
        }
        for v in extra["values"].as_array().into_iter().flatten() {
            line.push_str(&format!(
                "\n    #{}: {} -> {} (min {}, max {}{})",
                v["i"],
                v["first"],
                v["last"],
                v["min"][0],
                v["max"][0],
                if v.get("zero").is_some() {
                    ", reaches 0"
                } else {
                    ""
                }
            ));
        }
    }
    line
}

pub fn run_timeline(
    args: &TimelineArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::timeline::{
        DEFAULT_AFTER_EVENTS, DEFAULT_BEFORE_EVENTS, TimelineAxis, TimelineMode, TimelineSpec,
        timeline,
    };
    use logscope_core::engine::views::{
        Earlier, ROW_COLUMNS, event_ref, fit_timeline_page, summary_items, timeline_row,
    };
    let spec = TimelineSpec {
        anchors: args.anchors.clone(),
        before_ms: parse_duration_ms(&args.before)?,
        after_ms: parse_duration_ms(&args.after)?,
        before_events: args.before_events,
        after_events: args.after_events,
        query: QuerySpec {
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
            match_mode: if args.regex {
                MatchMode::Regex
            } else {
                MatchMode::Literal
            },
            ..QuerySpec::default()
        },
        mode: match args.mode.as_str() {
            "raw" => TimelineMode::Raw,
            "summary" => TimelineMode::Summary,
            _ => TimelineMode::Compact,
        },
        max_gap_ms: parse_duration_ms(&args.max_gap)?,
        profiles: args.profiles.clone(),
        limit: args.limit,
        cursor: args.cursor.clone(),
        ..TimelineSpec::default()
    };
    let profiles = profile_set();
    let opened = open(&args.source, registry, cancel)?;
    let tl = timeline(&opened.snapshot, &opened.index, &profiles, &spec, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let items: Vec<Value> = match &tl.summary {
        Some(summary) => summary_items(registry, &opened, summary, &mut redactions)?,
        None => tl
            .entries
            .iter()
            .map(|e| timeline_row(registry, &opened, e, &mut redactions))
            .collect::<Result<_>>()?,
    };
    let mut warnings = source_warnings(&opened);
    warnings.extend(tl.warnings.iter().cloned());
    let records = tl.axis == TimelineAxis::Records;
    let (before_events, after_events) = (
        spec.before_events.unwrap_or(DEFAULT_BEFORE_EVENTS),
        spec.after_events.unwrap_or(DEFAULT_AFTER_EVENTS),
    );
    // Time axis: first and last times; record axis: first and last lines, never a time span.
    let window = tl.window.map(|(a, b)| {
        let bound = |row: usize| {
            let view = opened.index.event(row);
            if records {
                Some(format!("L{}", view.line_start()))
            } else {
                logscope_core::render::format_time(&view.time())
            }
        };
        (bound(a), bound(b))
    });
    let summary = tl.summary.is_some();
    let render = |items: Vec<Value>, state: &PageState, earlier: &Earlier| -> Page {
        let mut all = warnings.clone();
        all.extend(state.warning.clone());
        let warnings = bounded_warnings(&all, &mut redactions);
        if args.output.json {
            let mut e = envelope("timeline", &args.source, &opened);
            e.insert("mode".into(), json!(args.mode));
            if records {
                e.insert(
                    "window".into(),
                    json!({
                        "axis": "records",
                        "from": tl.window.map(|w| event_ref(&opened, w.0)),
                        "to": tl.window.map(|w| event_ref(&opened, w.1)),
                        "events": tl.events,
                        "before_events": before_events,
                        "after_events": after_events,
                    }),
                );
            } else {
                e.insert(
                    "window".into(),
                    json!({"from": window.as_ref().map(|w| &w.0), "to": window.as_ref().map(|w| &w.1), "events": tl.events}),
                );
            }
            if !summary {
                e.insert("columns".into(), json!(ROW_COLUMNS));
                e.insert("entries_total".into(), json!(tl.entries_total));
                e.insert("next_cursor".into(), json!(state.next_cursor));
                e.insert("earlier_cursor".into(), json!(earlier.cursor));
                e.insert("earlier".into(), json!(earlier.count));
                e.insert("complete".into(), json!(state.complete));
            }
            return json_page(finish(e, &redactions, warnings), items, &limits);
        }
        let header = vec![
            header_line(&opened, &args.source),
            format!(
                "timeline ({}{}) {} -> {}: {} events, {} entries",
                args.mode,
                if records {
                    format!(", record order -{before_events}/+{after_events}")
                } else {
                    String::new()
                },
                window
                    .as_ref()
                    .and_then(|w| w.0.clone())
                    .unwrap_or_default(),
                window
                    .as_ref()
                    .and_then(|w| w.1.clone())
                    .unwrap_or_default(),
                tl.events,
                if summary {
                    items.len()
                } else {
                    tl.entries_total
                }
            ),
        ];
        let lines: Vec<String> = items
            .iter()
            .map(|item| {
                if item.is_array() {
                    timeline_line(item)
                } else {
                    item.to_string()
                }
            })
            .collect();
        let mut footer = Vec::new();
        if let Some(c) = &state.next_cursor {
            footer.push(format!("next page: --cursor {c}"));
        }
        if let Some(c) = &earlier.cursor {
            footer.push(format!("{} earlier entries: --cursor {c}", earlier.count));
        }
        footer.extend(warnings.iter().map(|w| format!("warning: {w}")));
        text_page(&header, &lines, &footer, &limits)
    };
    let (page, ..) = fit_timeline_page(
        &tl,
        args.cursor.as_deref(),
        items,
        limits.byte_cap(),
        render,
    );
    Ok(page)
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

#[derive(Debug, Args)]
pub struct ActivityArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Only these components (repeatable, exact name).
    #[arg(long = "component", short = 'c')]
    pub components: Vec<String>,
    /// Number of time buckets (10 to 500); the width is rounded to 1, 2, 5, 10, 15, 30...
    #[arg(long, default_value_t = 60)]
    pub buckets: u32,
}

#[derive(Debug, Args)]
pub struct AnomaliesArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Number of time buckets (10 to 500).
    #[arg(long, default_value_t = 60)]
    pub buckets: u32,
}

#[derive(Debug, Args)]
pub struct RelatedArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Event to expand from (`<snapshot>:<offset>`, repeatable, at most 10).
    #[arg(long = "anchor", required = true)]
    pub anchors: Vec<String>,
    /// 1: identifiers of the anchors; 2: also those of the related events.
    #[arg(long, default_value_t = 1)]
    pub depth: u8,
    /// Events listed (1 to 100).
    #[arg(long, default_value_t = 30)]
    pub limit: usize,
}

/// `logscope related`: events sharing identifiers with anchor events.
pub fn run_related(
    args: &RelatedArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::correlate::related;
    let opened = open(&args.source, registry, cancel)?;
    let mut rows = Vec::new();
    for a in &args.anchors {
        let reference: EventRef = a.parse()?;
        rows.push(opened.index.resolve(&reference)?);
    }
    let found = related(&opened.snapshot, &opened.index, &rows, args.depth, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let items = found
        .rows
        .iter()
        .take(args.limit.clamp(1, 100))
        .map(|(row, hop)| {
            let mut item = search_item(registry, &opened, *row, &mut redactions)?;
            item["hop"] = json!(hop);
            Ok(item)
        })
        .collect::<Result<Vec<Value>>>()?;
    let identifiers: Vec<Value> = found
        .identifiers
        .iter()
        .map(|i| json!({"token": redactions.clean(&i.token), "hop": i.hop, "events": i.events, "components": i.components.iter().map(|c| redactions.clean(c)).collect::<Vec<_>>()}))
        .collect();
    let components: Vec<Value> = found
        .components
        .iter()
        .take(10)
        .map(|c| json!({"component": c.component.as_deref().map(|n| redactions.clean(n)), "related": c.shared, "total": c.total, "lift": c.lift}))
        .collect();
    let mut warnings = source_warnings(&opened);
    warnings.extend(found.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    if args.output.json {
        let mut e = envelope("related", &args.source, &opened);
        e.insert(
            "related".into(),
            json!({"identifiers": identifiers, "components": components, "related_events": found.rows_total, "depth": args.depth}),
        );
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let mut header = vec![
        header_line(&opened, &args.source),
        format!(
            "{} related event(s), depth {}",
            found.rows_total, args.depth
        ),
    ];
    for i in &identifiers {
        header.push(format!(
            "  id {} (hop {}, {} event(s), {})",
            i["token"].as_str().unwrap_or(""),
            i["hop"],
            i["events"],
            i["components"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let lines: Vec<String> = items
        .iter()
        .map(|i| format!("[hop {}] {}", i["hop"], event_line(i)))
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&header, &lines, &footer, &limits))
}

fn offset_text(ms: f64) -> String {
    if ms >= 3_600_000.0 {
        format!("+{:.2}h", ms / 3_600_000.0)
    } else if ms >= 60_000.0 {
        format!("+{:.1}m", ms / 60_000.0)
    } else {
        format!("+{:.1}s", ms / 1_000.0)
    }
}

fn origin_text(opened: &OpenedIndex, row: usize) -> String {
    let view = opened.index.event(row);
    format!(
        "{} ({})",
        logscope_core::render::format_time(&view.time()).unwrap_or_default(),
        view.id()
    )
}

/// `logscope activity`: time histogram with ASCII bars.
pub fn run_activity(
    args: &ActivityArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::activity::{activity, sparkline};
    let opened = open(&args.source, registry, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let act = activity(
        &opened.index,
        &args.components,
        args.buckets.clamp(10, 500),
        cancel,
    )?
    .ok_or_else(|| Error::InvalidQuery("no event of this source has a time".into()))?;
    let mut warnings = source_warnings(&opened);
    warnings.extend(act.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let counts: Vec<u64> = act.buckets.iter().map(|b| b.events).collect();
    let items: Vec<Value> = act
        .buckets
        .iter()
        .enumerate()
        .map(|(i, b)| {
            json!({
                "from_ms": act.frame.offset_ms(i),
                "events": b.events, "warn": b.warn, "error": b.error,
                "first_event": b.first_row.map(|r| opened.index.event(r).id().to_string()),
            })
        })
        .collect();
    if args.output.json {
        let mut e = envelope("activity", &args.source, &opened);
        e.insert(
            "activity".into(),
            json!({
                "width_ms": act.frame.width_ms,
                "buckets": act.frame.buckets,
                "events": act.events,
                "origin": origin_text(&opened, act.frame.first_row),
                "chart": sparkline(&counts),
            }),
        );
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let max = counts.iter().copied().max().unwrap_or(0).max(1);
    let header = vec![
        header_line(&opened, &args.source),
        format!(
            "{} event(s) in {} buckets of {}; origin {}",
            act.events,
            act.frame.buckets,
            offset_text(act.frame.width_ms).trim_start_matches('+'),
            origin_text(&opened, act.frame.first_row)
        ),
        format!("|{}|", sparkline(&counts)),
    ];
    let lines: Vec<String> = act
        .buckets
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let bar = (b.events * 40).div_ceil(max) as usize;
            format!(
                "{:>9} {:>8} {:<40} {}{}",
                offset_text(act.frame.offset_ms(i)),
                b.events,
                "#".repeat(bar),
                if b.warn > 0 {
                    format!("w{} ", b.warn)
                } else {
                    String::new()
                },
                if b.error > 0 {
                    format!("e{}", b.error)
                } else {
                    String::new()
                }
            )
            .trim_end()
            .to_owned()
        })
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&header, &lines, &footer, &limits))
}

/// `logscope anomalies`: bursts, rate changes, silences and new patterns, with evidence.
pub fn run_anomalies(
    args: &AnomaliesArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::activity::anomalies;
    let opened = open(&args.source, registry, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let found = anomalies(&opened.index, args.buckets.clamp(10, 500), cancel)?
        .ok_or_else(|| Error::InvalidQuery("no event of this source has a time".into()))?;
    let mut warnings = source_warnings(&opened);
    warnings.extend(found.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let f = &found.frame;
    let items: Vec<Value> = found
        .anomalies
        .iter()
        .map(|a| {
            json!({
                "kind": a.kind,
                "component": a.component.as_deref().map(|c| redactions.clean(c)),
                "from_ms": f.offset_ms(a.from_bucket),
                "to_ms": f.offset_ms(a.to_bucket),
                "observed": a.observed,
                "baseline": a.baseline,
                "score": (a.score * 1000.0).round() / 1000.0,
                "evidence": a.evidence.iter().map(|r| opened.index.event(*r).id().to_string()).collect::<Vec<_>>(),
                "reason": redactions.clean(&a.reason),
            })
        })
        .collect();
    if args.output.json {
        let mut e = envelope("anomalies", &args.source, &opened);
        e.insert(
            "stats".into(),
            json!({"width_ms": f.width_ms, "buckets": f.buckets, "origin": origin_text(&opened, f.first_row), "components_examined": found.components_examined, "components_skipped": found.components_skipped}),
        );
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let header = vec![
        header_line(&opened, &args.source),
        format!(
            "{} anomaly(ies) in {} component(s) examined; buckets of {}; origin {}",
            items.len(),
            found.components_examined,
            offset_text(f.width_ms).trim_start_matches('+'),
            origin_text(&opened, f.first_row)
        ),
        "observations, not causes: check each one with timeline and evidence".to_owned(),
    ];
    let lines: Vec<String> = items
        .iter()
        .map(|a| {
            let evidence: Vec<&str> = a["evidence"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            format!(
                "{:.2} {} {} {}..{}: {}\n     evidence {}",
                a["score"].as_f64().unwrap_or(0.0),
                a["kind"].as_str().unwrap_or(""),
                a["component"].as_str().unwrap_or("<none>"),
                offset_text(a["from_ms"].as_f64().unwrap_or(0.0)),
                offset_text(a["to_ms"].as_f64().unwrap_or(0.0)),
                a["reason"].as_str().unwrap_or(""),
                evidence.join(" ")
            )
        })
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&header, &lines, &footer, &limits))
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Baseline: the good run, or the capture before a fix (a file, `cap_<id>` for its
    /// stdout or `cap_<id>:stderr`).
    pub baseline: String,
    /// Target: the failing run, or the capture after.
    pub target: String,
    /// Format id of both sources; detected from the content when omitted.
    #[arg(long)]
    pub format: Option<String>,
    /// Neither read nor write the persistent index cache.
    #[arg(long)]
    pub no_cache: bool,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Only these components, on both sides (repeatable, exact name).
    #[arg(long = "component", short = 'c')]
    pub components: Vec<String>,
    /// Minimum severity on both sides: trace, debug, info, warn, error, fatal.
    #[arg(long)]
    pub severity_min: Option<String>,
    /// Only events matching one of these terms, on both sides (repeatable).
    #[arg(long = "term", short = 't')]
    pub terms: Vec<String>,
    /// Changes listed (1 to 100).
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

/// A compared side: the file or capture stream, opened, with its capture line and manifest
/// if any.
struct CompareSide {
    name: String,
    opened: OpenedIndex,
    capture: Option<String>,
    manifest: Option<logscope_model::process::CaptureManifest>,
}

/// Comparability notes of two captures: differing or one-sided conditions, incomplete or
/// unproven captures, a different command.
fn capture_notes(base: &CompareSide, target: &CompareSide) -> Vec<String> {
    use logscope_model::process::CaptureCompleteness;
    let mut notes = Vec::new();
    for (label, side) in [("baseline", base), ("target", target)] {
        if let Some(m) = &side.manifest {
            match &m.completeness {
                CaptureCompleteness::Complete => {}
                CaptureCompleteness::Unknown => notes.push(format!(
                    "the {label} capture's completeness is not proven: missing or fewer patterns may come from what was not captured"
                )),
                _ => notes.push(format!(
                    "the {label} capture is incomplete: missing or fewer patterns may come from what was not captured"
                )),
            }
        }
    }
    if let (Some(b), Some(t)) = (&base.manifest, &target.manifest) {
        let keys: std::collections::BTreeSet<&String> =
            b.conditions.keys().chain(t.conditions.keys()).collect();
        let differing: Vec<String> = keys
            .into_iter()
            .filter_map(|k| {
                let (x, y) = (b.conditions.get(k), t.conditions.get(k));
                (x != y).then(|| {
                    format!(
                        "{k}: {} -> {}",
                        x.map_or("(not recorded)", String::as_str),
                        y.map_or("(not recorded)", String::as_str)
                    )
                })
            })
            .collect();
        if !differing.is_empty() {
            notes.push(format!("conditions differ: {}", differing.join("; ")));
        }
        if b.invocation.program != t.invocation.program || b.invocation.args != t.invocation.args {
            notes.push("the two captures ran different commands".into());
        }
    }
    notes
}

/// Opens a file or a capture stream (`cap_<id>`, `cap_<id>:stderr`) of this project.
fn open_named(
    spec: &str,
    format: Option<&str>,
    no_cache: bool,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<CompareSide> {
    let (file, capture, manifest) = match crate::run::capture_stream(spec)? {
        Some((path, manifest)) => {
            let spool = path.parent().map(PathBuf::from).unwrap_or_default();
            let line = crate::run::capture_line(&manifest, &spool);
            (path, Some(line), Some(manifest))
        }
        None => (PathBuf::from(spec), None, None),
    };
    let source = SourceArgs {
        file,
        format: format.map(str::to_owned),
        options: Vec::new(),
        no_cache,
    };
    let opened = open(&source, registry, cancel)?;
    let name = if capture.is_some() {
        spec.to_owned()
    } else {
        source
            .file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    Ok(CompareSide {
        name,
        opened,
        capture,
        manifest,
    })
}

fn compare_side_json(s: &CompareSide, stats: &logscope_core::engine::compare::SideStats) -> Value {
    json!({
        "name": s.name,
        "snapshot": s.opened.snapshot.id.short(),
        "format": s.opened.meta.backend_id,
        "events": stats.events,
        "severity": stats.severity,
        "patterns": stats.patterns,
        "capture": s.capture,
    })
}

fn compare_side_line(
    label: &str,
    s: &CompareSide,
    stats: &logscope_core::engine::compare::SideStats,
) -> String {
    let mut line = format!(
        "{label}: {}  snapshot {}  format {}  {} event(s)",
        s.name,
        s.opened.snapshot.id.short(),
        s.opened.meta.backend_id,
        stats.events
    );
    if let Some(capture) = &s.capture {
        line.push_str(&format!("\n  {capture}"));
    }
    line
}

/// `logscope compare <baseline> <target>`: patterns new, missing, more or less frequent in
/// the target, and the components that changed (M9, ADR-0025).
pub fn run_compare(
    args: &CompareArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::compare::{SCALE_METHOD, compare};
    use logscope_core::engine::views::{compare_component_item, compare_item, divergence_item};
    let open_side = |spec: &str| {
        open_named(
            spec,
            args.format.as_deref(),
            args.no_cache,
            registry,
            cancel,
        )
    };
    let base = open_side(&args.baseline)?;
    let target = open_side(&args.target)?;
    let query = QuerySpec {
        components: ComponentFilter {
            include: args.components.clone(),
            exclude: Vec::new(),
        },
        severity_min: args
            .severity_min
            .as_deref()
            .map(parse_severity)
            .transpose()?,
        terms: args.terms.clone(),
        ..QuerySpec::default()
    };
    let c = compare(&base.opened, &target.opened, &query, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let items = c
        .changes
        .iter()
        .take(args.limit.clamp(1, 100))
        .map(|ch| compare_item(registry, &base.opened, &target.opened, ch, &mut redactions))
        .collect::<Result<Vec<Value>>>()?;
    let components: Vec<Value> = c
        .components
        .iter()
        .take(10)
        .map(|x| compare_component_item(x, &mut redactions))
        .collect();
    let first_new_problem = c
        .first_new_problem
        .map(|r| target.opened.index.event(r).id().to_string());
    let first_divergence = c
        .first_divergence
        .as_ref()
        .map(|d| {
            divergence_item(
                registry,
                &base.opened,
                &target.opened,
                &c,
                d,
                &mut redactions,
            )
        })
        .transpose()?;
    let alternatives = c
        .divergence_alternatives
        .iter()
        .map(|d| {
            divergence_item(
                registry,
                &base.opened,
                &target.opened,
                &c,
                d,
                &mut redactions,
            )
        })
        .collect::<Result<Vec<Value>>>()?;
    let mut warnings = source_warnings(&base.opened);
    warnings.extend(source_warnings(&target.opened));
    warnings.extend(c.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let notes: Vec<String> = c
        .notes
        .iter()
        .cloned()
        .chain(capture_notes(&base, &target))
        .map(|n| redactions.clean(&n))
        .collect();
    if args.output.json {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("compare"));
        e.insert("baseline".into(), compare_side_json(&base, &c.baseline));
        e.insert("target".into(), compare_side_json(&target, &c.target));
        e.insert(
            "scale".into(),
            json!({"factor": (c.scale * 1000.0).round() / 1000.0, "from_shared_patterns": c.scale_from_shared_patterns, "shared_patterns": c.shared_patterns, "method": SCALE_METHOD}),
        );
        e.insert("changes_total".into(), json!(c.changes.len()));
        e.insert("changes_by_kind".into(), json!(c.changes_by_kind));
        e.insert("first_new_problem".into(), json!(first_new_problem));
        e.insert("first_divergence".into(), json!(first_divergence));
        e.insert("divergence_alternatives".into(), json!(alternatives));
        e.insert("landmarks".into(), json!(c.landmarks));
        e.insert("components".into(), json!(components));
        e.insert("notes".into(), json!(notes));
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let kinds: Vec<String> = c
        .changes_by_kind
        .iter()
        .map(|(k, n)| format!("{k} {n}"))
        .collect();
    let mut header = vec![
        compare_side_line("baseline", &base, &c.baseline),
        compare_side_line("target", &target, &c.target),
        format!(
            "scale {:.3} ({}); {} change(s){}",
            c.scale,
            if c.scale_from_shared_patterns {
                format!("median of {} shared patterns", c.shared_patterns)
            } else {
                "event ratio".to_owned()
            },
            c.changes.len(),
            if kinds.is_empty() {
                String::new()
            } else {
                format!(": {}", kinds.join(", "))
            }
        ),
    ];
    if let Some(id) = &first_new_problem {
        header.push(format!("first new problem in the target: {id}"));
    }
    let divergence_line = |d: &Value| {
        format!(
            "#{} {} at {}{}",
            d["rank"],
            d["kind"].as_str().unwrap_or(""),
            d["target_at"].as_str().unwrap_or(""),
            d["baseline_at"]
                .as_str()
                .map_or(String::new(), |b| format!(" (baseline {b})"))
        )
    };
    if let Some(d) = &first_divergence {
        header.push(format!(
            "first divergence: {}; {} landmark(s) align the runs",
            divergence_line(d),
            c.landmarks
        ));
        if !alternatives.is_empty() {
            let alt: Vec<String> = alternatives.iter().map(divergence_line).collect();
            header.push(format!("  then: {}", alt.join(", ")));
        }
    }
    for comp in &components {
        let side = |v: &Value| {
            v.as_array().map_or("-".to_owned(), |a| {
                format!("{} ev, {} warn, {} err", a[0], a[1], a[2])
            })
        };
        header.push(format!(
            "  component {}: baseline {} | target {}",
            comp["component"].as_str().unwrap_or(""),
            side(&comp["baseline"]),
            side(&comp["target"])
        ));
    }
    header.extend(notes.iter().map(|n| format!("note: {n}")));
    header.push("differences, not causes: read both sides with `logscope evidence`".to_owned());
    let lines: Vec<String> = items
        .iter()
        .map(|i| {
            let side = |v: &Value| {
                if v.is_null() {
                    "-".to_owned()
                } else {
                    format!(
                        "{}x {}..{}",
                        v["count"],
                        v["first"].as_str().unwrap_or(""),
                        v["last"].as_str().unwrap_or("")
                    )
                }
            };
            let head = format!(
                "{:.2} {:<7} {} {}: {}",
                i["score"].as_f64().unwrap_or(0.0),
                i["kind"].as_str().unwrap_or(""),
                i["sev"].as_str().unwrap_or("-"),
                i["component"].as_str().unwrap_or("<none>"),
                i["message"].as_str().unwrap_or(""),
            );
            let v = &i["values"];
            if v.is_object() {
                let range = |s: &Value| {
                    format!(
                        "{}..{} (mean {}, {} values)",
                        s["min"], s["max"], s["mean"], s["points"]
                    )
                };
                let label = match v["attribute"].as_str() {
                    Some(a) => format!("attribute {a}"),
                    None => format!("number {}", v["slot"]),
                };
                format!(
                    "{head}\n     {label}: baseline {} at {} | target {} at {}",
                    range(&v["baseline"]),
                    v["baseline_at"].as_str().unwrap_or(""),
                    range(&v["target"]),
                    v["target_at"].as_str().unwrap_or("")
                )
            } else {
                format!(
                    "{head}\n     baseline {} | target {} (expected {})",
                    side(&i["baseline"]),
                    side(&i["target"]),
                    i["expected"]
                )
            }
        })
        .collect();
    let footer: Vec<String> = warnings.iter().map(|w| format!("warning: {w}")).collect();
    Ok(text_page(&header, &lines, &footer, &limits))
}

#[derive(Debug, Args)]
pub struct MergeArgs {
    /// Two to eight files or captures (`cap_<id>`, `cap_<id>:stderr`); the first one sets
    /// the time axis.
    #[arg(required = true, num_args = 2..)]
    pub sources: Vec<String>,
    /// Format id of every source; detected from the content when omitted.
    #[arg(long)]
    pub format: Option<String>,
    #[arg(long)]
    pub no_cache: bool,
    #[command(flatten)]
    pub output: OutputArgs,
    /// Offset added to a source's times: `2=+3.2s`, `3=-500ms` (sources numbered from 1;
    /// same kind of clock as the first source only).
    #[arg(long = "offset", allow_hyphen_values = true)]
    pub offsets: Vec<String>,
    /// Simultaneous events of the first source and of another one: `<id>=<id>` (repeatable).
    #[arg(long = "pair")]
    pub pairs: Vec<String>,
    /// Do not align sources by their shared identifiers.
    #[arg(long)]
    pub no_ids: bool,
    /// Filter of one source, replacing the common one for that field: `2:component=Api`,
    /// `2:severity=warn`, `2:term=timeout` (repeatable; sources numbered from 1).
    #[arg(long = "filter")]
    pub filters: Vec<String>,
    /// Window around this event (of any aligned source).
    #[arg(long)]
    pub around: Option<String>,
    #[arg(long, default_value = "30s")]
    pub before: String,
    #[arg(long, default_value = "10s")]
    pub after: String,
    /// Only events matching one of these terms, in every source (repeatable).
    #[arg(long = "term", short = 't')]
    pub terms: Vec<String>,
    #[arg(long = "component", short = 'c')]
    pub components: Vec<String>,
    #[arg(long)]
    pub severity_min: Option<String>,
    /// Rows per page (1 to 200).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Position of the first row (`next` of the previous page).
    #[arg(long, default_value_t = 0)]
    pub start: usize,
}

/// `+3.2s`, `-500ms`, `2m` as signed nanoseconds.
fn parse_signed_ns(text: &str) -> Result<i128> {
    let bad = || Error::InvalidQuery(format!("invalid offset `{text}` (use +3.2s, -500ms or 2m)"));
    let (sign, rest) = match text.as_bytes().first() {
        Some(b'-') => (-1.0, &text[1..]),
        Some(b'+') => (1.0, &text[1..]),
        _ => (1.0, text),
    };
    let (number, factor) = if let Some(n) = rest.strip_suffix("ms") {
        (n, 1e6)
    } else if let Some(n) = rest.strip_suffix('s') {
        (n, 1e9)
    } else if let Some(n) = rest.strip_suffix('m') {
        (n, 60e9)
    } else {
        return Err(bad());
    };
    let v: f64 = number.trim().parse().map_err(|_| bad())?;
    if !v.is_finite() || v.abs() > 1e7 {
        return Err(bad());
    }
    Ok((sign * v * factor).round() as i128)
}

fn clock_text(clock: &logscope_core::engine::merge::Clock) -> String {
    use logscope_core::store::index::TimeKind;
    let kind = match clock.kind {
        TimeKind::Absolute => "UTC".to_owned(),
        TimeKind::Partial if clock.has_date => match clock.utc_offset_secs {
            Some(o) => format!("local date and time (UTC{:+})", o / 3600),
            None => "local date and time, no year or zone".to_owned(),
        },
        TimeKind::Partial => "local time of day".to_owned(),
        TimeKind::Relative => format!("relative clock {}", clock.clock),
    };
    let mut text = format!("{kind}, {} timed event(s)", clock.events);
    if clock.other_clock_events > 0 {
        text.push_str(&format!(
            ", {} on other clocks left out",
            clock.other_clock_events
        ));
    }
    if clock.untimed_events > 0 {
        text.push_str(&format!(", {} without time", clock.untimed_events));
    }
    text
}

fn alignment_text(a: &logscope_core::engine::merge::Alignment) -> String {
    use logscope_core::engine::merge::AlignMethod;
    let s = |ns: i128| ns as f64 / 1e9;
    let mut text = match a.method {
        AlignMethod::Reference => "reference (sets the axis)".to_owned(),
        AlignMethod::Explicit => format!("explicit offset {:+.3} s", s(a.offset_ns)),
        AlignMethod::Anchors => format!(
            "{} event pair(s): offset {:+.3} s +- {:.3} s",
            a.pairs,
            s(a.offset_ns),
            s(a.uncertainty_ns)
        ),
        AlignMethod::HostClock => format!(
            "host clocks: offset {:+.3} s +- {:.3} s",
            s(a.offset_ns),
            s(a.uncertainty_ns)
        ),
        AlignMethod::Utc => "UTC, offset 0".to_owned(),
        AlignMethod::Ids => format!(
            "{} shared identifier(s): offset {:+.3} s +- {:.3} s",
            a.pairs,
            s(a.offset_ns),
            s(a.uncertainty_ns)
        ),
        AlignMethod::Unaligned => "NOT ALIGNED: none of its events is placed".to_owned(),
    };
    if let Some(note) = &a.note {
        text.push_str(&format!(" ({note})"));
    }
    text
}

/// `logscope merge <sources...>`: one timeline of several sources whose clocks are aligned
/// with a stated justification (M9, ADR-0026).
pub fn run_merge(
    args: &MergeArgs,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    use logscope_core::engine::merge::{MergeSource, MergeSpec, merge};
    use logscope_core::engine::views::compact_row;
    let sides = args
        .sources
        .iter()
        .map(|s| open_named(s, args.format.as_deref(), args.no_cache, registry, cancel))
        .collect::<Result<Vec<_>>>()?;
    let find = |id: &str| -> Result<(usize, usize)> {
        let reference: EventRef = id.parse()?;
        sides
            .iter()
            .enumerate()
            .find(|(_, s)| {
                s.opened
                    .snapshot
                    .id
                    .matches_prefix(&reference.snapshot_prefix)
            })
            .ok_or_else(|| {
                Error::InvalidQuery(format!("event {id} belongs to none of the sources"))
            })
            .and_then(|(i, s)| Ok((i, s.opened.index.resolve(&reference)?)))
    };
    let mut offsets: Vec<Option<i128>> = vec![None; sides.len()];
    for o in &args.offsets {
        let (n, value) = o
            .split_once('=')
            .ok_or_else(|| Error::InvalidQuery(format!("`{o}`: use <source number>=<offset>")))?;
        let n: usize = n
            .trim()
            .parse()
            .ok()
            .filter(|n| (2..=sides.len()).contains(n))
            .ok_or_else(|| {
                Error::InvalidQuery(format!(
                    "`{o}`: the source number must be 2 to {}",
                    sides.len()
                ))
            })?;
        offsets[n - 1] = Some(parse_signed_ns(value.trim())?);
    }
    let mut pairs: Vec<Vec<(usize, usize)>> = vec![Vec::new(); sides.len()];
    for p in &args.pairs {
        let (a, b) = p
            .split_once('=')
            .ok_or_else(|| Error::InvalidQuery(format!("`{p}`: use <event id>=<event id>")))?;
        let (a, b) = (find(a.trim())?, find(b.trim())?);
        let (first, other) = match (a.0, b.0) {
            (0, j) if j > 0 => (a.1, b),
            (j, 0) if j > 0 => (b.1, a),
            _ => {
                return Err(Error::InvalidQuery(format!(
                    "`{p}`: a pair links an event of the first source to an event of another"
                )));
            }
        };
        pairs[other.0].push((first, other.1));
    }
    let around = args.around.as_deref().map(find).transpose()?;
    let spec = MergeSpec {
        query: QuerySpec {
            components: ComponentFilter {
                include: args.components.clone(),
                exclude: Vec::new(),
            },
            severity_min: args
                .severity_min
                .as_deref()
                .map(parse_severity)
                .transpose()?,
            terms: args.terms.clone(),
            ..QuerySpec::default()
        },
        use_ids: !args.no_ids,
        around,
        before_ms: parse_duration_ms(&args.before)?,
        after_ms: parse_duration_ms(&args.after)?,
        limit: args.limit.clamp(1, 200),
        start: args.start,
    };
    let mut queries: Vec<Option<QuerySpec>> = vec![None; sides.len()];
    for f in &args.filters {
        let bad = || {
            Error::InvalidQuery(format!(
                "`{f}`: use <source number>:component=NAME, :severity=LEVEL or :term=TEXT"
            ))
        };
        let (n, rest) = f.split_once(':').ok_or_else(bad)?;
        let n: usize = n
            .trim()
            .parse()
            .ok()
            .filter(|n| (1..=sides.len()).contains(n))
            .ok_or_else(bad)?;
        let (field, value) = rest.split_once('=').ok_or_else(bad)?;
        let q = queries[n - 1].get_or_insert_with(|| {
            let mut q = spec.query.clone();
            q.components.include.clear();
            q.terms.clear();
            q
        });
        match field.trim() {
            "component" => q.components.include.push(value.to_owned()),
            "severity" => q.severity_min = Some(parse_severity(value)?),
            "term" => q.terms.push(value.to_owned()),
            _ => return Err(bad()),
        }
    }
    // A source filtered on one field keeps the common filters of the others.
    for q in queries.iter_mut().flatten() {
        if q.components.include.is_empty() {
            q.components.include = spec.query.components.include.clone();
        }
        if q.terms.is_empty() {
            q.terms = spec.query.terms.clone();
        }
    }
    let sources: Vec<MergeSource<'_>> = sides
        .iter()
        .enumerate()
        .map(|(i, s)| MergeSource {
            opened: &s.opened,
            offset_ns: offsets[i],
            pairs: pairs[i].clone(),
            query: queries[i].clone(),
            host_clock: logscope_mcp::live::host_clock(&s.opened.snapshot.path),
        })
        .collect();
    let m = merge(&sources, &spec, cancel)?;
    let limits = args.output.limits();
    let mut redactions = Redactions::default();
    let items = m
        .rows
        .iter()
        .map(|r| {
            let opened = &sides[r.source].opened;
            let row = compact_row(registry, opened, r.row, &mut redactions)?;
            Ok(json!({
                "source": format!("s{}", r.source + 1),
                "at_ms": (r.at_ms * 10.0).round() / 10.0,
                "uncertain_order": r.uncertain_order,
                "id": opened.index.event(r.row).id().to_string(),
                "row": row,
            }))
        })
        .collect::<Result<Vec<Value>>>()?;
    let mut warnings: Vec<String> = sides
        .iter()
        .flat_map(|s| source_warnings(&s.opened))
        .collect();
    warnings.extend(m.warnings.iter().cloned());
    let warnings = bounded_warnings(&warnings, &mut redactions);
    let source_items: Vec<Value> = sides
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "source": format!("s{}", i + 1),
                "name": s.name,
                "snapshot": s.opened.snapshot.id.short(),
                "format": s.opened.meta.backend_id,
                "clock": m.clocks[i],
                "alignment": m.alignments[i],
                "rows_in_window": m.rows_per_source[i],
                "capture": s.capture,
            })
        })
        .collect();
    if args.output.json {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("merge"));
        e.insert("sources".into(), json!(source_items));
        e.insert("rows_total".into(), json!(m.rows_total));
        e.insert("next".into(), json!(m.next_start));
        return Ok(json_page(finish(e, &redactions, warnings), items, &limits));
    }
    let mut header: Vec<String> = sides
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let clock = m.clocks[i]
                .as_ref()
                .map_or("no timed event".to_owned(), clock_text);
            let mut line = format!(
                "s{} {}: {}; {}",
                i + 1,
                s.name,
                clock,
                alignment_text(&m.alignments[i])
            );
            if let Some(capture) = &s.capture {
                line.push_str(&format!("\n   {capture}"));
            }
            line
        })
        .collect();
    header.push(format!(
        "{} row(s) on the axis; times are milliseconds from the first row; ~ marks rows whose order with a neighbour of another source is uncertain",
        m.rows_total
    ));
    let lines: Vec<String> = items
        .iter()
        .map(|i| {
            let row = &i["row"];
            format!(
                "{} {:>+11.1}{} {} {} {}: {}  ({})",
                i["source"].as_str().unwrap_or(""),
                i["at_ms"].as_f64().unwrap_or(0.0),
                if i["uncertain_order"].as_bool() == Some(true) {
                    "~"
                } else {
                    " "
                },
                row[2].as_str().unwrap_or("-"),
                row[3].as_str().unwrap_or("-"),
                row[4].as_str().unwrap_or("<none>"),
                row[7].as_str().unwrap_or(""),
                i["id"].as_str().unwrap_or("")
            )
        })
        .collect();
    let mut footer = Vec::new();
    if let Some(next) = m.next_start {
        footer.push(format!("next page: --start {next}"));
    }
    footer.extend(warnings.iter().map(|w| format!("warning: {w}")));
    Ok(text_page(&header, &lines, &footer, &limits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_offsets() {
        assert_eq!(parse_signed_ns("+3.2s").unwrap(), 3_200_000_000);
        assert_eq!(parse_signed_ns("-500ms").unwrap(), -500_000_000);
        assert_eq!(parse_signed_ns("2m").unwrap(), 120_000_000_000);
        assert!(parse_signed_ns("3").is_err());
        assert!(parse_signed_ns("+xs").is_err());
    }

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
