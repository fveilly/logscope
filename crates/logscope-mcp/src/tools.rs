//! The MCP tools (spec section 10.1): `open_investigation`, `search_events`,
//! `rank_components` and `read_evidence`.
//!
//! Every response is a compact JSON envelope (section 10.2) rendered by
//! `logscope_core::render`: strict byte cap, redaction, omission counts. Search results are
//! compact positional rows (ADR-0011). The investigation budget is debited in the registry
//! with the size actually returned.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use logscope_core::engine::evidence::{MAX_CONTEXT_LINES, evidence};
use logscope_core::engine::overview::{ComponentStat, overview};
use logscope_core::engine::query::{
    Around, AttributeFilter, ComponentFilter, DEFAULT_LIMIT, MatchMode, QuerySpec, SearchTarget,
    SortOrder, TermOperator,
};
use logscope_core::engine::rank::{DEFAULT_TOP_K, DEFAULT_WINDOW_MS, GroupBy, RankSpec, rank};
use logscope_core::engine::search;
use logscope_core::engine::views::{
    PageState, ROW_COLUMNS, compact_row, event_ref, evidence_item, fit_search_page,
    hoist_common_attributes, offset_value, remaining_summary,
};
use logscope_core::render::{
    Limits, POLICY_MAX_TOKENS, Page, Redactions, bounded_warnings, estimate_tokens_for_len,
    json_page_reserving, truncate,
};
use logscope_model::{CancelToken, Error, EventRef, InvestigationId, Result, Severity};
use logscope_process::adb;
use logscope_process::live::{self, LiveOptions, LiveSource};
use logscope_registry::{BudgetLevel, BudgetState, CallMetrics, NewInvestigation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::SCHEMA_VERSION;
use crate::captures::parse_conditions;
use crate::live::{is_running, probe, session_dir, state_name, summarise};
use crate::state::{LoadedSource, ServerState, Session, SourceRequest};

/// A list that also accepts a single item, as models sometimes send one term or one query.
fn one_or_many<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    // Through a Value, so that a bad item keeps its own error message.
    let value = Value::deserialize(deserializer)?;
    let items = match value {
        Value::Array(_) => serde_json::from_value(value),
        one => serde_json::from_value(one).map(|item| vec![item]),
    };
    items.map_err(serde::de::Error::custom)
}

/// Sources opened by one call.
pub const MAX_SOURCES: usize = 8;
/// Event references per `read_evidence` call.
pub const MAX_EVIDENCE_REFS: usize = 20;
/// Smallest per-call target a client may ask for.
const MIN_CALL_TOKENS: u64 = 500;
/// Per-call target once the investigation budget is exceeded.
const REDUCED_TARGET_TOKENS: u64 = 1_000;
/// Bytes kept free under the cap for the budget fields added after the debit.
const BUDGET_RESERVE: usize = 320;
const TOP_COMPONENTS: usize = 8;

// --- Parameters ----------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceParam {
    /// Log file path, relative to the project directory (or absolute inside it).
    pub path: String,
    /// Format: `text`, `logcat` or `jsonl`. Detected when omitted.
    #[serde(default)]
    pub format: Option<String>,
    /// Parser options, e.g. {"group": "none"} (logcat) or {"message_field": "msg"} (jsonl).
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenParams {
    /// Log files to open (at most 8).
    #[serde(default)]
    pub sources: Vec<SourceParam>,
    /// Resume this investigation instead of creating one; `sources` are added to it.
    #[serde(default)]
    pub investigation_id: Option<String>,
    /// What is being investigated (new investigations only).
    #[serde(default)]
    pub goal: Option<String>,
    /// Soft budget of the whole investigation in estimated tokens (default 40000).
    #[serde(default)]
    pub budget_tokens: Option<u64>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Searches to run once the sources are open, as search_events `queries`; their
    /// results come back in `search`.
    #[serde(default, deserialize_with = "one_or_many")]
    pub search: Vec<SearchQuery>,
    /// Path or label of a healthy run among the sources: `compare` then lists what is new
    /// or changed in the other source against it, as inspect view compare, and `search`
    /// items without `source` skip it.
    #[serde(default)]
    pub baseline: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SeverityParam {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl From<SeverityParam> for Severity {
    fn from(s: SeverityParam) -> Self {
        match s {
            SeverityParam::Trace => Severity::Trace,
            SeverityParam::Debug => Severity::Debug,
            SeverityParam::Info => Severity::Info,
            SeverityParam::Warn => Severity::Warn,
            SeverityParam::Error => Severity::Error,
            SeverityParam::Fatal => Severity::Fatal,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetParam {
    #[default]
    MessageOrComponent,
    Message,
    Component,
    Raw,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrderParam {
    #[default]
    Relevance,
    File,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupByParam {
    #[default]
    Component,
    Pid,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RankParams {
    pub investigation_id: String,
    /// Source label (s1, s2...); needed only when the investigation has several sources.
    #[serde(default)]
    pub source: Option<String>,
    /// Symptoms and keywords (literal, case-insensitive), e.g. ["freeze", "no key"].
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
    /// Domain profile ids (see open_investigation `profiles`); they add terms and patterns.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Event ids known to be part of the incident.
    #[serde(default)]
    pub anchors: Vec<String>,
    /// Half-width of the window around anchors, in milliseconds (default 30000).
    #[serde(default)]
    pub window_ms: Option<u64>,
    #[serde(default)]
    pub group_by: Option<GroupByParam>,
    /// Groups returned, 1 to 50 (default 12); 20 % are exploratory candidates.
    #[serde(default)]
    pub top_k: Option<usize>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewParam {
    Overview,
    Components,
    Patterns,
    Session,
    Anomalies,
    Activity,
    Related,
    Compare,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InspectSort {
    /// components: most events first (default).
    Events,
    /// components: most errors, then warnings, first.
    Errors,
    /// patterns: most frequent first (default).
    Frequent,
    /// patterns: rarest first.
    Rare,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectParams {
    pub investigation_id: String,
    /// overview, components, patterns, activity (histogram), anomalies (bursts, rate
    /// changes, silences, new patterns), related (events sharing identifiers with
    /// `anchors`), compare (`source` against `baseline`), source (the code statements that
    /// may have written one anchor event or `message`, or the lines holding `literal`) or
    /// session.
    pub view: ViewParam,
    /// source: a log message to locate in the code, instead of an anchor event.
    #[serde(default)]
    pub message: Option<String>,
    /// source: the tag (component) of `message`.
    #[serde(default)]
    pub tag: Option<String>,
    /// source: the level of `message`.
    #[serde(default)]
    pub level: Option<SeverityParam>,
    /// source: a text searched as is in the code, instead of locating a message.
    #[serde(default)]
    pub literal: Option<String>,
    /// source: directories searched, under the allowed roots (default: the project).
    #[serde(default)]
    pub paths: Vec<String>,
    /// source: commit id or prefix of the binary that wrote the log; roots at another
    /// commit are reported.
    #[serde(default)]
    pub revision: Option<String>,
    /// compare: label of the baseline source (the good run, or the capture before a fix);
    /// `source` is the run to explain.
    #[serde(default)]
    pub baseline: Option<String>,
    /// related: event ids to expand from (1 to 10); source: the one event to locate.
    #[serde(default)]
    pub anchors: Vec<String>,
    /// related: 1 (identifiers of the anchors) or 2 (also those of the related events).
    #[serde(default)]
    pub depth: Option<u8>,
    /// Source label; overview shows every source when omitted.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sort: Option<InspectSort>,
    /// patterns, activity and compare: only these components.
    #[serde(default)]
    pub components: Vec<String>,
    /// activity and anomalies: number of time buckets, 10 to 120 (default 60).
    #[serde(default)]
    pub buckets: Option<u32>,
    /// patterns and compare: minimum severity.
    #[serde(default)]
    pub severity_min: Option<SeverityParam>,
    /// patterns and compare: only events matching one of these terms.
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
    /// Rows per page, 1 to 100 (default 30).
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseParams {
    pub investigation_id: String,
}

/// What this server offers, announced by `open_investigation` (spec section 16, M6).
pub fn capabilities() -> Value {
    let mut tools = vec![
        "open_investigation",
        "inspect",
        "rank_components",
        "search_events",
        "timeline",
        "read_evidence",
        "manage_captures",
        "close_investigation",
    ];
    if logscope_core::config::current().adb.mcp_tool {
        tools.push("adb_live");
    }
    if logscope_core::config::current().live.mcp_tool {
        tools.push("source_live");
    }
    json!({
        "tools": tools,
        "inspect_views": ["overview", "components", "patterns", "activity", "anomalies", "related", "compare", "source", "session"],
    })
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureAction {
    List,
    Status,
    Attach,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapturesParams {
    pub investigation_id: String,
    /// list: recent captures of the project; status: details; attach: add the capture's
    /// streams to the investigation as sources.
    pub action: CaptureAction,
    /// Capture ids (`cap_...`, printed by `logscope run`), for status and attach; at most 10.
    #[serde(default)]
    pub capture_ids: Vec<String>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LiveAction {
    Devices,
    Start,
    Status,
    Mark,
    Stop,
    Snapshot,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdbLiveParams {
    pub investigation_id: String,
    /// devices: attached devices; start: follow a device; status, mark, stop and snapshot:
    /// of `session`. snapshot attaches the frozen segments to the investigation.
    pub action: LiveAction,
    /// Session id (`live_...`, returned by start), for status, mark, stop and snapshot.
    #[serde(default)]
    pub session: Option<String>,
    /// start: device serial (from devices); needed when several devices are attached.
    #[serde(default)]
    pub serial: Option<String>,
    /// mark: label of the step (`tap play`), at most 200 bytes.
    #[serde(default)]
    pub label: Option<String>,
    /// start: stop after this many seconds (default and maximum: the user's
    /// `[adb] max_duration_secs`).
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// start: more conditions recorded with the session (`build=1.3.0`), at most 10.
    #[serde(default)]
    pub conditions: Vec<String>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceLiveAction {
    Sources,
    Start,
    Status,
    Mark,
    Stop,
    Snapshot,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceLiveParams {
    pub investigation_id: String,
    /// sources: the sources the user declared; start: follow one; status, mark, stop and
    /// snapshot: of `session`. snapshot attaches the frozen segments to the investigation.
    pub action: SourceLiveAction,
    /// start: name of a declared source (from sources).
    #[serde(default)]
    pub source: Option<String>,
    /// Session id (`live_...`, returned by start), for status, mark, stop and snapshot.
    #[serde(default)]
    pub session: Option<String>,
    /// mark: label of the step (`tap play`), at most 200 bytes.
    #[serde(default)]
    pub label: Option<String>,
    /// start: stop after this many seconds (default and maximum: the user's
    /// `[live] max_duration_secs`).
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// start: more conditions recorded with the session (`build=1.3.0`), at most 10.
    #[serde(default)]
    pub conditions: Vec<String>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModeParam {
    Raw,
    #[default]
    Compact,
    Summary,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimelineParams {
    pub investigation_id: String,
    /// Source label; by default the anchors' source.
    #[serde(default)]
    pub source: Option<String>,
    /// Event ids (1 to 10, one clock on the time axis); the window spans them. With
    /// `sources`, the first one centres the window (optional).
    #[serde(default)]
    pub anchors: Vec<String>,
    /// Merged timeline of 2 to 8 source labels; the first sets the time axis. Raw rows only;
    /// the others are aligned by `offsets_ms`, `pairs`, live-session host clocks, UTC or
    /// shared identifiers, or reported as unaligned (never interleaved).
    #[serde(default)]
    pub sources: Vec<String>,
    /// Merged timeline: milliseconds added to a source's times (label -> offset).
    #[serde(default)]
    pub offsets_ms: BTreeMap<String, f64>,
    /// Merged timeline: simultaneous events, [event of the first source, event of another].
    #[serde(default)]
    pub pairs: Vec<[String; 2]>,
    /// Merged timeline: align by shared identifiers when nothing else does (default true).
    #[serde(default)]
    pub align_by_ids: Option<bool>,
    /// Merged timeline: per-source filters (label -> filters) overriding the common
    /// `components`, `severity_min` and `terms`.
    #[serde(default)]
    pub source_filters: BTreeMap<String, SourceFilter>,
    /// Window before the earliest anchor, in milliseconds (default 30000).
    #[serde(default)]
    pub before_ms: Option<u64>,
    /// Window after the latest anchor, in milliseconds (default 10000).
    #[serde(default)]
    pub after_ms: Option<u64>,
    /// Record-order window (no timestamps): events before the first anchor, in file order
    /// (default 30). Not with time options.
    #[serde(default)]
    pub before_events: Option<u32>,
    /// Events after the last anchor (default 20).
    #[serde(default)]
    pub after_events: Option<u32>,
    /// compact (default: repetitions grouped with counts, intervals, varying values and error
    /// codes), raw (every event) or summary (severities, profile metrics with first
    /// zero/extremes, transitions, first errors, gaps, frequent templates, components).
    #[serde(default)]
    pub mode: Option<ModeParam>,
    /// Only events matching one of these terms (message or component).
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub exclude_components: Vec<String>,
    #[serde(default)]
    pub severity_min: Option<SeverityParam>,
    /// Profiles whose metrics and transitions the summary extracts (all by default).
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Largest gap between two grouped occurrences, in milliseconds (default 10000).
    #[serde(default)]
    pub max_gap_ms: Option<u64>,
    /// Entries per page, 1 to 100 (default 30).
    #[serde(default)]
    pub limit: Option<u32>,
    /// `next_cursor` or `earlier_cursor` of a previous page, with the same anchors and filters.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceFilter {
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub severity_min: Option<SeverityParam>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    pub investigation_id: String,
    /// Source label (s1, s2...) or `all`; by default every source (one result each).
    #[serde(default)]
    pub source: Option<String>,
    /// Several searches in one call (at most 6 with the sources): each item changes the
    /// filters it gives; results come back in `batch`, one per search and source.
    #[serde(default)]
    pub queries: Vec<SearchQuery>,
    /// Terms; an event matches any of them (all of them with `all_terms`). Case-insensitive.
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
    #[serde(default)]
    pub all_terms: bool,
    /// Terms are regular expressions (Rust syntax).
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    /// What terms match (default message_or_component).
    #[serde(default)]
    pub target: Option<TargetParam>,
    /// relevance (default: severe, rare and first occurrences first) or file order.
    #[serde(default)]
    pub order: Option<OrderParam>,
    /// Only these components (exact names, as listed by open_investigation).
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub exclude_components: Vec<String>,
    #[serde(default)]
    pub severity_min: Option<SeverityParam>,
    #[serde(default)]
    pub pids: Vec<u32>,
    #[serde(default)]
    pub tids: Vec<u32>,
    /// Exact attribute values, e.g. {"route": "/api/orders"}.
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
    /// Event id: restrict to a time window around this event (same clock).
    #[serde(default)]
    pub around: Option<String>,
    /// Window before `around`, in milliseconds.
    #[serde(default)]
    pub before_ms: Option<u64>,
    /// Window after `around`, in milliseconds.
    #[serde(default)]
    pub after_ms: Option<u64>,
    /// Page size, 1 to 100 (default 30).
    #[serde(default)]
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page, with the same filters.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Return full content for events already sent earlier in this investigation.
    #[serde(default)]
    pub include_seen: bool,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

/// One search of a batch: fields left out keep the call's values.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub terms: Vec<String>,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub severity_min: Option<SeverityParam>,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
    #[serde(default)]
    pub target: Option<TargetParam>,
    #[serde(default)]
    pub order: Option<OrderParam>,
    #[serde(default)]
    pub limit: Option<u32>,
}

impl SearchQuery {
    fn over(&self, base: &SearchParams) -> SearchParams {
        let mut p = base.clone();
        let q = self.clone();
        p.source = q.source.or(p.source);
        if !q.terms.is_empty() {
            p.terms = q.terms;
        }
        if !q.components.is_empty() {
            p.components = q.components;
        }
        p.severity_min = q.severity_min.or(p.severity_min);
        if !q.attributes.is_empty() {
            p.attributes = q.attributes;
        }
        p.target = q.target.or(p.target);
        p.order = q.order.or(p.order);
        p.limit = q.limit.or(p.limit);
        p
    }
}

impl SearchParams {
    fn to_spec(&self) -> Result<QuerySpec> {
        if self.around.is_none() && (self.before_ms.is_some() || self.after_ms.is_some()) {
            return Err(Error::InvalidQuery(
                "before_ms/after_ms need `around` (an event id)".into(),
            ));
        }
        Ok(QuerySpec {
            components: ComponentFilter {
                include: self.components.clone(),
                exclude: self.exclude_components.clone(),
            },
            severity_min: self.severity_min.map(Severity::from),
            terms: self.terms.clone(),
            term_operator: if self.all_terms {
                TermOperator::All
            } else {
                TermOperator::Any
            },
            match_mode: if self.regex {
                MatchMode::Regex
            } else {
                MatchMode::Literal
            },
            case_sensitive: self.case_sensitive,
            target: match self.target.unwrap_or_default() {
                TargetParam::MessageOrComponent => SearchTarget::MessageOrComponent,
                TargetParam::Message => SearchTarget::Message,
                TargetParam::Component => SearchTarget::Component,
                TargetParam::Raw => SearchTarget::Raw,
            },
            sort: match self.order.unwrap_or_default() {
                OrderParam::Relevance => SortOrder::Relevance,
                OrderParam::File => SortOrder::File,
            },
            attributes: self
                .attributes
                .iter()
                .map(|(key, value)| AttributeFilter {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect(),
            pids: self.pids.clone(),
            tids: self.tids.clone(),
            around: self.around.as_ref().map(|event| Around {
                event: event.clone(),
                before_ms: self.before_ms.unwrap_or(0),
                after_ms: self.after_ms.unwrap_or(0),
            }),
            limit: self.limit.unwrap_or(DEFAULT_LIMIT),
            cursor: self.cursor.clone(),
            ..QuerySpec::default()
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvidenceParams {
    pub investigation_id: String,
    /// Event ids (from search_events), at most 20. Returned in this order.
    pub events: Vec<String>,
    /// Context lines before and after each event (default 3, max 50).
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Output target in estimated tokens (default 2000, max 4000).
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

// --- Budget and envelope -------------------------------------------------------------------

/// Budget context of one call.
struct Call {
    tool: &'static str,
    investigation: InvestigationId,
    before: BudgetState,
    limits: Limits,
    query_id: String,
    warnings: Vec<String>,
    call_id: String,
    started: Instant,
    follow_up: bool,
}

fn call_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "mcp-{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

impl Call {
    fn begin(
        state: &ServerState,
        tool: &'static str,
        investigation: &InvestigationId,
        max_tokens: Option<u64>,
        started: Instant,
    ) -> Result<Self> {
        let before = state.with_registry(|r| r.budget(investigation))?;
        let mut tokens = max_tokens
            .unwrap_or(logscope_core::config::current().budget.call_target_tokens)
            .max(MIN_CALL_TOKENS);
        let mut warnings = Vec::new();
        if before.level == BudgetLevel::Exceeded {
            // Soft budget: keep answering, with smaller pages (spec section 9.1).
            tokens = tokens.min(REDUCED_TARGET_TOKENS);
            warnings.push(format!(
                "investigation budget exceeded ({} of {} estimated tokens): output reduced; conclude or ask the user for more budget",
                before.used_estimated_tokens, before.soft_limit_estimated_tokens
            ));
        }
        Ok(Self {
            tool,
            investigation: investigation.clone(),
            query_id: format!("q{}", before.debits + 1),
            limits: Limits::resolve(None, Some(tokens)),
            before,
            warnings,
            call_id: call_id(),
            started,
            follow_up: false,
        })
    }

    /// Marks a call that continues a previous one.
    fn paged(mut self, cursor: Option<&str>) -> Self {
        self.follow_up = cursor.is_some();
        self
    }

    fn envelope(&self) -> Map<String, Value> {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(SCHEMA_VERSION));
        e.insert("tool".into(), json!(self.tool));
        e.insert(
            "investigation_id".into(),
            json!(self.investigation.as_str()),
        );
        e.insert("query_id".into(), json!(self.query_id));
        e
    }

    fn page(&self, envelope: Map<String, Value>, items: Vec<Value>) -> Page {
        json_page_reserving(envelope, items, &self.limits, BUDGET_RESERVE)
    }

    /// Debits what is returned and completes the `budget` object. The debit covers the
    /// rendered page plus the reserved room, an upper bound of the final size.
    fn finish(&self, state: &ServerState, page: &Page) -> Result<String> {
        self.finish_cut(state, page, page.omitted)
    }

    /// [`Self::finish`] for a page fitted before rendering: `cut` items of the requested
    /// page were left out to fit the budget.
    fn finish_cut(&self, state: &ServerState, page: &Page, cut: usize) -> Result<String> {
        let charged_bytes = page.text.len() + BUDGET_RESERVE;
        let charged = estimate_tokens_for_len(charged_bytes);
        let metrics = CallMetrics {
            tool: self.tool.to_owned(),
            elapsed_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            follow_up: self.follow_up,
            items: page.included as u64,
            cut: cut as u64,
        };
        let after = state.with_registry(|r| {
            r.debit_call(
                &self.investigation,
                &self.call_id,
                charged,
                charged_bytes as u64,
                &metrics,
            )
        })?;
        let mut envelope: Map<String, Value> = serde_json::from_str(&page.text)
            .map_err(|e| Error::Internal(format!("rendered page is not JSON: {e}")))?;
        if let Some(Value::Object(budget)) = envelope.get_mut("budget") {
            budget.insert("estimated_tokens".into(), json!(charged));
            budget.insert(
                "used_estimated_tokens".into(),
                json!(after.used_estimated_tokens),
            );
            budget.insert(
                "soft_limit_estimated_tokens".into(),
                json!(after.soft_limit_estimated_tokens),
            );
            budget.insert("level".into(), json!(after.level));
        }
        if after.level > self.before.level && after.level != BudgetLevel::Normal {
            let percent =
                after.used_estimated_tokens * 100 / after.soft_limit_estimated_tokens.max(1);
            if let Some(Value::Array(warnings)) = envelope.get_mut("warnings") {
                warnings.push(json!(format!(
                    "investigation budget at {percent}% of its soft limit"
                )));
            }
        }
        serde_json::to_string(&envelope).map_err(|e| Error::Internal(e.to_string()))
    }

    /// Marks the references sent in full as seen, and records in the ledger how many were
    /// new to the investigation and how many were sent again (in full or as `short` rows).
    fn delivered(&self, state: &ServerState, sent: &[String], short: usize) -> Result<()> {
        state.with_registry(|r| {
            let added = r.mark_seen(&self.investigation, sent, &self.query_id)?;
            r.record_refs(
                &self.investigation,
                &self.call_id,
                added as u64,
                (sent.len() - added + short) as u64,
            )
        })
    }
}

/// A row already sent, shown as `[offset, "=<query>"]`.
fn is_short_ref(item: &Value) -> bool {
    item.as_array()
        .is_some_and(|r| r.len() == 2 && r[1].as_str().is_some_and(|s| s.starts_with('=')))
}

/// JSON body of a failed call. Messages never contain raw log lines; they are redacted and
/// stripped of local root paths anyway.
pub fn error_body(state: Option<&ServerState>, tool: &str, error: &Error) -> String {
    let message = error.to_string();
    let message = match state {
        Some(s) => s.config.scrub(&message),
        None => message,
    };
    let (message, _) = logscope_core::render::redact(&message);
    json!({
        "schema_version": SCHEMA_VERSION,
        "tool": tool,
        "error": {"code": error.code(), "message": truncate(&message, 600).0},
    })
    .to_string()
}

// --- open_investigation --------------------------------------------------------------------

fn component(c: &ComponentStat, redactions: &mut Redactions) -> Value {
    json!({"name": redactions.clean(&c.name), "events": c.events, "warn": c.warn, "error": c.error, "fatal": c.fatal})
}

/// Compact description of a source: format, coverage, severities, notable components and
/// the profiles whose component patterns match some of its components.
fn source_summary(
    state: &ServerState,
    source: &LoadedSource,
    redactions: &mut Redactions,
) -> Value {
    let opened = &source.opened;
    let report = &opened.meta.ingest_report;
    let ov = overview(&opened.index, usize::MAX);
    let profiles = state
        .profiles
        .matching(ov.top_components.iter().map(|c| c.name.as_str()));
    let top: Vec<Value> = ov
        .top_components
        .iter()
        .take(TOP_COMPONENTS)
        .map(|c| component(c, redactions))
        .collect();
    let mut noisy: Vec<&ComponentStat> = ov
        .top_components
        .iter()
        .filter(|c| c.warn + c.error + c.fatal > 0)
        .collect();
    noisy.sort_by(|a, b| {
        (b.fatal + b.error)
            .cmp(&(a.fatal + a.error))
            .then(b.warn.cmp(&a.warn))
            .then(a.name.cmp(&b.name))
    });
    let noisy: Vec<Value> = noisy
        .into_iter()
        .take(TOP_COMPONENTS)
        .map(|c| component(c, redactions))
        .collect();
    let attribute_keys: Vec<Value> = ov
        .attribute_keys
        .iter()
        .take(TOP_COMPONENTS)
        .map(|(k, n)| json!([redactions.clean(k), n]))
        .collect();
    // The first and last events of each clock as references `[offset, line, time]`, so a
    // capture that starts after the reported incident can be cited.
    let time: Vec<Value> = ov
        .time_coverage
        .iter()
        .map(|t| {
            json!({
                "kind": t.kind,
                "clock": t.clock,
                "events": t.events,
                "first": t.first,
                "last": t.last,
                "first_event": event_ref(opened, t.rows.0),
                "last_event": event_ref(opened, t.rows.1),
                "rollovers": t.rollovers,
            })
        })
        .collect();
    let cache = match &opened.cache.lookup {
        Some(logscope_core::store::persist::CacheLookup::Hit) => "cached",
        _ => "built",
    };
    json!({
        "source": source.label,
        "file": redactions.clean(&source.display),
        "snapshot": opened.snapshot.id.short(),
        "bytes": opened.snapshot.len,
        "format": opened.meta.backend_id,
        "selection": report.get("selection_mode"),
        "events": opened.index.len(),
        "time": time,
        "events_without_time": ov.events_without_time,
        "severity": ov.severity,
        "quality": report.get("quality"),
        "components": ov.components_total,
        "top_components": top,
        "most_warnings_errors": noisy,
        "attribute_keys": attribute_keys,
        "profiles": profiles,
        "index": cache,
    })
}

/// Opens, then compares with `baseline` (output target 1200 estimated tokens) and runs
/// the `search` queries (2000, or 1500 next to a comparison) in the same call, on top of
/// the open's own target, within the policy cap.
pub fn open_investigation(
    state: &ServerState,
    mut params: OpenParams,
    cancel: &CancelToken,
) -> Result<String> {
    let mut queries = std::mem::take(&mut params.search);
    let baseline = params.baseline.take();
    let text = open_one(state, params, cancel)?;
    if queries.is_empty() && baseline.is_none() {
        return Ok(text);
    }
    let mut opened: Map<String, Value> = serde_json::from_str(&text)
        .map_err(|e| Error::Internal(format!("open result is not JSON: {e}")))?;
    let id = opened["investigation_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let compared = baseline.is_some();
    if let Some(baseline) = baseline {
        let labels = opened_labels(&opened);
        let compared = baseline_and_target(&labels, &baseline)
            .and_then(|(base, target)| {
                // A search that names no source looks at the runs to explain, not the
                // healthy one: the comparison already covers it.
                let others: Vec<&str> = labels
                    .iter()
                    .map(|(label, _)| label.as_str())
                    .filter(|label| *label != base)
                    .collect();
                queries = std::mem::take(&mut queries)
                    .into_iter()
                    .flat_map(|q| match q.source {
                        Some(_) => vec![q],
                        None => others
                            .iter()
                            .map(|label| SearchQuery {
                                source: Some((*label).to_owned()),
                                ..q.clone()
                            })
                            .collect(),
                    })
                    .collect();
                open_compare(state, &id, base, target, cancel)
            })
            .unwrap_or_else(|e| error_body(Some(state), "inspect", &e));
        opened.insert(
            "compare".into(),
            serde_json::from_str(&compared)
                .map_err(|e| Error::Internal(format!("compare result is not JSON: {e}")))?,
        );
    }
    if queries.is_empty() {
        return serde_json::to_string(&opened).map_err(|e| Error::Internal(e.to_string()));
    }
    let search = SearchParams {
        investigation_id: id,
        queries,
        max_tokens: Some(if compared { 1_500 } else { 2_000 }),
        ..SearchParams::default()
    };
    let found = search_events(state, search, cancel)
        .unwrap_or_else(|e| error_body(Some(state), "search_events", &e));
    opened.insert(
        "search".into(),
        serde_json::from_str(&found)
            .map_err(|e| Error::Internal(format!("search result is not JSON: {e}")))?,
    );
    serde_json::to_string(&opened).map_err(|e| Error::Internal(e.to_string()))
}

/// The (label, file) of each source listed in an open result.
fn opened_labels(opened: &Map<String, Value>) -> Vec<(String, String)> {
    opened
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some((
                s["source"].as_str()?.to_owned(),
                s["file"].as_str().unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

/// The label of `baseline` (a label or a path) and of the first other source.
fn baseline_and_target<'a>(
    labels: &'a [(String, String)],
    baseline: &str,
) -> Result<(&'a str, &'a str)> {
    let base = labels
        .iter()
        .find(|(label, file)| label == baseline || file == baseline)
        .map(|(label, _)| label.as_str())
        .ok_or_else(|| {
            Error::InvalidQuery(format!(
                "baseline `{baseline}` is not one of the opened sources"
            ))
        })?;
    let target = labels
        .iter()
        .map(|(label, _)| label.as_str())
        .find(|label| *label != base)
        .ok_or_else(|| Error::InvalidQuery("baseline needs another source to compare".into()))?;
    Ok((base, target))
}

/// The compare view of `target` against `base`.
fn open_compare(
    state: &ServerState,
    id: &str,
    base: &str,
    target: &str,
    cancel: &CancelToken,
) -> Result<String> {
    let params = InspectParams {
        investigation_id: id.to_owned(),
        view: ViewParam::Compare,
        message: None,
        tag: None,
        level: None,
        literal: None,
        paths: Vec::new(),
        revision: None,
        baseline: Some(base.to_owned()),
        anchors: Vec::new(),
        depth: None,
        source: Some(target.to_owned()),
        sort: None,
        components: Vec::new(),
        buckets: None,
        severity_min: None,
        terms: Vec::new(),
        limit: None,
        cursor: None,
        max_tokens: Some(1_200),
    };
    inspect(state, params, cancel)
}

fn open_one(state: &ServerState, params: OpenParams, cancel: &CancelToken) -> Result<String> {
    let started = Instant::now();
    if params.sources.len() > MAX_SOURCES {
        return Err(Error::InvalidQuery(format!(
            "at most {MAX_SOURCES} sources per call"
        )));
    }
    let (existing, mut warnings) = match &params.investigation_id {
        Some(id) => {
            let (session, warnings) = state.session(id, cancel)?;
            // Resuming reopens a closed investigation.
            state.with_registry(|r| r.set_investigation_status(&session.id, "open"))?;
            (Some(session), warnings)
        }
        None => (None, Vec::new()),
    };
    if existing.is_some() && (params.goal.is_some() || params.budget_tokens.is_some()) {
        warnings.push("goal and budget_tokens only apply to new investigations".into());
    }

    // Open every new source before recording anything: a bad path leaves no trace.
    let mut known: Vec<_> = existing
        .iter()
        .flat_map(|s| s.sources.iter().map(|src| src.opened.snapshot.id))
        .collect();
    let mut opened = Vec::new();
    for param in &params.sources {
        let path = state.config.resolve(&param.path)?;
        let request = SourceRequest {
            format: param.format.clone(),
            options: param.options.clone(),
        };
        let source = state.open_source(&path, &request, String::new(), cancel)?;
        let id = source.opened.snapshot.id;
        if known.contains(&id) {
            warnings.push(format!(
                "`{}` has the same content as a source already open; ignored",
                param.path
            ));
            continue;
        }
        known.push(id);
        opened.push((source, request));
    }

    let investigation = match &existing {
        Some(session) => session.id.clone(),
        None => {
            let configured = &logscope_core::config::current().budget;
            let budget = params
                .budget_tokens
                .unwrap_or(configured.investigation_soft_tokens)
                .clamp(1_000, 10_000_000);
            // The hard cap comes from the local configuration only: a client cannot set or
            // raise it (ADR-0004).
            let hard = configured.investigation_hard_tokens;
            let goal = params.goal.as_deref().map(|g| truncate(g, 500).0);
            state
                .with_registry(|r| {
                    r.create_investigation(NewInvestigation {
                        project_root: state.config.project_key(),
                        goal,
                        soft_budget_tokens: budget,
                        hard_budget_tokens: hard,
                    })
                })?
                .id
        }
    };
    for (source, request) in &opened {
        state.attach(&investigation, source, request)?;
    }
    // Labels follow the registry's attachment order, as when the session is reloaded.
    let order = state.with_registry(|r| r.investigation_snapshots(&investigation))?;
    let label_of = |id: logscope_model::SnapshotId| {
        order
            .iter()
            .position(|s| *s == id)
            .map_or_else(|| "s?".to_owned(), |p| format!("s{}", p + 1))
    };
    let mut sources: Vec<Arc<LoadedSource>> = existing
        .as_ref()
        .map(|s| s.sources.clone())
        .unwrap_or_default();
    for (mut source, _) in opened {
        source.label = label_of(source.opened.snapshot.id);
        sources.push(Arc::new(source));
    }
    for source in &sources {
        if let Some(w) = source
            .opened
            .meta
            .ingest_report
            .get("warning")
            .and_then(Value::as_str)
        {
            warnings.push(format!("{}: {w}", source.label));
        }
    }
    let session = Arc::new(Session {
        id: investigation.clone(),
        attached: order.len(),
        sources,
    });
    state.store_session(session.clone());

    let call = Call::begin(
        state,
        "open_investigation",
        &investigation,
        params.max_tokens,
        started,
    )?;
    warnings.extend(call.warnings.iter().cloned());
    warnings.extend(state.profiles.warnings.iter().cloned());
    let mut redactions = Redactions::default();
    let items: Vec<Value> = session
        .sources
        .iter()
        .map(|s| source_summary(state, s, &mut redactions))
        .collect();
    let mut e = call.envelope();
    e.insert("capabilities".into(), capabilities());
    e.insert("resumed".into(), json!(existing.is_some()));
    e.insert(
        "sources_unavailable".into(),
        json!(session.attached - session.sources.len()),
    );
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    call.finish(state, &page)
}

// --- search_events -------------------------------------------------------------------------

/// Event id with a source label in place of the snapshot prefix (`s1:1048576`), as models
/// write it after reading `ref.source`, rewritten to that source's snapshot prefix. Labels
/// are not hexadecimal, so they cannot be mistaken for a prefix. A bare offset
/// (`1048576`) designates an event of the only source.
fn with_snapshot_prefix(session: &Session, id: &str) -> String {
    if let Some((label, rest)) = id.split_once(':')
        && let Some(s) = session.sources.iter().find(|s| s.label == label)
    {
        return format!("{}:{rest}", s.opened.snapshot.id);
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let offset = id.split('.').next().unwrap_or_default();
    if let [only] = session.sources.as_slice() {
        if digits(offset) {
            return format!("{}:{id}", only.opened.snapshot.id);
        }
        // `offset:line`, read from a row: too short to be a snapshot prefix.
        if let Some((offset, line)) = id.split_once(':')
            && offset.len() < logscope_model::ids::SNAPSHOT_PREFIX_LEN
            && digits(offset)
            && digits(line)
        {
            return format!("{}:{offset}", only.opened.snapshot.id);
        }
    }
    id.to_owned()
}

fn pick_source(
    session: &Session,
    source: Option<&str>,
    anchor: Option<&str>,
) -> Result<Arc<LoadedSource>> {
    let labels = || {
        session
            .sources
            .iter()
            .map(|s| s.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if session.sources.is_empty() {
        return Err(Error::InvalidQuery(
            "the investigation has no available source; add one with open_investigation".into(),
        ));
    }
    if let Some(wanted) = source {
        return session
            .sources
            .iter()
            .find(|s| {
                s.label == wanted
                    || (wanted.len() >= 4 && s.opened.snapshot.id.matches_prefix(wanted))
            })
            .cloned()
            .ok_or_else(|| {
                Error::InvalidQuery(format!(
                    "unknown source `{wanted}` (available: {})",
                    labels()
                ))
            });
    }
    if let Some(anchor) = anchor {
        let reference: EventRef = with_snapshot_prefix(session, anchor).parse()?;
        return session
            .sources
            .iter()
            .find(|s| {
                s.opened
                    .index
                    .snapshot
                    .matches_prefix(&reference.snapshot_prefix)
            })
            .cloned()
            .ok_or_else(|| {
                Error::EventNotFound(format!(
                    "{anchor} does not belong to an available source of this investigation"
                ))
            });
    }
    match session.sources.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(Error::InvalidQuery(format!(
            "several sources: give `source` ({})",
            labels()
        ))),
    }
}

/// Searches in one call (spec section 10.1): `queries` and `source: "all"` expand into
/// one search per query and source.
const MAX_BATCH: usize = 6;

/// One search per query and source, each with an equal share of the call's output target
/// (at least `MIN_CALL_TOKENS`, so that `MAX_BATCH` shares stay within the policy cap). A
/// failing search returns its error in its place and does not fail the others.
pub fn search_events(
    state: &ServerState,
    params: SearchParams,
    cancel: &CancelToken,
) -> Result<String> {
    if params.cursor.is_some() {
        if !params.queries.is_empty() {
            return Err(Error::InvalidQuery(
                "a cursor continues one search: give it without `queries`, with its `source`"
                    .into(),
            ));
        }
        return search_one(state, params, cancel);
    }
    let (session, _) = state.session(&params.investigation_id, cancel)?;
    let labels: Vec<String> = session.sources.iter().map(|s| s.label.clone()).collect();
    let mut base = params;
    let queries = std::mem::take(&mut base.queries);
    let searches = if queries.is_empty() {
        vec![base.clone()]
    } else {
        queries.iter().map(|q| q.over(&base)).collect()
    };
    let mut plan = Vec::new();
    for search in searches {
        let every = search.source.as_deref() == Some("all")
            || (search.source.is_none() && search.around.is_none() && labels.len() > 1);
        if every {
            for label in &labels {
                let mut one = search.clone();
                one.source = Some(label.clone());
                plan.push(one);
            }
        } else {
            plan.push(search);
        }
    }
    if plan.len() == 1 {
        return search_one(state, plan.remove(0), cancel);
    }
    if plan.len() > MAX_BATCH {
        return Err(Error::InvalidQuery(format!(
            "{} searches (queries x sources) in one call; at most {MAX_BATCH}",
            plan.len()
        )));
    }
    let total = base
        .max_tokens
        .unwrap_or(POLICY_MAX_TOKENS)
        .min(POLICY_MAX_TOKENS);
    let share = (total / plan.len() as u64).max(MIN_CALL_TOKENS);
    let mut batch = Vec::with_capacity(plan.len());
    for mut search in plan {
        cancel.check()?;
        search.max_tokens = Some(share);
        let text = search_one(state, search, cancel)
            .unwrap_or_else(|e| error_body(Some(state), "search_events", &e));
        batch.push(
            serde_json::from_str::<Value>(&text)
                .map_err(|e| Error::Internal(format!("search result is not JSON: {e}")))?,
        );
    }
    // What every item would repeat is given once: the envelope, the budget ledger after
    // the last search, and the row columns when they are the same everywhere.
    let mut budget = Value::Null;
    let mut columns: Option<Value> = None;
    let mut same_columns = true;
    for item in &mut batch {
        let Some(item) = item.as_object_mut() else {
            continue;
        };
        for key in ["schema_version", "tool", "investigation_id"] {
            item.remove(key);
        }
        if let Some(b) = item.remove("budget") {
            budget = b;
        }
        if let Some(c) = item.get("columns") {
            same_columns &= columns.get_or_insert_with(|| c.clone()) == c;
        }
    }
    let mut out = json!({
        "schema_version": SCHEMA_VERSION,
        "tool": "search_events",
        "investigation_id": session.id.as_str(),
        "budget": budget,
    });
    if let (true, Some(columns)) = (same_columns, columns) {
        for item in batch.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("columns");
        }
        out["columns"] = columns;
    }
    out["batch"] = Value::Array(batch);
    serde_json::to_string(&out).map_err(|e| Error::Internal(e.to_string()))
}

fn search_one(state: &ServerState, params: SearchParams, cancel: &CancelToken) -> Result<String> {
    let started = Instant::now();
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let mut params = params;
    params.around = params.around.map(|a| with_snapshot_prefix(&session, &a));
    let spec = params.to_spec()?;
    let source = pick_source(&session, params.source.as_deref(), params.around.as_deref())?;
    let call = Call::begin(
        state,
        "search_events",
        &session.id,
        params.max_tokens,
        started,
    )?
    .paged(spec.cursor.as_deref());
    warnings.extend(call.warnings.iter().cloned());
    let opened = &source.opened;
    let outcome = search(&opened.snapshot, &opened.index, &spec, cancel)?;
    warnings.extend(outcome.warnings.iter().cloned());
    // Nothing matched: how many events match with each restrictive filter dropped, so that
    // the next query need not guess which one excluded everything.
    let mut without = Map::new();
    if outcome.matched == 0 && spec.cursor.is_none() {
        let mut relaxed: Vec<(&str, QuerySpec)> = Vec::new();
        let base = QuerySpec {
            limit: 1,
            ..spec.clone()
        };
        if base.around.is_some() {
            relaxed.push((
                "around",
                QuerySpec {
                    around: None,
                    ..base.clone()
                },
            ));
        }
        if !base.components.include.is_empty() || !base.components.exclude.is_empty() {
            relaxed.push((
                "components",
                QuerySpec {
                    components: ComponentFilter::default(),
                    ..base.clone()
                },
            ));
        }
        if base.severity_min.is_some() {
            relaxed.push((
                "severity_min",
                QuerySpec {
                    severity_min: None,
                    ..base.clone()
                },
            ));
        }
        if base.terms.len() > 1 && base.term_operator == TermOperator::All {
            relaxed.push((
                "all_terms",
                QuerySpec {
                    term_operator: TermOperator::Any,
                    ..base.clone()
                },
            ));
        }
        if !base.terms.is_empty() {
            relaxed.push((
                "terms",
                QuerySpec {
                    terms: Vec::new(),
                    ..base.clone()
                },
            ));
        }
        for (name, s) in relaxed {
            let o = search(&opened.snapshot, &opened.index, &s, cancel)?;
            without.insert(name.into(), json!(o.matched));
        }
    }

    let mut redactions = Redactions::default();
    let mut items = Vec::with_capacity(outcome.rows.len());
    let mut fresh = Vec::with_capacity(outcome.rows.len());
    for row in &outcome.rows {
        let event_id = opened.index.event(*row).id();
        let id = event_id.to_string();
        let seen = if params.include_seen {
            None
        } else {
            state.with_registry(|r| r.seen_in(&session.id, &id))?
        };
        match seen {
            // Already sent: a short row instead of the content (spec section 9.3).
            Some(query) => {
                items.push(json!([offset_value(&event_id), format!("={query}")]));
                fresh.push(None);
            }
            None => {
                items.push(compact_row(&state.formats, opened, *row, &mut redactions)?);
                fresh.push(Some(id));
            }
        }
    }

    let render = |mut items: Vec<Value>, page_state: &PageState| -> Page {
        let remaining = remaining_summary(&opened.index, &outcome, items.len(), &mut redactions);
        let common = hoist_common_attributes(&mut items);
        let already_seen = items
            .iter()
            .filter(|i| i.as_array().is_some_and(|r| r.len() == 2))
            .count();
        let mut all_warnings = warnings.clone();
        all_warnings.extend(page_state.warning.clone());
        let mut e = call.envelope();
        e.insert("source".into(), json!(source.label));
        e.insert("snapshot".into(), json!(opened.snapshot.id.short()));
        e.insert("columns".into(), json!(ROW_COLUMNS));
        if let Some(common) = common {
            // Attributes every row of the page has, with the same value.
            e.insert("common".into(), json!({"attributes": common}));
        }
        e.insert(
            "order".into(),
            json!(if spec.sort == SortOrder::Relevance {
                "relevance"
            } else {
                "file"
            }),
        );
        e.insert(
            "stats".into(),
            json!({"matched": outcome.matched, "candidates": outcome.candidates, "already_seen": already_seen}),
        );
        if !without.is_empty() {
            // Matches with that one filter dropped (only when nothing matched).
            e.insert("matched_without".into(), json!(without));
        }
        e.insert("next_cursor".into(), json!(page_state.next_cursor));
        if let Some(remaining) = remaining {
            e.insert("remaining".into(), remaining);
        }
        e.insert("complete".into(), json!(page_state.complete));
        e.insert(
            "warnings".into(),
            json!(bounded_warnings(&all_warnings, &mut redactions)),
        );
        e.insert("redactions".into(), json!(redactions.0));
        call.page(e, items)
    };
    let short_rows: Vec<bool> = items.iter().map(is_short_ref).collect();
    let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
    let (page, _) = fit_search_page(&outcome, spec.cursor.as_deref(), items, cap, render);
    let cut = short_rows.len().saturating_sub(page.included);
    let text = call.finish_cut(state, &page, cut)?;
    let short = short_rows
        .iter()
        .take(page.included)
        .filter(|s| **s)
        .count();
    let sent: Vec<String> = fresh.into_iter().take(page.included).flatten().collect();
    call.delivered(state, &sent, short)?;
    Ok(text)
}

// --- rank_components -----------------------------------------------------------------------

pub fn rank_components(
    state: &ServerState,
    params: RankParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let mut params = params;
    params.anchors = params
        .anchors
        .iter()
        .map(|a| with_snapshot_prefix(&session, a))
        .collect();
    let source = pick_source(
        &session,
        params.source.as_deref(),
        params.anchors.first().map(String::as_str),
    )?;
    let call = Call::begin(
        state,
        "rank_components",
        &session.id,
        params.max_tokens,
        started,
    )?;
    warnings.extend(call.warnings.iter().cloned());
    let spec = RankSpec {
        terms: params.terms.clone(),
        profiles: params.profiles.clone(),
        anchors: params.anchors.clone(),
        window_ms: params.window_ms.unwrap_or(DEFAULT_WINDOW_MS),
        group_by: match params.group_by.unwrap_or_default() {
            GroupByParam::Component => GroupBy::Component,
            GroupByParam::Pid => GroupBy::Pid,
        },
        top_k: params.top_k.unwrap_or(DEFAULT_TOP_K),
        include_unknown: true,
    };
    let opened = &source.opened;
    let outcome = rank(
        &opened.snapshot,
        &opened.index,
        &state.profiles,
        &spec,
        cancel,
    )?;
    warnings.extend(outcome.warnings.iter().cloned());
    let mut redactions = Redactions::default();
    let items: Vec<Value> = outcome
        .groups
        .iter()
        .map(|g| {
            let mut item = Map::new();
            item.insert("key".into(), json!(redactions.clean(&g.key)));
            item.insert("score".into(), json!(g.score));
            item.insert("features".into(), json!(g.features));
            item.insert("matched".into(), json!(g.matched_events));
            item.insert("events".into(), json!(g.total_events));
            item.insert("wef".into(), json!([g.warn, g.error, g.fatal]));
            if !g.profiles.is_empty() {
                item.insert("profiles".into(), json!(g.profiles));
            }
            if !g.components.is_empty() {
                let names: Vec<String> = g.components.iter().map(|c| redactions.clean(c)).collect();
                item.insert("components".into(), json!(names));
            }
            let refs: Vec<String> = g
                .refs
                .iter()
                .map(|r| opened.index.event(*r).id().to_string())
                .collect();
            item.insert("refs".into(), json!(refs));
            let reasons: Vec<String> = g
                .reasons
                .iter()
                .map(|r| truncate(&redactions.clean(r), 200).0)
                .collect();
            item.insert("reasons".into(), json!(reasons));
            if g.exploratory {
                item.insert("exploratory".into(), json!(true));
            }
            Value::Object(item)
        })
        .collect();
    let mut e = call.envelope();
    e.insert("source".into(), json!(source.label));
    e.insert(
        "stats".into(),
        json!({
            "groups_total": outcome.groups_total,
            "complete": true,
            "profiles_used": outcome.profiles_used,
            "terms_used": outcome.terms_used,
        }),
    );
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    call.finish(state, &page)
}

// --- timeline ------------------------------------------------------------------------------

/// `timeline` with `sources`: one raw timeline of several sources whose clocks are aligned
/// with a stated justification (M9, ADR-0026).
fn merged_timeline(
    state: &ServerState,
    params: TimelineParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    use logscope_core::engine::merge::{MergeSource, MergeSpec, merge};
    use logscope_core::engine::timeline::{DEFAULT_AFTER_MS, DEFAULT_BEFORE_MS};
    use logscope_core::engine::views::fit_page;
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let mut params = params;
    params.anchors = params
        .anchors
        .iter()
        .map(|a| with_snapshot_prefix(&session, a))
        .collect();
    let chosen = params
        .sources
        .iter()
        .map(|label| pick_source(&session, Some(label), None))
        .collect::<Result<Vec<_>>>()?;
    let call = Call::begin(state, "timeline", &session.id, params.max_tokens, started)?
        .paged(params.cursor.as_deref());
    warnings.extend(call.warnings.iter().cloned());
    let find = |id: &str| -> Result<(usize, usize)> {
        let reference: EventRef = with_snapshot_prefix(&session, id).parse()?;
        chosen
            .iter()
            .enumerate()
            .find(|(_, s)| {
                s.opened
                    .snapshot
                    .id
                    .matches_prefix(&reference.snapshot_prefix)
            })
            .ok_or_else(|| Error::InvalidQuery(format!("event {id} belongs to none of `sources`")))
            .and_then(|(i, s)| Ok((i, s.opened.index.resolve(&reference)?)))
    };
    let mut offsets: Vec<Option<i128>> = vec![None; chosen.len()];
    for (label, ms) in &params.offsets_ms {
        let i = chosen
            .iter()
            .position(|s| &s.label == label)
            .filter(|i| *i > 0)
            .ok_or_else(|| {
                Error::InvalidQuery(format!(
                    "offsets_ms: `{label}` is not one of `sources` after the first"
                ))
            })?;
        if !ms.is_finite() || ms.abs() > 1e10 {
            return Err(Error::InvalidQuery("offsets_ms: invalid offset".into()));
        }
        offsets[i] = Some((ms * 1e6).round() as i128);
    }
    let mut pairs: Vec<Vec<(usize, usize)>> = vec![Vec::new(); chosen.len()];
    for [a, b] in &params.pairs {
        let (a, b) = (find(a)?, find(b)?);
        let (first, other) = match (a.0, b.0) {
            (0, j) if j > 0 => (a.1, b),
            (j, 0) if j > 0 => (b.1, a),
            _ => {
                return Err(Error::InvalidQuery(
                    "pairs: each pair links an event of the first source to an event of another"
                        .into(),
                ));
            }
        };
        pairs[other.0].push((first, other.1));
    }
    let around = params.anchors.first().map(|a| find(a)).transpose()?;
    let key = {
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(
            &(
                &params.sources,
                &params.anchors,
                &params.terms,
                &params.components,
                &params.exclude_components,
                &params.pairs,
            ),
            &mut hasher,
        );
        std::hash::Hash::hash(&format!("{:?}", params.source_filters), &mut hasher);
        std::hash::Hash::hash(
            &format!(
                "{:?}{:?}{:?}{:?}{:?}{}",
                params.offsets_ms,
                params.severity_min,
                params.before_ms,
                params.after_ms,
                params.align_by_ids,
                params.regex
            ),
            &mut hasher,
        );
        format!(
            "m{:x}",
            std::hash::Hasher::finish(&hasher) & 0xffff_ffff_ffff
        )
    };
    let start = list_start(params.cursor.as_deref(), &key)?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, 100) as usize;
    let spec = MergeSpec {
        query: QuerySpec {
            components: ComponentFilter {
                include: params.components.clone(),
                exclude: params.exclude_components.clone(),
            },
            severity_min: params.severity_min.map(Severity::from),
            terms: params.terms.clone(),
            match_mode: if params.regex {
                MatchMode::Regex
            } else {
                MatchMode::Literal
            },
            ..QuerySpec::default()
        },
        use_ids: params.align_by_ids.unwrap_or(true),
        around,
        before_ms: params.before_ms.unwrap_or(DEFAULT_BEFORE_MS),
        after_ms: params.after_ms.unwrap_or(DEFAULT_AFTER_MS),
        limit,
        start,
    };
    let mut queries: Vec<Option<QuerySpec>> = vec![None; chosen.len()];
    for (label, f) in &params.source_filters {
        let i = chosen
            .iter()
            .position(|s| &s.label == label)
            .ok_or_else(|| {
                Error::InvalidQuery(format!("source_filters: `{label}` is not one of `sources`"))
            })?;
        let mut q = spec.query.clone();
        if !f.components.is_empty() {
            q.components.include = f.components.clone();
        }
        if let Some(s) = f.severity_min {
            q.severity_min = Some(Severity::from(s));
        }
        if !f.terms.is_empty() {
            q.terms = f.terms.clone();
        }
        queries[i] = Some(q);
    }
    let sources: Vec<MergeSource<'_>> = chosen
        .iter()
        .enumerate()
        .map(|(i, s)| MergeSource {
            opened: &s.opened,
            offset_ns: offsets[i],
            pairs: pairs[i].clone(),
            query: queries[i].clone(),
            host_clock: crate::live::host_clock(&s.opened.snapshot.path),
        })
        .collect();
    let m = merge(&sources, &spec, cancel)?;
    warnings.extend(m.warnings.iter().cloned());
    let mut redactions = Redactions::default();
    let items = m
        .rows
        .iter()
        .map(|r| {
            let opened = &chosen[r.source].opened;
            Ok(json!({
                "source": chosen[r.source].label,
                "at_ms": (r.at_ms * 10.0).round() / 10.0,
                "uncertain_order": r.uncertain_order,
                "id": opened.index.event(r.row).id().to_string(),
                "row": compact_row(&state.formats, opened, r.row, &mut redactions)?,
            }))
        })
        .collect::<Result<Vec<Value>>>()?;
    let positions: Vec<usize> = (start..start + items.len()).collect();
    let next = m
        .next_start
        .map(|n| format!("k1.{key}.{}", n.saturating_sub(1)));
    let source_items: Vec<Value> = chosen
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "source": s.label,
                "snapshot": s.opened.snapshot.id.short(),
                "clock": m.clocks[i],
                "alignment": m.alignments[i],
                "rows_in_window": m.rows_per_source[i],
            })
        })
        .collect();
    let render = |items: Vec<Value>, page_state: &PageState| -> Page {
        let mut e = call.envelope();
        e.insert("mode".into(), json!("merged"));
        e.insert("sources".into(), json!(source_items));
        e.insert("row_columns".into(), json!(ROW_COLUMNS));
        e.insert("rows_total".into(), json!(m.rows_total));
        e.insert(
            "note".into(),
            json!("at_ms is on the first source's axis; uncertain_order: a row of another source is closer than the alignment uncertainty"),
        );
        e.insert("next_cursor".into(), json!(page_state.next_cursor));
        e.insert("complete".into(), json!(page_state.complete));
        let mut all = warnings.clone();
        all.extend(page_state.warning.clone());
        e.insert(
            "warnings".into(),
            json!(bounded_warnings(&all, &mut redactions)),
        );
        e.insert("redactions".into(), json!(redactions.0));
        call.page(e, items)
    };
    let ids: Vec<String> = items
        .iter()
        .filter_map(|i| i["id"].as_str().map(str::to_owned))
        .collect();
    let offered = items.len();
    let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
    let (page, _) = fit_page(
        next,
        &positions,
        |p| format!("k1.{key}.{p}"),
        params.cursor.as_deref(),
        items,
        cap,
        render,
    );
    let text = call.finish_cut(state, &page, offered.saturating_sub(page.included))?;
    let sent: Vec<String> = ids.into_iter().take(page.included).collect();
    call.delivered(state, &sent, 0)?;
    Ok(text)
}

pub fn timeline_events(
    state: &ServerState,
    params: TimelineParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    use logscope_core::engine::timeline::{
        DEFAULT_AFTER_EVENTS, DEFAULT_AFTER_MS, DEFAULT_BEFORE_EVENTS, DEFAULT_BEFORE_MS,
        DEFAULT_MAX_GAP_MS, TimelineAxis, TimelineMode, TimelineSpec, timeline,
    };
    use logscope_core::engine::views::{
        Earlier, event_ref, fit_timeline_page, summary_items, timeline_row,
    };
    let records = params.before_events.is_some() || params.after_events.is_some();
    if records
        && (params.before_ms.is_some()
            || params.after_ms.is_some()
            || params.max_gap_ms.is_some()
            || !params.sources.is_empty())
    {
        return Err(Error::InvalidQuery(
            "before_events/after_events (record order) exclude before_ms, after_ms, max_gap_ms \
             and sources (time)"
                .into(),
        ));
    }
    if !params.sources.is_empty() {
        return merged_timeline(state, params, cancel);
    }
    if params.cursor.is_some() && params.anchors.is_empty() {
        return Err(Error::InvalidQuery(
            "a cursor continues the call that returned it: repeat its anchors, source and              filters"
                .into(),
        ));
    }
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let mut params = params;
    params.anchors = params
        .anchors
        .iter()
        .map(|a| with_snapshot_prefix(&session, a))
        .collect();
    let source = pick_source(
        &session,
        params.source.as_deref(),
        params.anchors.first().map(String::as_str),
    )?;
    let call = Call::begin(state, "timeline", &session.id, params.max_tokens, started)?
        .paged(params.cursor.as_deref());
    warnings.extend(call.warnings.iter().cloned());
    let mode = match params.mode.unwrap_or_default() {
        ModeParam::Raw => TimelineMode::Raw,
        ModeParam::Compact => TimelineMode::Compact,
        ModeParam::Summary => TimelineMode::Summary,
    };
    let spec = TimelineSpec {
        anchors: params.anchors.clone(),
        before_ms: params.before_ms.unwrap_or(DEFAULT_BEFORE_MS),
        after_ms: params.after_ms.unwrap_or(DEFAULT_AFTER_MS),
        before_events: params.before_events,
        after_events: params.after_events,
        query: QuerySpec {
            components: ComponentFilter {
                include: params.components.clone(),
                exclude: params.exclude_components.clone(),
            },
            severity_min: params.severity_min.map(Severity::from),
            terms: params.terms.clone(),
            match_mode: if params.regex {
                MatchMode::Regex
            } else {
                MatchMode::Literal
            },
            ..QuerySpec::default()
        },
        mode,
        max_gap_ms: params.max_gap_ms.unwrap_or(DEFAULT_MAX_GAP_MS),
        profiles: params.profiles.clone(),
        limit: params.limit.unwrap_or(DEFAULT_LIMIT),
        cursor: params.cursor.clone(),
        ..TimelineSpec::default()
    };
    let opened = &source.opened;
    let tl = timeline(
        &opened.snapshot,
        &opened.index,
        &state.profiles,
        &spec,
        cancel,
    )?;
    warnings.extend(tl.warnings.iter().cloned());
    let mut redactions = Redactions::default();
    // Single events already sent become short rows; groups carry new information (counts,
    // values) and are always shown in full.
    let mut items = Vec::new();
    let mut fresh = Vec::new();
    match &tl.summary {
        Some(summary) => {
            items = summary_items(&state.formats, opened, summary, &mut redactions)?;
            fresh.resize(items.len(), None);
        }
        None => {
            for entry in &tl.entries {
                let event_id = opened.index.event(entry.first).id();
                let id = event_id.to_string();
                let seen = if entry.count == 1 && !entry.anchor {
                    state.with_registry(|r| r.seen_in(&session.id, &id))?
                } else {
                    None
                };
                match seen {
                    Some(query) => {
                        items.push(json!([offset_value(&event_id), format!("={query}")]));
                        fresh.push(None);
                    }
                    None => {
                        items.push(timeline_row(
                            &state.formats,
                            opened,
                            entry,
                            &mut redactions,
                        )?);
                        fresh.push(Some(id));
                    }
                }
            }
        }
    }
    // Record axis: the window is bounded by records, not times, and says so.
    let window = match tl.axis {
        TimelineAxis::Time => {
            let (from, to) = tl
                .window
                .map(|(a, b)| {
                    (
                        logscope_core::render::format_time(&opened.index.event(a).time()),
                        logscope_core::render::format_time(&opened.index.event(b).time()),
                    )
                })
                .unwrap_or_default();
            json!({"from": from, "to": to, "events": tl.events})
        }
        TimelineAxis::Records => json!({
            "axis": "records",
            "from": tl.window.map(|w| event_ref(opened, w.0)),
            "to": tl.window.map(|w| event_ref(opened, w.1)),
            "events": tl.events,
            "before_events": spec.before_events.unwrap_or(DEFAULT_BEFORE_EVENTS),
            "after_events": spec.after_events.unwrap_or(DEFAULT_AFTER_EVENTS),
        }),
    };
    let is_summary = tl.summary.is_some();
    let render = |mut items: Vec<Value>, page_state: &PageState, earlier: &Earlier| -> Page {
        let common = (!is_summary)
            .then(|| hoist_common_attributes(&mut items))
            .flatten();
        let already_seen = items
            .iter()
            .filter(|i| i.as_array().is_some_and(|r| r.len() == 2))
            .count();
        let mut all_warnings = warnings.clone();
        all_warnings.extend(page_state.warning.clone());
        let mut e = call.envelope();
        e.insert("source".into(), json!(source.label));
        e.insert("snapshot".into(), json!(opened.snapshot.id.short()));
        e.insert(
            "mode".into(),
            json!(match mode {
                TimelineMode::Raw => "raw",
                TimelineMode::Compact => "compact",
                TimelineMode::Summary => "summary",
            }),
        );
        e.insert("window".into(), window.clone());
        if is_summary {
            e.insert(
                "trend_method".into(),
                json!(logscope_core::engine::timeline::TREND_METHOD),
            );
        } else {
            e.insert("columns".into(), json!(ROW_COLUMNS));
            if let Some(common) = common {
                e.insert("common".into(), json!({"attributes": common}));
            }
            e.insert(
                "stats".into(),
                json!({"entries_total": tl.entries_total, "already_seen": already_seen, "earlier": earlier.count}),
            );
            e.insert("next_cursor".into(), json!(page_state.next_cursor));
            e.insert("earlier_cursor".into(), json!(earlier.cursor));
            e.insert("complete".into(), json!(page_state.complete));
        }
        e.insert(
            "warnings".into(),
            json!(bounded_warnings(&all_warnings, &mut redactions)),
        );
        e.insert("redactions".into(), json!(redactions.0));
        call.page(e, items)
    };
    let short_rows: Vec<bool> = items.iter().map(is_short_ref).collect();
    let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
    let (page, _, _, skipped) = fit_timeline_page(&tl, spec.cursor.as_deref(), items, cap, render);
    let cut = short_rows.len().saturating_sub(page.included);
    let text = call.finish_cut(state, &page, cut)?;
    let short = short_rows
        .iter()
        .skip(skipped)
        .take(page.included)
        .filter(|s| **s)
        .count();
    let sent: Vec<String> = fresh
        .into_iter()
        .skip(skipped)
        .take(page.included)
        .flatten()
        .collect();
    call.delivered(state, &sent, short)?;
    Ok(text)
}

// --- inspect and close_investigation -------------------------------------------------------

/// Columns of the `components` view rows.
const COMPONENT_COLUMNS: [&str; 5] = ["component", "events", "warn", "error", "fatal"];
/// Columns of an activity row: bucket start in seconds from the origin, counts, and the
/// offset of the bucket's first event.
const ACTIVITY_COLUMNS: [&str; 5] = ["from_s", "events", "warn", "error", "first_event"];

/// Position after a list cursor `k1.<key>.<pos>`; another key means another list.
fn list_start(cursor: Option<&str>, key: &str) -> Result<usize> {
    match cursor {
        None => Ok(0),
        Some(c) => match c.strip_prefix("k1.").and_then(|r| r.rsplit_once('.')) {
            Some((k, pos)) if k == key => pos
                .parse::<usize>()
                .map(|p| p.saturating_add(1))
                .map_err(|_| Error::InvalidQuery("malformed cursor".into())),
            Some(_) => Err(Error::StaleCursor),
            None => Err(Error::InvalidQuery("malformed cursor".into())),
        },
    }
}

pub fn inspect(state: &ServerState, params: InspectParams, cancel: &CancelToken) -> Result<String> {
    let started = Instant::now();
    use logscope_core::engine::activity::{DEFAULT_BUCKETS, Frame, activity, anomalies, sparkline};
    use logscope_core::engine::patterns::{PatternOrder, PatternsSpec, patterns, patterns_cursor};
    use logscope_core::engine::views::{fit_page, search_item, timeline_row};
    use logscope_core::render::format_time;
    let sort = params.sort;
    let bad_sort = |allowed: &str| {
        Err(Error::InvalidQuery(format!(
            "sort for this view must be {allowed}"
        )))
    };
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let call = Call::begin(state, "inspect", &session.id, params.max_tokens, started)?
        .paged(params.cursor.as_deref());
    warnings.extend(call.warnings.iter().cloned());
    let mut redactions = Redactions::default();
    let mut e = call.envelope();
    let view_name = match params.view {
        ViewParam::Overview => "overview",
        ViewParam::Components => "components",
        ViewParam::Patterns => "patterns",
        ViewParam::Activity => "activity",
        ViewParam::Anomalies => "anomalies",
        ViewParam::Related => "related",
        ViewParam::Compare => "compare",
        ViewParam::Source => "source",
        ViewParam::Session => "session",
    };
    if sort.is_some()
        && matches!(
            params.view,
            ViewParam::Activity
                | ViewParam::Anomalies
                | ViewParam::Related
                | ViewParam::Compare
                | ViewParam::Source
        )
    {
        return bad_sort("absent");
    }
    e.insert("view".into(), json!(view_name));
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, 100) as usize;
    let page = match params.view {
        ViewParam::Overview => {
            let sources: Vec<Arc<LoadedSource>> = match &params.source {
                Some(_) => vec![pick_source(&session, params.source.as_deref(), None)?],
                None => session.sources.clone(),
            };
            let items: Vec<Value> = sources
                .iter()
                .map(|s| source_summary(state, s, &mut redactions))
                .collect();
            e.insert(
                "warnings".into(),
                json!(bounded_warnings(&warnings, &mut redactions)),
            );
            e.insert("redactions".into(), json!(redactions.0));
            call.page(e, items)
        }
        ViewParam::Components => {
            let source = pick_source(&session, params.source.as_deref(), None)?;
            let by_errors = match sort {
                None | Some(InspectSort::Events) => false,
                Some(InspectSort::Errors) => true,
                Some(_) => return bad_sort("events or errors"),
            };
            let ov = overview(&source.opened.index, usize::MAX);
            let mut stats = ov.top_components;
            if by_errors {
                stats.sort_by(|a, b| {
                    (b.error + b.fatal)
                        .cmp(&(a.error + a.fatal))
                        .then(b.warn.cmp(&a.warn))
                        .then(a.name.cmp(&b.name))
                });
            }
            let snapshot = source.opened.snapshot.id.short();
            let key = format!("{snapshot}{}", if by_errors { "e" } else { "v" });
            let start = list_start(params.cursor.as_deref(), &key)?;
            let positions: Vec<usize> = (start..stats.len()).take(limit).collect();
            let items: Vec<Value> = positions
                .iter()
                .map(|p| {
                    let s = &stats[*p];
                    json!([
                        redactions.clean(&s.name),
                        s.events,
                        s.warn,
                        s.error,
                        s.fatal
                    ])
                })
                .collect();
            let next = (start + positions.len() < stats.len() && !positions.is_empty())
                .then(|| format!("k1.{key}.{}", positions[positions.len() - 1]));
            let total = stats.len();
            let render = |items: Vec<Value>, page_state: &PageState| -> Page {
                let mut e = e.clone();
                e.insert("source".into(), json!(source.label));
                e.insert("columns".into(), json!(COMPONENT_COLUMNS));
                e.insert(
                    "stats".into(),
                    json!({"components_total": total, "events_without_component": ov.events_without_component}),
                );
                e.insert("next_cursor".into(), json!(page_state.next_cursor));
                e.insert("complete".into(), json!(page_state.complete));
                let mut all = warnings.clone();
                all.extend(page_state.warning.clone());
                e.insert(
                    "warnings".into(),
                    json!(bounded_warnings(&all, &mut redactions)),
                );
                e.insert("redactions".into(), json!(redactions.0));
                call.page(e, items)
            };
            let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
            fit_page(
                next,
                &positions,
                |p| format!("k1.{key}.{p}"),
                params.cursor.as_deref(),
                items,
                cap,
                render,
            )
            .0
        }
        ViewParam::Patterns => {
            let source = pick_source(&session, params.source.as_deref(), None)?;
            let order = match sort {
                None | Some(InspectSort::Frequent) => PatternOrder::Frequent,
                Some(InspectSort::Rare) => PatternOrder::Rare,
                Some(_) => return bad_sort("frequent or rare"),
            };
            let spec = PatternsSpec {
                query: QuerySpec {
                    components: ComponentFilter {
                        include: params.components.clone(),
                        exclude: Vec::new(),
                    },
                    severity_min: params.severity_min.map(Severity::from),
                    terms: params.terms.clone(),
                    ..QuerySpec::default()
                },
                order,
                limit: limit as u32,
                cursor: params.cursor.clone(),
            };
            let opened = &source.opened;
            let found = patterns(&opened.snapshot, &opened.index, &spec, cancel)?;
            warnings.extend(found.warnings.iter().cloned());
            let items = found
                .entries
                .iter()
                .map(|entry| timeline_row(&state.formats, opened, entry, &mut redactions))
                .collect::<Result<Vec<_>>>()?;
            let render = |mut items: Vec<Value>, page_state: &PageState| -> Page {
                let common = hoist_common_attributes(&mut items);
                let mut e = e.clone();
                e.insert("source".into(), json!(source.label));
                e.insert("snapshot".into(), json!(opened.snapshot.id.short()));
                e.insert("columns".into(), json!(ROW_COLUMNS));
                if let Some(common) = common {
                    e.insert("common".into(), json!({"attributes": common}));
                }
                e.insert(
                    "stats".into(),
                    json!({"patterns_total": found.patterns_total, "events": found.events, "untracked_events": found.untracked_events}),
                );
                e.insert("next_cursor".into(), json!(page_state.next_cursor));
                e.insert("complete".into(), json!(page_state.complete));
                let mut all = warnings.clone();
                all.extend(page_state.warning.clone());
                e.insert(
                    "warnings".into(),
                    json!(bounded_warnings(&all, &mut redactions)),
                );
                e.insert("redactions".into(), json!(redactions.0));
                call.page(e, items)
            };
            let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
            fit_page(
                found.next_cursor.clone(),
                &found.positions,
                |p| patterns_cursor(&found.query_hash, p),
                params.cursor.as_deref(),
                items,
                cap,
                render,
            )
            .0
        }
        ViewParam::Activity | ViewParam::Anomalies => {
            let source = pick_source(&session, params.source.as_deref(), None)?;
            let opened = &source.opened;
            let buckets = params.buckets.unwrap_or(DEFAULT_BUCKETS).clamp(10, 120);
            let is_activity = params.view == ViewParam::Activity;
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&params.components, &mut hasher);
            let key = format!(
                "{}{buckets}{}{:x}",
                opened.snapshot.id.short(),
                if is_activity { "h" } else { "a" },
                std::hash::Hasher::finish(&hasher) & 0xffff_ffff
            );
            let start = list_start(params.cursor.as_deref(), &key)?;
            let id_offset = |row: usize| offset_value(&opened.index.event(row).id());
            let (frame, rows, mut extra): (Option<Frame>, Vec<Value>, Map<String, Value>) =
                if is_activity {
                    match activity(&opened.index, &params.components, buckets, cancel)? {
                        None => (None, Vec::new(), Map::new()),
                        Some(act) => {
                            warnings.extend(act.warnings.iter().cloned());
                            let rows = act
                                .buckets
                                .iter()
                                .enumerate()
                                .map(|(i, b)| {
                                    json!([
                                        (act.frame.offset_ms(i) / 1000.0),
                                        b.events,
                                        b.warn,
                                        b.error,
                                        b.first_row.map(id_offset)
                                    ])
                                })
                                .collect();
                            let mut extra = Map::new();
                            extra.insert("columns".into(), json!(ACTIVITY_COLUMNS));
                            extra.insert("events".into(), json!(act.events));
                            let counts: Vec<u64> = act.buckets.iter().map(|b| b.events).collect();
                            extra.insert("chart".into(), json!(sparkline(&counts)));
                            if !params.components.is_empty() {
                                extra.insert(
                                    "components".into(),
                                    json!(
                                        params
                                            .components
                                            .iter()
                                            .map(|c| redactions.clean(c))
                                            .collect::<Vec<_>>()
                                    ),
                                );
                            }
                            (Some(act.frame), rows, extra)
                        }
                    }
                } else {
                    match anomalies(&opened.index, buckets, cancel)? {
                        None => (None, Vec::new(), Map::new()),
                        Some(found) => {
                            warnings.extend(found.warnings.iter().cloned());
                            let mut rows = Vec::with_capacity(found.anomalies.len());
                            for a in &found.anomalies {
                                let message = match a.evidence.first() {
                                    Some(row) => {
                                        search_item(&state.formats, opened, *row, &mut redactions)?
                                            ["message"]
                                            .as_str()
                                            .map(|m| truncate(m, 160).0)
                                    }
                                    None => None,
                                };
                                rows.push(json!({
                                    "kind": a.kind,
                                    "component": a.component.as_deref().map(|c| redactions.clean(c)),
                                    "from_s": found.frame.offset_ms(a.from_bucket) / 1000.0,
                                    "to_s": found.frame.offset_ms(a.to_bucket) / 1000.0,
                                    "observed": (a.observed * 10.0).round() / 10.0,
                                    "baseline": (a.baseline * 10.0).round() / 10.0,
                                    "score": (a.score * 100.0).round() / 100.0,
                                    "evidence": a.evidence.iter().map(|r| id_offset(*r)).collect::<Vec<_>>(),
                                    "message": message,
                                    "reason": a.reason,
                                }));
                            }
                            let mut extra = Map::new();
                            extra.insert(
                                "stats".into(),
                                json!({"components_examined": found.components_examined, "components_skipped": found.components_skipped}),
                            );
                            extra.insert(
                                "note".into(),
                                json!("observations, not causes: check each with timeline and read_evidence"),
                            );
                            (Some(found.frame), rows, extra)
                        }
                    }
                };
            if frame.is_none() {
                warnings.push("no event of this source has a time: no histogram".into());
            }
            if let Some(f) = &frame {
                extra.insert("width_ms".into(), json!(f.width_ms));
                extra.insert("buckets".into(), json!(f.buckets));
                extra.insert(
                    "origin".into(),
                    json!({
                        "event": id_offset(f.first_row),
                        "time": format_time(&opened.index.event(f.first_row).time()),
                    }),
                );
            }
            // The histogram is one page (at most 120 buckets) unless the budget cuts it.
            let page_size = if is_activity { rows.len() } else { limit };
            let positions: Vec<usize> = (start..rows.len()).take(page_size).collect();
            let total = rows.len();
            let items: Vec<Value> = positions.iter().map(|p| rows[*p].clone()).collect();
            let next = (start + positions.len() < total && !positions.is_empty())
                .then(|| format!("k1.{key}.{}", positions[positions.len() - 1]));
            let render = |items: Vec<Value>, page_state: &PageState| -> Page {
                let mut e = e.clone();
                e.insert("source".into(), json!(source.label));
                e.insert("snapshot".into(), json!(opened.snapshot.id.short()));
                for (k, v) in &extra {
                    e.insert(k.clone(), v.clone());
                }
                e.insert("next_cursor".into(), json!(page_state.next_cursor));
                e.insert("complete".into(), json!(page_state.complete));
                let mut all = warnings.clone();
                all.extend(page_state.warning.clone());
                e.insert(
                    "warnings".into(),
                    json!(bounded_warnings(&all, &mut redactions)),
                );
                e.insert("redactions".into(), json!(redactions.0));
                call.page(e, items)
            };
            let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
            fit_page(
                next,
                &positions,
                |p| format!("k1.{key}.{p}"),
                params.cursor.as_deref(),
                items,
                cap,
                render,
            )
            .0
        }
        ViewParam::Related => {
            use logscope_core::engine::correlate::related;
            if params.anchors.is_empty() {
                return Err(Error::InvalidQuery(
                    "related needs `anchors` (event ids)".into(),
                ));
            }
            let source = pick_source(
                &session,
                params.source.as_deref(),
                Some(params.anchors[0].as_str()),
            )?;
            let opened = &source.opened;
            let mut anchor_rows = Vec::new();
            for a in &params.anchors {
                let reference: EventRef = with_snapshot_prefix(&session, a).parse()?;
                anchor_rows.push(opened.index.resolve(&reference)?);
            }
            let depth = params.depth.unwrap_or(1);
            let found = related(&opened.snapshot, &opened.index, &anchor_rows, depth, cancel)?;
            warnings.extend(found.warnings.iter().cloned());
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&params.anchors, &mut hasher);
            let key = format!(
                "{}r{depth}{:x}",
                opened.snapshot.id.short(),
                std::hash::Hasher::finish(&hasher) & 0xffff_ffff
            );
            let start = list_start(params.cursor.as_deref(), &key)?;
            let positions: Vec<usize> = (start..found.rows.len()).take(limit).collect();
            let items = positions
                .iter()
                .map(|p| compact_row(&state.formats, opened, found.rows[*p].0, &mut redactions))
                .collect::<Result<Vec<_>>>()?;
            let next = (start + positions.len() < found.rows.len() && !positions.is_empty())
                .then(|| format!("k1.{key}.{}", positions[positions.len() - 1]));
            let identifiers: Vec<Value> = found
                .identifiers
                .iter()
                .map(|i| {
                    json!([
                        redactions.clean(&i.token),
                        i.hop,
                        i.events,
                        i.components
                            .iter()
                            .map(|c| redactions.clean(c))
                            .collect::<Vec<_>>()
                    ])
                })
                .collect();
            let components: Vec<Value> = found
                .components
                .iter()
                .take(10)
                .map(|c| {
                    json!([
                        c.component.as_deref().map(|n| redactions.clean(n)),
                        c.shared,
                        c.total,
                        c.lift
                    ])
                })
                .collect();
            let too_common: Vec<Value> = found
                .too_common
                .iter()
                .map(|(t, n)| json!([redactions.clean(t), n]))
                .collect();
            let render = |mut items: Vec<Value>, page_state: &PageState| -> Page {
                let common = hoist_common_attributes(&mut items);
                let mut e = e.clone();
                e.insert("source".into(), json!(source.label));
                e.insert("snapshot".into(), json!(opened.snapshot.id.short()));
                e.insert("columns".into(), json!(ROW_COLUMNS));
                if let Some(common) = &common {
                    e.insert("common".into(), json!({"attributes": common}));
                }
                e.insert(
                    "identifiers".into(),
                    json!({"columns": ["token", "hop", "events", "components"], "rows": identifiers}),
                );
                e.insert(
                    "components".into(),
                    json!({"columns": ["component", "related", "total", "lift"], "rows": components}),
                );
                if !too_common.is_empty() {
                    e.insert("too_common".into(), json!(too_common));
                }
                e.insert(
                    "stats".into(),
                    json!({"related_events": found.rows_total, "depth": depth}),
                );
                e.insert("next_cursor".into(), json!(page_state.next_cursor));
                e.insert("complete".into(), json!(page_state.complete));
                let mut all = warnings.clone();
                all.extend(page_state.warning.clone());
                e.insert(
                    "warnings".into(),
                    json!(bounded_warnings(&all, &mut redactions)),
                );
                e.insert("redactions".into(), json!(redactions.0));
                call.page(e, items)
            };
            let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
            fit_page(
                next,
                &positions,
                |p| format!("k1.{key}.{p}"),
                params.cursor.as_deref(),
                items,
                cap,
                render,
            )
            .0
        }
        ViewParam::Compare => {
            use logscope_core::engine::compare::{SCALE_METHOD, compare};
            use logscope_core::engine::views::{
                compare_component_item, compare_item, divergence_item,
            };
            let Some(baseline_label) = params.baseline.as_deref() else {
                return Err(Error::InvalidQuery(
                    "compare needs `baseline` (the good run or the capture before) and `source` (the run to explain)".into(),
                ));
            };
            if params.source.is_none() {
                return Err(Error::InvalidQuery(
                    "compare needs `source`: the run to explain (the target)".into(),
                ));
            }
            let base = pick_source(&session, Some(baseline_label), None)?;
            let target = pick_source(&session, params.source.as_deref(), None)?;
            let query = QuerySpec {
                components: ComponentFilter {
                    include: params.components.clone(),
                    exclude: Vec::new(),
                },
                severity_min: params.severity_min.map(Severity::from),
                terms: params.terms.clone(),
                ..QuerySpec::default()
            };
            let c = compare(&base.opened, &target.opened, &query, cancel)?;
            warnings.extend(c.warnings.iter().cloned());
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&(&params.components, &params.terms), &mut hasher);
            std::hash::Hash::hash(&format!("{:?}", params.severity_min), &mut hasher);
            let key = format!(
                "{}{}c{:x}",
                base.opened.snapshot.id.short(),
                target.opened.snapshot.id.short(),
                std::hash::Hasher::finish(&hasher) & 0xffff_ffff
            );
            let start = list_start(params.cursor.as_deref(), &key)?;
            let positions: Vec<usize> = (start..c.changes.len()).take(limit).collect();
            let items = positions
                .iter()
                .map(|p| {
                    compare_item(
                        &state.formats,
                        &base.opened,
                        &target.opened,
                        &c.changes[*p],
                        &mut redactions,
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            let next = (start + positions.len() < c.changes.len() && !positions.is_empty())
                .then(|| format!("k1.{key}.{}", positions[positions.len() - 1]));
            let components: Vec<Value> = c
                .components
                .iter()
                .take(10)
                .map(|x| compare_component_item(x, &mut redactions))
                .collect();
            let notes: Vec<String> = c.notes.iter().map(|n| redactions.clean(n)).collect();
            let first_new_problem = c
                .first_new_problem
                .map(|r| target.opened.index.event(r).id().to_string());
            let mut divergence = |d| {
                divergence_item(
                    &state.formats,
                    &base.opened,
                    &target.opened,
                    &c,
                    d,
                    &mut redactions,
                )
            };
            let first_divergence = c
                .first_divergence
                .as_ref()
                .map(&mut divergence)
                .transpose()?;
            let alternatives = c
                .divergence_alternatives
                .iter()
                .map(&mut divergence)
                .collect::<Result<Vec<_>>>()?;
            let side = |s: &LoadedSource, stats: &logscope_core::engine::compare::SideStats| json!({"source": s.label, "snapshot": s.opened.snapshot.id.short(), "events": stats.events, "severity": stats.severity, "patterns": stats.patterns});
            let baseline_json = side(&base, &c.baseline);
            let target_json = side(&target, &c.target);
            let render = |items: Vec<Value>, page_state: &PageState| -> Page {
                let mut e = e.clone();
                e.insert("baseline".into(), baseline_json.clone());
                e.insert("target".into(), target_json.clone());
                e.insert(
                    "scale".into(),
                    json!({"factor": (c.scale * 1000.0).round() / 1000.0, "from_shared_patterns": c.scale_from_shared_patterns, "shared_patterns": c.shared_patterns, "method": SCALE_METHOD}),
                );
                e.insert(
                    "stats".into(),
                    json!({"changes_total": c.changes.len(), "by_kind": c.changes_by_kind}),
                );
                e.insert("first_new_problem".into(), json!(first_new_problem));
                e.insert("first_divergence".into(), json!(first_divergence));
                e.insert("divergence_alternatives".into(), json!(alternatives));
                e.insert("landmarks".into(), json!(c.landmarks));
                e.insert("components".into(), json!(components));
                if !notes.is_empty() {
                    e.insert("notes".into(), json!(notes));
                }
                e.insert(
                    "note".into(),
                    json!("differences, not causes: read both sides with read_evidence"),
                );
                e.insert("next_cursor".into(), json!(page_state.next_cursor));
                e.insert("complete".into(), json!(page_state.complete));
                let mut all = warnings.clone();
                all.extend(page_state.warning.clone());
                e.insert(
                    "warnings".into(),
                    json!(bounded_warnings(&all, &mut redactions)),
                );
                e.insert("redactions".into(), json!(redactions.0));
                call.page(e, items)
            };
            let cap = call.limits.byte_cap().saturating_sub(BUDGET_RESERVE);
            fit_page(
                next,
                &positions,
                |p| format!("k1.{key}.{p}"),
                params.cursor.as_deref(),
                items,
                cap,
                render,
            )
            .0
        }
        ViewParam::Source => {
            use logscope_core::code::locate::{LogLine, locate};
            use logscope_core::code::{CodeQuery, search as code_search, view};
            use logscope_core::engine::display::decoded_message;
            if params.cursor.is_some() {
                return Err(Error::InvalidQuery(
                    "source has a single page: narrow it with `paths`".into(),
                ));
            }
            let expected = params
                .revision
                .as_deref()
                .map(view::parse_revision)
                .transpose()?;
            let roots: Vec<std::path::PathBuf> = if params.paths.is_empty() {
                vec![state.config.project().canonical.clone()]
            } else {
                params
                    .paths
                    .iter()
                    .map(|p| {
                        let dir = state.config.resolve(p)?;
                        if dir.is_dir() {
                            Ok(dir)
                        } else {
                            Err(Error::InvalidQuery(format!("`{p}` is not a directory")))
                        }
                    })
                    .collect::<Result<_>>()?
            };
            let label = |p: &std::path::Path| match state.config.display(p) {
                d if d.is_empty() => ".".to_owned(),
                d => d,
            };
            let mut query = CodeQuery::new(params.literal.clone().unwrap_or_default());
            query.max_matches = limit;
            let asked = usize::from(params.literal.is_some())
                + usize::from(params.message.is_some())
                + usize::from(!params.anchors.is_empty());
            if asked != 1 || params.anchors.len() > 1 {
                return Err(Error::InvalidQuery(
                    "source needs one of `literal`, `message` or a single anchor event".into(),
                ));
            }
            let (fields, found_roots, mut more, items) = if params.literal.is_some() {
                let found = code_search(&roots, &query, cancel)?;
                let (fields, more) = view::search_fields(&found);
                let items: Vec<Value> = found
                    .files
                    .iter()
                    .map(|f| view::file_item(f, &mut redactions))
                    .collect();
                (fields, found.roots, more, items)
            } else {
                let event;
                let line = if let Some(message) = &params.message {
                    LogLine {
                        message: view::first_line(message),
                        tag: params.tag.as_deref(),
                        severity: params.level.map(Severity::from),
                    }
                } else {
                    let anchor = params.anchors[0].as_str();
                    let source = pick_source(&session, params.source.as_deref(), Some(anchor))?;
                    let opened = &source.opened;
                    let ev = opened.index.event(
                        opened
                            .index
                            .resolve(&with_snapshot_prefix(&session, anchor).parse()?)?,
                    );
                    let raw = opened
                        .snapshot
                        .read_range(ev.byte_start(), u64::from(ev.byte_len()))?;
                    let message = decoded_message(&state.formats, &opened.meta, &ev, &raw);
                    event = (
                        String::from_utf8_lossy(&message).into_owned(),
                        ev.component().map(str::to_owned),
                        ev.severity(),
                    );
                    e.insert("source".into(), json!(source.label));
                    LogLine {
                        message: view::first_line(&event.0),
                        tag: event.1.as_deref(),
                        severity: event.2,
                    }
                };
                let found = locate(&roots, &line, &query, cancel)?;
                let (fields, more) = view::located_fields(&found, &mut redactions);
                let items: Vec<Value> = found
                    .candidates
                    .iter()
                    .take(limit)
                    .map(|c| view::candidate_item(c, &mut redactions))
                    .collect();
                (fields, found.roots, more, items)
            };
            let (root_items, version) =
                view::roots(&found_roots, expected.as_deref(), &label, &mut redactions);
            e.insert(
                "mode".into(),
                json!(if params.literal.is_some() {
                    "literal"
                } else {
                    "locate"
                }),
            );
            e.insert("roots".into(), json!(root_items));
            e.extend(fields);
            warnings.extend(version);
            warnings.append(&mut more);
            e.insert(
                "warnings".into(),
                json!(bounded_warnings(&warnings, &mut redactions)),
            );
            e.insert("redactions".into(), json!(redactions.0));
            call.page(e, items)
        }
        ViewParam::Session => {
            let (investigation, budget, captures, seen) = state.with_registry(|r| {
                Ok((
                    r.investigation(&session.id)?,
                    r.budget(&session.id)?,
                    r.investigation_captures(&session.id)?,
                    r.seen_count(&session.id)?,
                ))
            })?;
            let sources: Vec<Value> = session
                .sources
                .iter()
                .map(|s| {
                    json!({
                        "source": s.label,
                        "file": redactions.clean(&s.display),
                        "format": s.opened.meta.backend_id,
                        "events": s.opened.index.len(),
                    })
                })
                .collect();
            let item = json!({
                "goal": investigation.goal.as_deref().map(|g| redactions.clean(g)),
                "status": investigation.status,
                "created_at": jiff::Timestamp::from_millisecond(investigation.created_at_ms)
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
                "calls": budget.debits,
                "budget": budget,
                "sources": sources,
                "sources_unavailable": session.attached - session.sources.len(),
                "captures": captures.iter().map(|c| c.as_str().to_owned()).collect::<Vec<_>>(),
                "events_already_sent": seen,
            });
            e.insert(
                "warnings".into(),
                json!(bounded_warnings(&warnings, &mut redactions)),
            );
            e.insert("redactions".into(), json!(redactions.0));
            call.page(e, vec![item])
        }
    };
    call.finish(state, &page)
}

pub fn close_investigation(
    state: &ServerState,
    params: CloseParams,
    _cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    let id: InvestigationId = params.investigation_id.parse()?;
    let investigation = state.with_registry(|r| r.investigation(&id))?;
    if investigation.project_root != state.config.project_key() {
        return Err(Error::PermissionDenied(format!(
            "investigation {id} belongs to another project"
        )));
    }
    let call = Call::begin(state, "close_investigation", &id, None, started)?;
    state.with_registry(|r| r.set_investigation_status(&id, "closed"))?;
    state.forget(&id);
    let mut e = call.envelope();
    e.insert("status".into(), json!("closed"));
    e.insert(
        "note".into(),
        json!("in-memory indexes released; open_investigation with this id resumes it"),
    );
    e.insert("warnings".into(), json!(Vec::<String>::new()));
    let page = call.page(e, Vec::new());
    call.finish(state, &page)
}

// --- manage_captures -----------------------------------------------------------------------

/// Captures listed per call.
const MAX_LISTED_CAPTURES: u32 = 20;

pub fn manage_captures(
    state: &ServerState,
    params: CapturesParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    use crate::captures::{attach_streams, summary};
    use logscope_model::CaptureId;
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let call = Call::begin(
        state,
        "manage_captures",
        &session.id,
        params.max_tokens,
        started,
    )?;
    warnings.extend(call.warnings.iter().cloned());
    let project = state.config.project_key();
    let ids = || -> Result<Vec<CaptureId>> {
        if params.capture_ids.is_empty() || params.capture_ids.len() > 10 {
            return Err(Error::InvalidQuery("give 1 to 10 capture ids".into()));
        }
        params.capture_ids.iter().map(|i| i.parse()).collect()
    };
    let mut redactions = Redactions::default();
    let mut items = Vec::new();
    match params.action {
        CaptureAction::List => {
            let records = state.with_registry(|r| {
                r.recent_captures(&project, MAX_LISTED_CAPTURES)?
                    .iter()
                    .map(|id| r.capture(id))
                    .collect::<Result<Vec<_>>>()
            })?;
            items = records
                .iter()
                .map(|r| summary(r, &mut redactions))
                .collect();
        }
        CaptureAction::Status => {
            for id in ids()? {
                let record = state.with_registry(|r| r.capture(&id))?;
                if record.project_root != project {
                    return Err(Error::PermissionDenied(format!(
                        "capture {id} belongs to another project"
                    )));
                }
                items.push(summary(&record, &mut redactions));
            }
        }
        CaptureAction::Attach => {
            for id in ids()? {
                let attached = state.with_registry(|r| {
                    attach_streams(
                        r,
                        &state.config.state_dir,
                        &project,
                        &session.id,
                        &id,
                        cancel,
                    )
                });
                items.push(match attached {
                    Ok(streams) => json!({"capture_id": id.as_str(), "attached_streams": streams}),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(e) => json!({"capture_id": id.as_str(), "error": {"code": e.code(), "message": state.config.scrub(&e.to_string())}}),
                });
            }
            // Rebuild the session so that the new sources get their labels.
            state.forget(&session.id);
            let (rebuilt, more) = state.session(&params.investigation_id, cancel)?;
            warnings.extend(more);
            let sources: Vec<Value> = rebuilt
                .sources
                .iter()
                .filter(|s| s.display.starts_with("cap_"))
                .map(|s| json!({"source": s.label, "file": s.display, "format": s.opened.meta.backend_id, "events": s.opened.index.len()}))
                .collect();
            items.push(json!({"capture_sources": sources}));
        }
    }
    let mut e = call.envelope();
    e.insert(
        "action".into(),
        json!(match params.action {
            CaptureAction::List => "list",
            CaptureAction::Status => "status",
            CaptureAction::Attach => "attach",
        }),
    );
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    call.finish(state, &page)
}

// --- adb_live ------------------------------------------------------------------------------

/// Segment size of a session started by `adb_live`.
const LIVE_SEGMENT_BYTES: u64 = 16 << 20;
/// How long a lost device is waited for.
const LIVE_RECONNECT: Duration = Duration::from_secs(300);
/// How long `stop` and `mark` wait for the collector to record them.
const LIVE_WAIT: Duration = Duration::from_secs(10);

/// A session's journal in a few fields.
fn live_status(dir: &Path, redactions: &mut Redactions) -> Result<Value> {
    let (journal, interrupted) = live::read_journal(dir)?;
    let markers: Vec<Value> = journal
        .markers
        .iter()
        .rev()
        .take(10)
        .rev()
        .map(|m| json!({"label": redactions.clean(&m.label), "offset": m.offset, "recorded_ms": m.recorded_ms}))
        .collect();
    Ok(json!({
        "session": journal.session,
        "state": state_name(journal.state, interrupted),
        // Names the host of an SSH session.
        "end_reason": journal.end_reason.as_deref().map(|r| redactions.clean(r)),
        "exit_code": journal.exit_code,
        "source": journal.source,
        // A remote target names the user's host and path: redacted like log text.
        "target": if journal.source == live::SourceKind::Ssh {
            redactions.clean(&journal.target())
        } else {
            journal.target()
        },
        "started_at_ms": journal.started_at_ms,
        "connections": journal.connections,
        "received": journal.received,
        "written": journal.written,
        "kept_bytes": journal.kept_bytes(),
        "segments": journal.segments.len(),
        "gaps": journal.gaps.len(),
        "markers": markers,
    }))
}

/// Waits until `done` holds for the session's journal, or `LIVE_WAIT` has passed.
fn wait_journal(
    dir: &Path,
    cancel: &CancelToken,
    done: impl Fn(&live::Journal, bool) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + LIVE_WAIT;
    while Instant::now() < deadline {
        cancel.check()?;
        let (journal, interrupted) = live::read_journal(dir)?;
        if done(&journal, interrupted) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// What `adb_live` and `source_live` share: status, mark, stop and snapshot of a live session.
#[allow(clippy::too_many_arguments)]
fn live_session_action(
    state: &ServerState,
    investigation_id: &str,
    investigation: &InvestigationId,
    action: LiveAction,
    live_id: Option<&str>,
    label: Option<&str>,
    cancel: &CancelToken,
    e: &mut Map<String, Value>,
    warnings: &mut Vec<String>,
    redactions: &mut Redactions,
) -> Result<Vec<Value>> {
    let state_dir = &state.config.state_dir;
    let live_id = live_id.ok_or_else(|| {
        Error::InvalidQuery("give `session` (live_..., returned by start)".into())
    })?;
    let dir = session_dir(state_dir, live_id)?;
    let mut items = Vec::new();
    match action {
        LiveAction::Mark | LiveAction::Stop => {
            let (journal, interrupted) = live::read_journal(&dir)?;
            if !is_running(&journal, interrupted) {
                return Err(Error::Conflict(format!(
                    "session {live_id} is {}",
                    state_name(journal.state, interrupted)
                )));
            }
            if let LiveAction::Mark = action {
                let label = label.unwrap_or("").trim();
                if label.is_empty() || label.len() > 200 {
                    return Err(Error::InvalidQuery(
                        "mark needs a label of 1 to 200 bytes".into(),
                    ));
                }
                let before = journal.markers.len();
                live::request(
                    &dir,
                    &json!({"mark": label, "time_ms": logscope_process::now_unix_ms()}),
                )?;
                wait_journal(&dir, cancel, |j, i| {
                    j.markers.len() > before || !is_running(j, i)
                })?;
            } else {
                live::request(&dir, &json!({"stop": true}))?;
                wait_journal(&dir, cancel, |j, i| !is_running(j, i))?;
            }
            items.push(live_status(&dir, redactions)?);
        }
        LiveAction::Snapshot => {
            let (frozen, snap_dir) = live::freeze(&dir)?;
            let request = SourceRequest {
                format: frozen.segment_format(),
                options: BTreeMap::new(),
            };
            let summary = summarise(frozen, &snap_dir, redactions, |path| {
                let loaded = state.open_source(path, &request, String::new(), cancel)?;
                state.attach(investigation, &loaded, &request)?;
                Ok(loaded.opened)
            })?;
            // Rebuild the session so that the frozen segments get their labels.
            state.forget(investigation);
            let (rebuilt, more) = state.session(investigation_id, cancel)?;
            warnings.extend(more);
            items = summary.items;
            for item in &mut items {
                let label = rebuilt
                    .sources
                    .iter()
                    .find(|s| item["kind"] == "segment" && item["source"] == s.display.as_str())
                    .map(|s| s.label.clone());
                if let Some(label) = label {
                    item["label"] = json!(label);
                }
            }
            let frozen = &summary.frozen;
            e.insert("session".into(), json!(frozen.session));
            e.insert("snapshot".into(), json!(frozen.name));
            e.insert(
                "state".into(),
                json!(state_name(frozen.state, frozen.interrupted)),
            );
            if frozen.source == live::SourceKind::Adb {
                e.insert("serial".into(), json!(frozen.serial));
            }
            e.insert(
                "conditions".into(),
                json!(crate::captures::redacted_conditions(
                    &frozen.conditions,
                    redactions
                )),
            );
            e.insert("written".into(), json!(frozen.written));
            e.insert("kept_bytes".into(), json!(summary.kept));
            e.insert("missing_bytes".into(), json!(summary.missing));
            e.insert("disconnections".into(), json!(summary.disconnections));
        }
        LiveAction::Status | LiveAction::Devices | LiveAction::Start => {
            items.push(live_status(&dir, redactions)?);
        }
    }
    Ok(items)
}

/// Checks the duration and the conditions of a session started from the MCP server.
fn live_start_limits(
    duration_secs: Option<u64>,
    max: u64,
    section: &str,
    conditions: &[String],
    warnings: &mut Vec<String>,
) -> Result<u64> {
    let secs = duration_secs.unwrap_or(max);
    if secs == 0 {
        return Err(Error::InvalidQuery("duration_secs must be positive".into()));
    }
    if secs > max {
        warnings.push(format!(
            "duration capped at {max} s by the user's [{section}] max_duration_secs"
        ));
    }
    if conditions.len() > 10 {
        return Err(Error::InvalidQuery("at most 10 conditions".into()));
    }
    // The client's conditions are checked before anything is started.
    parse_conditions(conditions)?;
    Ok(secs.min(max))
}

pub fn adb_live(
    state: &ServerState,
    params: AdbLiveParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    let adb = &logscope_core::config::current().adb;
    if !adb.mcp_tool {
        return Err(Error::PermissionDenied(
            "adb_live is disabled; the user enables it with `[adb] mcp_tool = true` in the LogScope configuration".into(),
        ));
    }
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let call = Call::begin(state, "adb_live", &session.id, params.max_tokens, started)?;
    warnings.extend(call.warnings.iter().cloned());
    // The program comes from the user configuration only, never from the client.
    let program = adb
        .program
        .clone()
        .map_or_else(|| OsString::from("adb"), PathBuf::into_os_string);
    let state_dir = &state.config.state_dir;
    let mut redactions = Redactions::default();
    let mut items = Vec::new();
    let mut e = call.envelope();
    match params.action {
        LiveAction::Devices => {
            for d in adb::devices(&program)? {
                items.push(json!({
                    "serial": d.serial,
                    "state": d.state,
                    "model": d.model.as_deref().map(|m| redactions.clean(m)),
                    "product": d.product.as_deref().map(|p| redactions.clean(p)),
                }));
            }
        }
        LiveAction::Start => {
            let secs = live_start_limits(
                params.duration_secs,
                adb.max_duration_secs,
                "adb",
                &params.conditions,
                &mut warnings,
            )?;
            let (serial, all_buffers, all) =
                probe(&program, params.serial.as_deref(), &params.conditions)?;
            let conditions = parse_conditions(&all)?;
            let (id, dir) = crate::live::new_session_dir(state_dir)?;
            state.start_live(LiveOptions {
                source: LiveSource::Adb {
                    adb: program,
                    serial,
                    all_buffers,
                    reconnect_timeout: LIVE_RECONNECT,
                },
                dir: dir.clone(),
                session: id,
                segment_bytes: LIVE_SEGMENT_BYTES,
                max_bytes: adb.max_bytes,
                duration: Some(Duration::from_secs(secs)),
                format: Some("logcat".into()),
                queue_chunks: 256,
                conditions,
                sealed: None,
                started: None,
            })?;
            e.insert("duration_secs".into(), json!(secs));
            items.push(live_status(&dir, &mut redactions)?);
        }
        action => {
            items = live_session_action(
                state,
                &params.investigation_id,
                &session.id,
                action,
                params.session.as_deref(),
                params.label.as_deref(),
                cancel,
                &mut e,
                &mut warnings,
                &mut redactions,
            )?;
        }
    }
    e.insert(
        "action".into(),
        json!(match params.action {
            LiveAction::Devices => "devices",
            LiveAction::Start => "start",
            LiveAction::Status => "status",
            LiveAction::Mark => "mark",
            LiveAction::Stop => "stop",
            LiveAction::Snapshot => "snapshot",
        }),
    );
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    call.finish(state, &page)
}

/// Named live sources of the user configuration (ADR-0055): the client names a declared
/// source, never a host, a path or a command.
pub fn source_live(
    state: &ServerState,
    params: SourceLiveParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    let config = logscope_core::config::current();
    let live_config = &config.live;
    if !live_config.mcp_tool {
        return Err(Error::PermissionDenied(
            "source_live is disabled; the user enables it with `[live] mcp_tool = true` in the LogScope configuration".into(),
        ));
    }
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let call = Call::begin(
        state,
        "source_live",
        &session.id,
        params.max_tokens,
        started,
    )?;
    warnings.extend(call.warnings.iter().cloned());
    let state_dir = &state.config.state_dir;
    let mut redactions = Redactions::default();
    let mut items = Vec::new();
    let mut e = call.envelope();
    let shared = match params.action {
        SourceLiveAction::Sources => {
            for s in &live_config.sources {
                items.push(json!({
                    "name": s.name,
                    "kind": if s.journal { "journal" } else { "file" },
                }));
            }
            None
        }
        SourceLiveAction::Start => {
            let name = params.source.as_deref().ok_or_else(|| {
                Error::InvalidQuery("give `source`: a name listed by sources".into())
            })?;
            let Some(named) = live_config.sources.iter().find(|s| s.name == name) else {
                return Err(Error::NotFound(format!(
                    "no live source `{name}` is declared by the user (see the sources action)"
                )));
            };
            let secs = live_start_limits(
                params.duration_secs,
                live_config.max_duration_secs,
                "live",
                &params.conditions,
                &mut warnings,
            )?;
            let mut conditions = parse_conditions(&params.conditions)?;
            conditions
                .entry("live_source".into())
                .or_insert_with(|| named.name.clone());
            let target = match &named.file {
                Some(path) => live::RemoteTarget::File(path.clone()),
                None => live::RemoteTarget::Journal {
                    unit: named.unit.clone(),
                },
            };
            // Refused before a session or a connection exists.
            live::ssh_follow_args(&named.ssh, &target, None)?;
            let format = match target {
                live::RemoteTarget::File(_) => named.format.clone(),
                live::RemoteTarget::Journal { .. } => Some("journald".into()),
            };
            // The program comes from the user configuration only, never from the client.
            let ssh = config
                .ssh
                .program
                .clone()
                .map_or_else(|| OsString::from("ssh"), PathBuf::into_os_string);
            let (id, dir) = crate::live::new_session_dir(state_dir)?;
            state.start_live(LiveOptions {
                source: LiveSource::Ssh {
                    ssh,
                    host: named.ssh.clone(),
                    target,
                    grace: Duration::from_millis(config.capture.grace_ms),
                    reconnect_timeout: LIVE_RECONNECT,
                },
                dir: dir.clone(),
                session: id,
                segment_bytes: LIVE_SEGMENT_BYTES,
                max_bytes: live_config.max_bytes,
                duration: Some(Duration::from_secs(secs)),
                format,
                queue_chunks: 256,
                conditions,
                sealed: None,
                started: None,
            })?;
            e.insert("duration_secs".into(), json!(secs));
            items.push(live_status(&dir, &mut redactions)?);
            None
        }
        SourceLiveAction::Status => Some(LiveAction::Status),
        SourceLiveAction::Mark => Some(LiveAction::Mark),
        SourceLiveAction::Stop => Some(LiveAction::Stop),
        SourceLiveAction::Snapshot => Some(LiveAction::Snapshot),
    };
    if let Some(action) = shared {
        items = live_session_action(
            state,
            &params.investigation_id,
            &session.id,
            action,
            params.session.as_deref(),
            params.label.as_deref(),
            cancel,
            &mut e,
            &mut warnings,
            &mut redactions,
        )?;
    }
    e.insert(
        "action".into(),
        json!(match params.action {
            SourceLiveAction::Sources => "sources",
            SourceLiveAction::Start => "start",
            SourceLiveAction::Status => "status",
            SourceLiveAction::Mark => "mark",
            SourceLiveAction::Stop => "stop",
            SourceLiveAction::Snapshot => "snapshot",
        }),
    );
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    call.finish(state, &page)
}

// --- read_evidence -------------------------------------------------------------------------

pub fn read_evidence(
    state: &ServerState,
    params: EvidenceParams,
    cancel: &CancelToken,
) -> Result<String> {
    let started = Instant::now();
    if params.events.is_empty() || params.events.len() > MAX_EVIDENCE_REFS {
        return Err(Error::InvalidQuery(format!(
            "give 1 to {MAX_EVIDENCE_REFS} event ids"
        )));
    }
    let (session, mut warnings) = state.session(&params.investigation_id, cancel)?;
    let call = Call::begin(
        state,
        "read_evidence",
        &session.id,
        params.max_tokens,
        started,
    )?;
    warnings.extend(call.warnings.iter().cloned());
    let context = params.context_lines.unwrap_or(3).min(MAX_CONTEXT_LINES);
    let mut redactions = Redactions::default();
    let mut items = Vec::with_capacity(params.events.len());
    let mut fresh = Vec::with_capacity(params.events.len());
    for event in &params.events {
        cancel.check()?;
        let read = |redactions: &mut Redactions| -> Result<Value> {
            let reference: EventRef = with_snapshot_prefix(&session, event).parse()?;
            let source = session
                .sources
                .iter()
                .find(|s| {
                    s.opened
                        .index
                        .snapshot
                        .matches_prefix(&reference.snapshot_prefix)
                })
                .ok_or_else(|| {
                    Error::EventNotFound(
                        "the event does not belong to an available source of this investigation"
                            .into(),
                    )
                })?;
            let found = evidence(
                &source.opened.snapshot,
                &source.opened.index,
                std::slice::from_ref(&reference),
                context,
            )?;
            let mut item = evidence_item(&source.opened, &found[0], redactions);
            item["source"] = json!(source.label);
            Ok(item)
        };
        match read(&mut redactions) {
            Ok(item) => {
                fresh.push(item["id"].as_str().map(str::to_owned));
                items.push(item);
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // One bad reference does not fail the others.
            Err(error) => {
                fresh.push(None);
                let id = truncate(&redactions.clean(event), 120).0;
                let message = redactions.clean(&state.config.scrub(&error.to_string()));
                items.push(json!({
                    "id": id,
                    "error": {"code": error.code(), "message": truncate(&message, 300).0},
                }));
            }
        }
    }
    let mut e = call.envelope();
    e.insert("context_lines".into(), json!(context));
    e.insert(
        "warnings".into(),
        json!(bounded_warnings(&warnings, &mut redactions)),
    );
    e.insert("redactions".into(), json!(redactions.0));
    let page = call.page(e, items);
    let text = call.finish(state, &page)?;
    let sent: Vec<String> = fresh.into_iter().take(page.included).flatten().collect();
    call.delivered(state, &sent, 0)?;
    Ok(text)
}
