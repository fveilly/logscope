//! Correlation identifiers and bounded investigation expansion (spec sections 7.3 and 7.4,
//! M7, ADR-0019).
//!
//! An identifier is a specific token of a message: 6 to 128 characters of letters, digits,
//! `_`, `-` and `.`, with at least one digit, and either a letter or only digits (a segment
//! name, a session or key id, a UUID, a request number). Decimals and times are not
//! identifiers. Base-rate correction: a token is used only if it appears in at least one
//! event besides the ones it was taken from, and in no more than `max(50, 1 %)` of the
//! events (beyond that it identifies nothing). Expansion starts from anchor events, follows
//! at most 10 identifiers per hop, for 1 or 2 hops, and returns the events that share them,
//! in file order; it never changes the logs or the query.

use std::collections::{BTreeSet, HashMap, HashSet};

use logscope_model::{CancelToken, Error, Result};
use serde::Serialize;

use super::raw::RawReader;
use crate::ingest::Snapshot;
use crate::render::redact;
use crate::store::index::{EventIndex, NONE_U32};

pub const MAX_ANCHORS: usize = 10;
pub const MAX_DEPTH: u8 = 2;
pub const MAX_IDS_PER_HOP: usize = 10;
/// Candidate tokens counted per hop.
pub const MAX_CANDIDATES: usize = 64;
/// Related events returned (the total is still counted).
pub const MAX_ROWS: usize = 2_000;
/// Hop-1 events whose tokens feed hop 2.
const HOP2_SOURCE_ROWS: usize = 500;

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Whether a token is identifier-like (see the module documentation).
pub fn is_id_like(t: &[u8]) -> bool {
    if t.len() < 6 || t.len() > 128 {
        return false;
    }
    let digits = t.iter().filter(|b| b.is_ascii_digit()).count();
    let letters = t.iter().filter(|b| b.is_ascii_alphabetic()).count();
    digits > 0 && (letters > 0 || digits == t.len())
}

/// Identifier-like tokens of a message, in order (duplicates included).
pub fn id_tokens(message: &[u8]) -> impl Iterator<Item = &[u8]> {
    message
        .split(|b| !is_token_byte(*b))
        .map(|t| {
            let start = t
                .iter()
                .position(|b| b.is_ascii_alphanumeric())
                .unwrap_or(t.len());
            let end = t
                .iter()
                .rposition(|b| b.is_ascii_alphanumeric())
                .map_or(start, |e| e + 1);
            &t[start..end.max(start)]
        })
        .filter(|t| is_id_like(t))
}

/// Largest number of events an identifier may appear in.
pub fn common_limit(events: usize) -> u64 {
    (events as u64 / 100).max(50)
}

/// Message bytes of a row.
fn message<'r>(reader: &'r mut RawReader<'_>, index: &EventIndex, row: usize) -> Result<&'r [u8]> {
    let view = index.event(row);
    let raw = reader.read(view.byte_start(), view.byte_len())?;
    Ok(&raw[view.message_offset().min(raw.len())..])
}

/// A message as the model may see it: redacted, with the redaction markers removed, so that
/// a secret value is never taken as an identifier (and never listed as one).
pub(crate) fn safe_text(message: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(message);
    let (redacted, _) = redact(&lossy);
    let mut out = String::with_capacity(redacted.len());
    let mut rest: &str = &redacted;
    while let Some(start) = rest.find("[REDACTED:") {
        out.push_str(&rest[..start]);
        out.push(' ');
        rest = match rest[start..].find(']') {
            Some(end) => &rest[start + end + 1..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Identifier tokens of some rows, distinct, in order of appearance, at most `max`, taken
/// from their redacted text.
pub fn tokens_of(
    snapshot: &Snapshot,
    index: &EventIndex,
    rows: &[usize],
    max: usize,
) -> Result<Vec<Vec<u8>>> {
    let mut reader = RawReader::new(snapshot)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &row in rows {
        let text = safe_text(message(&mut reader, index, row)?);
        for t in id_tokens(text.as_bytes()) {
            if out.len() < max && seen.insert(t.to_vec()) {
                out.push(t.to_vec());
            }
        }
    }
    reader.finish()?;
    Ok(out)
}

struct Count {
    events: u64,
    rows: Vec<usize>,
}

/// Identifiers chosen at one hop, with their counts.
type Hop = (u8, Vec<(Vec<u8>, Count)>);

/// Occurrences (events) of each candidate token in the whole source.
fn count(
    snapshot: &Snapshot,
    index: &EventIndex,
    candidates: &[Vec<u8>],
    cancel: &CancelToken,
) -> Result<Vec<Count>> {
    let position: HashMap<&[u8], usize> = candidates
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_slice(), i))
        .collect();
    let mut counts: Vec<Count> = candidates
        .iter()
        .map(|_| Count {
            events: 0,
            rows: Vec::new(),
        })
        .collect();
    let mut reader = RawReader::new(snapshot)?;
    let mut hit = Vec::new();
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        hit.clear();
        for t in id_tokens(message(&mut reader, index, row)?) {
            if let Some(&i) = position.get(t)
                && !hit.contains(&i)
            {
                hit.push(i);
            }
        }
        for &i in &hit {
            counts[i].events += 1;
            if counts[i].rows.len() < MAX_ROWS {
                counts[i].rows.push(row);
            }
        }
    }
    reader.finish()?;
    Ok(counts)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Identifier {
    pub token: String,
    /// 1: taken from the anchors; 2: from the events of hop 1.
    pub hop: u8,
    /// Events of the source containing it.
    pub events: u64,
    /// Its busiest components (at most 3).
    pub components: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ComponentShare {
    pub component: Option<String>,
    /// Related events of this component.
    pub shared: u64,
    pub total: u64,
    /// Share of the component's events that are related, over the share in the source.
    pub lift: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Related {
    pub identifiers: Vec<Identifier>,
    /// Candidates set aside: (token, events), too common to identify anything.
    pub too_common: Vec<(String, u64)>,
    /// (row, hop) of the related events in file order, anchors excluded, at most `MAX_ROWS`.
    pub rows: Vec<(usize, u8)>,
    pub rows_total: u64,
    pub components: Vec<ComponentShare>,
    pub warnings: Vec<String>,
}

/// Picks the usable identifiers of one hop: in another event than `known`, not too common;
/// the rarest first.
fn select(
    candidates: Vec<Vec<u8>>,
    counts: Vec<Count>,
    known: &BTreeSet<usize>,
    limit: u64,
    too_common: &mut Vec<(String, u64)>,
) -> Vec<(Vec<u8>, Count)> {
    let mut usable: Vec<(Vec<u8>, Count)> = Vec::new();
    for (token, c) in candidates.into_iter().zip(counts) {
        if c.events > limit {
            too_common.push((String::from_utf8_lossy(&token).into_owned(), c.events));
        } else if c.rows.iter().any(|r| !known.contains(r)) {
            usable.push((token, c));
        }
    }
    usable.sort_by(|a, b| a.1.events.cmp(&b.1.events).then(a.0.cmp(&b.0)));
    usable.truncate(MAX_IDS_PER_HOP);
    usable
}

/// Events related to the anchors through shared identifiers, in up to `depth` hops.
pub fn related(
    snapshot: &Snapshot,
    index: &EventIndex,
    anchors: &[usize],
    depth: u8,
    cancel: &CancelToken,
) -> Result<Related> {
    if anchors.is_empty() || anchors.len() > MAX_ANCHORS {
        return Err(Error::InvalidQuery(format!(
            "between 1 and {MAX_ANCHORS} anchors are needed"
        )));
    }
    if !(1..=MAX_DEPTH).contains(&depth) {
        return Err(Error::InvalidQuery(format!(
            "depth must be between 1 and {MAX_DEPTH}"
        )));
    }
    let limit = common_limit(index.len());
    let mut warnings = Vec::new();
    let mut too_common = Vec::new();
    let mut known: BTreeSet<usize> = anchors.iter().copied().collect();
    let mut hops: Vec<Hop> = Vec::new();
    let mut sources = anchors.to_vec();
    let mut used: HashSet<Vec<u8>> = HashSet::new();
    for hop in 1..=depth {
        let candidates: Vec<Vec<u8>> = tokens_of(snapshot, index, &sources, MAX_CANDIDATES * 4)?
            .into_iter()
            .filter(|t| !used.contains(t))
            .take(MAX_CANDIDATES)
            .collect();
        if candidates.is_empty() {
            if hop == 1 {
                warnings.push("the anchors contain no identifier-like token".into());
            }
            break;
        }
        let counts = count(snapshot, index, &candidates, cancel)?;
        let chosen = select(candidates, counts, &known, limit, &mut too_common);
        if chosen.is_empty() {
            if hop == 1 {
                warnings.push(
                    "no identifier of the anchors appears in another event (or they are all too common)"
                        .into(),
                );
            }
            break;
        }
        let mut next = Vec::new();
        for (token, c) in &chosen {
            used.insert(token.clone());
            for &r in &c.rows {
                if known.insert(r) && next.len() < HOP2_SOURCE_ROWS {
                    next.push(r);
                }
            }
        }
        next.sort_unstable();
        hops.push((hop, chosen));
        sources = next;
    }

    let c = &index.columns;
    let name_of = |id: u32| (id != NONE_U32).then(|| index.strings.get(id).to_owned());
    let mut hop_of: HashMap<usize, u8> = HashMap::new();
    let mut identifiers = Vec::new();
    for (hop, chosen) in &hops {
        for (token, count) in chosen {
            let mut per: HashMap<u32, u64> = HashMap::new();
            for &r in &count.rows {
                *per.entry(c.component[r]).or_default() += 1;
                if !anchors.contains(&r) {
                    hop_of.entry(r).or_insert(*hop);
                }
            }
            let mut per: Vec<(u32, u64)> = per.into_iter().collect();
            per.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            identifiers.push(Identifier {
                token: String::from_utf8_lossy(token).into_owned(),
                hop: *hop,
                events: count.events,
                components: per
                    .iter()
                    .take(3)
                    .map(|(id, _)| name_of(*id).unwrap_or_else(|| "(none)".into()))
                    .collect(),
            });
            if count.events > count.rows.len() as u64 {
                warnings.push("an identifier's events were truncated".into());
            }
        }
    }
    let mut rows: Vec<(usize, u8)> = hop_of.into_iter().collect();
    rows.sort_unstable();
    let rows_total = rows.len() as u64;

    let mut totals: HashMap<u32, u64> = HashMap::new();
    for &comp in &c.component {
        *totals.entry(comp).or_default() += 1;
    }
    let mut shared: HashMap<u32, u64> = HashMap::new();
    for (r, _) in &rows {
        *shared.entry(c.component[*r]).or_default() += 1;
    }
    let base = rows_total as f64 / index.len().max(1) as f64;
    let mut components: Vec<ComponentShare> = shared
        .into_iter()
        .map(|(id, n)| {
            let total = totals[&id];
            ComponentShare {
                component: name_of(id),
                shared: n,
                total,
                lift: if base > 0.0 {
                    ((n as f64 / total as f64) / base * 10.0).round() / 10.0
                } else {
                    0.0
                },
            }
        })
        .collect();
    components.sort_by(|a, b| {
        b.shared
            .cmp(&a.shared)
            .then(b.lift.total_cmp(&a.lift))
            .then(a.component.cmp(&b.component))
    });
    if rows.len() > MAX_ROWS {
        warnings.push(format!(
            "{} related events, the first {MAX_ROWS} in file order returned",
            rows.len()
        ));
        rows.truncate(MAX_ROWS);
    }
    too_common.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    too_common.truncate(10);
    Ok(Related {
        identifiers,
        too_common,
        rows,
        rows_total,
        components,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_tokens() {
        let msg = b"Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3 (seg_00015.m4s). at 10:00:01.250 v=1.2.3456 id 123456 kid=a1b2c3d4 req 550e8400-e29b-41d4-a716-446655440000";
        let found: Vec<String> = id_tokens(msg)
            .map(|t| String::from_utf8_lossy(t).into_owned())
            .collect();
        assert_eq!(
            found,
            [
                "seg_00015.m4s",
                "8000ms",
                "seg_00015.m4s",
                "123456",
                "a1b2c3d4",
                "550e8400-e29b-41d4-a716-446655440000"
            ]
        );
        assert!(!is_id_like(b"1.2.3456"));
        assert!(!is_id_like(b"ERR_TIMED_OUT"));
        assert!(!is_id_like(b"12345"));
        // Secret values never become identifiers.
        let safe = safe_text(b"login password=Abc12345 session=s9f8e7d6 kid=a1b2c3d4ef");
        let found: Vec<&[u8]> = id_tokens(safe.as_bytes()).collect();
        assert_eq!(found, [b"s9f8e7d6".as_slice()]);
        assert_eq!(common_limit(1_000), 50);
        assert_eq!(common_limit(1_000_000), 10_000);
    }
}
