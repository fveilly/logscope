//! M9 and M13.1: comparison of each incident (target) with a healthy run of the same
//! scenario (baseline): the incident without its essential, supporting and consequence
//! records. The distractors stay in both, as in a real pair of runs, so a useful comparison
//! does not show them. Measures, in the top changes, how many essential lines are shown (as
//! the first or last occurrence of a change), how many distractors are, how many changes show
//! no annotated line at all (false differences), and where the first divergence falls.
//!
//! Two baselines are measured:
//!
//! - `shared`: the same noise as the incident, which favours the comparison;
//! - `other`: the noise of another run of the scenario (every generator reseeded), so the
//!   two runs also differ by their noise, as real runs do.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use logscope_core::engine::compare::{ChangeKind, Comparison, compare};
use logscope_core::engine::query::QuerySpec;
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_model::CancelToken;
use serde::Serialize;

use crate::incidents::{self, Incident};
use crate::model::{Evidence, Role};
use crate::render::render;
use crate::rng::with_variant;

/// Top changes inspected.
pub const TOP: [usize; 2] = [5, 15];

#[derive(Debug, Serialize)]
pub struct IncidentResult {
    pub incident: String,
    pub split: &'static str,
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
    /// Top 5 and top 15 changes that show no essential, supporting or consequence line.
    pub false_differences: [usize; 2],
    /// Line of the first new warning-or-worse pattern, and whether it is essential.
    pub first_new_problem_line: Option<u64>,
    pub first_new_problem_essential: bool,
    /// Target line of the first divergence and its annotated role (none when unannotated).
    pub first_divergence_line: Option<u64>,
    pub first_divergence_kind: Option<ChangeKind>,
    pub first_divergence_role: Option<Role>,
    /// Landmarks aligning both runs.
    pub landmarks: usize,
}

#[derive(Debug, Serialize)]
pub struct Totals {
    pub split: &'static str,
    pub incidents: usize,
    pub essential_total: usize,
    pub essential_shown: [usize; 2],
    pub false_differences: [usize; 2],
    pub first_new_problem_essential: usize,
    /// First divergences by annotated role (`none`: no annotated line, `absent`: no
    /// divergence found).
    pub first_divergence_roles: BTreeMap<String, usize>,
}

#[derive(Debug, Serialize)]
pub struct Baseline {
    pub noise: &'static str,
    pub totals: Vec<Totals>,
    pub incidents: Vec<IncidentResult>,
}

#[derive(Debug, Serialize)]
pub struct CompareReport {
    pub schema_version: u32,
    pub method: &'static str,
    pub baselines: Vec<Baseline>,
}

pub fn healthy(incident: &Incident) -> Vec<crate::model::Record> {
    incident
        .records
        .iter()
        .filter(|r| {
            !matches!(
                r.annotation,
                Some((Role::Essential | Role::Supporting | Role::Consequence, _))
            )
        })
        .cloned()
        .collect()
}

fn measure(
    incident: &Incident,
    split: &'static str,
    evidence: &[Evidence],
    target: &OpenedIndex,
    c: &Comparison,
) -> IncidentResult {
    let roles: BTreeMap<u64, Role> = evidence.iter().map(|e| (e.line, e.role)).collect();
    let lines_of = |role: Role| -> BTreeSet<u64> {
        roles
            .iter()
            .filter(|(_, r)| **r == role)
            .map(|(l, _)| *l)
            .collect()
    };
    let essential = lines_of(Role::Essential);
    let distractors = lines_of(Role::Distractor);
    let line = |row: usize| target.index.event(row).line_start();
    let rows_of = |ch: &logscope_core::engine::compare::PatternChange| -> Vec<u64> {
        let mut rows: Vec<usize> = ch.target.map_or(Vec::new(), |o| vec![o.first, o.last]);
        rows.extend(ch.values.as_ref().map(|v| v.target_row));
        rows.into_iter().map(line).collect()
    };
    let shown =
        |n: usize| -> BTreeSet<u64> { c.changes.iter().take(n).flat_map(rows_of).collect() };
    let annotated = |l: &u64| {
        matches!(
            roles.get(l),
            Some(Role::Essential | Role::Supporting | Role::Consequence)
        )
    };
    let false_differences = TOP.map(|n| {
        c.changes
            .iter()
            .take(n)
            .filter(|ch| !rows_of(ch).iter().any(annotated))
            .count()
    });
    let count = |kind: ChangeKind| c.changes.iter().filter(|ch| ch.kind == kind).count();
    let first_line = c.first_new_problem.map(line);
    let divergence_line = c.first_divergence.map(|d| line(d.target_row));
    IncidentResult {
        incident: incident.id.to_owned(),
        split,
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
        false_differences,
        first_new_problem_line: first_line,
        first_new_problem_essential: first_line.is_some_and(|l| essential.contains(&l)),
        first_divergence_line: divergence_line,
        first_divergence_kind: c.first_divergence.map(|d| c.changes[d.change].kind),
        first_divergence_role: divergence_line.and_then(|l| roles.get(&l).copied()),
        landmarks: c.landmarks,
    }
}

fn totals(results: &[IncidentResult]) -> Vec<Totals> {
    ["development", "holdout"]
        .into_iter()
        .map(|split| {
            let rows: Vec<&IncidentResult> = results.iter().filter(|r| r.split == split).collect();
            let sum2 = |f: &dyn Fn(&IncidentResult) -> [usize; 2]| {
                rows.iter().fold([0, 0], |a, r| {
                    let v = f(r);
                    [a[0] + v[0], a[1] + v[1]]
                })
            };
            let mut roles: BTreeMap<String, usize> = BTreeMap::new();
            for r in &rows {
                let name = match (r.first_divergence_line, r.first_divergence_role) {
                    (None, _) => "absent".to_owned(),
                    (Some(_), None) => "none".to_owned(),
                    (Some(_), Some(role)) => serde_json::to_value(role)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                };
                *roles.entry(name).or_default() += 1;
            }
            Totals {
                split,
                incidents: rows.len(),
                essential_total: rows.iter().map(|r| r.essential_total).sum(),
                essential_shown: sum2(&|r| r.essential_shown),
                false_differences: sum2(&|r| r.false_differences),
                first_new_problem_essential: rows
                    .iter()
                    .filter(|r| r.first_new_problem_essential)
                    .count(),
                first_divergence_roles: roles,
            }
        })
        .collect()
}

pub fn evaluate(scratch: &Path) -> Result<CompareReport> {
    fs::create_dir_all(scratch)?;
    let formats = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let options = OpenOptions::default();
    let targets = incidents::all();
    let mut baselines = Vec::new();
    for (noise, variant) in [("shared", 0u64), ("other", 1u64)] {
        let sources = with_variant(variant, incidents::all);
        let mut results = Vec::new();
        for (incident, source) in targets.iter().zip(&sources) {
            let (target_bytes, evidence) = render(&incident.clock, &incident.records);
            let (baseline_bytes, _) = render(&source.clock, &healthy(source));
            let ext = incident.extension();
            let target_path = scratch.join(format!("{}.{ext}", incident.id));
            let baseline_path = scratch.join(format!("{}-healthy-{noise}.{ext}", incident.id));
            fs::write(&target_path, &target_bytes)?;
            fs::write(&baseline_path, &baseline_bytes)?;
            let target = open_index(&target_path, &formats, &options, &cancel)
                .with_context(|| target_path.display().to_string())?;
            let baseline = open_index(&baseline_path, &formats, &options, &cancel)
                .with_context(|| baseline_path.display().to_string())?;
            let c = compare(&baseline, &target, &QuerySpec::default(), &cancel)?;
            let r = measure(
                incident,
                incidents::split(incident.id),
                &evidence,
                &target,
                &c,
            );
            println!(
                "{noise:<6} {:<30} changes {:>4} (new {:>3}, missing {:>3}, more {:>2}, fewer {:>2}, values {:>2})  essential {}/{} top5, {}/{} top15  false {}/{}  first divergence {} ({:?}, {} landmarks)",
                r.incident,
                r.changes,
                r.new,
                r.missing,
                r.more,
                r.fewer,
                r.values,
                r.essential_shown[0],
                r.essential_total,
                r.essential_shown[1],
                r.essential_total,
                r.false_differences[0],
                r.false_differences[1],
                r.first_divergence_role
                    .map_or("-".to_owned(), |role| format!("{role:?}")),
                r.first_divergence_kind,
                r.landmarks,
            );
            results.push(r);
        }
        let totals = totals(&results);
        for t in &totals {
            println!(
                "{noise:<6} {:<12} {} incidents  essential {}/{} top5, {}/{} top15  false {}/{}  first new problem essential {}  first divergence {:?}",
                t.split,
                t.incidents,
                t.essential_shown[0],
                t.essential_total,
                t.essential_shown[1],
                t.essential_total,
                t.false_differences[0],
                t.false_differences[1],
                t.first_new_problem_essential,
                t.first_divergence_roles
            );
        }
        baselines.push(Baseline {
            noise,
            totals,
            incidents: results,
        });
    }
    Ok(CompareReport {
        schema_version: 2,
        method: "target: the incident; baseline: the incident without its essential, supporting and consequence records (distractors kept), with the incident's noise (shared) or another run's (other); shown: first or last occurrence of one of the top changes; false difference: a top change showing no essential, supporting or consequence line",
        baselines,
    })
}
