//! M13: totals of a `bench-mcp` report per corpus split and strategy, and the regression
//! check against the committed baseline (ADR-0060).
//!
//! A regression is a strategy that surfaces fewer essential evidence lines or fewer relevant
//! components on an incident than the baseline, returns more than 10 % more bytes, or is
//! missing. Byte counts vary slightly with the machine (path lengths in the responses), hence
//! the tolerance; evidence and component counts do not.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bench_mcp::STRATEGIES;

pub const BYTES_TOLERANCE: f64 = 1.10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Score {
    pub incident: String,
    pub split: String,
    pub strategy: String,
    pub calls: u64,
    pub essential_found: u64,
    pub essential_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components_in_top10: Option<(u64, u64)>,
    pub total_bytes: u64,
    pub estimated_tokens: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Baseline {
    pub schema_version: u32,
    pub scores: Vec<Score>,
}

/// Scores of a `bench-mcp` report (`schema_version` 2).
pub fn scores(report: &Value) -> Result<Vec<Score>> {
    let results = report["results"]
        .as_array()
        .context("not a bench-mcp report: no `results`")?;
    let u = |v: &Value| v.as_u64().unwrap_or(0);
    Ok(results
        .iter()
        .map(|r| Score {
            incident: r["incident"].as_str().unwrap_or_default().to_owned(),
            split: r["split"].as_str().unwrap_or("development").to_owned(),
            strategy: r["strategy"].as_str().unwrap_or_default().to_owned(),
            calls: u(&r["calls"]),
            essential_found: u(&r["essential_found"]),
            essential_total: u(&r["essential_total"]),
            components_in_top10: r["relevant_components_in_top10"]
                .as_array()
                .map(|a| (u(&a[0]), u(&a[1]))),
            total_bytes: u(&r["total_bytes"]),
            estimated_tokens: u(&r["total_estimated_tokens"]),
        })
        .collect())
}

/// 95 % Wilson score interval of `k` successes out of `n`.
pub fn wilson(k: u64, n: u64) -> (f64, f64) {
    if n == 0 {
        return (0.0, 0.0);
    }
    let (k, n, z) = (k as f64, n as f64, 1.96_f64);
    let p = k / n;
    let denominator = 1.0 + z * z / n;
    let center = (p + z * z / (2.0 * n)) / denominator;
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / denominator;
    ((center - half).max(0.0), (center + half).min(1.0))
}

/// Totals per split and strategy, as a text table.
pub fn totals(scores: &[Score]) -> String {
    let mut out = format!(
        "{:<12} {:<24} {:>4} {:>9} {:>9} {:>14} {:>5} {:>6} {:>10} {:>9}\n",
        "split",
        "strategy",
        "inc",
        "found",
        "recall",
        "95% interval",
        "hit",
        "calls",
        "bytes",
        "est.tok"
    );
    for split in ["development", "holdout"] {
        for strategy in STRATEGIES {
            let rows: Vec<&Score> = scores
                .iter()
                .filter(|s| s.split == split && s.strategy == *strategy)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let found: u64 = rows.iter().map(|s| s.essential_found).sum();
            let total: u64 = rows.iter().map(|s| s.essential_total).sum();
            let (lo, hi) = wilson(found, total);
            // Incidents with at least one essential line found.
            let hit = rows.iter().filter(|s| s.essential_found > 0).count();
            out.push_str(&format!(
                "{split:<12} {strategy:<24} {:>4} {:>9} {:>8.1}% {:>5.1}%-{:>5.1}% {:>5} {:>6} {:>10} {:>9}\n",
                rows.len(),
                format!("{found}/{total}"),
                100.0 * found as f64 / total.max(1) as f64,
                100.0 * lo,
                100.0 * hi,
                hit,
                rows.iter().map(|s| s.calls).sum::<u64>(),
                rows.iter().map(|s| s.total_bytes).sum::<u64>(),
                rows.iter().map(|s| s.estimated_tokens).sum::<u64>(),
            ));
        }
    }
    out
}

/// Regressions of `current` against `baseline`, and the improvements (which only a reviewed
/// `--update` turns into the new baseline).
pub fn compare(baseline: &[Score], current: &[Score]) -> (Vec<String>, Vec<String>) {
    let key = |s: &Score| (s.incident.clone(), s.strategy.clone());
    let now: BTreeMap<_, _> = current.iter().map(|s| (key(s), s)).collect();
    let mut regressions = Vec::new();
    let mut improvements = Vec::new();
    for b in baseline {
        let name = format!("{} / {}", b.incident, b.strategy);
        let Some(c) = now.get(&key(b)) else {
            regressions.push(format!("{name}: missing"));
            continue;
        };
        if c.essential_found < b.essential_found {
            regressions.push(format!(
                "{name}: essential {}/{} (baseline {})",
                c.essential_found, c.essential_total, b.essential_found
            ));
        } else if c.essential_found > b.essential_found {
            improvements.push(format!(
                "{name}: essential {}/{} (baseline {})",
                c.essential_found, c.essential_total, b.essential_found
            ));
        }
        if let (Some((cf, ct)), Some((bf, _))) = (c.components_in_top10, b.components_in_top10) {
            if cf < bf {
                regressions.push(format!(
                    "{name}: relevant components in top 10 {cf}/{ct} (baseline {bf})"
                ));
            } else if cf > bf {
                improvements.push(format!(
                    "{name}: relevant components in top 10 {cf}/{ct} (baseline {bf})"
                ));
            }
        }
        if c.total_bytes as f64 > b.total_bytes as f64 * BYTES_TOLERANCE {
            regressions.push(format!(
                "{name}: {} bytes returned (baseline {}, tolerance 10 %)",
                c.total_bytes, b.total_bytes
            ));
        }
    }
    let known: Vec<_> = baseline.iter().map(key).collect();
    for c in current.iter().filter(|c| !known.contains(&key(c))) {
        improvements.push(format!(
            "{} / {}: new, essential {}/{}",
            c.incident, c.strategy, c.essential_found, c.essential_total
        ));
    }
    (regressions, improvements)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(incident: &str, found: u64, bytes: u64) -> Score {
        Score {
            incident: incident.to_owned(),
            split: "development".to_owned(),
            strategy: "rank-timeline".to_owned(),
            calls: 4,
            essential_found: found,
            essential_total: 3,
            components_in_top10: Some((found, 3)),
            total_bytes: bytes,
            estimated_tokens: bytes / 3,
        }
    }

    #[test]
    fn regressions_are_fewer_findings_more_bytes_or_missing_rows() {
        let baseline = [
            score("i01", 3, 10_000),
            score("i02", 2, 10_000),
            score("i03", 2, 10_000),
        ];
        let current = [
            score("i01", 2, 10_000),
            score("i02", 3, 11_500),
            score("i04", 1, 9_000),
        ];
        let (regressions, improvements) = compare(&baseline, &current);
        assert_eq!(
            regressions,
            [
                "i01 / rank-timeline: essential 2/3 (baseline 3)",
                "i01 / rank-timeline: relevant components in top 10 2/3 (baseline 3)",
                "i02 / rank-timeline: 11500 bytes returned (baseline 10000, tolerance 10 %)",
                "i03 / rank-timeline: missing",
            ]
        );
        assert_eq!(
            improvements,
            [
                "i02 / rank-timeline: essential 3/3 (baseline 2)",
                "i02 / rank-timeline: relevant components in top 10 3/3 (baseline 2)",
                "i04 / rank-timeline: new, essential 1/3",
            ]
        );
        assert!(compare(&baseline, &baseline).0.is_empty());
    }

    #[test]
    fn wilson_interval_matches_known_values() {
        let (lo, hi) = wilson(18, 19);
        assert!(
            (lo - 0.754).abs() < 0.001 && (hi - 0.991).abs() < 0.001,
            "{lo} {hi}"
        );
        assert_eq!(wilson(0, 0), (0.0, 0.0));
    }
}
