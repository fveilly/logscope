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
use crate::formats::FormatRegistry;
use crate::render::{Page, Redactions, format_time, truncate};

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
        next_cursor: outcome.next_cursor.clone(),
        complete: outcome.next_cursor.is_none(),
        warning: None,
    };
    let page = render(items.clone(), &state);
    if page.omitted == 0 {
        return (page, state);
    }
    let mut shown = page.included;
    loop {
        if shown == 0 {
            return too_small(&mut render);
        }
        items.truncate(shown);
        let state = PageState {
            next_cursor: Some(cursor_after(&outcome.query_hash, outcome.rows[shown - 1])),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{Limits, json_page};
    use serde_json::Map;

    fn outcome(rows: usize) -> SearchOutcome {
        SearchOutcome {
            rows: (0..rows).collect(),
            matched: rows as u64 + 10,
            candidates: rows as u64 + 10,
            query_hash: "0123456789abcdef".into(),
            next_cursor: Some(cursor_after("0123456789abcdef", rows - 1)),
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
