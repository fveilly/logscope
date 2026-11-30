//! Evaluation on real logs: the loghub 2k samples (https://github.com/logpai/loghub).
//!
//! Each sample comes with a structured CSV giving, per line, the fields a parser should find
//! (time, level, component...) and the ground-truth message template (`EventId`); BGL and
//! Thunderbird also label alert lines. The evaluation measures, per dataset:
//!
//! - parsing: detected format, events, share of events with a time, a severity and a
//!   component, and agreement of severity and component with the ground truth;
//! - grouping: how LogScope's deterministic templates partition the lines compared with
//!   the ground truth (grouping accuracy, and the share of lines whose group never mixes
//!   two true templates, the property that matters for "no event hidden by a merge");
//! - relevance (labelled datasets): alerts among the first 30 events in file order and in
//!   relevance order.
//!
//! The data is fetched by `corpus/fetch-loghub.{sh,ps1}` and never committed.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use logscope_core::engine::query::{QuerySpec, SortOrder};
use logscope_core::engine::relevance::template_key;
use logscope_core::engine::{OpenOptions, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::store::index::NONE_U32;
use logscope_model::{CancelToken, Severity};
use serde::Serialize;

pub const DATASETS: &[&str] = &[
    "Android",
    "Apache",
    "BGL",
    "Hadoop",
    "HDFS",
    "HealthApp",
    "HPC",
    "Linux",
    "Mac",
    "OpenSSH",
    "OpenStack",
    "Proxifier",
    "Spark",
    "Thunderbird",
    "Windows",
    "Zookeeper",
];

/// Minimal RFC 4180 reader (quoted fields, doubled quotes, newlines inside quotes).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Normalised severity of a ground-truth level, when it is one.
fn level_severity(level: &str) -> Option<Severity> {
    match level.trim().to_ascii_lowercase().as_str() {
        "v" | "verbose" | "trace" | "finest" | "finer" => Some(Severity::Trace),
        "d" | "debug" | "fine" => Some(Severity::Debug),
        "i" | "info" | "information" | "notice" | "informational" => Some(Severity::Info),
        "w" | "warn" | "warning" => Some(Severity::Warn),
        "e" | "error" | "err" | "severe" | "crit" | "critical" => Some(Severity::Error),
        "f" | "fatal" | "a" | "alert" | "emerg" | "panic" | "failure" => Some(Severity::Fatal),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
pub struct DatasetResult {
    pub dataset: String,
    pub format: String,
    pub selection: String,
    pub lines: usize,
    pub events: usize,
    pub with_time: f64,
    pub with_severity: f64,
    pub with_component: f64,
    /// Agreement with the ground-truth level, over lines whose level is a severity.
    pub severity_agreement: Option<f64>,
    pub component_agreement: Option<f64>,
    pub true_templates: usize,
    pub predicted_groups: usize,
    /// Lines whose predicted group is exactly their true group.
    pub grouping_accuracy: f64,
    /// Lines whose predicted group holds only one true template (no merge across templates).
    pub merge_purity: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts_in_first30_file_order: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts_in_first30_relevance: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct LoghubReport {
    pub schema_version: u32,
    pub source: &'static str,
    pub datasets: Vec<DatasetResult>,
}

fn column(header: &[String], name: &str) -> Option<usize> {
    header.iter().position(|h| h == name)
}

fn share(n: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        ((n as f64 / total as f64) * 1000.0).round() / 1000.0
    }
}

pub fn evaluate(dir: &Path) -> Result<LoghubReport> {
    let formats = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let mut out = Vec::new();
    for name in DATASETS {
        let log = dir.join(name).join(format!("{name}_2k.log"));
        let csv_path = dir.join(name).join(format!("{name}_2k.log_structured.csv"));
        if !log.exists() {
            continue;
        }
        let csv =
            std::fs::read_to_string(&csv_path).with_context(|| csv_path.display().to_string())?;
        let rows = parse_csv(&csv);
        let header = &rows[0];
        let truth: Vec<&Vec<String>> = rows[1..]
            .iter()
            .filter(|r| r.len() == header.len())
            .collect();
        let event_col = column(header, "EventId").context("EventId column")?;
        let level_col = column(header, "Level");
        let component_col = column(header, "Component");
        let label_col = column(header, "Label");

        let opened = open_index(&log, &formats, &OpenOptions::default(), &cancel)
            .with_context(|| log.display().to_string())?;
        let report = &opened.meta.ingest_report;
        let index = &opened.index;
        let c = &index.columns;

        // Per line (1-based): predicted template, severity, component of its event.
        let lines = truth.len();
        let mut predicted: Vec<Option<u64>> = vec![None; lines + 1];
        let mut sev_by_line: Vec<Option<Severity>> = vec![None; lines + 1];
        let mut comp_by_line: Vec<Option<String>> = vec![None; lines + 1];
        let (mut with_time, mut with_sev, mut with_comp) = (0, 0, 0);
        for (row, &component) in c.component.iter().enumerate() {
            let view = index.event(row);
            let raw = opened
                .snapshot
                .read_range(view.byte_start(), u64::from(view.byte_len()))?;
            let message = &raw[view.message_offset().min(raw.len())..];
            let key = template_key(component, message);
            with_time += usize::from(view.time_domain().is_some());
            with_sev += usize::from(view.severity().is_some());
            with_comp += usize::from(component != NONE_U32);
            let range = view.lines(&raw);
            for line in range.start..=range.end {
                let l = line as usize;
                if l <= lines {
                    predicted[l] = Some(key);
                    sev_by_line[l] = view.severity();
                    comp_by_line[l] = view.component().map(str::to_owned);
                }
            }
        }

        // Grouping accuracy (Zhu et al.) and merge purity.
        let truth_ids: Vec<&str> = truth.iter().map(|r| r[event_col].as_str()).collect();
        let mut pair: HashMap<(u64, &str), usize> = HashMap::new();
        let mut pred_size: HashMap<u64, usize> = HashMap::new();
        let mut true_size: HashMap<&str, usize> = HashMap::new();
        for (i, t) in truth_ids.iter().enumerate() {
            let p = predicted[i + 1].unwrap_or(u64::MAX - i as u64);
            *pair.entry((p, t)).or_default() += 1;
            *pred_size.entry(p).or_default() += 1;
            *true_size.entry(t).or_default() += 1;
        }
        let (mut exact, mut pure) = (0, 0);
        for (i, t) in truth_ids.iter().enumerate() {
            let p = predicted[i + 1].unwrap_or(u64::MAX - i as u64);
            let both = pair[&(p, *t)];
            if both == pred_size[&p] {
                pure += 1;
                if both == true_size[t] {
                    exact += 1;
                }
            }
        }

        let agreement = |col: Option<usize>, f: &dyn Fn(usize, &str) -> Option<bool>| {
            let col = col?;
            let (mut n, mut ok) = (0, 0);
            for (i, r) in truth.iter().enumerate() {
                if let Some(good) = f(i + 1, &r[col]) {
                    n += 1;
                    ok += usize::from(good);
                }
            }
            (n > 0).then(|| share(ok, n))
        };
        let severity_agreement = agreement(level_col, &|line, level| {
            level_severity(level).map(|s| sev_by_line[line] == Some(s))
        });
        let component_agreement = agreement(component_col, &|line, comp| {
            let comp = comp.trim();
            (!comp.is_empty()).then(|| comp_by_line[line].as_deref() == Some(comp))
        });

        // Alerts in the first 30 events, file order and relevance order.
        let (mut alerts, mut first_file, mut first_rel) = (None, None, None);
        if let Some(col) = label_col {
            let is_alert: Vec<bool> = truth.iter().map(|r| r[col].trim() != "-").collect();
            alerts = Some(is_alert.iter().filter(|a| **a).count());
            let count = |sort: SortOrder| -> Result<usize> {
                let spec = QuerySpec {
                    sort,
                    limit: 30,
                    ..QuerySpec::default()
                };
                let outcome = search(&opened.snapshot, index, &spec, &cancel)?;
                Ok(outcome
                    .rows
                    .iter()
                    .filter(|r| {
                        let view = index.event(**r);
                        let raw = opened
                            .snapshot
                            .read_range(view.byte_start(), u64::from(view.byte_len()))
                            .unwrap_or_default();
                        let line = view.lines(&raw).start as usize;
                        line >= 1 && line <= is_alert.len() && is_alert[line - 1]
                    })
                    .count())
            };
            first_file = Some(count(SortOrder::File)?);
            first_rel = Some(count(SortOrder::Relevance)?);
        }

        let events = index.len();
        out.push(DatasetResult {
            dataset: (*name).to_owned(),
            format: opened.meta.backend_id.clone(),
            selection: report["selection_mode"].as_str().unwrap_or("?").to_owned(),
            lines,
            events,
            with_time: share(with_time, events),
            with_severity: share(with_sev, events),
            with_component: share(with_comp, events),
            severity_agreement,
            component_agreement,
            true_templates: true_size.len(),
            predicted_groups: pred_size.len(),
            grouping_accuracy: share(exact, lines),
            merge_purity: share(pure, lines),
            alerts,
            alerts_in_first30_file_order: first_file,
            alerts_in_first30_relevance: first_rel,
        });
    }
    Ok(LoghubReport {
        schema_version: 1,
        source: "loghub 2k samples (https://github.com/logpai/loghub), digests in corpus/loghub.sha256",
        datasets: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_handles_quotes_commas_and_newlines() {
        let rows = parse_csv("a,b,c\n1,\"x, \"\"y\"\"\",3\r\n2,\"multi\nline\",\n");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], ["1", "x, \"y\"", "3"]);
        assert_eq!(rows[2], ["2", "multi\nline", ""]);
    }

    #[test]
    fn levels_map_to_severities() {
        assert_eq!(level_severity("WARNING"), Some(Severity::Warn));
        assert_eq!(level_severity("E"), Some(Severity::Error));
        assert_eq!(level_severity("notice"), Some(Severity::Info));
        assert_eq!(level_severity("combo"), None);
    }
}
