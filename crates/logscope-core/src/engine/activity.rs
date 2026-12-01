//! Activity histograms and explainable activity anomalies (spec sections 7.3 and 8.4, M7,
//! ADR-0018).
//!
//! Times are bucketed on the dominant clock: the group of comparable time domains holding
//! the most events. Events on another clock or without time are counted, never placed. The
//! bucket width adapts to the span: the smallest round width (1 ms to 7 days) giving at most
//! the requested number of buckets; a bucket is a time range, never presented as an instant.
//!
//! Anomalies are observations with their evidence events, never causes:
//! - `burst`: buckets of a component far above its own robust baseline (median and MAD of
//!   its active span, with a Poisson floor), for components active in at least 30 % of
//!   their span (occasional clusters are not bursts);
//! - `rate_change`: the best split of a component's series into a before and an after whose
//!   rates differ by 4x or more relative to the whole source (base-rate correction: a global
//!   verbosity change is not reported), with a significance check;
//! - `silence`: a component that logged regularly, then stopped for a run of buckets during
//!   which other components kept logging (a capture that ends or stops for everyone is not
//!   a silence);
//! - `new_pattern`: a message template first seen after the first quarter of the span:
//!   warnings and errors, or a new message of an already active component;
//! - `broken_sequence`: within a component, a message usually followed (in at least 95 % of
//!   at least 20 occurrences) by another one among its next 5 events and before it repeats,
//!   here not followed by it although the component kept logging (occurrences near the end
//!   of the capture are not judged).

use std::collections::{HashMap, HashSet};

use logscope_model::{CancelToken, Result, Severity};
use serde::Serialize;

use super::raw::RawReader;
use super::relevance::{combine, rarity, severity_weight, template_key};
use crate::ingest::Snapshot;
use crate::store::index::{EventIndex, NONE_U16, NONE_U32, TimeKind, severity_from_code};

pub const DEFAULT_BUCKETS: u32 = 60;
pub const MAX_BUCKETS: u32 = 500;
/// Components examined for anomalies (the busiest); the others are counted as skipped.
pub const MAX_COMPONENTS: usize = 2_000;
/// Timed events a component needs to be examined.
pub const MIN_COMPONENT_EVENTS: u64 = 20;
pub const MAX_ANOMALIES: usize = 200;
const MAX_TEMPLATES: usize = 200_000;
const MAX_NEW_PATTERNS: usize = 30;
const NICE_MS: &[i128] = &[
    1,
    2,
    5,
    10,
    20,
    50,
    100,
    200,
    500,
    1_000,
    2_000,
    5_000,
    10_000,
    15_000,
    30_000,
    60_000,
    120_000,
    300_000,
    600_000,
    900_000,
    1_800_000,
    3_600_000,
    7_200_000,
    10_800_000,
    21_600_000,
    43_200_000,
    86_400_000,
    172_800_000,
    604_800_000,
];
const MS: i128 = 1_000_000;

/// The time frame of a source: dominant clock, origin and bucket width.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Frame {
    pub width_ms: f64,
    pub buckets: usize,
    /// First timed event of the dominant clock (the histogram's origin is its bucket).
    pub first_row: usize,
    pub timed_events: u64,
    pub untimed_events: u64,
    pub other_clock_events: u64,
    #[serde(skip)]
    start: i128,
    #[serde(skip)]
    width: i128,
    #[serde(skip)]
    chosen: Vec<bool>,
}

impl Frame {
    /// Bucket of a row, or `None` when it has no time on the dominant clock.
    fn bucket(&self, index: &EventIndex, row: usize) -> Option<usize> {
        let d = index.columns.time_domain[row];
        if d == NONE_U16 || !self.chosen[usize::from(d)] {
            return None;
        }
        let v = index.domains[usize::from(d)].order_value(index.columns.time_key[row]);
        Some((((v - self.start) / self.width) as usize).min(self.buckets - 1))
    }

    /// Milliseconds from the origin to the start of a bucket.
    pub fn offset_ms(&self, bucket: usize) -> f64 {
        bucket as f64 * self.width_ms
    }
}

fn domain_key(index: &EventIndex, d: usize) -> (TimeKind, u32, bool) {
    let dom = &index.domains[d];
    (dom.kind, dom.clock, dom.has_date)
}

/// Builds the frame, or `None` when no event has a time.
pub fn frame(
    index: &EventIndex,
    target_buckets: u32,
    cancel: &CancelToken,
) -> Result<Option<Frame>> {
    let c = &index.columns;
    let mut per_domain = vec![0u64; index.domains.len()];
    let mut untimed = 0u64;
    for (row, &d) in c.time_domain.iter().enumerate() {
        if row % 262_144 == 0 {
            cancel.check()?;
        }
        if d == NONE_U16 {
            untimed += 1;
        } else {
            per_domain[usize::from(d)] += 1;
        }
    }
    let mut groups: HashMap<(TimeKind, u32, bool), u64> = HashMap::new();
    for (d, n) in per_domain.iter().enumerate() {
        *groups.entry(domain_key(index, d)).or_default() += n;
    }
    let Some((key, timed)) = groups
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
    else {
        return Ok(None);
    };
    let chosen: Vec<bool> = (0..index.domains.len())
        .map(|d| domain_key(index, d) == key)
        .collect();
    let (mut min, mut max, mut first_row) = (i128::MAX, i128::MIN, 0);
    for row in 0..index.len() {
        let d = c.time_domain[row];
        if d == NONE_U16 || !chosen[usize::from(d)] {
            continue;
        }
        let v = index.domains[usize::from(d)].order_value(c.time_key[row]);
        if v < min {
            min = v;
            first_row = row;
        }
        max = max.max(v);
    }
    let target = i128::from(target_buckets.clamp(1, MAX_BUCKETS));
    let span = max - min;
    let raw = (span / target).max(1);
    let width = NICE_MS
        .iter()
        .map(|ms| ms * MS)
        .find(|w| *w * target > span)
        .unwrap_or_else(|| (raw / (1_000 * MS) + 1) * 1_000 * MS);
    let start = min.div_euclid(width) * width;
    let buckets = ((max - start) / width + 1) as usize;
    Ok(Some(Frame {
        width_ms: (width as f64) / 1e6,
        buckets,
        first_row,
        timed_events: timed,
        untimed_events: untimed,
        other_clock_events: index.len() as u64 - timed - untimed,
        start,
        width,
        chosen,
    }))
}

/// One bucket of a histogram.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Bucket {
    pub events: u64,
    pub warn: u64,
    /// Errors and fatal events.
    pub error: u64,
    pub first_row: Option<usize>,
    pub last_row: Option<usize>,
}

impl Bucket {
    fn add(&mut self, row: usize, severity: Option<Severity>) {
        self.events += 1;
        match severity {
            Some(Severity::Warn) => self.warn += 1,
            Some(Severity::Error | Severity::Fatal) => self.error += 1,
            _ => {}
        }
        self.first_row.get_or_insert(row);
        self.last_row = Some(row);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Activity {
    pub frame: Frame,
    pub buckets: Vec<Bucket>,
    /// Events counted (the selected components only, when a filter is given).
    pub events: u64,
    pub warnings: Vec<String>,
}

/// Histogram of a source, or of some of its components (exact names).
pub fn activity(
    index: &EventIndex,
    components: &[String],
    target_buckets: u32,
    cancel: &CancelToken,
) -> Result<Option<Activity>> {
    let Some(frame) = frame(index, target_buckets, cancel)? else {
        return Ok(None);
    };
    let mut warnings = Vec::new();
    let mut ids = Vec::new();
    for name in components {
        match index.strings.lookup(name) {
            Some(id) => ids.push(id),
            None => warnings.push(format!("no component named `{name}` in this source")),
        }
    }
    let mut buckets = vec![Bucket::default(); frame.buckets];
    let mut events = 0;
    let c = &index.columns;
    for row in 0..index.len() {
        if row % 262_144 == 0 {
            cancel.check()?;
        }
        if !components.is_empty() && !ids.contains(&c.component[row]) {
            continue;
        }
        if let Some(b) = frame.bucket(index, row) {
            buckets[b].add(row, severity_from_code(c.severity[row]));
            events += 1;
        }
    }
    clock_warnings(&frame, &mut warnings);
    Ok(Some(Activity {
        frame,
        buckets,
        events,
        warnings,
    }))
}

/// One ASCII character per value, from ` ` (zero) to `#` (the maximum); any non-zero value
/// is at least `.`, so that a silence stays visible next to low activity.
pub fn sparkline(values: &[u64]) -> String {
    const LEVELS: &[u8] = b" .:-=+*#";
    let max = values.iter().copied().max().unwrap_or(0);
    values
        .iter()
        .map(|&v| {
            if v == 0 || max == 0 {
                ' '
            } else {
                let i = 1 + ((v as f64 / max as f64) * (LEVELS.len() - 2) as f64).round() as usize;
                LEVELS[i.min(LEVELS.len() - 1)] as char
            }
        })
        .collect()
}

fn clock_warnings(frame: &Frame, warnings: &mut Vec<String>) {
    if frame.untimed_events > 0 {
        warnings.push(format!(
            "{} event(s) without a time are not placed",
            frame.untimed_events
        ));
    }
    if frame.other_clock_events > 0 {
        warnings.push(format!(
            "{} event(s) on another clock are not placed",
            frame.other_clock_events
        ));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    Burst,
    RateChange,
    Silence,
    NewPattern,
    BrokenSequence,
}

/// Events of the same component examined after a message.
pub const SEQUENCE_WINDOW: usize = 5;
/// Occurrences a message needs before its usual successor is trusted.
pub const SEQUENCE_MIN_OCCURRENCES: usize = 20;
/// Share of occurrences followed by the successor for a rule.
pub const SEQUENCE_MIN_SHARE: f64 = 0.95;
const MAX_BROKEN_SEQUENCES: usize = 30;
/// Events kept for sequence detection (8 bytes each): beyond, later events are not examined
/// for broken sequences and a warning says so, so that memory stays bounded (ADR-0022).
pub const MAX_SEQUENCE_EVENTS: usize = 32 << 20;

/// Broken sequences of one component's events (`stream`: rows in file order with their
/// template keys folded to 32 bits).
fn broken_sequences(
    name: &Option<String>,
    stream: &[(u32, u32)],
    frame: &Frame,
    bucket_of: &dyn Fn(usize) -> usize,
    out: &mut Vec<Anomaly>,
) {
    let mut positions: HashMap<u32, Vec<u32>> = HashMap::new();
    for (p, (_, key)) in stream.iter().enumerate() {
        positions.entry(*key).or_default().push(p as u32);
    }
    let mut seen = HashSet::new();
    for (key, occurrences) in &positions {
        // The events after an occurrence, up to the next occurrence of the same message and
        // at most the window; judged only when that span is complete (not cut by the end of
        // the capture).
        let span = |i: usize| -> Option<std::ops::Range<usize>> {
            let p = occurrences[i] as usize;
            let limit = p + 1 + SEQUENCE_WINDOW;
            let end = occurrences
                .get(i + 1)
                .map_or(usize::MAX, |n| *n as usize)
                .min(limit);
            (end <= stream.len()).then_some(p + 1..end)
        };
        let judged: Vec<(usize, std::ops::Range<usize>)> = (0..occurrences.len())
            .filter_map(|i| span(i).map(|r| (occurrences[i] as usize, r)))
            .collect();
        if judged.len() < SEQUENCE_MIN_OCCURRENCES {
            continue;
        }
        let mut follows: HashMap<u32, usize> = HashMap::new();
        for (_, range) in &judged {
            seen.clear();
            for (_, next) in &stream[range.clone()] {
                if next != key && seen.insert(*next) {
                    *follows.entry(*next).or_default() += 1;
                }
            }
        }
        let Some((successor, n)) = follows
            .iter()
            .filter(|(_, n)| (**n as f64) >= SEQUENCE_MIN_SHARE * judged.len() as f64)
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        else {
            continue;
        };
        if *n == judged.len() {
            continue;
        }
        let broken: Vec<usize> = judged
            .iter()
            .filter(|(_, range)| !stream[range.clone()].iter().any(|(_, k)| k == successor))
            .map(|(p, _)| *p)
            .collect();
        let share = *n as f64 / judged.len() as f64;
        // The broken occurrence and the event that followed it instead.
        let (first_row, next_row) = (
            stream[broken[0]].0 as usize,
            stream[broken[0] + 1].0 as usize,
        );
        let evidence = vec![first_row, next_row];
        out.push(Anomaly {
            kind: AnomalyKind::BrokenSequence,
            component: name.clone(),
            from_bucket: bucket_of(first_row),
            to_bucket: (bucket_of(next_row) + 1).min(frame.buckets),
            observed: broken.len() as f64,
            baseline: judged.len() as f64,
            score: (share * (judged.len() as f64 / 50.0).min(1.0)).clamp(0.0, 1.0),
            evidence,
            reason: format!(
                "this message is followed within the component's next {SEQUENCE_WINDOW} events by the same other message in {n} of {} cases ({:.0} %); not here{}",
                judged.len(),
                share * 100.0,
                if broken.len() > 1 {
                    format!(" ({} times, the first shown)", broken.len())
                } else {
                    String::new()
                }
            ),
        });
    }
}

/// An observation, with the events that support it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Anomaly {
    pub kind: AnomalyKind,
    pub component: Option<String>,
    /// Buckets covered: `from` included, `to` excluded.
    pub from_bucket: usize,
    pub to_bucket: usize,
    /// Events per bucket observed in the anomaly, and in its baseline.
    pub observed: f64,
    pub baseline: f64,
    /// Strength in [0, 1]; never a probability of causality.
    pub score: f64,
    /// Rows of the supporting events, in file order.
    pub evidence: Vec<usize>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Anomalies {
    pub frame: Frame,
    pub anomalies: Vec<Anomaly>,
    pub components_examined: usize,
    pub components_skipped: usize,
    pub warnings: Vec<String>,
}

struct Series {
    cells: Vec<Bucket>,
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

fn duration(ms: f64) -> String {
    if ms >= 3_600_000.0 {
        format!("{:.1} h", ms / 3_600_000.0)
    } else if ms >= 60_000.0 {
        format!("{:.1} min", ms / 60_000.0)
    } else if ms >= 1_000.0 {
        format!("{:.1} s", ms / 1_000.0)
    } else {
        format!("{ms:.0} ms")
    }
}

fn bursts(name: &Option<String>, s: &Series, frame: &Frame, out: &mut Vec<Anomaly>) {
    let active: Vec<usize> = (0..s.cells.len())
        .filter(|b| s.cells[*b].events > 0)
        .collect();
    let (Some(&fb), Some(&lb)) = (active.first(), active.last()) else {
        return;
    };
    // A component that logs in occasional clusters has no baseline to burst from.
    if lb - fb + 1 < 10 || (active.len() as f64) < 0.3 * (lb - fb + 1) as f64 {
        return;
    }
    let mut values: Vec<f64> = s.cells[fb..=lb].iter().map(|c| c.events as f64).collect();
    let m = median(&mut values);
    let mut dev: Vec<f64> = values.iter().map(|v| (v - m).abs()).collect();
    let mad = median(&mut dev);
    let sigma = (1.4826 * mad).max(m.sqrt()).max(1.0);
    let threshold = (m + 6.0 * sigma).max(10.0).max(3.0 * m.max(1.0));
    let mut b = fb;
    while b <= lb {
        if (s.cells[b].events as f64) < threshold {
            b += 1;
            continue;
        }
        let from = b;
        while b <= lb && s.cells[b].events as f64 >= threshold {
            b += 1;
        }
        let run = &s.cells[from..b];
        let peak = run.iter().map(|c| c.events).max().unwrap_or(0) as f64;
        let events: u64 = run.iter().map(|c| c.events).sum();
        out.push(Anomaly {
            kind: AnomalyKind::Burst,
            component: name.clone(),
            from_bucket: from,
            to_bucket: b,
            observed: peak,
            baseline: m,
            score: ((peak / (m + 1.0)).ln() / 100f64.ln()).clamp(0.0, 1.0),
            evidence: [run[0].first_row, run[run.len() - 1].last_row]
                .into_iter()
                .flatten()
                .collect(),
            reason: format!(
                "{events} event(s) in {} (peak {peak:.0} per {}), against a median of {m:.1} per {}",
                duration(frame.width_ms * (b - from) as f64),
                duration(frame.width_ms),
                duration(frame.width_ms)
            ),
        });
    }
}

fn rate_change(
    name: &Option<String>,
    s: &Series,
    source: &[u64],
    frame: &Frame,
    out: &mut Vec<Anomaly>,
) {
    let n = s.cells.len();
    let side = (n / 10).max(5);
    if n < 2 * side {
        return;
    }
    let prefix = |v: &mut dyn Iterator<Item = u64>| {
        let mut p = vec![0u64];
        for x in v {
            p.push(p.last().unwrap() + x);
        }
        p
    };
    let pc = prefix(&mut s.cells.iter().map(|c| c.events));
    let ps = prefix(&mut source.iter().copied());
    let mut best: Option<(f64, usize, f64, f64, f64)> = None;
    for k in side..=n - side {
        let (cb, ca) = (pc[k], pc[n] - pc[k]);
        if cb == 0 || ca == 0 || cb.max(ca) < MIN_COMPONENT_EVENTS {
            continue;
        }
        let (lb, la) = (k as f64, (n - k) as f64);
        let before = cb as f64 / lb;
        let after = ca as f64 / la;
        let sb = (ps[k] - cb) as f64 / lb;
        let sa = ((ps[n] - pc[n]) - (ps[k] - cb)) as f64 / la;
        let ratio_c = (after + 0.5) / (before + 0.5);
        let ratio_s = (sa + 0.5) / (sb + 0.5);
        let rel = ratio_c / ratio_s;
        let expected = before * ratio_s * la;
        let z = (ca as f64 - expected) / (expected + 1.0).sqrt();
        if rel.ln().abs() >= 4f64.ln()
            && z.abs() >= 5.0
            && best.is_none_or(|b| rel.ln().abs() > b.0.ln().abs())
        {
            best = Some((rel, k, before, after, ratio_s));
        }
    }
    let Some((rel, k, before, after, ratio_s)) = best else {
        return;
    };
    let last_before = s.cells[..k].iter().rev().find_map(|c| c.last_row);
    let first_after = s.cells[k..].iter().find_map(|c| c.first_row);
    let others = if (ratio_s - 1.0).abs() < 0.25 {
        "the other components' rate stayed about the same".to_owned()
    } else {
        format!("the other components' rate changed {ratio_s:.1}x")
    };
    out.push(Anomaly {
        kind: AnomalyKind::RateChange,
        component: name.clone(),
        from_bucket: k,
        to_bucket: n,
        observed: after,
        baseline: before,
        score: (rel.ln().abs() / 50f64.ln()).clamp(0.0, 1.0),
        evidence: [last_before, first_after].into_iter().flatten().collect(),
        reason: format!(
            "{before:.1} -> {after:.1} event(s) per {} from +{}, {rel:.1}x relative to the source; {others}",
            duration(frame.width_ms),
            duration(frame.offset_ms(k))
        ),
    });
}

fn silence(
    name: &Option<String>,
    s: &Series,
    source: &[u64],
    frame: &Frame,
    out: &mut Vec<Anomaly>,
) {
    let n = s.cells.len();
    let Some(fb) = s.cells.iter().position(|c| c.events > 0) else {
        return;
    };
    let mut best: Option<Anomaly> = None;
    let mut b = fb;
    while b < n {
        if s.cells[b].events > 0 {
            b += 1;
            continue;
        }
        let k = b;
        while b < n && s.cells[b].events == 0 {
            b += 1;
        }
        let (run_len, base) = (b - k, &s.cells[fb..k]);
        let active = base.iter().filter(|c| c.events > 0).count();
        if active < 8 || (active as f64) < 0.6 * base.len() as f64 {
            continue;
        }
        let (mut longest, mut current) = (0, 0);
        for c in base {
            current = if c.events == 0 { current + 1 } else { 0 };
            longest = longest.max(current);
        }
        if run_len < (3 * (longest + 1)).max(5) {
            continue;
        }
        let others_active = (k..b).filter(|i| source[*i] > s.cells[*i].events).count();
        if (others_active as f64) < 0.8 * run_len as f64 {
            continue;
        }
        let rate = base.iter().map(|c| c.events).sum::<u64>() as f64 / base.len() as f64;
        let expected = rate * run_len as f64;
        let score = ((1.0 + expected).ln() / 200f64.ln()).clamp(0.0, 1.0);
        if best.as_ref().is_some_and(|a| a.score >= score) {
            continue;
        }
        let last_before = base.iter().rev().find_map(|c| c.last_row);
        let first_after = s.cells[b..].iter().find_map(|c| c.first_row);
        let until = if b == n {
            ", until the end of the capture".to_owned()
        } else {
            format!(", then resumed at +{}", duration(frame.offset_ms(b)))
        };
        best = Some(Anomaly {
            kind: AnomalyKind::Silence,
            component: name.clone(),
            from_bucket: k,
            to_bucket: b,
            observed: 0.0,
            baseline: rate,
            score,
            evidence: [last_before, first_after].into_iter().flatten().collect(),
            reason: format!(
                "logged in {active} of {} buckets ({rate:.1} per {}), then nothing for {} from +{} while other components kept logging{until} (about {expected:.0} event(s) expected); a silence can also come from a log level change",
                base.len(),
                duration(frame.width_ms),
                duration(frame.width_ms * run_len as f64),
                duration(frame.offset_ms(k)),
            ),
        });
    }
    out.extend(best);
}

struct TemplateStat {
    first_row: usize,
    last_row: usize,
    first_bucket: usize,
    count: u64,
    severity: u8,
    component: u32,
}

/// Activity anomalies of a source.
pub fn anomalies(
    snapshot: &Snapshot,
    index: &EventIndex,
    target_buckets: u32,
    cancel: &CancelToken,
) -> Result<Option<Anomalies>> {
    let Some(frame) = frame(index, target_buckets, cancel)? else {
        return Ok(None);
    };
    let mut warnings = Vec::new();
    clock_warnings(&frame, &mut warnings);
    let c = &index.columns;
    let mut totals: HashMap<u32, u64> = HashMap::new();
    for (row, &comp) in c.component.iter().enumerate() {
        if row % 262_144 == 0 {
            cancel.check()?;
        }
        if frame.bucket(index, row).is_some() {
            *totals.entry(comp).or_default() += 1;
        }
    }
    let mut eligible: Vec<(u32, u64)> = totals
        .iter()
        .filter(|(_, n)| **n >= MIN_COMPONENT_EVENTS)
        .map(|(k, n)| (*k, *n))
        .collect();
    eligible.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let skipped = totals.len() - eligible.len().min(MAX_COMPONENTS);
    eligible.truncate(MAX_COMPONENTS);
    let slot: HashMap<u32, usize> = eligible
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (*k, i))
        .collect();
    let mut series: Vec<Series> = eligible
        .iter()
        .map(|_| Series {
            cells: vec![Bucket::default(); frame.buckets],
        })
        .collect();
    let mut source = vec![0u64; frame.buckets];
    let mut templates: HashMap<u64, TemplateStat> = HashMap::new();
    // Template keys of each examined component's events, for sequences. Rows beyond u32 or
    // beyond MAX_SEQUENCE_EVENTS are not kept.
    let mut streams: Vec<Vec<(u32, u32)>> = vec![Vec::new(); eligible.len()];
    let mut stream_events = 0usize;
    let mut sequences_cut = false;
    let mut reader = RawReader::new(snapshot)?;
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        let Some(b) = frame.bucket(index, row) else {
            continue;
        };
        source[b] += 1;
        let comp = c.component[row];
        if let Some(&i) = slot.get(&comp) {
            series[i].cells[b].add(row, severity_from_code(c.severity[row]));
        }
        let view = index.event(row);
        let raw = reader.read(view.byte_start(), view.byte_len())?;
        let message = &raw[view.message_offset().min(raw.len())..];
        let key = template_key(comp, message) ^ u64::from(c.severity[row]).rotate_left(56);
        if let Some(&i) = slot.get(&comp) {
            match u32::try_from(row) {
                Ok(r) if stream_events < MAX_SEQUENCE_EVENTS => {
                    streams[i].push((r, (key ^ (key >> 32)) as u32));
                    stream_events += 1;
                }
                _ => sequences_cut = true,
            }
        }
        let tracked = templates.len();
        match templates.get_mut(&key) {
            Some(t) => {
                t.count += 1;
                t.last_row = row;
            }
            None if tracked < MAX_TEMPLATES => {
                templates.insert(
                    key,
                    TemplateStat {
                        first_row: row,
                        last_row: row,
                        first_bucket: b,
                        count: 1,
                        severity: c.severity[row],
                        component: comp,
                    },
                );
            }
            None => {}
        }
    }
    reader.finish()?;

    let name_of = |id: u32| (id != NONE_U32).then(|| index.strings.get(id).to_owned());
    let mut found = Vec::new();
    if frame.buckets < 10 {
        warnings.push(format!(
            "only {} bucket(s): too short a span for activity anomalies",
            frame.buckets
        ));
    } else {
        for (i, (id, _)) in eligible.iter().enumerate() {
            let name = name_of(*id);
            bursts(&name, &series[i], &frame, &mut found);
            rate_change(&name, &series[i], &source, &frame, &mut found);
            silence(&name, &series[i], &source, &frame, &mut found);
        }
        // New patterns: first seen after the first quarter of the span.
        let baseline_end = (frame.buckets / 4).max(1);
        let active_before = |comp: u32| {
            slot.get(&comp).is_some_and(|i| {
                series[*i].cells[..baseline_end]
                    .iter()
                    .any(|c| c.events > 0)
            })
        };
        let mut new: Vec<Anomaly> = templates
            .values()
            .filter(|t| t.first_bucket >= baseline_end)
            .filter(|t| {
                severity_from_code(t.severity).is_some_and(|s| s >= Severity::Warn)
                    || active_before(t.component)
            })
            .map(|t| {
                let sev = severity_from_code(t.severity)
                    .map(|s| format!("{s:?}").to_lowercase())
                    .unwrap_or_else(|| "no severity".into());
                Anomaly {
                    kind: AnomalyKind::NewPattern,
                    component: name_of(t.component),
                    from_bucket: t.first_bucket,
                    to_bucket: frame.buckets,
                    observed: t.count as f64,
                    baseline: 0.0,
                    score: combine(&[
                        (0.6, Some(severity_weight(t.severity))),
                        (0.4, Some(rarity(t.count))),
                    ]),
                    evidence: if t.count > 1 {
                        vec![t.first_row, t.last_row]
                    } else {
                        vec![t.first_row]
                    },
                    reason: format!(
                        "new message ({sev}) first seen at +{}, {} occurrence(s), absent from the first {}",
                        duration(frame.offset_ms(t.first_bucket)),
                        t.count,
                        duration(frame.offset_ms(baseline_end))
                    ),
                }
            })
            .collect();
        new.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.evidence.cmp(&b.evidence))
        });
        if new.len() > MAX_NEW_PATTERNS {
            warnings.push(format!(
                "{} new patterns, the {MAX_NEW_PATTERNS} strongest kept (inspect patterns sort=rare for all)",
                new.len()
            ));
            new.truncate(MAX_NEW_PATTERNS);
        }
        found.extend(new);
        if sequences_cut {
            warnings.push(format!(
                "broken sequences examined on the first {MAX_SEQUENCE_EVENTS} events of the examined components only"
            ));
        }
        let bucket_of = |row: usize| frame.bucket(index, row).unwrap_or(0);
        let mut sequences = Vec::new();
        for (i, (id, _)) in eligible.iter().enumerate() {
            broken_sequences(
                &name_of(*id),
                &streams[i],
                &frame,
                &bucket_of,
                &mut sequences,
            );
        }
        sequences.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.evidence.cmp(&b.evidence))
        });
        if sequences.len() > MAX_BROKEN_SEQUENCES {
            warnings.push(format!(
                "{} broken sequences, the {MAX_BROKEN_SEQUENCES} strongest kept",
                sequences.len()
            ));
            sequences.truncate(MAX_BROKEN_SEQUENCES);
        }
        found.extend(sequences);
    }
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} component(s) not examined (fewer than {MIN_COMPONENT_EVENTS} timed events, or beyond the {MAX_COMPONENTS} busiest)"
        ));
    }
    found.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.evidence.first().cmp(&b.evidence.first()))
    });
    if found.len() > MAX_ANOMALIES {
        warnings.push(format!(
            "{} anomalies, the {MAX_ANOMALIES} strongest kept",
            found.len()
        ));
        found.truncate(MAX_ANOMALIES);
    }
    Ok(Some(Anomalies {
        frame,
        anomalies: found,
        components_examined: eligible.len(),
        components_skipped: skipped,
        warnings,
    }))
}
