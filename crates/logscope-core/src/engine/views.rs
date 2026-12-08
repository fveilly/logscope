//! Result items and budget-bounded search pages shared by the CLI and the MCP server.
//!
//! Both front ends must give the same answer to the same query: the items, their redaction
//! and the way a page is cut under the byte cap live here, only the envelopes differ.

use logscope_model::Result;
use serde_json::{Value, json};

use crate::engine::OpenedIndex;
use crate::engine::display::{decoded_message, event_item};
use crate::engine::evidence::{ContextLine, Evidence};
use crate::engine::query::{SearchOutcome, cursor_after};
use crate::engine::timeline::Timeline;
use crate::formats::FormatRegistry;
use crate::render::{Page, Redactions, format_time, truncate};
use crate::store::index::{EventIndex, NONE_U32, severity_from_code};

/// Longest raw excerpt of one event in an evidence item.
pub const MAX_EVIDENCE_RAW_BYTES: usize = 4_000;
/// Longest context line in an evidence item.
pub const MAX_CONTEXT_LINE_BYTES: usize = 1_000;

/// Search result item of `row`: decoded message, fields and attributes, redacted.
pub fn search_item(
    formats: &FormatRegistry,
    opened: &OpenedIndex,
    row: usize,
    redactions: &mut Redactions,
) -> Result<Value> {
    let view = opened.index.event(row);
    let raw = opened
        .snapshot
        .read_range(view.byte_start(), u64::from(view.byte_len()))?;
    let message = decoded_message(formats, &opened.meta, &view, &raw);
    Ok(event_item(&view, &raw, &message, redactions))
}

/// Columns of a compact search row (ADR-0011). The event id is `<snapshot>:<offset>`; a row
/// of two elements `[offset, "=q3"]` is an event already sent by query `q3`.
pub const ROW_COLUMNS: [&str; 9] = [
    "offset",
    "line",
    "time",
    "sev",
    "component",
    "pid",
    "tid",
    "message",
    "extra",
];

/// One-letter severity of compact rows.
pub fn severity_letter(severity: Option<logscope_model::Severity>) -> Option<&'static str> {
    use logscope_model::Severity::*;
    severity.map(|s| match s {
        Trace => "T",
        Debug => "D",
        Info => "I",
        Warn => "W",
        Error => "E",
        Fatal => "F",
    })
}

/// Offset part of an event id: a number, or `"<offset>.<segment>"` for a segment of a long
/// record.
pub fn offset_value(id: &logscope_model::EventId) -> Value {
    if id.segment == 0 {
        json!(id.byte_start)
    } else {
        json!(format!("{}.{}", id.byte_start, id.segment))
    }
}

/// Compact search row: positional fields, then an optional `extra` object holding the
/// attributes, a parse quality below `full` and the truncation flag. Roughly the size of
/// the original line, where a keyed item is about 2.4 times larger (M3.5 benchmark).
pub fn compact_row(
    formats: &FormatRegistry,
    opened: &OpenedIndex,
    row: usize,
    redactions: &mut Redactions,
) -> Result<Value> {
    let item = search_item(formats, opened, row, redactions)?;
    let view = opened.index.event(row);
    let mut extra = serde_json::Map::new();
    for key in ["attributes", "quality", "truncated"] {
        if let Some(v) = item.get(key) {
            extra.insert(key.into(), v.clone());
        }
    }
    let mut out = vec![
        offset_value(&view.id()),
        item["lines"][0].clone(),
        item["time"].clone(),
        json!(severity_letter(view.severity())),
        item["component"].clone(),
        item.get("pid").cloned().unwrap_or(Value::Null),
        item.get("tid").cloned().unwrap_or(Value::Null),
        item["message"].clone(),
    ];
    if !extra.is_empty() {
        out.push(Value::Object(extra));
    }
    Ok(Value::Array(out))
}

/// Moves the attributes shared, with the same value, by every full row of a page into one
/// object (for example the logcat buffer, `android.buffer: system`, on every line). Rows
/// keep their other attributes; an emptied `extra` is dropped. Returns the shared
/// attributes, if any.
pub fn hoist_common_attributes(rows: &mut [Value]) -> Option<Value> {
    let full: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].as_array().is_some_and(|r| r.len() > 2))
        .collect();
    if full.len() < 2 {
        return None;
    }
    let attrs = |row: &Value| -> Option<serde_json::Map<String, Value>> {
        row.get(8)?.get("attributes")?.as_object().cloned()
    };
    let mut common = attrs(&rows[full[0]])?;
    for &i in &full[1..] {
        let other = attrs(&rows[i]).unwrap_or_default();
        common.retain(|k, v| other.get(k) == Some(v));
        if common.is_empty() {
            return None;
        }
    }
    for &i in &full {
        let Some(row) = rows[i].as_array_mut() else {
            continue;
        };
        if let Some(Value::Object(extra)) = row.get_mut(8) {
            if let Some(Value::Object(a)) = extra.get_mut("attributes") {
                a.retain(|k, _| !common.contains_key(k));
                if a.is_empty() {
                    extra.remove("attributes");
                }
            }
            if extra.is_empty() {
                row.truncate(8);
            }
        }
    }
    Some(Value::Object(common))
}

/// Short reference to an event inside an envelope that names its snapshot:
/// `[offset, line, time]`.
pub fn event_ref(opened: &OpenedIndex, row: usize) -> Value {
    let view = opened.index.event(row);
    let line = view.line_start();
    json!([offset_value(&view.id()), line, format_time(&view.time())])
}

/// A timeline entry as a compact row (`ROW_COLUMNS`) whose `extra` adds, for a group: `n`
/// occurrences, the `last` one, `every_ms` [min, median, max], the varying numbers
/// (`values`: slot, first, last, min and max with their event, first zero) and `similar`
/// when the messages differ by their numbers (the first one is shown). Anchors carry
/// `anchor: true`.
pub fn timeline_row(
    formats: &FormatRegistry,
    opened: &OpenedIndex,
    entry: &crate::engine::timeline::Entry,
    redactions: &mut Redactions,
) -> Result<Value> {
    let mut row = compact_row(formats, opened, entry.first, redactions)?;
    let Some(fields) = row.as_array_mut() else {
        return Ok(row);
    };
    let mut extra = match fields.get(8) {
        Some(Value::Object(m)) => m.clone(),
        _ => serde_json::Map::new(),
    };
    if entry.anchor {
        extra.insert("anchor".into(), json!(true));
    }
    if entry.count > 1 {
        extra.insert("n".into(), json!(entry.count));
        extra.insert("last".into(), event_ref(opened, entry.last));
        if let Some((min, median, max)) = entry.every_ms {
            let r = |x: f64| (x * 10.0).round() / 10.0;
            extra.insert("every_ms".into(), json!([r(min), r(median), r(max)]));
        }
        if !entry.exact {
            extra.insert("similar".into(), json!(true));
        }
        if !entry.values.is_empty() {
            let values: Vec<Value> = entry
                .values
                .iter()
                .map(|s| {
                    let mut v = json!({
                        "i": s.slot,
                        "first": s.first,
                        "last": s.last,
                        "min": [s.min.0, offset_value(&opened.index.event(s.min.1).id())],
                        "max": [s.max.0, offset_value(&opened.index.event(s.max.1).id())],
                    });
                    if let Some(z) = s.first_zero {
                        v["zero"] = offset_value(&opened.index.event(z).id());
                    }
                    v
                })
                .collect();
            extra.insert("values".into(), json!(values));
        }
        if !entry.codes.is_empty() {
            let codes: Vec<Value> = entry
                .codes
                .iter()
                .map(|c| {
                    let values: Vec<Value> = c
                        .values
                        .iter()
                        .map(|(text, row)| {
                            json!([
                                redactions.clean(text),
                                offset_value(&opened.index.event(*row).id())
                            ])
                        })
                        .collect();
                    let mut v = json!({"i": c.slot, "values": values});
                    if c.more > 0 {
                        v["more"] = json!(c.more);
                    }
                    v
                })
                .collect();
            extra.insert("codes".into(), json!(codes));
        }
    }
    fields.truncate(8);
    if !extra.is_empty() {
        fields.push(Value::Object(extra));
    }
    Ok(row)
}

/// One side of a comparison change: count, first and last event ids.
fn compare_side(opened: &OpenedIndex, occ: Option<crate::engine::compare::Occurrences>) -> Value {
    match occ {
        None => Value::Null,
        Some(o) => json!({
            "count": o.count,
            "first": opened.index.event(o.first).id().to_string(),
            "last": opened.index.event(o.last).id().to_string(),
        }),
    }
}

/// A comparison change as an item: kind, severity letter, component, the message of its
/// first occurrence (target side when present), both sides and the expected count.
pub fn compare_item(
    formats: &FormatRegistry,
    baseline: &OpenedIndex,
    target: &OpenedIndex,
    change: &crate::engine::compare::PatternChange,
    redactions: &mut Redactions,
) -> Result<Value> {
    // A value change shows the target event that carries it (the zero or the extreme).
    let (opened, row) = match (&change.values, change.target, change.baseline) {
        (Some(v), _, _) => (target, v.target_row),
        (None, Some(t), _) => (target, t.first),
        (None, None, Some(b)) => (baseline, b.first),
        (None, None, None) => unreachable!("a change has at least one side"),
    };
    let item = search_item(formats, opened, row, redactions)?;
    let message = item["message"].as_str().unwrap_or("");
    let mut out = json!({
        "kind": change.kind,
        "sev": severity_letter(severity_from_code(change.severity)),
        "component": change.component.as_deref().map(|c| redactions.clean(c)),
        "message": truncate(message, 200).0,
        "baseline": compare_side(baseline, change.baseline),
        "target": compare_side(target, change.target),
        "expected": (change.expected * 10.0).round() / 10.0,
        "score": (change.score * 1000.0).round() / 1000.0,
    });
    if let Some(v) = &change.values {
        let r = |x: f64| (x * 1000.0).round() / 1000.0;
        let stats = |s: &crate::engine::compare::SlotStats| json!({"min": r(s.min.0), "max": r(s.max.0), "mean": r(s.mean), "points": s.points});
        out["values"] = json!({
            "slot": v.slot,
            "attribute": v.attribute.as_deref().map(|a| redactions.clean(a)),
            "baseline": stats(&v.baseline),
            "target": stats(&v.target),
            "baseline_at": baseline.index.event(v.baseline_row).id().to_string(),
            "target_at": target.index.event(v.target_row).id().to_string(),
        });
    }
    if let Some(covered) = change.covered {
        out["covered"] = json!(covered);
    }
    Ok(out)
}

/// The first divergence of a comparison, or one of its alternatives: the change (its rank in
/// the list of changes, kind and message) and where it shows on each side. For `missing`,
/// `target_at` is the target event where the pattern was expected.
pub fn divergence_item(
    formats: &FormatRegistry,
    baseline: &OpenedIndex,
    target: &OpenedIndex,
    comparison: &crate::engine::compare::Comparison,
    divergence: &crate::engine::compare::Divergence,
    redactions: &mut Redactions,
) -> Result<Value> {
    let change = &comparison.changes[divergence.change];
    let item = compare_item(formats, baseline, target, change, redactions)?;
    Ok(json!({
        "rank": divergence.change + 1,
        "kind": item["kind"],
        "sev": item["sev"],
        "component": item["component"],
        "message": item["message"],
        "target_at": target.index.event(divergence.target_row).id().to_string(),
        "baseline_at": divergence.baseline_row.map(|r| baseline.index.event(r).id().to_string()),
    }))
}

/// A component of a comparison: `[events, warn, errors]` on each side (null when absent).
pub fn compare_component_item(
    change: &crate::engine::compare::ComponentChange,
    redactions: &mut Redactions,
) -> Value {
    let side = |s: &Option<crate::engine::compare::ComponentSide>| {
        s.as_ref()
            .map_or(Value::Null, |s| json!([s.events, s.warn, s.errors]))
    };
    json!({
        "component": redactions.clean(&change.name),
        "baseline": side(&change.baseline),
        "target": side(&change.target),
        "error_excess": (change.error_excess * 10.0).round() / 10.0,
        "event_ratio": change.event_ratio.map(|r| (r * 100.0).round() / 100.0),
    })
}

/// Summary sections as items, most important first, so that a tight budget cuts the least
/// useful ones: severity, metrics, transitions, first errors, gaps, frequent templates,
/// components. Every item has a `kind`.
pub fn summary_items(
    formats: &FormatRegistry,
    opened: &OpenedIndex,
    summary: &crate::engine::timeline::Summary,
    redactions: &mut Redactions,
) -> Result<Vec<Value>> {
    let short = |row: Value| -> Value {
        // Summary rows keep a 200-byte message.
        let mut row = row;
        if let Some(m) = row.get_mut(7).and_then(|m| m.as_str().map(str::to_owned)) {
            let (t, _) = truncate(&m, 200);
            row[7] = json!(t);
        }
        row
    };
    let mut items = vec![json!({"kind": "severity", "counts": summary.severity})];
    for m in &summary.metrics {
        let r = |p: (f64, usize)| json!([p.0, event_ref(opened, p.1)]);
        let mut item = json!({
            "kind": "metric",
            "profile": m.profile,
            "name": m.name,
            "unit": m.unit,
            "points": m.points,
            "first": r(m.first),
            "last": r(m.last),
            "min": r(m.min),
            "max": r(m.max),
            "trend": m.trend,
        });
        if let Some(z) = m.first_zero {
            item["first_zero"] = event_ref(opened, z);
        }
        if let Some(s) = m.first_sign_change {
            item["first_sign_change"] = event_ref(opened, s);
        }
        if !m.breaks.is_empty() {
            item["breaks"] = json!(
                m.breaks
                    .iter()
                    .map(|(row, from, to)| json!([event_ref(opened, *row), from, to]))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(c) = m.first_critical {
            item["first_critical"] = event_ref(opened, c);
            item["critical_points"] = json!(m.critical_points);
        }
        items.push(item);
    }
    for t in &summary.transitions {
        let changes: Vec<Value> = t
            .changes
            .iter()
            .map(|(row, value)| json!([event_ref(opened, *row), redactions.clean(value)]))
            .collect();
        let mut item = json!({
            "kind": "transition",
            "profile": t.profile,
            "name": t.name,
            "total_changes": t.total_changes,
            "changes": changes,
        });
        if t.critical_total > 0 {
            item["critical"] = json!(
                t.critical
                    .iter()
                    .map(|(row, value)| json!([event_ref(opened, *row), redactions.clean(value)]))
                    .collect::<Vec<_>>()
            );
            item["critical_total"] = json!(t.critical_total);
        }
        items.push(item);
    }
    for row in &summary.first_errors {
        items.push(json!({
            "kind": "first_error",
            "event": short(compact_row(formats, opened, *row, redactions)?),
        }));
    }
    for g in &summary.gaps {
        items.push(json!({
            "kind": "gap",
            "ms": (g.ms * 10.0).round() / 10.0,
            "before": event_ref(opened, g.before),
            "after": event_ref(opened, g.after),
        }));
    }
    for t in &summary.templates {
        items.push(json!({
            "kind": "template",
            "n": t.count,
            "first": short(compact_row(formats, opened, t.first, redactions)?),
            "last": event_ref(opened, t.last),
        }));
    }
    for c in &summary.components {
        items.push(json!({
            "kind": "component",
            "name": redactions.clean(&c.name),
            "events": c.events,
            "wef": [c.warn, c.error, c.fatal],
        }));
    }
    Ok(items)
}

/// Evidence item: the event's exact bytes (redacted, bounded) and its context lines.
pub fn evidence_item(opened: &OpenedIndex, ev: &Evidence, redactions: &mut Redactions) -> Value {
    let view = opened.index.event(ev.row);
    let lines = view.lines(&ev.raw);
    let raw_text = redactions.clean(&String::from_utf8_lossy(&ev.raw));
    let (raw_text, truncated) = truncate(&raw_text, MAX_EVIDENCE_RAW_BYTES);
    let mut context = |lines: &[ContextLine]| -> Vec<Value> {
        lines
            .iter()
            .map(|l| {
                let text = redactions.clean(&String::from_utf8_lossy(&l.text));
                json!({"line": l.line, "text": truncate(&text, MAX_CONTEXT_LINE_BYTES).0})
            })
            .collect()
    };
    let before = context(&ev.before);
    let after = context(&ev.after);
    json!({
        "id": view.id().to_string(),
        "lines": [lines.start, lines.end],
        "time": format_time(&view.time()),
        "severity": view.severity().map(|s| s.as_str()),
        "component": view.component().map(|c| redactions.clean(c)),
        "raw": raw_text,
        "truncated": truncated,
        "before": before,
        "after": after,
    })
}

/// Pagination state of the page actually shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageState {
    pub next_cursor: Option<String>,
    pub complete: bool,
    /// Set when not even one result fits in the output budget.
    pub warning: Option<String>,
}

/// Renders a search page under the byte cap without ever skipping a result.
///
/// The page shown may be shorter than the query page: the cursor then continues right after
/// the last item shown. If not even one item fits, the cursor stays where the request put it
/// and a warning says why. `render` builds the whole output for some items and a state; it
/// is called again whenever the page has to be cut.
pub fn fit_search_page(
    outcome: &SearchOutcome,
    requested_cursor: Option<&str>,
    items: Vec<Value>,
    byte_cap: usize,
    render: impl FnMut(Vec<Value>, &PageState) -> Page,
) -> (Page, PageState) {
    fit_page(
        outcome.next_cursor.clone(),
        &outcome.cursor_keys,
        |key| cursor_after(&outcome.query_hash, key),
        requested_cursor,
        items,
        byte_cap,
        render,
    )
}

/// [`fit_search_page`] for any paged list: `next_cursor` is the cursor after the full page,
/// `keys[i]` the cursor key of item `i`, `make_cursor` builds the cursor after a key.
pub fn fit_page(
    next_cursor: Option<String>,
    keys: &[usize],
    make_cursor: impl Fn(usize) -> String,
    requested_cursor: Option<&str>,
    mut items: Vec<Value>,
    byte_cap: usize,
    mut render: impl FnMut(Vec<Value>, &PageState) -> Page,
) -> (Page, PageState) {
    let too_small = |render: &mut dyn FnMut(Vec<Value>, &PageState) -> Page| {
        let state = PageState {
            next_cursor: requested_cursor.map(str::to_owned),
            complete: false,
            warning: Some(format!(
                "the output budget ({byte_cap} bytes) is too small for a single result; raise the byte or token limit"
            )),
        };
        (render(Vec::new(), &state), state)
    };
    let state = PageState {
        complete: next_cursor.is_none(),
        next_cursor,
        warning: None,
    };
    let page = render(items.clone(), &state);
    // Nothing to page through (for example summary sections): the cut stays reported in
    // `omitted_for_budget`.
    if page.omitted == 0 || keys.len() < items.len() {
        return (page, state);
    }
    let mut shown = page.included;
    loop {
        if shown == 0 {
            return too_small(&mut render);
        }
        items.truncate(shown);
        let state = PageState {
            next_cursor: Some(make_cursor(keys[shown - 1])),
            complete: false,
            warning: None,
        };
        let page = render(items.clone(), &state);
        // The longer cursor may push one more item out: cut again until it fits.
        if page.omitted == 0 {
            return (page, state);
        }
        shown = page.included;
    }
}

/// Entries of a timeline before the page shown, reachable with `cursor` (none when the page
/// starts at the first entry).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Earlier {
    pub cursor: Option<String>,
    pub count: usize,
}

/// [`fit_page`] for a timeline page. On a first page (no cursor) that the byte cap would cut
/// before its anchor, the entries before the anchor are dropped one by one until the anchor
/// fits: the anchor is always shown, and the dropped entries join the earlier ones. `render`
/// also gets the earlier entries; `complete` is only true when none remain on either side.
/// Returns the page, its state, the earlier entries and how many leading items were dropped.
pub fn fit_timeline_page(
    tl: &Timeline,
    requested_cursor: Option<&str>,
    items: Vec<Value>,
    byte_cap: usize,
    mut render: impl FnMut(Vec<Value>, &PageState, &Earlier) -> Page,
) -> (Page, PageState, Earlier, usize) {
    let anchor = requested_cursor
        .is_none()
        .then(|| tl.entries.iter().position(|e| e.anchor))
        .flatten()
        .filter(|&a| a < items.len() && tl.positions.len() == items.len())
        .unwrap_or(0);
    let mut skip = 0;
    loop {
        let earlier = Earlier {
            cursor: tl.earlier_cursor_to(tl.positions.get(skip).copied().unwrap_or(0)),
            count: tl.positions.get(skip).copied().unwrap_or(0),
        };
        let (page, state) = fit_page(
            tl.next_cursor.clone(),
            &tl.positions[skip.min(tl.positions.len())..],
            |p| tl.cursor_after(p),
            requested_cursor,
            items[skip.min(items.len())..].to_vec(),
            byte_cap,
            |items, state| {
                let state = PageState {
                    complete: state.complete && earlier.cursor.is_none(),
                    ..state.clone()
                };
                render(items, &state, &earlier)
            },
        );
        if skip >= anchor || page.included > anchor - skip {
            let state = PageState {
                complete: state.complete && earlier.cursor.is_none(),
                ..state
            };
            return (page, state, earlier, skip);
        }
        skip += 1;
    }
}

/// Most components named in a `remaining` summary.
pub const REMAINING_COMPONENTS: usize = 5;
const MAX_REMAINING_NAME_BYTES: usize = 80;

/// Facts about the matching events a search page does not show, the first `shown` rows of
/// `outcome` being shown: their count, the count per severity, the most frequent components
/// with the number of distinct ones, and the first and last of them in file order as
/// `[offset, time]`. Every figure is exact. `None` when nothing remains.
pub fn remaining_summary(
    index: &EventIndex,
    outcome: &SearchOutcome,
    shown: usize,
    redactions: &mut Redactions,
) -> Option<Value> {
    let mut rest = outcome.rest.clone();
    for &row in outcome.rows.iter().skip(shown) {
        rest.add(index, row);
    }
    let (first, last) = rest.rows?;
    let mut severities = serde_json::Map::new();
    for (code, &n) in rest.severities.iter().enumerate() {
        if n > 0 {
            let key = severity_letter(severity_from_code(code as u8)).unwrap_or("none");
            severities.insert(key.into(), json!(n));
        }
    }
    let mut components: Vec<(u32, u64)> = rest.components.into_iter().collect();
    let distinct = components.len();
    components.sort_by_key(|&(id, n)| (std::cmp::Reverse(n), id));
    let components: Vec<Value> = components
        .into_iter()
        .take(REMAINING_COMPONENTS)
        .map(|(id, n)| {
            let name = (id != NONE_U32).then(|| {
                truncate(
                    &redactions.clean(index.strings.get(id)),
                    MAX_REMAINING_NAME_BYTES,
                )
                .0
            });
            json!([name, n])
        })
        .collect();
    let bound = |row: usize| {
        let view = index.event(row);
        json!([offset_value(&view.id()), format_time(&view.time())])
    };
    Some(json!({
        "events": rest.events,
        "sev": severities,
        "components": components,
        "distinct_components": distinct,
        "first": bound(first),
        "last": bound(last),
    }))
}

/// One-line text form of [`remaining_summary`].
pub fn remaining_line(summary: &Value) -> String {
    let sev: Vec<String> = summary["sev"]
        .as_object()
        .map(|m| m.iter().map(|(k, n)| format!("{k} {n}")).collect())
        .unwrap_or_default();
    let components: Vec<String> = summary["components"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| format!("{} {}", c[0].as_str().unwrap_or("-"), c[1]))
                .collect()
        })
        .unwrap_or_default();
    let time = |k: &str| summary[k][1].as_str().unwrap_or("-").to_owned();
    format!(
        "remaining: {} event(s); {}; {} component(s): {}; from {} to {}",
        summary["events"],
        sev.join(", "),
        summary["distinct_components"],
        components.join(", "),
        time("first"),
        time("last"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{Limits, json_page};
    use serde_json::Map;

    fn outcome(rows: usize) -> SearchOutcome {
        SearchOutcome {
            rows: (0..rows).collect(),
            cursor_keys: (0..rows).collect(),
            sort: crate::engine::query::SortOrder::File,
            matched: rows as u64 + 10,
            candidates: rows as u64 + 10,
            query_hash: "0123456789abcdef".into(),
            next_cursor: Some(cursor_after("0123456789abcdef", rows - 1)),
            rest: Default::default(),
            warnings: Vec::new(),
        }
    }

    fn render_with(limits: Limits) -> impl FnMut(Vec<Value>, &PageState) -> Page {
        move |items, state| {
            let mut e = Map::new();
            e.insert("next_cursor".into(), json!(state.next_cursor));
            e.insert("warning".into(), json!(state.warning));
            json_page(e, items, &limits)
        }
    }

    #[test]
    fn cut_page_continues_after_last_item_shown() {
        let items: Vec<Value> = (0..20)
            .map(|i| json!({"i": i, "pad": "x".repeat(80)}))
            .collect();
        let limits = Limits::resolve(Some(600), None);
        let (page, state) = fit_search_page(
            &outcome(20),
            None,
            items,
            limits.byte_cap(),
            render_with(limits),
        );
        assert!(page.included > 0 && page.omitted == 0, "{page:?}");
        assert!(page.text.len() <= 600);
        assert_eq!(
            state.next_cursor,
            Some(cursor_after("0123456789abcdef", page.included - 1))
        );
        assert!(!state.complete);
    }

    #[test]
    fn common_attributes_are_hoisted_once() {
        let mut rows = vec![
            json!([1, 1, null, "I", "A", null, null, "a", {"attributes": {"buf": "main", "k": 1}}]),
            json!([2, "=q1"]),
            json!([3, 2, null, "I", "A", null, null, "b", {"attributes": {"buf": "main"}, "truncated": true}]),
        ];
        let common = hoist_common_attributes(&mut rows).unwrap();
        assert_eq!(common, json!({"buf": "main"}));
        assert_eq!(rows[0][8], json!({"attributes": {"k": 1}}));
        assert_eq!(rows[2][8], json!({"truncated": true}));
        let mut different = vec![
            json!([1, 1, null, "I", "A", null, null, "a", {"attributes": {"buf": "main"}}]),
            json!([3, 2, null, "I", "A", null, null, "b", {"attributes": {"buf": "system"}}]),
        ];
        assert!(hoist_common_attributes(&mut different).is_none());
        let mut plain = vec![json!([1, 1, null, "I", "A", null, null, "a"]); 2];
        assert!(hoist_common_attributes(&mut plain).is_none());
        let mut only = vec![
            json!([1, 1, null, "I", "A", null, null, "a", {"attributes": {"buf": "main"}}]);
            2
        ];
        hoist_common_attributes(&mut only).unwrap();
        assert_eq!(only[0].as_array().unwrap().len(), 8);
    }

    #[test]
    fn lists_without_cursor_keys_are_cut_not_paged() {
        let items: Vec<Value> = (0..40)
            .map(|i| json!({"kind": "x", "i": i, "pad": "y".repeat(60)}))
            .collect();
        let limits = Limits::resolve(Some(800), None);
        let (page, state) = fit_page(
            None,
            &[],
            |_| unreachable!(),
            None,
            items,
            limits.byte_cap(),
            render_with(limits),
        );
        assert!(page.omitted > 0 && page.included > 0);
        assert!(state.next_cursor.is_none());
    }

    #[test]
    fn budget_too_small_keeps_the_requested_cursor() {
        let items = vec![json!({"pad": "x".repeat(2_000)})];
        let limits = Limits::resolve(Some(400), None);
        let (page, state) = fit_search_page(
            &outcome(1),
            Some("c1.0123456789abcdef.7"),
            items,
            limits.byte_cap(),
            render_with(limits),
        );
        assert_eq!(page.included, 0);
        assert_eq!(state.next_cursor.as_deref(), Some("c1.0123456789abcdef.7"));
        assert!(state.warning.is_some());
    }
}
