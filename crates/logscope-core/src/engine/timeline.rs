//! Timelines and conservative compression (spec sections 8 and 10.1, `timeline`).
//!
//! A timeline covers a window around one or more anchor events, on one of two axes:
//!
//! - time (default): a time window in the anchors' clock domain, in time order;
//! - records (`before_events` or `after_events`): the anchors' records with N records before
//!   and after them in the source's own order, for sources without timestamps (build and
//!   test outputs). No time is inferred: intervals are left out and a segmented record is
//!   kept whole.
//!
//! Three modes:
//!
//! - `raw`: every event of the window, in time order;
//! - `compact`: repetitions grouped (count, first/last, intervals, varying numbers kept with
//!   their extremes and first zero), errors and stack traces grouped only when identical, so
//!   a new error code stays visible; anchors always stand alone;
//! - `summary`: aggregates, frequent templates, first errors, profile metrics and state
//!   transitions, and the largest gaps.
//!
//! Every entry keeps the ids of its first and last events and the real number of
//! occurrences: grouping never makes an event unreachable.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use logscope_model::{CancelToken, Error, EventRef, Result, Severity};
use serde::{Deserialize, Serialize};

use super::query::{Around, QuerySpec, SortOrder, matching_rows, matching_rows_in};
use super::raw::RawReader;
use super::relevance::template_key;
use crate::ingest::Snapshot;
use crate::profiles::ProfileSet;
use crate::store::index::{EventIndex, NONE_U16, NONE_U32, severity_from_code};

pub const TIMELINE_SCHEMA_VERSION: u32 = 1;
/// Events a timeline window may hold; beyond, `RESOURCE_LIMIT` (narrow the window).
pub const MAX_TIMELINE_EVENTS: usize = 1_000_000;
pub const MAX_ANCHORS: usize = 10;
pub const DEFAULT_BEFORE_MS: u64 = 30_000;
pub const DEFAULT_AFTER_MS: u64 = 10_000;
pub const DEFAULT_MAX_GAP_MS: u64 = 10_000;
/// Record-order window when only one side is given.
pub const DEFAULT_BEFORE_EVENTS: u32 = 30;
pub const DEFAULT_AFTER_EVENTS: u32 = 20;
/// Records a record-order window may span on each side.
pub const MAX_WINDOW_EVENTS: u32 = 10_000;
const MAX_GAP_LIMIT_MS: u64 = 3_600_000;
/// Numeric fields considered per message (in its first 256 bytes).
const MAX_SLOTS: usize = 16;
/// Intervals kept per group for the median.
const MAX_INTERVALS: usize = 4_096;
const SUMMARY_COMPONENTS: usize = 15;
const SUMMARY_TEMPLATES: usize = 10;
const SUMMARY_ERRORS: usize = 10;
const SUMMARY_CHANGES: usize = 20;
const SUMMARY_GAPS: usize = 3;
/// Smallest gap reported by the summary.
const MIN_GAP_NANOS: i128 = 2_000_000_000;
/// Share of the first page given to the entries before the earliest anchor (1/4): the
/// anchor stays near the top, so a page cut by the byte cap still shows it and what follows.
const LEAD_DIVISOR: usize = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineMode {
    Raw,
    #[default]
    Compact,
    Summary,
}

/// A timeline request. `query` holds the filters and terms; its window, order, page size and
/// cursor are ignored (the timeline sets its own).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TimelineSpec {
    pub schema_version: u32,
    pub anchors: Vec<String>,
    pub before_ms: u64,
    pub after_ms: u64,
    /// Record-order axis: records before the earliest anchor and after the latest one. When
    /// either is set, `before_ms` and `after_ms` are not used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_events: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_events: Option<u32>,
    pub query: QuerySpec,
    pub mode: TimelineMode,
    /// Largest gap between two occurrences still grouped together.
    pub max_gap_ms: u64,
    /// Profiles whose metrics and transitions the summary extracts (all when empty).
    pub profiles: Vec<String>,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl Default for TimelineSpec {
    fn default() -> Self {
        Self {
            schema_version: TIMELINE_SCHEMA_VERSION,
            anchors: Vec::new(),
            before_ms: DEFAULT_BEFORE_MS,
            after_ms: DEFAULT_AFTER_MS,
            before_events: None,
            after_events: None,
            query: QuerySpec::default(),
            mode: TimelineMode::Compact,
            max_gap_ms: DEFAULT_MAX_GAP_MS,
            profiles: Vec::new(),
            limit: 30,
            cursor: None,
        }
    }
}

/// Summary of a numeric field that varies within a group.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlotSummary {
    /// Position of the number in the message (0 = first number).
    pub slot: usize,
    pub first: f64,
    pub last: f64,
    pub min: (f64, usize),
    pub max: (f64, usize),
    /// First event where the value is zero.
    pub first_zero: Option<usize>,
}

/// One timeline entry: a single event or a group of repetitions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub first: usize,
    pub last: usize,
    pub count: u64,
    pub anchor: bool,
    /// All occurrences have the same message (exact deduplication).
    pub exact: bool,
    /// Interval between occurrences in milliseconds: min, median, max.
    pub every_ms: Option<(f64, f64, f64)>,
    pub values: Vec<SlotSummary>,
    /// Error groups: every distinct value of the fields that vary.
    pub codes: Vec<CodeSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ComponentCount {
    pub name: String,
    pub events: u64,
    pub warn: u64,
    pub error: u64,
    pub fatal: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TemplateCount {
    pub first: usize,
    pub last: usize,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricSeries {
    pub profile: String,
    pub name: String,
    pub unit: Option<String>,
    pub points: u64,
    pub first: (f64, usize),
    pub last: (f64, usize),
    pub min: (f64, usize),
    pub max: (f64, usize),
    pub first_zero: Option<usize>,
    /// `increasing`, `decreasing`, `flat` or `mixed` (see `TREND_METHOD`).
    pub trend: &'static str,
    /// First point whose sign differs from the first non-zero value's.
    pub first_sign_change: Option<usize>,
    /// Largest steps (row of the new value, before, after), at least half the value range,
    /// at most 3, in file order.
    pub breaks: Vec<(usize, f64, f64)>,
    /// With profile thresholds: first point beyond them, and how many points are.
    pub first_critical: Option<usize>,
    pub critical_points: u64,
}

/// Breaks kept per metric.
const SUMMARY_BREAKS: usize = 3;

/// How `MetricSeries::trend` is decided.
pub const TREND_METHOD: &str = "flat if all equal; increasing/decreasing if the last value is above/below the first and at least 80 % of the steps go that way or stay; mixed otherwise";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransitionSeries {
    pub profile: String,
    pub name: String,
    /// (row, new value) for each change, the first observed value included.
    pub changes: Vec<(usize, String)>,
    pub total_changes: u64,
    /// Entries into the profile's critical states (row, state), the first ones.
    pub critical: Vec<(usize, String)>,
    pub critical_total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gap {
    pub before: usize,
    pub after: usize,
    pub ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub severity: BTreeMap<String, u64>,
    pub components: Vec<ComponentCount>,
    pub components_total: usize,
    pub templates: Vec<TemplateCount>,
    pub templates_total: usize,
    pub first_errors: Vec<usize>,
    pub metrics: Vec<MetricSeries>,
    pub transitions: Vec<TransitionSeries>,
    pub gaps: Vec<Gap>,
}

/// What orders a timeline and bounds its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineAxis {
    Time,
    Records,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Timeline {
    pub mode: TimelineMode,
    pub axis: TimelineAxis,
    /// First and last events of the window.
    pub window: Option<(usize, usize)>,
    pub events: u64,
    pub anchors: Vec<usize>,
    /// Entries of the whole timeline (all pages).
    pub entries_total: usize,
    /// This page.
    pub entries: Vec<Entry>,
    /// Position of each entry of the page, for cursors.
    pub positions: Vec<usize>,
    /// End (exclusive) of the range this page belongs to: `entries_total`, or the first
    /// page's start for the pages of `earlier_cursor`.
    pub range_end: usize,
    pub summary: Option<Summary>,
    pub query_hash: String,
    pub next_cursor: Option<String>,
    /// First page without a cursor: it starts shortly before the earliest anchor, and this
    /// cursor pages through the `earlier` entries before it, up to it.
    pub earlier_cursor: Option<String>,
    pub earlier: usize,
    pub warnings: Vec<String>,
}

impl Timeline {
    /// Cursor continuing after the entry at `position` of this page's range.
    pub fn cursor_after(&self, position: usize) -> String {
        if self.range_end == self.entries_total {
            timeline_cursor(&self.query_hash, position)
        } else {
            range_cursor(&self.query_hash, position + 1, self.range_end)
        }
    }

    /// Cursor for the entries before `start` (none when `start` is the first entry).
    pub fn earlier_cursor_to(&self, start: usize) -> Option<String> {
        (start > 0).then(|| range_cursor(&self.query_hash, 0, start))
    }
}

impl TimelineSpec {
    /// The axis this request asks for.
    pub fn axis(&self) -> TimelineAxis {
        if self.before_events.is_some() || self.after_events.is_some() {
            TimelineAxis::Records
        } else {
            TimelineAxis::Time
        }
    }

    fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(Error::InvalidQuery(m));
        if self.schema_version != TIMELINE_SCHEMA_VERSION {
            return bad(format!(
                "unsupported timeline schema_version {}",
                self.schema_version
            ));
        }
        if self.anchors.is_empty() || self.anchors.len() > MAX_ANCHORS {
            return bad(format!("give 1 to {MAX_ANCHORS} anchor event ids"));
        }
        if self.limit == 0 || self.limit > super::query::MAX_LIMIT {
            return bad(format!(
                "limit must be between 1 and {}",
                super::query::MAX_LIMIT
            ));
        }
        if self.before_events.unwrap_or(0) > MAX_WINDOW_EVENTS
            || self.after_events.unwrap_or(0) > MAX_WINDOW_EVENTS
        {
            return bad(format!(
                "before_events and after_events must be at most {MAX_WINDOW_EVENTS}"
            ));
        }
        if self.max_gap_ms > MAX_GAP_LIMIT_MS {
            return bad(format!("max_gap_ms must be at most {MAX_GAP_LIMIT_MS}"));
        }
        if self.query.around.is_some() || self.query.cursor.is_some() {
            return bad("the timeline window comes from `anchors`; leave query.around and query.cursor empty".into());
        }
        Ok(())
    }

    /// Hash of what defines the timeline (not the page size nor the cursor).
    pub fn result_hash(&self, index: &EventIndex) -> String {
        let mut normalised = self.clone();
        normalised.limit = 0;
        normalised.cursor = None;
        let json = serde_json::to_vec(&(index.snapshot.to_hex(), normalised)).expect("serialises");
        blake3::hash(&json).as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Range of entries a cursor asks for: `t1.<hash>.<pos>` continues after `pos` to the end,
/// `t2.<hash>.<start>.<end>` covers `start..end` (the entries before a first page).
fn decode_cursor(cursor: &str, hash: &str) -> Result<(usize, Option<usize>)> {
    let malformed = || Error::InvalidQuery("malformed cursor".into());
    let number = |s: &str| s.parse::<usize>().map_err(|_| malformed());
    let parts: Vec<&str> = cursor.split('.').collect();
    let range = match parts.as_slice() {
        ["t1", _, pos] => (number(pos)?.saturating_add(1), None),
        ["t2", _, start, end] => (number(start)?, Some(number(end)?)),
        _ => return Err(malformed()),
    };
    if parts[1] != hash {
        return Err(Error::StaleCursor);
    }
    Ok(range)
}

/// Cursor continuing after the entry at `position`.
pub fn timeline_cursor(hash: &str, position: usize) -> String {
    format!("t1.{hash}.{position}")
}

/// Cursor for the entries `start..end`.
fn range_cursor(hash: &str, start: usize, end: usize) -> String {
    format!("t2.{hash}.{start}.{end}")
}

/// A numeric field of a message: its text (bounded) and, for a decimal run, its value.
#[derive(Debug, Clone, PartialEq)]
struct SlotValue {
    text: String,
    value: Option<f64>,
}

/// Numbers of a message, aligned with the slots of its template: every digit run (with the
/// hexadecimal characters glued to it) is a slot; decimal runs have a value.
fn numeric_slots(message: &[u8]) -> Vec<SlotValue> {
    let message = &message[..message.len().min(256)];
    let mut out = Vec::new();
    let mut i = 0;
    while i < message.len() && out.len() < MAX_SLOTS {
        if message[i].is_ascii_digit() {
            let start = i;
            while i < message.len()
                && (message[i].is_ascii_hexdigit() || matches!(message[i], b'x' | b'X'))
            {
                i += 1;
            }
            let run = &message[start..i];
            let negative = start > 0 && message[start - 1] == b'-';
            let value = run
                .iter()
                .all(u8::is_ascii_digit)
                .then(|| std::str::from_utf8(run).ok()?.parse::<f64>().ok())
                .flatten()
                .map(|v| if negative { -v } else { v });
            let text = String::from_utf8_lossy(&run[..run.len().min(24)]);
            out.push(SlotValue {
                text: if negative {
                    format!("-{text}")
                } else {
                    text.into_owned()
                },
                value,
            });
        } else {
            i += 1;
        }
    }
    out
}

/// Distinct texts of a numeric field across a group of errors (error codes stay visible).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CodeSummary {
    pub slot: usize,
    /// (text, first event) of each distinct value, in order of appearance, at most 8.
    pub values: Vec<(String, usize)>,
    /// Distinct values beyond those listed.
    pub more: u64,
}

const MAX_CODES: usize = 8;

/// Per-event data computed once, in file order.
struct EventData {
    row: usize,
    time: i128,
    /// Clock domain, `NONE_U16` when untimed.
    domain: u16,
    key: u64,
    /// Template of the message, for the summary's first errors.
    template: u64,
    error: bool,
    message_hash: u64,
    slots: Vec<SlotValue>,
    metrics: Vec<(usize, f64)>,
    states: Vec<(usize, String)>,
}

struct Group {
    entry: Entry,
    last_time: i128,
    intervals: Vec<f64>,
    slots: Vec<Option<SlotSummary>>,
    /// Error groups only: distinct texts per slot, with the count beyond `MAX_CODES`.
    codes: Vec<(Vec<(String, usize)>, u64)>,
    first_message_hash: u64,
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Anchors (row, order value), matching rows and warnings of a window.
type Window = (Vec<(usize, i128)>, Vec<usize>, Vec<String>);

/// Anchors (row, order value) and matching rows of a time window: the anchors share a clock
/// domain, and the window spans from the earliest to the latest.
fn time_window(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &TimelineSpec,
    cancel: &CancelToken,
) -> Result<Window> {
    let c = &index.columns;
    // Anchors: same clock domain; the window spans from the earliest to the latest.
    let mut anchors: Vec<(usize, i128)> = Vec::new();
    let mut domain = None;
    for a in &spec.anchors {
        let reference: EventRef = a.parse()?;
        let row = index.resolve(&reference)?;
        let d = c.time_domain[row];
        if d == NONE_U16 {
            return Err(Error::ClockUnaligned(format!(
                "anchor {a} has no timestamp; give a record-order window (events before and after) instead"
            )));
        }
        let dom = &index.domains[usize::from(d)];
        if let Some(first) = domain
            && !dom.comparable_with(&index.domains[usize::from(first)])
        {
            return Err(Error::ClockUnaligned(
                "anchors are on different clocks; give anchors of one clock".into(),
            ));
        }
        domain.get_or_insert(d);
        anchors.push((row, dom.order_value(c.time_key[row])));
    }
    anchors.sort_by_key(|a| (a.1, a.0));
    let (earliest_row, earliest) = anchors[0];
    let latest = anchors[anchors.len() - 1].1;
    let span_ms = u64::try_from((latest - earliest).div_euclid(1_000_000) + 1).unwrap_or(u64::MAX);
    let query = QuerySpec {
        around: Some(Around {
            event: index.event(earliest_row).id().to_string(),
            before_ms: spec.before_ms,
            after_ms: span_ms.saturating_add(spec.after_ms),
        }),
        sort: SortOrder::File,
        limit: super::query::DEFAULT_LIMIT,
        cursor: None,
        ..spec.query.clone()
    };
    let (rows, warnings) = matching_rows(snapshot, index, &query, cancel, MAX_TIMELINE_EVENTS)?;
    Ok((anchors, rows, warnings))
}

/// Anchors (row, row) and matching rows of a record-order window: the anchors' records with
/// `before_events` records before the first and `after_events` after the last, in file order.
/// A segmented record at either edge is kept whole.
fn record_window(
    snapshot: &Snapshot,
    index: &EventIndex,
    spec: &TimelineSpec,
    cancel: &CancelToken,
) -> Result<Window> {
    let mut anchors = Vec::new();
    for a in &spec.anchors {
        let reference: EventRef = a.parse()?;
        let row = index.resolve(&reference)?;
        anchors.push((row, row as i128));
    }
    anchors.sort_unstable();
    let before = spec.before_events.unwrap_or(DEFAULT_BEFORE_EVENTS) as usize;
    let after = spec.after_events.unwrap_or(DEFAULT_AFTER_EVENTS) as usize;
    let mut start = anchors[0].0.saturating_sub(before);
    while start > 0 && index.event(start).id().segment > 0 {
        start -= 1;
    }
    let mut end = anchors[anchors.len() - 1]
        .0
        .saturating_add(after)
        .min(index.len() - 1);
    while end + 1 < index.len() && index.event(end + 1).id().segment > 0 {
        end += 1;
    }
    let query = QuerySpec {
        sort: SortOrder::File,
        limit: super::query::DEFAULT_LIMIT,
        cursor: None,
        ..spec.query.clone()
    };
    let (rows, warnings) = matching_rows_in(
        snapshot,
        index,
        &query,
        start..end + 1,
        cancel,
        MAX_TIMELINE_EVENTS,
    )?;
    Ok((anchors, rows, warnings))
}

/// Builds a timeline.
pub fn timeline(
    snapshot: &Snapshot,
    index: &EventIndex,
    profile_set: &ProfileSet,
    spec: &TimelineSpec,
    cancel: &CancelToken,
) -> Result<Timeline> {
    spec.validate()?;
    let c = &index.columns;
    let hash = spec.result_hash(index);
    let requested = spec
        .cursor
        .as_deref()
        .map(|cur| decode_cursor(cur, &hash))
        .transpose()?;

    let axis = spec.axis();
    let (anchors, mut rows, mut warnings) = match axis {
        TimelineAxis::Time => time_window(snapshot, index, spec, cancel)?,
        TimelineAxis::Records => record_window(snapshot, index, spec, cancel)?,
    };
    // Anchors are always part of their timeline, whatever the filters.
    for (row, _) in &anchors {
        if let Err(pos) = rows.binary_search(row) {
            rows.insert(pos, *row);
        }
    }

    let profiles = if spec.profiles.is_empty() {
        profile_set.iter().collect()
    } else {
        profile_set.resolve(&spec.profiles)?
    };
    let summary_mode = spec.mode == TimelineMode::Summary;
    let compact = spec.mode == TimelineMode::Compact;

    // One forward read of every event of the window.
    let mut data = Vec::with_capacity(rows.len());
    let mut reader = RawReader::new(snapshot)?;
    for (n, &row) in rows.iter().enumerate() {
        if n % 65_536 == 0 {
            cancel.check()?;
        }
        let view = index.event(row);
        let d = c.time_domain[row];
        let time = if d == NONE_U16 {
            i128::MIN
        } else {
            index.domains[usize::from(d)].order_value(c.time_key[row])
        };
        let raw = reader.read(view.byte_start(), view.byte_len())?;
        let message = &raw[view.message_offset().min(raw.len())..];
        let component = c.component[row];
        let pid = c.pid[row];
        let sev = c.severity[row];
        // Multi-line records (stack traces) are only grouped when identical; errors are
        // grouped by template, and their groups list every distinct value of their numbers.
        let error = severity_from_code(sev).is_some_and(|s| s >= Severity::Error);
        let template = template_key(component, c.template[row]);
        let content = if message.contains(&b'\n') {
            hash_bytes(message)
        } else {
            template
        };
        let key = hash_bytes(
            &[
                component.to_le_bytes(),
                pid.to_le_bytes(),
                u32::from(sev).to_le_bytes(),
            ]
            .concat(),
        ) ^ content.rotate_left(1);
        let mut metrics = Vec::new();
        let mut states = Vec::new();
        if summary_mode {
            let text = String::from_utf8_lossy(message);
            let mut slot = 0;
            for p in &profiles {
                for (i, regex) in p.metrics.iter().enumerate() {
                    if let Some(v) = regex
                        .captures(&text)
                        .and_then(|cap| cap.name("value")?.as_str().parse::<f64>().ok())
                    {
                        metrics.push((slot + i, v));
                    }
                }
                slot += p.metrics.len();
            }
            let mut slot = 0;
            for p in &profiles {
                for (i, regex) in p.transitions.iter().enumerate() {
                    if let Some(v) = regex.captures(&text).and_then(|cap| cap.name("value")) {
                        states.push((slot + i, v.as_str().to_owned()));
                    }
                }
                slot += p.transitions.len();
            }
        }
        data.push(EventData {
            row,
            time,
            domain: d,
            key,
            template,
            error,
            message_hash: if compact { hash_bytes(message) } else { 0 },
            slots: if compact {
                numeric_slots(message)
            } else {
                Vec::new()
            },
            metrics,
            states,
        });
    }
    reader.finish()?;
    // Rows come in file order, which is the record axis's order.
    if axis == TimelineAxis::Time {
        data.sort_by_key(|e| (e.time, e.row));
    }
    let anchor_rows: Vec<usize> = anchors.iter().map(|a| a.0).collect();
    let window = data.first().map(|f| (f.row, data[data.len() - 1].row));
    let events = data.len() as u64;

    let (all_entries, summary) = match spec.mode {
        TimelineMode::Raw => (
            data.iter()
                .map(|e| Entry {
                    first: e.row,
                    last: e.row,
                    count: 1,
                    anchor: anchor_rows.contains(&e.row),
                    exact: true,
                    every_ms: None,
                    values: Vec::new(),
                    codes: Vec::new(),
                })
                .collect(),
            None,
        ),
        TimelineMode::Compact => (
            group(&data, &anchor_rows, axis, spec.max_gap_ms, &mut warnings),
            None,
        ),
        TimelineMode::Summary => (Vec::new(), Some(summarise(index, &data, &profiles, axis))),
    };
    let entries_total = all_entries.len();
    let limit = spec.limit as usize;
    // Without a cursor, the page starts shortly before the earliest anchor: on a dense
    // source a page from the window start would end long before it.
    let (start, range_end) = match requested {
        Some((start, end)) => (start, end.unwrap_or(entries_total).min(entries_total)),
        None => {
            let anchor = all_entries.iter().position(|e| e.anchor).unwrap_or(0);
            (anchor.saturating_sub(limit / LEAD_DIVISOR), entries_total)
        }
    };
    let positions: Vec<usize> = (start..range_end).take(limit).collect();
    let entries: Vec<Entry> = positions.iter().map(|p| all_entries[*p].clone()).collect();
    let mut tl = Timeline {
        mode: spec.mode,
        axis,
        window,
        events,
        anchors: anchor_rows,
        entries_total,
        entries,
        positions,
        range_end,
        summary,
        query_hash: hash,
        next_cursor: None,
        earlier_cursor: None,
        earlier: 0,
        warnings,
    };
    if let Some(&last) = tl.positions.last()
        && last + 1 < range_end
    {
        tl.next_cursor = Some(tl.cursor_after(last));
    }
    if requested.is_none() {
        tl.earlier = start;
        tl.earlier_cursor = tl.earlier_cursor_to(start);
    }
    Ok(tl)
}

/// Groups repetitions (same component, process, severity and template, or same exact message
/// for errors and stack traces) while their gap stays within `max_gap_ms`.
/// On the record axis, repetitions are grouped whatever their time and no interval is given.
fn group(
    data: &[EventData],
    anchors: &[usize],
    axis: TimelineAxis,
    max_gap_ms: u64,
    warnings: &mut Vec<String>,
) -> Vec<Entry> {
    let records = axis == TimelineAxis::Records;
    let max_gap = i128::from(max_gap_ms) * 1_000_000;
    let mut groups: Vec<Group> = Vec::new();
    let mut open: HashMap<u64, usize> = HashMap::new();
    for e in data {
        let is_anchor = anchors.contains(&e.row);
        let joinable = if is_anchor {
            None
        } else {
            open.get(&e.key)
                .copied()
                .filter(|&g| records || e.time.saturating_sub(groups[g].last_time) <= max_gap)
        };
        match joinable {
            Some(g) => {
                let group = &mut groups[g];
                if !records && group.intervals.len() < MAX_INTERVALS {
                    group
                        .intervals
                        .push((e.time - group.last_time) as f64 / 1e6);
                }
                group.entry.count += 1;
                group.entry.last = e.row;
                group.last_time = e.time;
                if e.message_hash != group.first_message_hash {
                    group.entry.exact = false;
                }
                for (i, slot) in e.slots.iter().enumerate() {
                    if let Some((codes, more)) = group.codes.get_mut(i)
                        && !codes.iter().any(|(t, _)| *t == slot.text)
                    {
                        if codes.len() < MAX_CODES {
                            codes.push((slot.text.clone(), e.row));
                        } else {
                            *more += 1;
                        }
                    }
                    if i >= group.slots.len() {
                        continue;
                    }
                    if let (Some(s), Some(v)) = (group.slots[i].as_mut(), slot.value) {
                        s.last = v;
                        if v < s.min.0 {
                            s.min = (v, e.row);
                        }
                        if v > s.max.0 {
                            s.max = (v, e.row);
                        }
                        if v == 0.0 && s.first_zero.is_none() {
                            s.first_zero = Some(e.row);
                        }
                    }
                }
            }
            None => {
                let slots = e
                    .slots
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        s.value.map(|v| SlotSummary {
                            slot: i,
                            first: v,
                            last: v,
                            min: (v, e.row),
                            max: (v, e.row),
                            first_zero: (v == 0.0).then_some(e.row),
                        })
                    })
                    .collect();
                let codes = if e.error {
                    e.slots
                        .iter()
                        .map(|s| (vec![(s.text.clone(), e.row)], 0))
                        .collect()
                } else {
                    Vec::new()
                };
                groups.push(Group {
                    entry: Entry {
                        first: e.row,
                        last: e.row,
                        count: 1,
                        anchor: is_anchor,
                        exact: true,
                        every_ms: None,
                        values: Vec::new(),
                        codes: Vec::new(),
                    },
                    last_time: e.time,
                    intervals: Vec::new(),
                    slots,
                    codes,
                    first_message_hash: e.message_hash,
                });
                if !is_anchor {
                    open.insert(e.key, groups.len() - 1);
                }
            }
        }
    }
    let grouped = groups.iter().filter(|g| g.entry.count > 1).count();
    if grouped > 0 && groups.iter().any(|g| g.intervals.len() == MAX_INTERVALS) {
        warnings.push(format!(
            "interval statistics use the first {MAX_INTERVALS} intervals of large groups"
        ));
    }
    groups
        .into_iter()
        .map(|mut g| {
            if g.entry.count > 1 {
                let mut iv = g.intervals.clone();
                iv.sort_by(f64::total_cmp);
                if !iv.is_empty() {
                    g.entry.every_ms = Some((iv[0], iv[iv.len() / 2], iv[iv.len() - 1]));
                }
                // Varying numbers only: constant ones are in the representative message.
                g.entry.values = g
                    .slots
                    .into_iter()
                    .flatten()
                    .filter(|s| s.min.0 != s.max.0)
                    .collect();
                g.entry.codes = g
                    .codes
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (values, more))| values.len() > 1 || *more > 0)
                    .map(|(slot, (values, more))| CodeSummary { slot, values, more })
                    .collect();
            }
            g.entry
        })
        .collect()
}

fn trend(values: &[f64]) -> &'static str {
    let (first, last) = (values[0], values[values.len() - 1]);
    if values.iter().all(|v| *v == first) {
        return "flat";
    }
    let steps = values.len().saturating_sub(1).max(1) as f64;
    let down = values.windows(2).filter(|w| w[1] <= w[0]).count() as f64;
    let up = values.windows(2).filter(|w| w[1] >= w[0]).count() as f64;
    if last < first && down / steps >= 0.8 {
        "decreasing"
    } else if last > first && up / steps >= 0.8 {
        "increasing"
    } else {
        "mixed"
    }
}

fn is_critical(spec: &crate::profiles::MetricSpec, v: f64) -> bool {
    spec.critical_below.is_some_and(|t| v < t) || spec.critical_above.is_some_and(|t| v > t)
}

/// First point whose sign differs from the first non-zero value's (zeros are neutral).
fn first_sign_change(points: &[(f64, usize)]) -> Option<usize> {
    let first = points.iter().find(|p| p.0 != 0.0)?.0.signum();
    points
        .iter()
        .find(|p| p.0 != 0.0 && p.0.signum() != first)
        .map(|p| p.1)
}

/// Steps of at least half the value range, the largest first, kept in file order.
fn breaks(points: &[(f64, usize)], range: f64) -> Vec<(usize, f64, f64)> {
    if points.len() < 3 || range <= 0.0 {
        return Vec::new();
    }
    let mut steps: Vec<(usize, f64, f64)> = points
        .windows(2)
        .filter(|w| (w[1].0 - w[0].0).abs() >= range / 2.0)
        .map(|w| (w[1].1, w[0].0, w[1].0))
        .collect();
    steps.sort_by(|a, b| {
        (b.2 - b.1)
            .abs()
            .total_cmp(&(a.2 - a.1).abs())
            .then(a.0.cmp(&b.0))
    });
    steps.truncate(SUMMARY_BREAKS);
    steps.sort_by_key(|s| s.0);
    steps
}

fn summarise(
    index: &EventIndex,
    data: &[EventData],
    profiles: &[&crate::profiles::Profile],
    axis: TimelineAxis,
) -> Summary {
    let c = &index.columns;
    let mut severity: BTreeMap<String, u64> = BTreeMap::new();
    let mut components: HashMap<u32, ComponentCount> = HashMap::new();
    let mut templates: HashMap<u64, TemplateCount> = HashMap::new();
    let mut template_order: Vec<u64> = Vec::new();
    let mut first_errors = Vec::new();
    let mut seen_error_keys: Vec<u64> = Vec::new();
    for e in data {
        let sev = severity_from_code(c.severity[e.row]);
        *severity
            .entry(sev.map_or("none", |s| s.as_str()).to_owned())
            .or_default() += 1;
        let component = c.component[e.row];
        let stat = components
            .entry(component)
            .or_insert_with(|| ComponentCount {
                name: if component == NONE_U32 {
                    "(none)".into()
                } else {
                    index.strings.get(component).to_owned()
                },
                events: 0,
                warn: 0,
                error: 0,
                fatal: 0,
            });
        stat.events += 1;
        match sev {
            Some(Severity::Warn) => stat.warn += 1,
            Some(Severity::Error) => stat.error += 1,
            Some(Severity::Fatal) => stat.fatal += 1,
            _ => {}
        }
        let t = templates.entry(e.key).or_insert_with(|| {
            template_order.push(e.key);
            TemplateCount {
                first: e.row,
                last: e.row,
                count: 0,
            }
        });
        t.count += 1;
        t.last = e.row;
        // First occurrence of each error template: one per kind of error, not per value.
        if e.error && !seen_error_keys.contains(&e.template) && first_errors.len() < SUMMARY_ERRORS
        {
            seen_error_keys.push(e.template);
            first_errors.push(e.row);
        }
    }
    let components_total = components.len();
    let mut components: Vec<ComponentCount> = components.into_values().collect();
    components.sort_by(|a, b| b.events.cmp(&a.events).then(a.name.cmp(&b.name)));
    components.truncate(SUMMARY_COMPONENTS);
    let templates_total = templates.len();
    let mut tlist: Vec<TemplateCount> = template_order
        .iter()
        .map(|k| templates[k].clone())
        .collect();
    tlist.sort_by(|a, b| b.count.cmp(&a.count).then(a.first.cmp(&b.first)));
    tlist.truncate(SUMMARY_TEMPLATES);

    // Metrics and transitions, by global slot.
    let mut metric_names = Vec::new();
    let mut transition_names = Vec::new();
    for p in profiles {
        for m in &p.spec.metrics {
            metric_names.push((p.id().to_owned(), m.name.clone(), m.unit.clone(), m));
        }
        for t in &p.spec.transitions {
            transition_names.push((p.id().to_owned(), t.name.clone(), &t.critical));
        }
    }
    let mut series: BTreeMap<usize, Vec<(f64, usize)>> = BTreeMap::new();
    /// Changes of one transition: listed changes, total count, current value.
    #[derive(Default)]
    struct Changes {
        listed: Vec<(usize, String)>,
        total: u64,
        current: Option<String>,
        critical: Vec<(usize, String)>,
        critical_total: u64,
    }
    let mut changes: BTreeMap<usize, Changes> = BTreeMap::new();
    for e in data {
        for (slot, v) in &e.metrics {
            series.entry(*slot).or_default().push((*v, e.row));
        }
        for (slot, value) in &e.states {
            let entry = changes.entry(*slot).or_default();
            if entry.current.as_deref() != Some(value.as_str()) {
                entry.total += 1;
                if entry.listed.len() < SUMMARY_CHANGES {
                    entry.listed.push((e.row, value.clone()));
                }
                if transition_names[*slot].2.contains(value) {
                    entry.critical_total += 1;
                    if entry.critical.len() < SUMMARY_CHANGES {
                        entry.critical.push((e.row, value.clone()));
                    }
                }
                entry.current = Some(value.clone());
            }
        }
    }
    let metrics = series
        .into_iter()
        .map(|(slot, points)| {
            let (profile, name, unit, spec) = metric_names[slot].clone();
            let values: Vec<f64> = points.iter().map(|p| p.0).collect();
            let min = points
                .iter()
                .copied()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap_or((0.0, 0));
            let max = points
                .iter()
                .copied()
                .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)))
                .unwrap_or((0.0, 0));
            MetricSeries {
                profile,
                name,
                unit,
                points: points.len() as u64,
                first: points[0],
                last: points[points.len() - 1],
                min,
                max,
                first_zero: points.iter().find(|p| p.0 == 0.0).map(|p| p.1),
                trend: trend(&values),
                first_sign_change: first_sign_change(&points),
                breaks: breaks(&points, max.0 - min.0),
                first_critical: points.iter().find(|p| is_critical(spec, p.0)).map(|p| p.1),
                critical_points: points.iter().filter(|p| is_critical(spec, p.0)).count() as u64,
            }
        })
        .collect();
    let transitions = changes
        .into_iter()
        .map(|(slot, c)| {
            let (profile, name, _) = transition_names[slot].clone();
            TransitionSeries {
                profile,
                name,
                changes: c.listed,
                total_changes: c.total,
                critical: c.critical,
                critical_total: c.critical_total,
            }
        })
        .collect();
    let mut gaps: Vec<Gap> = data
        .windows(2)
        // On the record axis, only between neighbours on one clock: record order says nothing
        // of elapsed time.
        .filter(|w| {
            w[0].domain != NONE_U16
                && w[1].domain != NONE_U16
                && (axis == TimelineAxis::Time || w[0].domain == w[1].domain)
                && w[1].time - w[0].time >= MIN_GAP_NANOS
        })
        .map(|w| Gap {
            before: w[0].row,
            after: w[1].row,
            ms: (w[1].time - w[0].time) as f64 / 1e6,
        })
        .collect();
    gaps.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(a.before.cmp(&b.before)));
    gaps.truncate(SUMMARY_GAPS);
    Summary {
        severity,
        components,
        components_total,
        templates: tlist,
        templates_total,
        first_errors,
        metrics,
        transitions,
        gaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_follow_the_template() {
        let slots = numeric_slots(b"bufferedDurationUs=2500000 pos=-12 addr=0x7f err 3");
        let values: Vec<Option<f64>> = slots.iter().map(|s| s.value).collect();
        assert_eq!(values, [Some(2_500_000.0), Some(-12.0), None, Some(3.0)]);
        let texts: Vec<&str> = slots.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["2500000", "-12", "0x7f", "3"]);
        assert!(numeric_slots(b"no numbers").is_empty());
    }

    #[test]
    fn trends() {
        assert_eq!(trend(&[3.0, 3.0]), "flat");
        assert_eq!(trend(&[5.0, 4.0, 4.0, 1.0, 0.0]), "decreasing");
        assert_eq!(trend(&[1.0, 2.0, 3.0]), "increasing");
        assert_eq!(trend(&[1.0, 5.0, 0.0, 4.0]), "mixed");
    }
}
