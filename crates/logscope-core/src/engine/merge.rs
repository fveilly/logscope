//! Timeline of several sources on one time axis (spec section 16, M9; ADR-0026).
//!
//! Each source keeps its own clock: its main clock domain (the one most of its timed events
//! use). Two clocks are never merged without a justification, which is reported with the
//! result:
//!
//! - `reference`: the first source sets the axis;
//! - `explicit`: an offset given by the user (same kind of clock only);
//! - `anchors`: pairs of events, one in the first source and one in this one, that the user
//!   knows to be simultaneous (median offset; the spread is the uncertainty);
//! - `host_clock`: both sources were collected by live sessions whose host clocks are known
//!   against this machine's, one of them at least probed over SSH (ADR-0055); UTC clocks, or
//!   local clocks of two probed hosts with their UTC offsets;
//! - `utc`: both sources carry UTC times (offset 0);
//! - `ids`: identifiers seen at most [`MAX_ID_OCCURRENCES`] times in each source pair their
//!   first occurrences; the median offset is used when at least [`MIN_ID_PAIRS`] agree,
//!   with half the interquartile range as uncertainty (a request logged on both sides is not
//!   simultaneous: the uncertainty includes that latency);
//! - `unaligned`: none of the above; the source is listed but none of its events is placed
//!   on the axis.
//!
//! Rows are ordered by their aligned time; two rows of different sources closer than their
//! combined uncertainty are flagged: their order is not known.

use std::collections::HashMap;

use logscope_model::{CancelToken, Error, Result};
use serde::Serialize;

use super::correlate::{id_tokens, safe_text};
use super::open::OpenedIndex;
use super::query::{QuerySpec, for_each_match};
use crate::store::index::{EventIndex, NONE_U16, TimeKind};

/// Rows placed on the axis before paging; beyond, the window must be narrowed.
pub const MAX_MERGED_ROWS: usize = 2_000_000;
/// Distinct identifiers tracked per source for the `ids` alignment.
pub const MAX_TRACKED_IDS: usize = 500_000;
/// An identifier pairs events only if it occurs at most this often in each source.
pub const MAX_ID_OCCURRENCES: u32 = 3;
/// Pairs needed for the `ids` alignment.
pub const MIN_ID_PAIRS: usize = 3;
/// Beyond this uncertainty, identifiers do not align a source (10 minutes).
pub const MAX_ID_UNCERTAINTY_NS: i128 = 600_000_000_000;
pub const MAX_SOURCES: usize = 8;

const MS: i128 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlignMethod {
    Reference,
    Explicit,
    Anchors,
    HostClock,
    Utc,
    Ids,
    Unaligned,
}

/// How one source is placed on the axis: aligned time = own time + `offset_ns`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alignment {
    pub method: AlignMethod,
    pub offset_ns: i128,
    pub uncertainty_ns: i128,
    /// Pairs of events used (anchors or identifiers).
    pub pairs: usize,
    pub note: Option<String>,
}

/// The main clock of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Clock {
    pub kind: TimeKind,
    pub clock: u32,
    pub has_date: bool,
    pub utc_offset_secs: Option<i32>,
    /// Timed events of this clock, and timed events of other clocks (left out).
    pub events: u64,
    pub other_clock_events: u64,
    pub untimed_events: u64,
}

/// The clock of the machine a source was collected on, against this machine's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HostClock {
    /// The host's clock minus this machine's (0 for this machine).
    pub offset_ns: i128,
    pub uncertainty_ns: i128,
    /// The host's UTC offset when probed; `None` for this machine (not known here).
    pub utc_offset_secs: Option<i32>,
    /// Probed over SSH; otherwise this machine.
    pub remote: bool,
}

/// A source to merge, with what the caller knows about its clock.
pub struct MergeSource<'a> {
    pub opened: &'a OpenedIndex,
    /// Offset to add to this source's times (`explicit`).
    pub offset_ns: Option<i128>,
    /// Simultaneous events: (row in the first source, row in this source).
    pub pairs: Vec<(usize, usize)>,
    /// Filters of this source only, instead of the spec's (per-source filters).
    pub query: Option<QuerySpec>,
    /// The clock of the machine it was collected on, when a live session knows it.
    pub host_clock: Option<HostClock>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeSpec {
    /// Filters applied to every source.
    pub query: QuerySpec,
    /// Use shared identifiers when nothing else aligns a source.
    pub use_ids: bool,
    /// Window around an event: (source index, row), before and after in milliseconds.
    pub around: Option<(usize, usize)>,
    pub before_ms: u64,
    pub after_ms: u64,
    pub limit: usize,
    /// Position of the first row of the page.
    pub start: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergedRow {
    pub source: usize,
    pub row: usize,
    /// Milliseconds from the first row of the window, on the aligned axis.
    pub at_ms: f64,
    /// A row of another source is closer than the combined uncertainty.
    pub uncertain_order: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Merged {
    pub clocks: Vec<Option<Clock>>,
    pub alignments: Vec<Alignment>,
    /// Rows of the window per source.
    pub rows_per_source: Vec<u64>,
    pub rows_total: usize,
    pub rows: Vec<MergedRow>,
    pub next_start: Option<usize>,
    pub warnings: Vec<String>,
}

type ClockKey = (TimeKind, u32, bool, Option<i32>);

fn main_clock(index: &EventIndex) -> Option<(ClockKey, Clock)> {
    let c = &index.columns;
    let mut counts: HashMap<ClockKey, u64> = HashMap::new();
    let mut untimed = 0u64;
    for row in 0..index.len() {
        let d = c.time_domain[row];
        if d == NONE_U16 {
            untimed += 1;
            continue;
        }
        let dom = &index.domains[usize::from(d)];
        *counts
            .entry((dom.kind, dom.clock, dom.has_date, dom.utc_offset_secs))
            .or_default() += 1;
    }
    let total: u64 = counts.values().sum();
    let (key, events) = counts.into_iter().max_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| format!("{:?}", b.0).cmp(&format!("{:?}", a.0)))
    })?;
    Some((
        key,
        Clock {
            kind: key.0,
            clock: key.1,
            has_date: key.2,
            utc_offset_secs: key.3,
            events,
            other_clock_events: total - events,
            untimed_events: untimed,
        },
    ))
}

/// Time of a row on its source's own axis, if it uses the source's main clock.
fn own_time(index: &EventIndex, key: &ClockKey, row: usize) -> Option<i128> {
    let d = index.columns.time_domain[row];
    if d == NONE_U16 {
        return None;
    }
    let dom = &index.domains[usize::from(d)];
    ((dom.kind, dom.clock, dom.has_date, dom.utc_offset_secs) == *key)
        .then(|| dom.order_value(index.columns.time_key[row]))
}

/// First own time of every identifier of a source (identifiers seen too often dropped).
fn id_times(
    opened: &OpenedIndex,
    key: &ClockKey,
    cancel: &CancelToken,
) -> Result<HashMap<Vec<u8>, (u32, i128)>> {
    let index = &opened.index;
    let mut out: HashMap<Vec<u8>, (u32, i128)> = HashMap::new();
    for_each_match(
        &opened.snapshot,
        index,
        &QuerySpec::default(),
        cancel,
        |row, message| {
            let Some(t) = own_time(index, key, row) else {
                return Ok(());
            };
            let text = safe_text(message);
            let mut seen: Vec<&[u8]> = Vec::new();
            for token in id_tokens(text.as_bytes()) {
                if seen.contains(&token) {
                    continue;
                }
                seen.push(token);
                if let Some(e) = out.get_mut(token) {
                    e.0 = e.0.saturating_add(1);
                } else if out.len() < MAX_TRACKED_IDS {
                    out.insert(token.to_vec(), (1, t));
                }
            }
            Ok(())
        },
    )?;
    out.retain(|_, (n, _)| *n <= MAX_ID_OCCURRENCES);
    Ok(out)
}

/// Median and half interquartile range of sorted offsets.
fn median_spread(offsets: &mut [i128]) -> (i128, i128) {
    offsets.sort_unstable();
    let n = offsets.len();
    let q = |p: usize| offsets[(n - 1) * p / 4];
    (q(2), (q(3) - q(1)) / 2)
}

fn same_kind(a: &ClockKey, b: &ClockKey) -> bool {
    a.0 == b.0 && a.2 == b.2
}

pub fn merge(
    sources: &[MergeSource<'_>],
    spec: &MergeSpec,
    cancel: &CancelToken,
) -> Result<Merged> {
    if sources.len() < 2 || sources.len() > MAX_SOURCES {
        return Err(Error::InvalidQuery(format!(
            "a merged timeline needs 2 to {MAX_SOURCES} sources"
        )));
    }
    if spec.limit == 0 || spec.limit > 200 {
        return Err(Error::InvalidQuery(
            "limit must be between 1 and 200".into(),
        ));
    }
    let mut warnings = Vec::new();
    let clocks: Vec<Option<(ClockKey, Clock)>> = sources
        .iter()
        .map(|s| main_clock(&s.opened.index))
        .collect();
    let Some((ref_key, _)) = clocks[0] else {
        return Err(Error::InvalidQuery(
            "the first source has no timed event: it cannot set the time axis".into(),
        ));
    };
    let mut ref_ids: Option<HashMap<Vec<u8>, (u32, i128)>> = None;
    let mut alignments = Vec::with_capacity(sources.len());
    for (i, source) in sources.iter().enumerate() {
        let unaligned = |note: String| Alignment {
            method: AlignMethod::Unaligned,
            offset_ns: 0,
            uncertainty_ns: 0,
            pairs: 0,
            note: Some(note),
        };
        if i == 0 {
            alignments.push(Alignment {
                method: AlignMethod::Reference,
                offset_ns: 0,
                uncertainty_ns: 0,
                pairs: 0,
                note: None,
            });
            continue;
        }
        let Some((key, _)) = clocks[i] else {
            alignments.push(unaligned("no timed event".into()));
            continue;
        };
        if let Some(offset) = source.offset_ns {
            if !same_kind(&key, &ref_key) {
                return Err(Error::InvalidQuery(format!(
                    "source {} uses another kind of clock than the first source: align it with event pairs or identifiers, not an offset",
                    i + 1
                )));
            }
            alignments.push(Alignment {
                method: AlignMethod::Explicit,
                offset_ns: offset,
                uncertainty_ns: 0,
                pairs: 0,
                note: None,
            });
            continue;
        }
        if !source.pairs.is_empty() {
            let mut offsets = Vec::with_capacity(source.pairs.len());
            for &(ref_row, row) in &source.pairs {
                let a = own_time(&sources[0].opened.index, &ref_key, ref_row);
                let b = own_time(&source.opened.index, &key, row);
                match (a, b) {
                    (Some(a), Some(b)) => offsets.push(a - b),
                    _ => {
                        return Err(Error::InvalidQuery(
                            "an event of a pair has no time on its source's main clock".into(),
                        ));
                    }
                }
            }
            let (offset, spread) = median_spread(&mut offsets);
            alignments.push(Alignment {
                method: AlignMethod::Anchors,
                offset_ns: offset,
                uncertainty_ns: spread,
                pairs: offsets.len(),
                note: None,
            });
            continue;
        }
        if let Some(h) = source.host_clock {
            let ms = |ns: i128| ns / MS;
            match sources[0].host_clock {
                Some(r) if (h.remote || r.remote) && same_kind(&key, &ref_key) => {
                    // Local times also differ by the hosts' UTC offsets.
                    let zones = match (key.0, h.utc_offset_secs, r.utc_offset_secs) {
                        (TimeKind::Absolute, _, _) => Some(0),
                        (TimeKind::Partial, Some(hz), Some(rz)) => {
                            Some(i128::from(rz - hz) * 1_000_000_000)
                        }
                        _ => None,
                    };
                    if let Some(zones) = zones {
                        alignments.push(Alignment {
                            method: AlignMethod::HostClock,
                            offset_ns: r.offset_ns - h.offset_ns + zones,
                            uncertainty_ns: (r.uncertainty_ns + h.uncertainty_ns).max(MS),
                            pairs: 0,
                            note: Some(format!(
                                "host clocks {:+} ms and {:+} ms from this machine's",
                                ms(r.offset_ns),
                                ms(h.offset_ns)
                            )),
                        });
                        continue;
                    }
                    warnings.push(format!(
                        "source {}: its host clock is known, but not the UTC offset its local times need",
                        i + 1
                    ));
                }
                None if h.remote => warnings.push(format!(
                    "source {} was collected over SSH from a host whose clock is {:+} ms (+- {} ms) from this machine's; if source 1 was written on this machine, an offset of {:+} ms aligns it (UTC clocks)",
                    i + 1,
                    ms(h.offset_ns),
                    ms(h.uncertainty_ns),
                    -ms(h.offset_ns)
                )),
                _ => {}
            }
        }
        if key.0 == TimeKind::Absolute && ref_key.0 == TimeKind::Absolute {
            alignments.push(Alignment {
                method: AlignMethod::Utc,
                offset_ns: 0,
                uncertainty_ns: 0,
                pairs: 0,
                note: Some(
                    "both clocks are UTC; their synchronisation is assumed, not checked".into(),
                ),
            });
            continue;
        }
        if !spec.use_ids {
            alignments.push(unaligned(
                "different clocks and no offset, pairs or identifiers to align them".into(),
            ));
            continue;
        }
        if ref_ids.is_none() {
            ref_ids = Some(id_times(sources[0].opened, &ref_key, cancel)?);
        }
        let ref_map = ref_ids.as_ref().expect("computed above");
        let own = id_times(source.opened, &key, cancel)?;
        let mut offsets: Vec<i128> = own
            .iter()
            .filter_map(|(token, (_, t))| ref_map.get(token).map(|(_, rt)| rt - t))
            .collect();
        if offsets.len() < MIN_ID_PAIRS {
            alignments.push(unaligned(format!(
                "different clocks; {} shared identifier(s), {MIN_ID_PAIRS} needed to align",
                offsets.len()
            )));
            continue;
        }
        let (offset, spread) = median_spread(&mut offsets);
        if spread > MAX_ID_UNCERTAINTY_NS {
            alignments.push(unaligned(format!(
                "{} shared identifiers disagree (spread {} s)",
                offsets.len(),
                spread / 1_000_000_000
            )));
            continue;
        }
        alignments.push(Alignment {
            method: AlignMethod::Ids,
            offset_ns: offset,
            uncertainty_ns: spread.max(MS),
            pairs: offsets.len(),
            note: None,
        });
    }

    // Window on the aligned axis.
    let window = match spec.around {
        None => None,
        Some((s, row)) => {
            let Some((key, _)) = clocks.get(s).copied().flatten() else {
                return Err(Error::InvalidQuery(
                    "the window's event has no source clock".into(),
                ));
            };
            if alignments[s].method == AlignMethod::Unaligned {
                return Err(Error::InvalidQuery(
                    "the window's event belongs to an unaligned source".into(),
                ));
            }
            let t = own_time(&sources[s].opened.index, &key, row).ok_or_else(|| {
                Error::InvalidQuery("the window's event has no time on its source's clock".into())
            })? + alignments[s].offset_ns;
            Some((
                t - i128::from(spec.before_ms) * MS,
                t + i128::from(spec.after_ms) * MS,
            ))
        }
    };

    let mut placed: Vec<(i128, usize, usize)> = Vec::new();
    let mut rows_per_source = vec![0u64; sources.len()];
    let mut truncated = false;
    for (i, source) in sources.iter().enumerate() {
        let Some((key, _)) = clocks[i] else { continue };
        if alignments[i].method == AlignMethod::Unaligned {
            continue;
        }
        let offset = alignments[i].offset_ns;
        let index = &source.opened.index;
        let mut w = for_each_match(
            &source.opened.snapshot,
            index,
            source.query.as_ref().unwrap_or(&spec.query),
            cancel,
            |row, _| {
                let Some(t) = own_time(index, &key, row) else {
                    return Ok(());
                };
                let t = t + offset;
                if window.is_some_and(|(lo, hi)| t < lo || t > hi) {
                    return Ok(());
                }
                if placed.len() >= MAX_MERGED_ROWS {
                    truncated = true;
                    return Ok(());
                }
                placed.push((t, i, row));
                rows_per_source[i] += 1;
                Ok(())
            },
        )?;
        warnings.append(&mut w);
    }
    if truncated {
        warnings.push(format!(
            "more than {MAX_MERGED_ROWS} rows in the window: later rows are left out; narrow the window or the filters"
        ));
    }
    placed.sort_unstable();
    let origin = placed.first().map(|p| p.0).unwrap_or(0);
    let total = placed.len();
    let end = (spec.start + spec.limit).min(total);
    let rows = (spec.start.min(total)..end)
        .map(|p| {
            let (t, s, row) = placed[p];
            let unc = alignments[s].uncertainty_ns;
            let near = |q: usize| {
                let (tq, sq, _) = placed[q];
                sq != s && (t - tq).abs() <= unc + alignments[sq].uncertainty_ns
            };
            let uncertain_order = (unc > 0
                || p > 0 && alignments[placed[p - 1].1].uncertainty_ns > 0)
                && ((p > 0 && near(p - 1)) || (p + 1 < total && near(p + 1)));
            MergedRow {
                source: s,
                row,
                at_ms: (t - origin) as f64 / 1e6,
                uncertain_order,
            }
        })
        .collect();
    Ok(Merged {
        clocks: clocks.into_iter().map(|c| c.map(|(_, c)| c)).collect(),
        alignments,
        rows_per_source,
        rows_total: total,
        rows,
        next_start: (end < total).then_some(end),
        warnings,
    })
}
