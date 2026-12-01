//! M9: comparison of each incident (target) with a healthy run of the same scenario
//! (baseline): the incident without its essential, supporting and consequence records. The
//! distractors stay in both, as in a real pair of runs, so a useful comparison does not show
//! them. Measures, in the top changes, how many essential lines are shown (as the first or
//! last occurrence of a change) and how many distractors are.
//!
//! The noise of both runs is identical, which favours the comparison: two real runs differ
//! by their noise too.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use logscope_core::engine::compare::{ChangeKind, compare};
use logscope_core::engine::query::QuerySpec;
use logscope_core::engine::{OpenOptions, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_model::CancelToken;
use serde::Serialize;

use crate::incidents;
use crate::model::Role;
use crate::render::render;

/// Top changes inspected.
pub const TOP: [usize; 2] = [5, 15];

#[derive(Debug, Serialize)]
pub struct IncidentResult {
    pub incident: String,
    pub baseline_events: u64,
    pub target_events: u64,
    pub scale: f64,
    pub scale_from_shared_patterns: bool,
    pub changes: usize,
    pub new: usize,
    pub missing: usize,
    pub more: usize,
    pub fewer: usize,
    /// Value changes of shared patterns (reaches_zero, above_range, below_range, shifted).
    pub values: usize,
    pub essential_total: usize,
    /// Essential lines shown by the top 5 and top 15 changes.
    pub essential_shown: [usize; 2],
    /// Distractor lines shown by the top 5 and top 15 changes.
    pub distractors_shown: [usize; 2],
    /// Line of the first new warning-or-worse pattern, and whether it is essential.
    pub first_new_problem_line: Option<u64>,
    pub first_new_problem_essential: bool,
}

#[derive(Debug, Serialize)]
pub struct CompareReport {
    pub schema_version: u32,
    pub method: &'static str,
    pub incidents: Vec<IncidentResult>,
}

pub fn evaluate(scratch: &Path) -> Result<CompareReport> {
    fs::create_dir_all(scratch)?;
    let formats = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let options = OpenOptions::default();
    let mut results = Vec::new();
    for incident in incidents::all() {
        let (target_bytes, evidence) = render(&incident.clock, &incident.records);
        let healthy: Vec<_> = incident
            .records
            .iter()
            .filter(|r| {
                !matches!(
                    r.annotation,
                    Some((Role::Essential | Role::Supporting | Role::Consequence, _))
                )
            })
            .cloned()
            .collect();
        let (baseline_bytes, _) = render(&incident.clock, &healthy);
        let ext = incident.extension();
        let target_path = scratch.join(format!("{}.{ext}", incident.id));
        let baseline_path = scratch.join(format!("{}-healthy.{ext}", incident.id));
        fs::write(&target_path, &target_bytes)?;
        fs::write(&baseline_path, &baseline_bytes)?;
        let target = open_index(&target_path, &formats, &options, &cancel)
            .with_context(|| target_path.display().to_string())?;
        let baseline = open_index(&baseline_path, &formats, &options, &cancel)
            .with_context(|| baseline_path.display().to_string())?;
        let c = compare(&baseline, &target, &QuerySpec::default(), &cancel)?;

        let lines_of = |role: Role| -> BTreeSet<u64> {
            evidence
                .iter()
                .filter(|e| e.role == role)
                .map(|e| e.line)
                .collect()
        };
        let essential = lines_of(Role::Essential);
        let distractors = lines_of(Role::Distractor);
        let line = |row: usize| target.index.event(row).line_start();
        let shown = |n: usize| -> BTreeSet<u64> {
            c.changes
                .iter()
                .take(n)
                .flat_map(|ch| {
                    let mut rows: Vec<usize> =
                        ch.target.map_or(Vec::new(), |o| vec![o.first, o.last]);
                    rows.extend(ch.values.as_ref().map(|v| v.target_row));
                    rows
                })
                .map(line)
                .collect()
        };
        let count = |kind: ChangeKind| c.changes.iter().filter(|ch| ch.kind == kind).count();
        let first_line = c.first_new_problem.map(line);
        let result = IncidentResult {
            incident: incident.id.to_owned(),
            baseline_events: c.baseline.events,
            target_events: c.target.events,
            scale: (c.scale * 1000.0).round() / 1000.0,
            scale_from_shared_patterns: c.scale_from_shared_patterns,
            changes: c.changes.len(),
            new: count(ChangeKind::New),
            missing: count(ChangeKind::Missing),
            more: count(ChangeKind::More),
            fewer: count(ChangeKind::Fewer),
            values: count(ChangeKind::ReachesZero)
                + count(ChangeKind::AboveRange)
                + count(ChangeKind::BelowRange)
                + count(ChangeKind::Shifted),
            essential_total: essential.len(),
            essential_shown: TOP.map(|n| shown(n).intersection(&essential).count()),
            distractors_shown: TOP.map(|n| shown(n).intersection(&distractors).count()),
            first_new_problem_line: first_line,
            first_new_problem_essential: first_line.is_some_and(|l| essential.contains(&l)),
        };
        println!(
            "{:<32} changes {:>3} (new {:>3}, missing {:>2}, more {:>2}, fewer {:>2}, values {:>2})  essential {}/{} top5, {}/{} top15  distractors {}/{}  first problem essential: {}",
            result.incident,
            result.changes,
            result.new,
            result.missing,
            result.more,
            result.fewer,
            result.values,
            result.essential_shown[0],
            result.essential_total,
            result.essential_shown[1],
            result.essential_total,
            result.distractors_shown[0],
            result.distractors_shown[1],
            result.first_new_problem_essential
        );
        results.push(result);
    }
    Ok(CompareReport {
        schema_version: 1,
        method: "target: the incident; baseline: the incident without its essential, supporting and consequence records (distractors kept); shown: first or last occurrence of one of the top changes",
        incidents: results,
    })
}
