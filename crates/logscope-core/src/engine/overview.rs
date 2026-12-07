//! Global statistics of an indexed snapshot (spec section 10.1, `inspect view=overview`).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::render::format_time;
use crate::store::index::{EventIndex, NONE_U16, NONE_U32, TimeKind, severity_from_code};

#[derive(Debug, Clone, Serialize)]
pub struct ComponentStat {
    pub name: String,
    pub events: u64,
    pub warn: u64,
    pub error: u64,
    pub fatal: u64,
}

/// Time coverage of one clock domain group (same clock, all rollovers).
#[derive(Debug, Clone, Serialize)]
pub struct TimeCoverage {
    pub kind: TimeKind,
    pub clock: u32,
    pub events: u64,
    pub first: Option<String>,
    pub last: Option<String>,
    pub rollovers: u16,
    /// Rows of the first and last events, for references to them.
    #[serde(skip)]
    pub rows: (usize, usize),
}

#[derive(Debug, Clone, Serialize)]
pub struct Overview {
    pub events: u64,
    pub events_without_time: u64,
    pub time_coverage: Vec<TimeCoverage>,
    pub severity: BTreeMap<String, u64>,
    pub components_total: u64,
    pub events_without_component: u64,
    pub top_components: Vec<ComponentStat>,
    pub other_components_events: u64,
    pub processes: u64,
    pub attribute_keys: Vec<(String, u64)>,
}

/// Running time coverage of one clock: event count, earliest and latest (order value, row),
/// highest rollover seen.
struct Span {
    events: u64,
    first: (i128, usize),
    last: (i128, usize),
    rollovers: u16,
}

/// Computes the overview; `top` bounds the component list.
pub fn overview(index: &EventIndex, top: usize) -> Overview {
    let c = &index.columns;
    let mut per_component: BTreeMap<u32, ComponentStat> = BTreeMap::new();
    let mut severity: BTreeMap<String, u64> = BTreeMap::new();
    let mut without_component = 0;
    let mut coverage: BTreeMap<(TimeKind, u32, bool), Span> = BTreeMap::new();
    let mut without_time = 0;
    let mut pids = std::collections::BTreeSet::new();
    let mut set_counts: Vec<u64> = vec![0; index.attr_sets.len()];

    for row in 0..index.len() {
        let sev = severity_from_code(c.severity[row]);
        let sev_name = sev.map_or("none", |s| s.as_str());
        *severity.entry(sev_name.to_owned()).or_default() += 1;
        let component = c.component[row];
        if component == NONE_U32 {
            without_component += 1;
        } else {
            let stat = per_component
                .entry(component)
                .or_insert_with(|| ComponentStat {
                    name: index.strings.get(component).to_owned(),
                    events: 0,
                    warn: 0,
                    error: 0,
                    fatal: 0,
                });
            stat.events += 1;
            match sev_name {
                "warn" => stat.warn += 1,
                "error" => stat.error += 1,
                "fatal" => stat.fatal += 1,
                _ => {}
            }
        }
        let d = c.time_domain[row];
        if d == NONE_U16 {
            without_time += 1;
        } else {
            let domain = &index.domains[usize::from(d)];
            let v = domain.order_value(c.time_key[row]);
            let span = coverage
                .entry((domain.kind, domain.clock, domain.has_date))
                .or_insert(Span {
                    events: 0,
                    first: (v, row),
                    last: (v, row),
                    rollovers: 0,
                });
            span.events += 1;
            if v < span.first.0 {
                span.first = (v, row);
            }
            if v > span.last.0 {
                span.last = (v, row);
            }
            span.rollovers = span.rollovers.max(domain.rollover);
        }
        if c.pid[row] != NONE_U32 {
            pids.insert(c.pid[row]);
        }
        set_counts[c.attr_set[row] as usize] += 1;
    }

    let components_total = per_component.len() as u64;
    let mut components: Vec<ComponentStat> = per_component.into_values().collect();
    components.sort_by(|a, b| b.events.cmp(&a.events).then_with(|| a.name.cmp(&b.name)));
    let other: u64 = components.iter().skip(top).map(|s| s.events).sum();
    components.truncate(top);

    let mut keys: BTreeMap<String, u64> = BTreeMap::new();
    for (set, count) in index.attr_sets.iter().zip(&set_counts) {
        for (k, _) in set.iter() {
            *keys.entry(index.strings.get(*k).to_owned()).or_default() += count;
        }
    }
    let mut attribute_keys: Vec<(String, u64)> = keys.into_iter().filter(|(_, n)| *n > 0).collect();
    attribute_keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    attribute_keys.truncate(top);

    let time_coverage = coverage
        .into_iter()
        .map(|((kind, clock, _), span)| TimeCoverage {
            kind,
            clock,
            events: span.events,
            first: format_time(&index.event(span.first.1).time()),
            last: format_time(&index.event(span.last.1).time()),
            rollovers: span.rollovers,
            rows: (span.first.1, span.last.1),
        })
        .collect();

    Overview {
        events: index.len() as u64,
        events_without_time: without_time,
        time_coverage,
        severity,
        components_total,
        events_without_component: without_component,
        top_components: components,
        other_components_events: other,
        processes: pids.len() as u64,
        attribute_keys,
    }
}
