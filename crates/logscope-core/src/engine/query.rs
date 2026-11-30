//! `QuerySpec` and its execution over a columnar index (spec section 7.1).
//!
//! Structured filters are combined with AND and evaluated as column scans; terms are matched
//! against bytes re-read from the snapshot. Results are ordered by position in the file
//! (stable); relevance ranking arrives in M4. Pagination uses an opaque cursor bound to the
//! snapshot and to the query, so a changed query cannot silently reuse an old cursor.

use logscope_model::{CancelToken, Error, EventRef, Result, Severity, SnapshotId};
use regex::bytes::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::raw::RawReader;
use crate::ingest::Snapshot;
use crate::store::index::{ATTR_TAGS, EventIndex, NONE_U16, severity_code};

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
    /// The message part of the raw record (for JSON Lines, the whole object).
    #[default]
    Message,
    /// The whole raw record, headers included.
    Raw,
}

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
            target: SearchTarget::Message,
            attributes: Vec::new(),
            pids: Vec::new(),
            tids: Vec::new(),
            around: None,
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

/// Opaque cursor: `c1.<result hash>.<last row>`.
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
}

/// Result of a search: one page of rows plus exact counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchOutcome {
    pub rows: Vec<usize>,
    /// Events matching the whole query (all pages).
    pub matched: u64,
    /// Events passing the structured filters (before term matching).
    pub candidates: u64,
    pub query_hash: String,
    pub next_cursor: Option<String>,
    pub warnings: Vec<String>,
}

/// Column predicates prepared once per query.
struct Filters {
    include: Option<Vec<u32>>,
    exclude: Vec<u32>,
    severity_min: u8,
    attr_sets: Option<Vec<bool>>,
    window: Option<(u16, i128, i128)>,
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
    Ok(Filters {
        include,
        exclude,
        severity_min: spec.severity_min.map_or(0, |s| severity_code(Some(s))),
        attr_sets,
        window,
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
    let after_row = match &spec.cursor {
        Some(c) => Some(decode_cursor(c, &query_hash)?),
        None => None,
    };
    let mut warnings = Vec::new();
    let filters = prepare_filters(index, spec, &mut warnings)?;
    let mut reader = match matcher {
        Matcher::None => None,
        _ => Some(RawReader::new(snapshot)?),
    };
    let limit = spec.limit as usize;
    let mut rows = Vec::with_capacity(limit);
    let mut matched = 0u64;
    let mut candidates = 0u64;
    let mut has_more = false;
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        if !passes(index, spec, &filters, row) {
            continue;
        }
        candidates += 1;
        if let Some(reader) = reader.as_mut() {
            let view = index.event(row);
            let raw = reader.read(view.byte_start(), view.byte_len())?;
            let haystack = match spec.target {
                SearchTarget::Raw => raw,
                SearchTarget::Message => &raw[view.message_offset().min(raw.len())..],
            };
            if !matcher.is_match(haystack) {
                continue;
            }
        }
        matched += 1;
        if after_row.is_some_and(|a| row <= a) {
            continue;
        }
        if rows.len() < limit {
            rows.push(row);
        } else {
            has_more = true;
        }
    }
    if let Some(reader) = reader {
        reader.finish()?;
    }
    let next_cursor = (has_more && !rows.is_empty())
        .then(|| encode_cursor(&query_hash, *rows.last().expect("non-empty")));
    Ok(SearchOutcome {
        rows,
        matched,
        candidates,
        query_hash,
        next_cursor,
        warnings,
    })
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
