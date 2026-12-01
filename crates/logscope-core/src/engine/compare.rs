//! Comparison of two sources: a baseline (a good run, or the capture before a fix) and a
//! target (the failing run, or the capture after) (spec section 16, M9; ADR-0025).
//!
//! Both sources are reduced to patterns keyed by component name, severity and message
//! template, so the key does not depend on either index. Counts of the baseline are scaled
//! to the target by the median ratio of the patterns frequent in both (robust to a flood of
//! errors in one run), or by the event ratio when they share too few. The changes are:
//!
//! - `new`: patterns absent from the baseline;
//! - `missing`: patterns of the baseline expected at least [`MIN_EXPECTED_MISSING`] times in
//!   the target and never seen there;
//! - `more` / `fewer`: patterns of both whose target count differs from the expected one by a
//!   factor of at least [`MIN_RATIO`] and by at least [`MIN_DIFFERENCE`] events.
//!
//! Changes are ordered by a deterministic score (severity, then strength of the change);
//! every change points to its first and last occurrence on each side. A difference is never
//! called a cause.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use logscope_model::{CancelToken, Error, Result};
use serde::Serialize;

use super::open::OpenedIndex;
use super::query::{MAX_LIMIT, QuerySpec, for_each_match};
use super::relevance::{severity_weight, template_key};
use crate::ingest::Snapshot;
use crate::store::index::{EventIndex, NONE_U32, severity_from_code};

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

/// How the scale is decided, reported with every comparison.
pub const SCALE_METHOD: &str = "median of target/baseline counts over the patterns seen at least 5 times on both sides (at least 3 such patterns), otherwise the ratio of matching events";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    New,
    Missing,
    More,
    Fewer,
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
    /// Comparability limits found in the data.
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

struct Group {
    component: u32,
    severity: u8,
    occ: Occurrences,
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
        let key = template_key(0, message) ^ component_hash ^ u64::from(sev).rotate_left(56);
        let len = groups.len();
        match groups.get_mut(&key) {
            Some(g) => {
                g.occ.count += 1;
                g.occ.last = row;
            }
            None if len < MAX_PATTERNS => {
                groups.insert(
                    key,
                    Group {
                        component,
                        severity: sev,
                        occ: Occurrences {
                            count: 1,
                            first: row,
                            last: row,
                        },
                    },
                );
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
        ChangeKind::More | ChangeKind::Fewer => {
            let ratio = (target + 1.0) / (expected + 1.0);
            let s = (ratio.ln().abs() / 16f64.ln()).min(1.0);
            let factor = if kind == ChangeKind::More { 0.75 } else { 0.55 };
            w * factor * (0.5 + 0.5 * s)
        }
    }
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
    let (scale, from_shared) = if shared >= MIN_SHARED_PATTERNS {
        (ratios[shared / 2], true)
    } else {
        (event_ratio, false)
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
            }),
            Some(b) => {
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

    let mut notes = Vec::new();
    if !from_shared {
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
        notes,
        warnings,
    })
}
