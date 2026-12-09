//! Comparison of two sources: a baseline (a good run, or the capture before a fix) and a
//! target (the failing run, or the capture after) (spec section 16, M9; ADR-0025).
//!
//! Both sources are reduced to patterns keyed by component name, severity and message
//! template, so the key does not depend on either index. Counts of the baseline are scaled
//! to the target by the median ratio of the patterns frequent in both (robust to a flood of
//! errors in one run), when most of them agree with it; otherwise, or when they share too
//! few, by the event ratio. The changes are:
//!
//! - `new`: patterns absent from the baseline;
//! - `missing`: patterns of the baseline expected at least [`MIN_EXPECTED_MISSING`] times in
//!   the target and never seen there;
//! - `more` / `fewer`: patterns of both whose target count differs from the expected one by a
//!   factor of at least [`MIN_RATIO`] and by at least [`MIN_DIFFERENCE`] events;
//! - value changes of a number of a pattern both sources share (part 2): it reaches zero in
//!   the target only (`reaches_zero`), goes at least twice above the baseline's maximum
//!   (`above_range`) or below half its minimum (`below_range`), or its mean moves by a factor
//!   of 2 (`shifted`). A new extreme must also lie beyond half the baseline's spread from
//!   its range. Counters (values that never decrease in the target) are skipped.
//!
//! Changes are ordered by a deterministic score (severity, then strength of the change);
//! every change points to its first and last occurrence on each side. A difference is never
//! called a cause.
//!
//! The first divergence (spec section 8.7) is the earliest, in the target, of the
//! highest-scored changes that happen at a point: a new pattern, a missing one, a value that
//! reaches zero or leaves its range. Both runs are aligned by landmarks: patterns seen exactly
//! once on each side, in the same order. A missing pattern is placed after the landmark that
//! precedes it in the baseline, and counts only if the target covers the time (or the
//! events) where it was expected.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use logscope_model::{CancelToken, Error, Result};
use serde::Serialize;

use super::open::OpenedIndex;
use super::query::{MAX_LIMIT, QuerySpec, for_each_match};
use super::relevance::{severity_weight, template_key};
use crate::ingest::Snapshot;
use crate::store::index::{EventIndex, NONE_U32, StoredAttr, severity_from_code};

/// Patterns tracked per side; events of further patterns are only counted.
pub const MAX_PATTERNS: usize = 200_000;
/// Smallest change of rate reported as `more` or `fewer`.
pub const MIN_RATIO: f64 = 4.0;
/// Smallest absolute difference (events) for `more` or `fewer`.
pub const MIN_DIFFERENCE: f64 = 5.0;
/// A baseline pattern is `missing` only if it was expected this many times in the target.
pub const MIN_EXPECTED_MISSING: f64 = 3.0;
/// Patterns with at least this many events on both sides set the scale.
pub const MIN_SHARED_COUNT: u64 = 5;
/// Shared patterns needed to use their median ratio as the scale.
pub const MIN_SHARED_PATTERNS: usize = 3;

/// A shared pattern agrees with the median when its ratio is within this factor of it.
pub const SCALE_AGREEMENT: f64 = 2.0;

/// How the scale is decided, reported with every comparison.
pub const SCALE_METHOD: &str = "median of target/baseline counts over the patterns seen at least 5 times on both sides (at least 3 such patterns, more than half of them within a factor of 2 of the median), otherwise the ratio of matching events";

/// Keys of the message field of a JSON record, as the JSON Lines and journald backends read
/// them by default.
const JSON_MESSAGE_KEYS: [&str; 6] = ["msg", "message", "MESSAGE", "text", "log", "Message"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    New,
    Missing,
    More,
    Fewer,
    ReachesZero,
    AboveRange,
    BelowRange,
    Shifted,
}

/// Numbers tracked per pattern (in message order).
pub const MAX_VALUE_SLOTS: usize = 4;
/// Values needed on each side before a value change is reported.
pub const MIN_VALUE_POINTS: u64 = 5;
/// Numeric attributes tracked per pattern (structured formats such as JSON Lines).
pub const MAX_ATTRIBUTE_SLOTS: usize = 8;

/// Statistics of one number of a pattern on one side; rows are that side's.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SlotStats {
    pub points: u64,
    pub min: (f64, usize),
    pub max: (f64, usize),
    pub mean: f64,
    pub first_zero: Option<usize>,
}

/// A number of a shared pattern whose values changed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ValueChange {
    /// Position of the number in the message (0 = first number); 0 for an attribute.
    pub slot: usize,
    /// Name of the numeric attribute (structured formats), when the number is one.
    pub attribute: Option<String>,
    pub baseline: SlotStats,
    pub target: SlotStats,
    /// Event showing the change on each side (the zero, the maximum or the minimum).
    pub baseline_row: usize,
    pub target_row: usize,
}

/// Occurrences of a pattern in one source (rows of that source's index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Occurrences {
    pub count: u64,
    pub first: usize,
    pub last: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PatternChange {
    pub kind: ChangeKind,
    pub component: Option<String>,
    /// Severity code (see `store::index::severity_code`).
    pub severity: u8,
    pub baseline: Option<Occurrences>,
    pub target: Option<Occurrences>,
    /// Baseline count scaled to the target (0 for `new`).
    pub expected: f64,
    pub score: f64,
    /// Value changes only.
    pub values: Option<ValueChange>,
    /// `missing` only: whether the target covers where the pattern was expected.
    pub covered: Option<bool>,
}

/// Highest-scored changes searched for the first divergence: about one page.
pub const DIVERGENCE_TOP: usize = 15;
/// Other candidates reported with the first divergence.
pub const DIVERGENCE_ALTERNATIVES: usize = 3;

/// A change placed in the target's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Divergence {
    /// Position of the change in [`Comparison::changes`].
    pub change: usize,
    /// Target event where the change shows; for `missing`, the event after which the
    /// pattern was expected (the aligned landmark, or the start of the capture).
    pub target_row: usize,
    /// Baseline counterpart: the event that differs, or the expected occurrence.
    pub baseline_row: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentSide {
    pub events: u64,
    pub warn: u64,
    /// Errors and fatal events.
    pub errors: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ComponentChange {
    pub name: String,
    pub baseline: Option<ComponentSide>,
    pub target: Option<ComponentSide>,
    /// Target errors minus scaled baseline errors.
    pub error_excess: f64,
    /// Target events over scaled baseline events (`None` when one side is absent).
    pub event_ratio: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SideStats {
    pub events: u64,
    pub severity: BTreeMap<String, u64>,
    pub patterns: usize,
    pub untracked_events: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    pub baseline: SideStats,
    pub target: SideStats,
    /// Factor applied to baseline counts to compare them with the target.
    pub scale: f64,
    pub scale_from_shared_patterns: bool,
    pub shared_patterns: usize,
    /// Every change, ordered by score (the caller pages it).
    pub changes: Vec<PatternChange>,
    pub changes_by_kind: BTreeMap<String, usize>,
    /// Components new, missing, or whose errors or volume changed.
    pub components: Vec<ComponentChange>,
    /// First target event of a new warning-or-worse pattern: where to start reading.
    pub first_new_problem: Option<usize>,
    /// Earliest point change among the [`DIVERGENCE_TOP`] highest-scored ones.
    pub first_divergence: Option<Divergence>,
    /// The next candidates in target order.
    pub divergence_alternatives: Vec<Divergence>,
    /// Patterns seen once on each side, in the same order, that align both runs.
    pub landmarks: usize,
    /// Comparability limits found in the data.
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy)]
struct SlotAcc {
    points: u64,
    min: (f64, usize),
    max: (f64, usize),
    sum: f64,
    first_zero: Option<usize>,
    prev: f64,
    non_decreasing: bool,
}

impl SlotAcc {
    fn new(v: f64, row: usize) -> Self {
        Self {
            points: 1,
            min: (v, row),
            max: (v, row),
            sum: v,
            first_zero: (v == 0.0).then_some(row),
            prev: v,
            non_decreasing: true,
        }
    }

    fn add(&mut self, v: f64, row: usize) {
        self.points += 1;
        if v < self.min.0 {
            self.min = (v, row);
        }
        if v > self.max.0 {
            self.max = (v, row);
        }
        self.sum += v;
        if v == 0.0 && self.first_zero.is_none() {
            self.first_zero = Some(row);
        }
        if v < self.prev {
            self.non_decreasing = false;
        }
        self.prev = v;
    }

    fn stats(&self) -> SlotStats {
        SlotStats {
            points: self.points,
            min: self.min,
            max: self.max,
            mean: self.sum / self.points as f64,
            first_zero: self.first_zero,
        }
    }

    /// A counter, position or clock: never decreases, and moves.
    fn is_counter(&self) -> bool {
        self.non_decreasing && self.max.0 > self.min.0
    }
}

/// Numbers of a message, in order: decimal numbers standing alone or followed by a short
/// unit (`120`, `-110`, `29.24s`, `5000ms`). Digits inside identifiers (`seg_00015`,
/// `0x1f`, `3f9a0c12`, `1920x1080`, `v1.2`) are not numbers.
pub fn numbers(message: &[u8]) -> Vec<f64> {
    let m = &message[..message.len().min(256)];
    let mut out = Vec::new();
    let mut i = 0;
    while i < m.len() && out.len() < MAX_VALUE_SLOTS {
        let glued = i > 0 && (m[i - 1].is_ascii_alphanumeric() || matches!(m[i - 1], b'_' | b'.'));
        if !m[i].is_ascii_digit() || glued {
            i += 1;
            continue;
        }
        let start = i;
        while i < m.len() && m[i].is_ascii_digit() {
            i += 1;
        }
        if i + 1 < m.len() && m[i] == b'.' && m[i + 1].is_ascii_digit() {
            i += 1;
            while i < m.len() && m[i].is_ascii_digit() {
                i += 1;
            }
        }
        let end = i;
        let mut j = i;
        while j < m.len() && (m[j].is_ascii_alphanumeric() || m[j] == b'_') {
            j += 1;
        }
        let suffix = &m[end..j];
        i = j;
        let unit = suffix.is_empty()
            || (suffix.len() <= 3
                && suffix.iter().all(u8::is_ascii_alphabetic)
                && !matches!(suffix[0], b'x' | b'X'));
        if !unit {
            continue;
        }
        let negative = start > 0
            && m[start - 1] == b'-'
            && (start < 2 || !m[start - 2].is_ascii_alphanumeric());
        if let Some(v) = std::str::from_utf8(&m[start..end])
            .ok()
            .and_then(|t| t.parse::<f64>().ok())
        {
            out.push(if negative { -v } else { v });
        }
    }
    out
}

struct Group {
    component: u32,
    severity: u8,
    occ: Occurrences,
    slots: Vec<SlotAcc>,
    /// Numeric attributes by name.
    attrs: Vec<(String, SlotAcc)>,
}

/// Numbers of an event's message. A JSON record is not its message: its numbers are read
/// from the message field only (numeric fields are tracked as attributes), so timestamps and
/// identifiers elsewhere in the record are not taken for values.
fn message_numbers(message: &[u8]) -> Vec<f64> {
    if message.first() != Some(&b'{') {
        return numbers(message);
    }
    let Ok(serde_json::Value::Object(object)) = serde_json::from_slice(message) else {
        return numbers(message);
    };
    JSON_MESSAGE_KEYS
        .iter()
        .find_map(|k| object.get(*k).and_then(|v| v.as_str()))
        .map_or_else(Vec::new, |text| numbers(text.as_bytes()))
}

impl Group {
    fn add_values(&mut self, index: &EventIndex, message: &[u8], row: usize) {
        for (i, v) in message_numbers(message).into_iter().enumerate() {
            if i < self.slots.len() {
                self.slots[i].add(v, row);
            } else {
                self.slots.push(SlotAcc::new(v, row));
            }
        }
        for (key, value) in index.event(row).attributes() {
            let v = match value {
                StoredAttr::Int(i) => i as f64,
                StoredAttr::Float(f) if f.is_finite() => f,
                _ => continue,
            };
            match self.attrs.iter().position(|(k, _)| k == key) {
                Some(i) => self.attrs[i].1.add(v, row),
                None if self.attrs.len() < MAX_ATTRIBUTE_SLOTS => {
                    self.attrs.push((key.to_owned(), SlotAcc::new(v, row)))
                }
                None => {}
            }
        }
    }
}

struct Side {
    groups: HashMap<u64, Group>,
    events: u64,
    untracked: u64,
    severity: BTreeMap<String, u64>,
    warnings: Vec<String>,
}

fn name_hash(name: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    h.finish()
}

fn collect(
    snapshot: &Snapshot,
    index: &EventIndex,
    query: &QuerySpec,
    cancel: &CancelToken,
) -> Result<Side> {
    let c = &index.columns;
    let mut names: HashMap<u32, u64> = HashMap::new();
    let mut groups: HashMap<u64, Group> = HashMap::new();
    let (mut events, mut untracked) = (0u64, 0u64);
    let mut severity: BTreeMap<String, u64> = BTreeMap::new();
    let warnings = for_each_match(snapshot, index, query, cancel, |row, message| {
        events += 1;
        let component = c.component[row];
        let sev = c.severity[row];
        *severity
            .entry(
                severity_from_code(sev)
                    .map_or("none", |s| s.as_str())
                    .to_owned(),
            )
            .or_default() += 1;
        let component_hash = *names.entry(component).or_insert_with(|| {
            if component == NONE_U32 {
                0
            } else {
                name_hash(index.strings.get(component))
            }
        });
        let key =
            template_key(0, c.template[row]) ^ component_hash ^ u64::from(sev).rotate_left(56);
        let len = groups.len();
        match groups.get_mut(&key) {
            Some(g) => {
                g.occ.count += 1;
                g.occ.last = row;
                g.add_values(index, message, row);
            }
            None if len < MAX_PATTERNS => {
                let mut g = Group {
                    component,
                    severity: sev,
                    occ: Occurrences {
                        count: 1,
                        first: row,
                        last: row,
                    },
                    slots: Vec::new(),
                    attrs: Vec::new(),
                };
                g.add_values(index, message, row);
                groups.insert(key, g);
            }
            None => untracked += 1,
        }
        Ok(())
    })?;
    Ok(Side {
        groups,
        events,
        untracked,
        severity,
        warnings,
    })
}

fn component_name(index: &EventIndex, id: u32) -> Option<String> {
    (id != NONE_U32).then(|| index.strings.get(id).to_owned())
}

/// Strength in [0, 1] of a count, saturating at `full`.
fn strength(count: f64, full: f64) -> f64 {
    ((1.0 + count).ln() / (1.0 + full).ln()).min(1.0)
}

fn score(kind: ChangeKind, severity: u8, target: f64, expected: f64) -> f64 {
    let w = severity_weight(severity);
    match kind {
        ChangeKind::New => w * (0.7 + 0.3 * strength(target, 20.0)),
        // A routine message that stops is a strong signal whatever its severity.
        ChangeKind::Missing => w.max(0.5) * (0.5 + 0.3 * strength(expected, 20.0)),
        ChangeKind::ReachesZero => w.max(0.5) * 0.9,
        ChangeKind::AboveRange | ChangeKind::BelowRange => {
            // `target` and `expected` carry the extreme values here.
            let ratio = if kind == ChangeKind::AboveRange {
                target / expected.max(f64::MIN_POSITIVE)
            } else {
                expected / target.max(f64::MIN_POSITIVE)
            };
            w.max(0.4) * (0.5 + 0.3 * (ratio.ln() / 16f64.ln()).clamp(0.0, 1.0))
        }
        ChangeKind::Shifted => w.max(0.3) * 0.5,
        ChangeKind::More | ChangeKind::Fewer => {
            let ratio = (target + 1.0) / (expected + 1.0);
            let s = (ratio.ln().abs() / 16f64.ln()).min(1.0);
            let factor = if kind == ChangeKind::More { 0.75 } else { 0.55 };
            w * factor * (0.5 + 0.5 * s)
        }
    }
}

/// The value change of one number between both sides, if any: kind, baseline row, target
/// row.
fn judge(bs: &SlotAcc, ts: &SlotAcc) -> Option<(ChangeKind, usize, usize)> {
    if bs.points < MIN_VALUE_POINTS || ts.points < MIN_VALUE_POINTS || ts.is_counter() {
        return None;
    }
    let (b, t) = (bs.stats(), ts.stats());
    if let (Some(zero), None) = (t.first_zero, b.first_zero)
        && b.min.0 > 0.0
    {
        return Some((ChangeKind::ReachesZero, b.min.1, zero));
    }
    if b.min.0 < 0.0 || t.min.0 < 0.0 {
        return None;
    }
    // A new extreme counts only beyond half the baseline's spread from its range: values
    // drawn from a wide range reach new extremes in every run.
    let margin = (b.max.0 - b.min.0) / 2.0;
    if b.max.0 > 0.0 && t.max.0 >= 2.0 * b.max.0 && t.max.0 > b.max.0 + margin {
        Some((ChangeKind::AboveRange, b.max.1, t.max.1))
    } else if b.min.0 > 0.0 && t.min.0 <= b.min.0 / 2.0 && t.min.0 < b.min.0 - margin {
        Some((ChangeKind::BelowRange, b.min.1, t.min.1))
    } else if b.mean > 0.0 && t.mean > 0.0 && t.mean / b.mean >= 2.0 {
        Some((ChangeKind::Shifted, b.max.1, t.max.1))
    } else if b.mean > 0.0 && t.mean > 0.0 && t.mean / b.mean <= 0.5 {
        Some((ChangeKind::Shifted, b.min.1, t.min.1))
    } else {
        None
    }
}

/// Value changes between the numbers (message numbers by position, numeric attributes by
/// name) of a pattern on both sides, one per number at most.
fn value_changes(b: &Group, t: &Group) -> Vec<(ChangeKind, ValueChange)> {
    let make = |slot, attribute: Option<&str>, bs: &SlotAcc, ts: &SlotAcc| {
        judge(bs, ts).map(|(kind, baseline_row, target_row)| {
            (
                kind,
                ValueChange {
                    slot,
                    attribute: attribute.map(str::to_owned),
                    baseline: bs.stats(),
                    target: ts.stats(),
                    baseline_row,
                    target_row,
                },
            )
        })
    };
    let mut out: Vec<(ChangeKind, ValueChange)> = b
        .slots
        .iter()
        .zip(&t.slots)
        .enumerate()
        .filter_map(|(slot, (bs, ts))| make(slot, None, bs, ts))
        .collect();
    for (key, bs) in &b.attrs {
        if let Some((_, ts)) = t.attrs.iter().find(|(k, _)| k == key) {
            out.extend(make(0, Some(key), bs, ts));
        }
    }
    out
}

fn components(
    baseline_index: &EventIndex,
    target_index: &EventIndex,
    base: &Side,
    target: &Side,
    scale: f64,
) -> Vec<ComponentChange> {
    let mut per: BTreeMap<String, (Option<ComponentSide>, Option<ComponentSide>)> = BTreeMap::new();
    for (index, side, is_target) in [(baseline_index, base, false), (target_index, target, true)] {
        for g in side.groups.values() {
            let Some(name) = component_name(index, g.component) else {
                continue;
            };
            let entry = per.entry(name).or_default();
            let slot = if is_target {
                &mut entry.1
            } else {
                &mut entry.0
            };
            let s = slot.get_or_insert(ComponentSide {
                events: 0,
                warn: 0,
                errors: 0,
            });
            s.events += g.occ.count;
            match g.severity {
                4 => s.warn += g.occ.count,
                5 | 6 => s.errors += g.occ.count,
                _ => {}
            }
        }
    }
    let mut out: Vec<ComponentChange> = per
        .into_iter()
        .filter_map(|(name, (b, t))| {
            let (be, bx) = b.as_ref().map_or((0.0, 0.0), |s| {
                (s.events as f64 * scale, s.errors as f64 * scale)
            });
            let (te, tx) = t
                .as_ref()
                .map_or((0.0, 0.0), |s| (s.events as f64, s.errors as f64));
            let error_excess = tx - bx;
            let event_ratio = (b.is_some() && t.is_some()).then(|| (te + 1.0) / (be + 1.0));
            let changed = b.is_none()
                || t.is_none()
                || error_excess.abs() >= MIN_DIFFERENCE
                    && ((tx + 1.0) / (bx + 1.0)).ln().abs() >= 2f64.ln()
                || event_ratio.is_some_and(|r| {
                    r.ln().abs() >= MIN_RATIO.ln() && (te - be).abs() >= MIN_DIFFERENCE
                });
            changed.then_some(ComponentChange {
                name,
                baseline: b,
                target: t,
                error_excess,
                event_ratio,
            })
        })
        .collect();
    let weight = |c: &ComponentChange| -> f64 {
        let presence = if c.baseline.is_none() || c.target.is_none() {
            1.0
        } else {
            0.0
        };
        c.error_excess.abs() * 2.0 + presence * 10.0 + c.event_ratio.map_or(0.0, |r| r.ln().abs())
    };
    out.sort_by(|a, b| weight(b).total_cmp(&weight(a)).then(a.name.cmp(&b.name)));
    out
}

/// Compares `target` with `baseline`, both filtered by `query` (its order, page and cursor
/// are ignored).
pub fn compare(
    baseline: &OpenedIndex,
    target: &OpenedIndex,
    query: &QuerySpec,
    cancel: &CancelToken,
) -> Result<Comparison> {
    if baseline.snapshot.id == target.snapshot.id {
        return Err(Error::InvalidQuery(
            "the baseline and the target are the same snapshot".into(),
        ));
    }
    let query = QuerySpec {
        limit: MAX_LIMIT.min(super::query::DEFAULT_LIMIT),
        cursor: None,
        ..query.clone()
    };
    let base = collect(&baseline.snapshot, &baseline.index, &query, cancel)?;
    let tgt = collect(&target.snapshot, &target.index, &query, cancel)?;

    let mut ratios: Vec<f64> = base
        .groups
        .iter()
        .filter_map(|(k, b)| {
            let t = tgt.groups.get(k)?;
            (b.occ.count >= MIN_SHARED_COUNT && t.occ.count >= MIN_SHARED_COUNT)
                .then(|| t.occ.count as f64 / b.occ.count as f64)
        })
        .collect();
    ratios.sort_by(f64::total_cmp);
    let shared = ratios.len();
    let event_ratio = if base.events == 0 {
        1.0
    } else {
        tgt.events as f64 / base.events as f64
    };
    let median = (shared >= MIN_SHARED_PATTERNS).then(|| ratios[shared / 2]);
    let agreeing = median.map_or(0, |m| {
        ratios
            .iter()
            .filter(|r| (*r / m).ln().abs() <= SCALE_AGREEMENT.ln())
            .count()
    });
    let (scale, from_shared) = match median {
        Some(m) if agreeing * 2 > shared => (m, true),
        _ => (event_ratio, false),
    };

    let mut changes = Vec::new();
    for (k, t) in &tgt.groups {
        let tc = t.occ.count as f64;
        match base.groups.get(k) {
            None => changes.push(PatternChange {
                kind: ChangeKind::New,
                component: component_name(&target.index, t.component),
                severity: t.severity,
                baseline: None,
                target: Some(t.occ),
                expected: 0.0,
                score: score(ChangeKind::New, t.severity, tc, 0.0),
                values: None,
                covered: None,
            }),
            Some(b) => {
                for (kind, values) in value_changes(b, t) {
                    let (bv, tv) = match kind {
                        ChangeKind::BelowRange => (values.baseline.min.0, values.target.min.0),
                        _ => (values.baseline.max.0, values.target.max.0),
                    };
                    changes.push(PatternChange {
                        kind,
                        component: component_name(&target.index, t.component),
                        severity: t.severity,
                        baseline: Some(b.occ),
                        target: Some(t.occ),
                        expected: b.occ.count as f64 * scale,
                        score: score(kind, t.severity, tv, bv),
                        values: Some(values),
                        covered: None,
                    });
                }
                let expected = b.occ.count as f64 * scale;
                let ratio = (tc + 1.0) / (expected + 1.0);
                let kind = if ratio >= MIN_RATIO {
                    ChangeKind::More
                } else if ratio <= 1.0 / MIN_RATIO {
                    ChangeKind::Fewer
                } else {
                    continue;
                };
                if (tc - expected).abs() < MIN_DIFFERENCE {
                    continue;
                }
                changes.push(PatternChange {
                    kind,
                    component: component_name(&target.index, t.component),
                    severity: t.severity,
                    baseline: Some(b.occ),
                    target: Some(t.occ),
                    expected,
                    score: score(kind, t.severity, tc, expected),
                    values: None,
                    covered: None,
                });
            }
        }
    }
    for (k, b) in &base.groups {
        if tgt.groups.contains_key(k) {
            continue;
        }
        let expected = b.occ.count as f64 * scale;
        if expected < MIN_EXPECTED_MISSING {
            continue;
        }
        changes.push(PatternChange {
            kind: ChangeKind::Missing,
            component: component_name(&baseline.index, b.component),
            severity: b.severity,
            baseline: Some(b.occ),
            target: None,
            expected,
            score: score(ChangeKind::Missing, b.severity, 0.0, expected),
            values: None,
            covered: None,
        });
    }
    let first_row = |c: &PatternChange| c.target.or(c.baseline).map_or(usize::MAX, |o| o.first);
    changes.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.kind.cmp(&b.kind))
            .then(first_row(a).cmp(&first_row(b)))
    });
    let mut changes_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for c in &changes {
        let name = serde_json::to_value(c.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        *changes_by_kind.entry(name).or_default() += 1;
    }
    let first_new_problem = changes
        .iter()
        .filter(|c| c.kind == ChangeKind::New && c.severity >= 4)
        .filter_map(|c| c.target.map(|o| o.first))
        .min();

    let marks = landmarks(&base, &tgt);
    let end = (0..target.index.len())
        .rev()
        .find_map(|r| time_of(&target.index, r));
    let mut placed = Vec::new();
    let mut uncovered = 0usize;
    for (i, c) in changes.iter_mut().enumerate() {
        let at = match (c.kind, &c.values, c.target, c.baseline) {
            (ChangeKind::New, _, Some(t), _) => Some((t.first, None)),
            (
                ChangeKind::ReachesZero | ChangeKind::AboveRange | ChangeKind::BelowRange,
                Some(v),
                _,
                _,
            ) => Some((v.target_row, Some(v.baseline_row))),
            (ChangeKind::Missing, _, _, Some(b)) => {
                let expected = place_missing(&baseline.index, &target.index, &marks, end, b.first);
                c.covered = Some(expected.is_some());
                if expected.is_none() && i < DIVERGENCE_TOP {
                    uncovered += 1;
                }
                expected.map(|row| (row, Some(b.first)))
            }
            _ => None,
        };
        if let (true, Some((target_row, baseline_row))) = (i < DIVERGENCE_TOP, at) {
            placed.push(Divergence {
                change: i,
                target_row,
                baseline_row,
            });
        }
    }
    placed.sort_by_key(|d| (d.target_row, d.change));
    let first_divergence = placed.first().copied();
    let divergence_alternatives: Vec<Divergence> = placed
        .iter()
        .skip(1)
        .take(DIVERGENCE_ALTERNATIVES)
        .copied()
        .collect();

    let mut notes = Vec::new();
    if uncovered > 0 {
        notes.push(format!(
            "{uncovered} missing pattern(s) were expected where the target has no events: the target capture stops earlier, so their absence is not evidence"
        ));
    }
    if marks.is_empty() && changes.iter().any(|c| c.kind == ChangeKind::Missing) {
        notes.push(
            "no pattern is seen exactly once in both sources: missing patterns are placed by their distance from the start of each capture".into(),
        );
    }
    if !from_shared && shared >= MIN_SHARED_PATTERNS {
        notes.push(format!(
            "the {shared} patterns frequent in both sources disagree on the scale (only {agreeing} within a factor of 2 of their median): counts are scaled by the event ratio ({event_ratio:.3}), and more/fewer changes are less reliable"
        ));
    } else if !from_shared {
        notes.push(format!(
            "only {shared} pattern(s) are frequent in both sources: counts are scaled by the event ratio ({event_ratio:.3}), and more/fewer changes are less reliable"
        ));
    } else if event_ratio > 0.0 && (scale / event_ratio).ln().abs() > 2f64.ln() {
        notes.push(format!(
            "the shared patterns scale by {scale:.3} but the event counts by {event_ratio:.3}: one source has many events the other lacks"
        ));
    }
    if baseline.meta.backend_id != target.meta.backend_id {
        notes.push(format!(
            "different formats ({} and {}): templates may not line up",
            baseline.meta.backend_id, target.meta.backend_id
        ));
    }
    let components = components(&baseline.index, &target.index, &base, &tgt, scale);
    let mut warnings = base.warnings;
    warnings.extend(tgt.warnings);
    for (side, s) in [("baseline", &base.untracked), ("target", &tgt.untracked)] {
        if *s > 0 {
            warnings.push(format!(
                "{side}: more than {MAX_PATTERNS} patterns; {s} event(s) of further patterns are only counted"
            ));
        }
    }
    Ok(Comparison {
        baseline: SideStats {
            events: base.events,
            severity: base.severity,
            patterns: base.groups.len(),
            untracked_events: base.untracked,
        },
        target: SideStats {
            events: tgt.events,
            severity: tgt.severity,
            patterns: tgt.groups.len(),
            untracked_events: tgt.untracked,
        },
        scale,
        scale_from_shared_patterns: from_shared,
        shared_patterns: shared,
        changes,
        changes_by_kind,
        components,
        first_new_problem,
        first_divergence,
        divergence_alternatives,
        landmarks: marks.len(),
        notes,
        warnings,
    })
}

/// Shared patterns seen exactly once on each side, as `(baseline row, target row)`: the
/// longest chain in the same order on both sides.
fn landmarks(base: &Side, tgt: &Side) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(usize, usize)> = base
        .groups
        .iter()
        .filter_map(|(k, b)| {
            let t = tgt.groups.get(k)?;
            (b.occ.count == 1 && t.occ.count == 1).then_some((b.occ.first, t.occ.first))
        })
        .collect();
    pairs.sort_unstable();
    // Longest increasing subsequence of the target rows, with its predecessors.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev = vec![usize::MAX; pairs.len()];
    for i in 0..pairs.len() {
        let pos = tails.partition_point(|&j| pairs[j].1 < pairs[i].1);
        if pos > 0 {
            prev[i] = tails[pos - 1];
        }
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }
    let mut chain = Vec::with_capacity(tails.len());
    let mut i = tails.last().copied().unwrap_or(usize::MAX);
    while i != usize::MAX {
        chain.push(pairs[i]);
        i = prev[i];
    }
    chain.reverse();
    chain
}

/// Time of an event as `(domain, ordered value)`, if it has one.
fn time_of(index: &EventIndex, row: usize) -> Option<(u16, i128)> {
    let d = index.columns.time_domain[row];
    (d != crate::store::index::NONE_U16).then(|| {
        (
            d,
            index.domains[usize::from(d)].order_value(index.columns.time_key[row]),
        )
    })
}

/// Where a baseline pattern first seen at `row` is expected in the target: after the
/// landmark that precedes it, at the same distance (in time when both sides have it, in
/// events otherwise). `None` when the target ends (`target_end`: its last time) before that
/// point.
fn place_missing(
    baseline: &EventIndex,
    target: &EventIndex,
    marks: &[(usize, usize)],
    target_end: Option<(u16, i128)>,
    row: usize,
) -> Option<usize> {
    if target.is_empty() || baseline.is_empty() {
        return None;
    }
    let (b0, t0) = match marks.partition_point(|m| m.0 <= row) {
        0 => (0, 0),
        n => marks[n - 1],
    };
    let scale = target.len() as f64 / baseline.len() as f64;
    let estimate = t0 + ((row - b0) as f64 * scale).round() as usize;
    let last = target.len() - 1;
    let times = (
        time_of(baseline, b0),
        time_of(baseline, row),
        time_of(target, t0),
        target_end,
    );
    if let (Some((db, tb0)), Some((dr, tr)), Some((dt, tt0)), Some((de, te))) = times
        && db == dr
        && dt == de
    {
        return (te >= tt0 + (tr - tb0)).then_some(estimate.min(last));
    }
    (estimate <= last).then_some(estimate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_skip_identifiers_and_keep_units() {
        assert_eq!(
            numbers(b"seg_00015.m4s downloaded in 120ms, buffer 29.24s err=-110"),
            [120.0, 29.24, -110.0]
        );
        assert!(numbers(b"id 3f9a0c12 addr 0x1f mode 1920x1080p60 v1.2 a692").is_empty());
        assert_eq!(numbers(b"pool 20/20 waiters=7"), [20.0, 20.0, 7.0]);
        assert_eq!(numbers(b"1 2 3 4 5 6").len(), MAX_VALUE_SLOTS);
    }

    #[test]
    fn json_records_give_the_numbers_of_their_message_only() {
        let record = br#"{"duration_ms":31,"msg":"retry 3 of 5","trace_id":"89021034","ts":"2026-11-20T09:00:02.389Z"}"#;
        assert_eq!(message_numbers(record), [3.0, 5.0]);
        assert!(
            message_numbers(br#"{"msg":"cache miss","ts":"2026-11-20T09:00:02.389Z"}"#).is_empty()
        );
        assert_eq!(message_numbers(b"plain 42 line"), [42.0]);
    }
}
