//! Message patterns of a source (`inspect view=patterns`, spec section 10.1).
//!
//! One pass over the matching events groups them by component, severity and message
//! template (see [`super::relevance::template_key`]). Each pattern keeps its real count and
//! its first and last events, so that any of its occurrences stays reachable. The most
//! frequent patterns show what a source is made of; the rarest ones are where unusual
//! events hide.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use logscope_model::{CancelToken, Error, Result};
use serde::{Deserialize, Serialize};

use super::query::{MAX_LIMIT, QuerySpec, for_each_match};
use super::relevance::template_key;
use super::timeline::Entry;
use crate::ingest::Snapshot;
use crate::store::index::EventIndex;

/// Patterns tracked; events of further new patterns are counted together.
pub const MAX_PATTERNS: usize = 200_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternOrder {
    /// Most frequent first.
    #[default]
    Frequent,
    /// Rarest first (single occurrences first), ties in file order.
    Rare,
}

/// A patterns request: `query` filters the events (its order, page and cursor are ignored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PatternsSpec {
    pub query: QuerySpec,
    pub order: PatternOrder,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl Default for PatternsSpec {
    fn default() -> Self {
        Self {
            query: QuerySpec::default(),
            order: PatternOrder::Frequent,
            limit: 30,
            cursor: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Patterns {
    /// This page.
    pub entries: Vec<Entry>,
    pub positions: Vec<usize>,
    pub patterns_total: usize,
    /// Events represented by all patterns.
    pub events: u64,
    /// Events of patterns beyond [`MAX_PATTERNS`], not represented individually.
    pub untracked_events: u64,
    pub query_hash: String,
    pub next_cursor: Option<String>,
    pub warnings: Vec<String>,
}

fn spec_hash(index: &EventIndex, spec: &PatternsSpec) -> String {
    let mut normalised = spec.clone();
    normalised.limit = 0;
    normalised.cursor = None;
    let json = serde_json::to_vec(&(index.snapshot.to_hex(), normalised)).expect("serialises");
    blake3::hash(&json).as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Cursor continuing after the pattern at `position`.
pub fn patterns_cursor(hash: &str, position: usize) -> String {
    format!("p1.{hash}.{position}")
}

fn decode_cursor(cursor: &str, hash: &str) -> Result<usize> {
    let mut parts = cursor.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("p1"), Some(h), Some(pos), None) => {
            if h != hash {
                return Err(Error::StaleCursor);
            }
            pos.parse()
                .map_err(|_| Error::InvalidQuery("malformed cursor".into()))
        }
        _ => Err(Error::InvalidQuery("malformed cursor".into())),
    }
}

fn message_hash(message: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    message.hash(&mut h);
    h.finish()
}

/// Patterns of the events matching `spec.query`.
pub fn patterns(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &PatternsSpec,
    cancel: &CancelToken,
) -> Result<Patterns> {
    if spec.limit == 0 || spec.limit > MAX_LIMIT {
        return Err(Error::InvalidQuery(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let hash = spec_hash(index, spec);
    let after = spec
        .cursor
        .as_deref()
        .map(|c| decode_cursor(c, &hash))
        .transpose()?;
    let query = QuerySpec {
        limit: super::query::DEFAULT_LIMIT,
        cursor: None,
        ..spec.query.clone()
    };
    let c = &index.columns;
    // key -> (entry, hash of its first message)
    let mut groups: HashMap<u64, (Entry, u64)> = HashMap::new();
    let mut events = 0u64;
    let mut untracked = 0u64;
    let mut warnings = for_each_match(snapshot, index, &query, cancel, |row, message| {
        events += 1;
        let key = template_key(c.component[row], c.template[row])
            ^ u64::from(c.severity[row]).rotate_left(56);
        let len = groups.len();
        match groups.get_mut(&key) {
            Some((entry, first_hash)) => {
                entry.count += 1;
                entry.last = row;
                if entry.exact && message_hash(message) != *first_hash {
                    entry.exact = false;
                }
            }
            None if len < MAX_PATTERNS => {
                groups.insert(
                    key,
                    (
                        Entry {
                            first: row,
                            last: row,
                            count: 1,
                            anchor: false,
                            exact: true,
                            every_ms: None,
                            values: Vec::new(),
                            codes: Vec::new(),
                        },
                        message_hash(message),
                    ),
                );
            }
            None => untracked += 1,
        }
        Ok(())
    })?;
    if untracked > 0 {
        warnings.push(format!(
            "more than {MAX_PATTERNS} patterns: {untracked} event(s) of further patterns are only counted"
        ));
    }
    let mut all: Vec<Entry> = groups.into_values().map(|(e, _)| e).collect();
    match spec.order {
        PatternOrder::Frequent => {
            all.sort_by(|a, b| b.count.cmp(&a.count).then(a.first.cmp(&b.first)))
        }
        PatternOrder::Rare => all.sort_by(|a, b| a.count.cmp(&b.count).then(a.first.cmp(&b.first))),
    }
    let total = all.len();
    let start = after.map_or(0, |p| p.saturating_add(1));
    let positions: Vec<usize> = (start..total).take(spec.limit as usize).collect();
    let entries = positions.iter().map(|p| all[*p].clone()).collect();
    let next_cursor = (start + positions.len() < total && !positions.is_empty())
        .then(|| patterns_cursor(&hash, positions[positions.len() - 1]));
    Ok(Patterns {
        entries,
        positions,
        patterns_total: total,
        events,
        untracked_events: untracked,
        query_hash: hash,
        next_cursor,
        warnings,
    })
}
