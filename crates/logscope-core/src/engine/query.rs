//! `QuerySpec` and its execution over a columnar index (spec section 7.1).
//!
//! Structured filters are combined with AND and evaluated as column scans; terms are matched
//! against bytes re-read from the snapshot. Results come in file order or by relevance
//! (severity, template rarity, first occurrence, term coverage, component rarity, anchor
//! proximity; ADR-0011). Pagination uses an opaque cursor bound to the snapshot and to the
//! query, so a changed query cannot silently reuse an old cursor.

use std::collections::HashMap;

use logscope_model::{CancelToken, Error, EventRef, Result, Severity, SnapshotId};
use regex::bytes::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::raw::RawReader;
use super::relevance::{combine, rarity, severity_weight, template_key};
use crate::ingest::Snapshot;
use crate::store::index::{ATTR_TAGS, EventIndex, EventView, NONE_U16, NONE_U32, severity_code};

pub const QUERY_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_LIMIT: u32 = 30;
/// Strict page size cap (spec section 9.1).
pub const MAX_LIMIT: u32 = 100;
pub const MAX_TERMS: usize = 32;
pub const MAX_TERM_LEN: usize = 512;
const REGEX_SIZE_LIMIT: usize = 1 << 20;
const REGEX_DFA_SIZE_LIMIT: usize = 2 << 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermOperator {
    #[default]
    Any,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    Literal,
    Regex,
}

/// What the terms are matched against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchTarget {
    /// The message or the component name (default): `hdmi` finds the `hdmi_cec` tag.
    #[default]
    MessageOrComponent,
    /// The message part of the raw record only (for JSON Lines, the whole object). For OTLP
    /// and Windows event XML, the decoded message and the attribute values, not the record.
    Message,
    /// The component name only.
    Component,
    /// The whole raw record, headers included.
    Raw,
}

/// Order of the results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// Position in the file.
    #[default]
    File,
    /// Most relevant first (ADR-0011); ties in file order.
    Relevance,
}

/// Matches kept with their relevance features; beyond, matches are still returned (after
/// the ranked ones, in file order) but not ranked.
pub const MAX_RANKED: usize = 2_000_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentFilter {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributeFilter {
    pub key: String,
    pub value: String,
}

/// Time window around an anchor event, in the anchor's clock domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Around {
    pub event: String,
    #[serde(default)]
    pub before_ms: u64,
    #[serde(default)]
    pub after_ms: u64,
}

/// A serialisable, versioned query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuerySpec {
    pub schema_version: u32,
    pub components: ComponentFilter,
    pub severity_min: Option<Severity>,
    pub terms: Vec<String>,
    pub term_operator: TermOperator,
    pub match_mode: MatchMode,
    pub case_sensitive: bool,
    pub target: SearchTarget,
    pub attributes: Vec<AttributeFilter>,
    pub pids: Vec<u32>,
    pub tids: Vec<u32>,
    pub around: Option<Around>,
    pub sort: SortOrder,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl Default for QuerySpec {
    fn default() -> Self {
        Self {
            schema_version: QUERY_SCHEMA_VERSION,
            components: ComponentFilter::default(),
            severity_min: None,
            terms: Vec::new(),
            term_operator: TermOperator::Any,
            match_mode: MatchMode::Literal,
            case_sensitive: false,
            target: SearchTarget::MessageOrComponent,
            attributes: Vec::new(),
            pids: Vec::new(),
            tids: Vec::new(),
            around: None,
            sort: SortOrder::File,
            limit: DEFAULT_LIMIT,
            cursor: None,
        }
    }
}

impl QuerySpec {
    /// Hash of everything that defines the result set (not the page size nor the cursor).
    pub fn result_hash(&self, snapshot: &SnapshotId) -> String {
        let mut normalised = self.clone();
        normalised.limit = 0;
        normalised.cursor = None;
        let json = serde_json::to_vec(&(snapshot.to_hex(), normalised)).expect("query serialises");
        hex16(blake3::hash(&json).as_bytes())
    }

    fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(Error::InvalidQuery(m));
        if self.schema_version != QUERY_SCHEMA_VERSION {
            return bad(format!(
                "unsupported query schema_version {}",
                self.schema_version
            ));
        }
        if self.limit == 0 || self.limit > MAX_LIMIT {
            return bad(format!("limit must be between 1 and {MAX_LIMIT}"));
        }
        if self.terms.len() > MAX_TERMS {
            return bad(format!("at most {MAX_TERMS} terms"));
        }
        if let Some(t) = self
            .terms
            .iter()
            .find(|t| t.is_empty() || t.len() > MAX_TERM_LEN)
        {
            return bad(format!(
                "terms must be 1 to {MAX_TERM_LEN} bytes (got {})",
                t.len()
            ));
        }
        Ok(())
    }
}

fn hex16(bytes: &[u8]) -> String {
    bytes[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Opaque cursor: `c1.<result hash>.<key>`, the key being the last row shown (file order)
/// or the last position shown (relevance order); the hash covers the order.
fn encode_cursor(hash: &str, row: usize) -> String {
    format!("c1.{hash}.{row}")
}

fn decode_cursor(cursor: &str, hash: &str) -> Result<usize> {
    let mut parts = cursor.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("c1"), Some(h), Some(row), None) => {
            if h != hash {
                return Err(Error::StaleCursor);
            }
            row.parse()
                .map_err(|_| Error::InvalidQuery("malformed cursor".into()))
        }
        _ => Err(Error::InvalidQuery("malformed cursor".into())),
    }
}

/// Compiled term matcher.
enum Matcher {
    None,
    Any(Regex),
    All(Vec<Regex>),
}

fn build_regex(pattern: &str, case_sensitive: bool) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .build()
        .map_err(|e| Error::InvalidQuery(format!("invalid pattern: {e}")))
}

impl Matcher {
    fn new(spec: &QuerySpec) -> Result<Self> {
        if spec.terms.is_empty() {
            return Ok(Matcher::None);
        }
        let patterns: Vec<String> = spec
            .terms
            .iter()
            .map(|t| match spec.match_mode {
                MatchMode::Literal => regex::escape(t),
                MatchMode::Regex => t.clone(),
            })
            .collect();
        Ok(match spec.term_operator {
            TermOperator::Any => {
                let joined = patterns
                    .iter()
                    .map(|p| format!("(?:{p})"))
                    .collect::<Vec<_>>()
                    .join("|");
                Matcher::Any(build_regex(&joined, spec.case_sensitive)?)
            }
            TermOperator::All => Matcher::All(
                patterns
                    .iter()
                    .map(|p| build_regex(p, spec.case_sensitive))
                    .collect::<Result<_>>()?,
            ),
        })
    }

    fn is_match(&self, haystack: &[u8]) -> bool {
        match self {
            Matcher::None => true,
            Matcher::Any(r) => r.is_match(haystack),
            Matcher::All(rs) => rs.iter().all(|r| r.is_match(haystack)),
        }
    }

    /// Term coverage of a matching haystack: distinct matched texts (case-folded unless the
    /// query is case-sensitive), at most 3. `None` without terms.
    fn coverage(&self, haystack: &[u8], case_sensitive: bool) -> Option<usize> {
        match self {
            Matcher::None => None,
            Matcher::All(rs) => Some(rs.len().min(3)),
            Matcher::Any(r) => {
                let mut seen: Vec<Vec<u8>> = Vec::new();
                for m in r.find_iter(haystack).take(16) {
                    let text = if case_sensitive {
                        m.as_bytes().to_vec()
                    } else {
                        m.as_bytes().to_ascii_lowercase()
                    };
                    if !seen.contains(&text) {
                        seen.push(text);
                        if seen.len() == 3 {
                            break;
                        }
                    }
                }
                Some(seen.len().max(1))
            }
        }
    }
}

/// For an event searched on its fields (OTLP, Windows event XML): its decoded message, then
/// its indexed attribute values, one per line. The message targets match this instead of
/// the raw record, whose field names are not part of the event.
fn fields_text(
    index: &EventIndex,
    view: &EventView<'_>,
    target: SearchTarget,
    raw: &[u8],
) -> Option<Vec<u8>> {
    if matches!(target, SearchTarget::Raw | SearchTarget::Component) || !view.search_fields() {
        return None;
    }
    let format = index.format.as_ref()?;
    let mut text = format.0.search_message(raw)?;
    for (_, value) in view.attributes() {
        text.push(b'\n');
        text.extend_from_slice(value.text().as_bytes());
    }
    Some(text)
}

/// Bytes a target matches against; `buffer` holds `component \n message` when both apply.
/// `fields` replaces the message of an event searched on its fields.
fn haystack<'a>(
    target: SearchTarget,
    component: Option<&'a str>,
    raw: &'a [u8],
    message_offset: usize,
    fields: Option<&'a [u8]>,
    buffer: &'a mut Vec<u8>,
) -> &'a [u8] {
    let message = fields.unwrap_or(&raw[message_offset.min(raw.len())..]);
    match target {
        SearchTarget::Raw => raw,
        SearchTarget::Message => message,
        SearchTarget::Component => component.unwrap_or("").as_bytes(),
        SearchTarget::MessageOrComponent => match component {
            None => message,
            Some(c) => {
                buffer.clear();
                buffer.extend_from_slice(c.as_bytes());
                buffer.push(b'\n');
                buffer.extend_from_slice(message);
                buffer
            }
        },
    }
}

/// Column facts about matching events not on the page (what the cursor would return), so a
/// caller can tell whether paging is worth it. Exact: every match is examined anyway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Rest {
    pub events: u64,
    /// Count per severity code (`severity_code`).
    pub severities: [u64; 7],
    /// Count per component string id (`NONE_U32` for none).
    pub components: std::collections::BTreeMap<u32, u64>,
    /// First and last row in file order.
    pub rows: Option<(usize, usize)>,
}

impl Rest {
    pub fn add(&mut self, index: &EventIndex, row: usize) {
        self.events += 1;
        self.severities[usize::from(index.columns.severity[row]).min(6)] += 1;
        *self
            .components
            .entry(index.columns.component[row])
            .or_default() += 1;
        self.rows = Some(match self.rows {
            None => (row, row),
            Some((a, b)) => (a.min(row), b.max(row)),
        });
    }
}

/// Result of a search: one page of rows plus exact counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchOutcome {
    pub rows: Vec<usize>,
    /// Cursor key of each row (its row in file order, its position in relevance order).
    pub cursor_keys: Vec<usize>,
    pub sort: SortOrder,
    /// Events matching the whole query (all pages).
    pub matched: u64,
    /// Events passing the structured filters (before term matching).
    pub candidates: u64,
    pub query_hash: String,
    pub next_cursor: Option<String>,
    /// Matches after this page.
    pub rest: Rest,
    pub warnings: Vec<String>,
}

/// Column predicates prepared once per query.
struct Filters {
    include: Option<Vec<u32>>,
    exclude: Vec<u32>,
    severity_min: u8,
    attr_sets: Option<Vec<bool>>,
    window: Option<(u16, i128, i128)>,
    /// Anchor domain, time and half-width of the window, for proximity.
    anchor: Option<(u16, i128, i128)>,
}

fn prepare_filters(
    index: &EventIndex,
    spec: &QuerySpec,
    warnings: &mut Vec<String>,
) -> Result<Filters> {
    let include = if spec.components.include.is_empty() {
        None
    } else {
        let ids: Vec<u32> = spec
            .components
            .include
            .iter()
            .filter_map(|name| {
                let id = index.strings.lookup(name);
                if id.is_none() {
                    warnings.push(format!("component `{name}` does not occur in this source"));
                }
                id
            })
            .collect();
        Some(ids)
    };
    let exclude = spec
        .components
        .exclude
        .iter()
        .filter_map(|n| index.strings.lookup(n))
        .collect();
    let attr_sets = if spec.attributes.is_empty() {
        None
    } else {
        // A filter value matches whatever its stored type (`20` matches the string "20" and
        // the integer 20).
        let wanted: Vec<Option<(u32, Vec<u32>)>> = spec
            .attributes
            .iter()
            .map(|a| {
                let key = index.strings.lookup(&a.key)?;
                let values: Vec<u32> = ATTR_TAGS
                    .iter()
                    .filter_map(|tag| index.strings.lookup(&format!("{tag}{}", a.value)))
                    .collect();
                (!values.is_empty()).then_some((key, values))
            })
            .collect();
        Some(
            index
                .attr_sets
                .iter()
                .map(|set| {
                    wanted.iter().all(|w| {
                        w.as_ref().is_some_and(|(key, values)| {
                            set.iter().any(|(k, v)| k == key && values.contains(v))
                        })
                    })
                })
                .collect(),
        )
    };
    let window = match &spec.around {
        None => None,
        Some(around) => {
            let anchor: EventRef = around.event.parse()?;
            let row = index.resolve(&anchor)?;
            let view = index.event(row);
            let domain_id = index.columns.time_domain[row];
            let Some(domain) = view.time_domain() else {
                return Err(Error::ClockUnaligned(format!(
                    "anchor {} has no timestamp",
                    around.event
                )));
            };
            let centre = domain.order_value(view.time_key());
            let before = i128::from(around.before_ms) * 1_000_000;
            let after = i128::from(around.after_ms) * 1_000_000;
            Some((domain_id, centre - before, centre + after))
        }
    };
    let anchor = window.map(|(domain, from, to)| {
        let centre = from + i128::from(spec.around.as_ref().map_or(0, |a| a.before_ms)) * 1_000_000;
        (
            domain,
            centre,
            (centre - from).max(to - centre).max(1_000_000),
        )
    });
    Ok(Filters {
        include,
        exclude,
        severity_min: spec.severity_min.map_or(0, |s| severity_code(Some(s))),
        attr_sets,
        window,
        anchor,
    })
}

fn passes(index: &EventIndex, spec: &QuerySpec, f: &Filters, row: usize) -> bool {
    let c = &index.columns;
    let component = c.component[row];
    if let Some(include) = &f.include
        && !include.contains(&component)
    {
        return false;
    }
    if f.exclude.contains(&component) {
        return false;
    }
    if c.severity[row] < f.severity_min {
        return false;
    }
    if !spec.pids.is_empty() && !spec.pids.contains(&c.pid[row]) {
        return false;
    }
    if !spec.tids.is_empty() && !spec.tids.contains(&c.tid[row]) {
        return false;
    }
    if let Some(sets) = &f.attr_sets
        && !sets[c.attr_set[row] as usize]
    {
        return false;
    }
    if let Some((anchor_domain, from, to)) = f.window {
        let d = c.time_domain[row];
        if d == NONE_U16 {
            return false;
        }
        let anchor = &index.domains[usize::from(anchor_domain)];
        let domain = &index.domains[usize::from(d)];
        if !domain.comparable_with(anchor) {
            return false;
        }
        let v = domain.order_value(c.time_key[row]);
        if v < from || v > to {
            return false;
        }
    }
    true
}

/// Runs a query. Every candidate is examined, so `matched` is exact; the page holds at most
/// `spec.limit` rows after the cursor.
pub fn search(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &QuerySpec,
    cancel: &CancelToken,
) -> Result<SearchOutcome> {
    spec.validate()?;
    let matcher = Matcher::new(spec)?;
    let query_hash = spec.result_hash(&index.snapshot);
    let after_key = match &spec.cursor {
        Some(c) => Some(decode_cursor(c, &query_hash)?),
        None => None,
    };
    let mut warnings = Vec::new();
    let filters = prepare_filters(index, spec, &mut warnings)?;
    let relevance = spec.sort == SortOrder::Relevance;
    let has_terms = !matches!(matcher, Matcher::None);
    // Relevance needs every message (templates), terms need it unless they target the
    // component name only.
    let needs_raw = relevance || (has_terms && spec.target != SearchTarget::Component);
    let mut reader = if needs_raw {
        Some(RawReader::new(snapshot)?)
    } else {
        None
    };
    let limit = spec.limit as usize;
    let mut rows = Vec::with_capacity(limit);
    let mut hits: Vec<Hit> = Vec::new();
    let mut unranked: Vec<usize> = Vec::new();
    let mut matched = 0u64;
    let mut candidates = 0u64;
    let mut has_more = false;
    let mut rest = Rest::default();
    let mut buffer = Vec::new();
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        if !passes(index, spec, &filters, row) {
            continue;
        }
        candidates += 1;
        let view = index.event(row);
        let raw: &[u8] = match reader.as_mut() {
            Some(reader) => reader.read(view.byte_start(), view.byte_len())?,
            None => &[],
        };
        let mut coverage = None;
        if has_terms {
            let fields = fields_text(index, &view, spec.target, raw);
            let hay = haystack(
                spec.target,
                view.component(),
                raw,
                view.message_offset(),
                fields.as_deref(),
                &mut buffer,
            );
            if !matcher.is_match(hay) {
                continue;
            }
            if relevance {
                coverage = matcher.coverage(hay, spec.case_sensitive);
            }
        }
        matched += 1;
        if relevance {
            if hits.len() < MAX_RANKED {
                hits.push(Hit {
                    row,
                    template: template_key(index.columns.component[row], view.template()),
                    coverage: coverage.map(|c| c as u8),
                });
            } else {
                unranked.push(row);
            }
            continue;
        }
        if after_key.is_some_and(|a| row <= a) {
            continue;
        }
        if rows.len() < limit {
            rows.push(row);
        } else {
            has_more = true;
            rest.add(index, row);
        }
    }
    if let Some(reader) = reader {
        reader.finish()?;
    }
    let cursor_keys = if relevance {
        if !unranked.is_empty() {
            warnings.push(format!(
                "only the first {MAX_RANKED} matches are ranked; the {} others follow in file order",
                unranked.len()
            ));
        }
        let mut order = rank_hits(index, &filters, hits);
        order.extend(unranked);
        let start = after_key.map_or(0, |a| a.saturating_add(1));
        let positions: Vec<usize> = (start..order.len()).take(limit).collect();
        has_more = start.saturating_add(limit) < order.len();
        for &row in order.iter().skip(start.saturating_add(limit)) {
            rest.add(index, row);
        }
        rows = positions.iter().map(|p| order[*p]).collect();
        positions
    } else {
        rows.clone()
    };
    let next_cursor = (has_more && !cursor_keys.is_empty())
        .then(|| encode_cursor(&query_hash, *cursor_keys.last().expect("non-empty")));
    Ok(SearchOutcome {
        rows,
        cursor_keys,
        sort: spec.sort,
        matched,
        candidates,
        query_hash,
        next_cursor,
        rest,
        warnings,
    })
}

/// Every row matching `spec` (filters and terms), in file order. Ignores the page size,
/// the cursor and the order. More than `max_rows` matches is a `RESOURCE_LIMIT` error,
/// never a silent cut: callers say how to narrow the request.
pub fn matching_rows(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &QuerySpec,
    cancel: &CancelToken,
    max_rows: usize,
) -> Result<(Vec<usize>, Vec<String>)> {
    matching_rows_in(snapshot, index, spec, 0..index.len(), cancel, max_rows)
}

/// [`matching_rows`] restricted to the rows of `range`.
pub fn matching_rows_in(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &QuerySpec,
    range: std::ops::Range<usize>,
    cancel: &CancelToken,
    max_rows: usize,
) -> Result<(Vec<usize>, Vec<String>)> {
    spec.validate()?;
    let matcher = Matcher::new(spec)?;
    let mut warnings = Vec::new();
    let filters = prepare_filters(index, spec, &mut warnings)?;
    let has_terms = !matches!(matcher, Matcher::None);
    let mut reader = if has_terms && spec.target != SearchTarget::Component {
        Some(RawReader::new(snapshot)?)
    } else {
        None
    };
    let mut rows = Vec::new();
    let mut buffer = Vec::new();
    for row in range {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        if !passes(index, spec, &filters, row) {
            continue;
        }
        if has_terms {
            let view = index.event(row);
            let raw: &[u8] = match reader.as_mut() {
                Some(reader) => reader.read(view.byte_start(), view.byte_len())?,
                None => &[],
            };
            let fields = fields_text(index, &view, spec.target, raw);
            let hay = haystack(
                spec.target,
                view.component(),
                raw,
                view.message_offset(),
                fields.as_deref(),
                &mut buffer,
            );
            if !matcher.is_match(hay) {
                continue;
            }
        }
        if rows.len() == max_rows {
            return Err(Error::ResourceLimit(format!(
                "more than {max_rows} events match; narrow the time window or add filters"
            )));
        }
        rows.push(row);
    }
    if let Some(reader) = reader {
        reader.finish()?;
    }
    Ok((rows, warnings))
}

/// Streams every event matching `spec` (filters and terms), in file order, to `f` with its
/// message bytes, without collecting rows: for whole-source aggregates. Returns the filter
/// warnings.
pub fn for_each_match(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &QuerySpec,
    cancel: &CancelToken,
    mut f: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<Vec<String>> {
    spec.validate()?;
    let matcher = Matcher::new(spec)?;
    let mut warnings = Vec::new();
    let filters = prepare_filters(index, spec, &mut warnings)?;
    let mut reader = RawReader::new(snapshot)?;
    let mut buffer = Vec::new();
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        if !passes(index, spec, &filters, row) {
            continue;
        }
        let view = index.event(row);
        let raw = reader.read(view.byte_start(), view.byte_len())?;
        let fields = if matches!(matcher, Matcher::None) {
            None
        } else {
            fields_text(index, &view, spec.target, raw)
        };
        let hay = haystack(
            spec.target,
            view.component(),
            raw,
            view.message_offset(),
            fields.as_deref(),
            &mut buffer,
        );
        if !matcher.is_match(hay) {
            continue;
        }
        f(row, &raw[view.message_offset().min(raw.len())..])?;
    }
    reader.finish()?;
    Ok(warnings)
}

/// A match kept for relevance ordering.
struct Hit {
    row: usize,
    template: u64,
    /// Distinct matched texts (1 to 3); `None` without terms.
    coverage: Option<u8>,
}

/// Relevance weights (ADR-0011): severity, template rarity among the matches, first
/// occurrence of the template, term coverage, rarity of the component in the whole source,
/// proximity to the anchor. Missing features are left out, not counted as zero.
const W_SEVERITY: f64 = 0.30;
const W_TEMPLATE: f64 = 0.25;
const W_FIRST: f64 = 0.15;
const W_COVERAGE: f64 = 0.15;
const W_COMPONENT: f64 = 0.05;
const W_PROXIMITY: f64 = 0.10;

/// Orders matches (given in file order) by relevance, ties in file order.
fn rank_hits(index: &EventIndex, filters: &Filters, hits: Vec<Hit>) -> Vec<usize> {
    let c = &index.columns;
    let mut templates: HashMap<u64, (u64, usize)> = HashMap::new();
    for h in &hits {
        templates.entry(h.template).or_insert((0, h.row)).0 += 1;
    }
    let mut component_totals: HashMap<u32, u64> = HashMap::new();
    for component in &c.component {
        *component_totals.entry(*component).or_default() += 1;
    }
    let mut scored: Vec<(f64, usize)> = hits
        .iter()
        .map(|h| {
            let (count, first) = templates[&h.template];
            let component = c.component[h.row];
            let proximity = filters.anchor.map(|(domain, centre, span)| {
                let d = c.time_domain[h.row];
                if d == NONE_U16
                    || !index.domains[usize::from(d)]
                        .comparable_with(&index.domains[usize::from(domain)])
                {
                    return 0.0;
                }
                let v = index.domains[usize::from(d)].order_value(c.time_key[h.row]);
                1.0 - ((v - centre).abs() as f64 / span as f64).min(1.0)
            });
            let score = combine(&[
                (W_SEVERITY, Some(severity_weight(c.severity[h.row]))),
                (W_TEMPLATE, Some(rarity(count))),
                (W_FIRST, Some(if first == h.row { 1.0 } else { 0.0 })),
                (W_COVERAGE, h.coverage.map(|n| f64::from(n) / 3.0)),
                (
                    W_COMPONENT,
                    (component != NONE_U32).then(|| rarity(component_totals[&component])),
                ),
                (W_PROXIMITY, proximity),
            ]);
            (score, h.row)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, row)| row).collect()
}

/// Cursor continuing after `row`, for callers that cut a page short (for example to fit the
/// output budget).
pub fn cursor_after(query_hash: &str, row: usize) -> String {
    encode_cursor(query_hash, row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_json_roundtrip_and_validation() {
        let spec: QuerySpec = serde_json::from_str(
            r#"{"terms":["no key"],"severity_min":"warn","components":{"include":["MediaDrmBridge"]}}"#,
        )
        .unwrap();
        assert_eq!(spec.limit, DEFAULT_LIMIT);
        assert_eq!(spec.severity_min, Some(Severity::Warn));
        assert!(
            serde_json::from_str::<QuerySpec>(r#"{"term":["x"]}"#).is_err(),
            "unknown field"
        );
        let too_big = QuerySpec {
            limit: 1000,
            ..QuerySpec::default()
        };
        assert!(too_big.validate().is_err());
        let bad_regex = QuerySpec {
            terms: vec!["(".into()],
            match_mode: MatchMode::Regex,
            ..QuerySpec::default()
        };
        assert_eq!(
            Matcher::new(&bad_regex).err().unwrap().code(),
            "INVALID_QUERY"
        );
    }

    #[test]
    fn cursor_is_bound_to_the_query() {
        let snap = SnapshotId::from_digest([1; 32]);
        let a = QuerySpec {
            terms: vec!["x".into()],
            ..QuerySpec::default()
        };
        let b = QuerySpec {
            terms: vec!["y".into()],
            ..QuerySpec::default()
        };
        let page_size_only = QuerySpec {
            limit: 5,
            ..a.clone()
        };
        assert_eq!(a.result_hash(&snap), page_size_only.result_hash(&snap));
        let cursor = encode_cursor(&a.result_hash(&snap), 41);
        assert_eq!(decode_cursor(&cursor, &a.result_hash(&snap)).unwrap(), 41);
        assert!(matches!(
            decode_cursor(&cursor, &b.result_hash(&snap)),
            Err(Error::StaleCursor)
        ));
        assert!(decode_cursor("garbage", "x").is_err());
    }
}
