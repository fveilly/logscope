//! Baselines M0 : grep/ripgrep (performance et rappel des preuves) et commandes natives.
//!
//! Ces mesures servent de point de comparaison pour LogScope (spec sections 15.2, 15.2.1).
//! Elles ne mesurent pas le comportement de l'outil Bash de Claude Code lui-même : la
//! fenêtre de troncature de 30 000 caractères est une approximation déclarée.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::generate::{noise_file_name, write_noise};

/// Fenêtre de sortie approximant la troncature de l'outil Bash de Claude Code.
pub const TRUNCATION_WINDOW_CHARS: usize = 30_000;

#[derive(Debug, Serialize)]
pub struct Environment {
    pub machine: String,
    pub os: &'static str,
    pub arch: &'static str,
    pub reference_platform: bool,
    pub tools: Vec<ToolVersion>,
}

#[derive(Debug, Serialize)]
pub struct ToolVersion {
    pub name: String,
    pub path: String,
    pub version: String,
}

#[derive(Debug, Serialize)]
pub struct PerfResult {
    pub tool: String,
    pub file: String,
    pub file_bytes: u64,
    pub query: String,
    pub args: Vec<String>,
    pub runs: usize,
    pub median_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub output_bytes: usize,
}

#[derive(Debug, Serialize)]
pub struct RecallResult {
    pub incident: String,
    pub tool: String,
    pub query: String,
    pub output_lines: usize,
    pub output_bytes: usize,
    /// Estimation grossière (octets / 4) ; ce n'est pas une mesure de tokenizer.
    pub rough_tokens: usize,
    pub essential_total: usize,
    pub essential_found: usize,
    pub essential_found_in_window: usize,
}

/// Union sur toutes les requêtes naïves d'un incident : ce qu'un assistant obtiendrait en
/// lançant chaque requête l'une après l'autre, chaque sortie étant tronquée séparément.
#[derive(Debug, Serialize)]
pub struct IncidentUnion {
    pub incident: String,
    pub tool: String,
    pub queries: usize,
    pub total_output_bytes: usize,
    pub total_rough_tokens: usize,
    pub essential_total: usize,
    pub essential_found: usize,
    pub essential_found_in_window: usize,
}

#[derive(Debug, Serialize)]
pub struct GrepReport {
    pub schema_version: u32,
    pub environment: Environment,
    pub truncation_window_chars: usize,
    pub perf: Vec<PerfResult>,
    pub recall: Vec<RecallResult>,
    pub recall_union: Vec<IncidentUnion>,
}

#[derive(Debug, Deserialize)]
struct EvidenceRef {
    line: u64,
    role: String,
}

#[derive(Debug, Deserialize)]
struct AnnotationRef {
    id: String,
    log_file: String,
    naive_queries: Vec<String>,
    evidence: Vec<EvidenceRef>,
}

pub fn tool_version(name: &str, path: &str) -> ToolVersion {
    let version = Command::new(path)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());
    ToolVersion {
        name: name.to_owned(),
        path: path.to_owned(),
        version,
    }
}

pub fn environment(machine: &str, tools: Vec<ToolVersion>) -> Environment {
    Environment {
        machine: machine.to_owned(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        reference_platform: std::env::consts::OS == "linux",
        tools,
    }
}

fn run_capture(program: &str, args: &[String]) -> Result<(f64, Vec<u8>)> {
    let start = Instant::now();
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("run {program}"))?;
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    // grep et rg retournent 1 quand rien ne correspond : ce n'est pas une erreur ici.
    match output.status.code() {
        Some(0 | 1) => Ok((elapsed, output.stdout)),
        other => bail!(
            "{program} {args:?} failed with {other:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

fn stats(mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(f64::total_cmp);
    let median = samples[samples.len() / 2];
    (median, samples[0], samples[samples.len() - 1])
}

/// Outils de recherche à mesurer : `(nom, chemin)`.
pub type Tools = Vec<(String, String)>;

fn perf_args(tool: &str, query: &str, file: &Path) -> Vec<String> {
    let file = file.display().to_string();
    match tool {
        "rg" => vec!["-c".into(), "-i".into(), "-e".into(), query.into(), file],
        _ => vec!["-c".into(), "-i".into(), "-E".into(), query.into(), file],
    }
}

fn listing_args(tool: &str, query: &str, file: &Path) -> Vec<String> {
    let file = file.display().to_string();
    match tool {
        "rg" => vec![
            "-n".into(),
            "-i".into(),
            "--no-heading".into(),
            "-e".into(),
            query.into(),
            file,
        ],
        _ => vec!["-n".into(), "-i".into(), "-E".into(), query.into(), file],
    }
}

const PERF_QUERIES: &[&str] = &[
    "Waiting for key",
    "freeze|stall|buffering|timeout",
    " E [A-Za-z_]+ *:",
];

pub fn grep_baseline(
    corpus: &Path,
    tools: &Tools,
    noise_mib: &[u64],
    runs: usize,
    machine: &str,
) -> Result<GrepReport> {
    let versions = tools.iter().map(|(n, p)| tool_version(n, p)).collect();
    let mut perf = Vec::new();
    let noise_dir = corpus.join("noise");
    for &mib in noise_mib {
        let file = noise_dir.join(noise_file_name(mib));
        if !file.exists() {
            write_noise(&noise_dir, mib)?;
        }
        let file_bytes = fs::metadata(&file)?.len();
        for (name, path) in tools {
            for query in PERF_QUERIES {
                let args = perf_args(name, query, &file);
                // Une exécution à blanc pour chauffer le cache disque.
                run_capture(path, &args)?;
                let mut samples = Vec::with_capacity(runs);
                let mut output_bytes = 0;
                for _ in 0..runs {
                    let (ms, out) = run_capture(path, &args)?;
                    samples.push(ms);
                    output_bytes = out.len();
                }
                let (median_ms, min_ms, max_ms) = stats(samples);
                perf.push(PerfResult {
                    tool: name.clone(),
                    file: noise_file_name(mib),
                    file_bytes,
                    query: (*query).to_owned(),
                    args: args[..args.len() - 1].to_vec(),
                    runs,
                    median_ms,
                    min_ms,
                    max_ms,
                    output_bytes,
                });
            }
        }
    }

    let mut recall = Vec::new();
    let mut recall_union = Vec::new();
    let mut annotation_files: Vec<PathBuf> = fs::read_dir(corpus.join("annotations"))
        .context("corpus annotations missing; run `generate` first")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    annotation_files.sort();
    for ann_path in annotation_files {
        let ann: AnnotationRef = toml::from_str(&fs::read_to_string(&ann_path)?)
            .with_context(|| ann_path.display().to_string())?;
        let essential: BTreeSet<u64> = ann
            .evidence
            .iter()
            .filter(|e| e.role == "essential")
            .map(|e| e.line)
            .collect();
        let log = corpus.join(&ann.log_file);
        for (name, path) in tools {
            let mut found_all = BTreeSet::new();
            let mut found_window = BTreeSet::new();
            let mut total_bytes = 0;
            for query in &ann.naive_queries {
                let (_, out) = run_capture(path, &listing_args(name, query, &log))?;
                let (result, found, in_window) = recall_for(&ann.id, name, query, &out, &essential);
                total_bytes += result.output_bytes;
                found_all.extend(found);
                found_window.extend(in_window);
                recall.push(result);
            }
            recall_union.push(IncidentUnion {
                incident: ann.id.clone(),
                tool: name.clone(),
                queries: ann.naive_queries.len(),
                total_output_bytes: total_bytes,
                total_rough_tokens: total_bytes.div_ceil(4),
                essential_total: essential.len(),
                essential_found: found_all.len(),
                essential_found_in_window: found_window.len(),
            });
        }
    }

    Ok(GrepReport {
        schema_version: 2,
        environment: environment(machine, versions),
        truncation_window_chars: TRUNCATION_WINDOW_CHARS,
        perf,
        recall,
        recall_union,
    })
}

fn recall_for(
    incident: &str,
    tool: &str,
    query: &str,
    out: &[u8],
    essential: &BTreeSet<u64>,
) -> (RecallResult, BTreeSet<u64>, BTreeSet<u64>) {
    let text = String::from_utf8_lossy(out);
    let mut found = BTreeSet::new();
    let mut found_in_window = BTreeSet::new();
    let mut consumed_chars = 0usize;
    let mut output_lines = 0usize;
    for line in text.lines() {
        output_lines += 1;
        let line_chars = line.chars().count() + 1;
        let in_window = consumed_chars + line_chars <= TRUNCATION_WINDOW_CHARS;
        consumed_chars += line_chars;
        let Some((number, _)) = line.split_once(':') else {
            continue;
        };
        let Ok(number) = number.parse::<u64>() else {
            continue;
        };
        if essential.contains(&number) {
            found.insert(number);
            if in_window {
                found_in_window.insert(number);
            }
        }
    }
    let result = RecallResult {
        incident: incident.to_owned(),
        tool: tool.to_owned(),
        query: query.to_owned(),
        output_lines,
        output_bytes: out.len(),
        rough_tokens: out.len().div_ceil(4),
        essential_total: essential.len(),
        essential_found: found.len(),
        essential_found_in_window: found_in_window.len(),
    };
    (result, found, found_in_window)
}

#[derive(Debug, Serialize)]
pub struct CommandResult {
    pub case: String,
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub runs: usize,
    pub median_ms: f64,
    /// Variante « redirection vers fichier puis grep -c » : durée totale médiane.
    pub redirect_grep_median_ms: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct CommandReport {
    pub schema_version: u32,
    pub environment: Environment,
    pub commands: Vec<CommandResult>,
}

const COMMAND_CASES: &[(&str, &[&str])] = &[
    ("small-exit-0", &["exit", "--code", "0"]),
    ("exit-3", &["exit", "--code", "3"]),
    ("interleave-10k", &["interleave", "--lines", "10000"]),
    ("flood-stdout-40mib", &["flood", "--bytes", "41943040"]),
    (
        "flood-both-8mib",
        &["flood", "--bytes", "8388608", "--stream", "both"],
    ),
    ("stderr-only-info", &["stderr-info", "--frames", "2000"]),
    ("failing-test", &["failing-test"]),
    ("binary-1mib", &["binary", "--bytes", "1048576"]),
];

pub fn command_baseline(
    fixture: &str,
    grep: Option<&str>,
    runs: usize,
    machine: &str,
    scratch: &Path,
) -> Result<CommandReport> {
    fs::create_dir_all(scratch)?;
    let mut tools = vec![tool_version("fixture-cmd", fixture)];
    if let Some(g) = grep {
        tools.push(tool_version("grep", g));
    }
    let mut commands = Vec::new();
    for (case, args) in COMMAND_CASES {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut samples = Vec::with_capacity(runs);
        let mut last = None;
        for _ in 0..runs {
            let start = Instant::now();
            let output = Command::new(fixture)
                .args(&args)
                .stdin(Stdio::null())
                .output()?;
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
            last = Some(output);
        }
        let output = last.context("no run")?;
        let redirect_grep_median_ms = match grep {
            Some(g) => {
                let mut redirect_samples = Vec::with_capacity(runs);
                for _ in 0..runs {
                    let file = scratch.join(format!("{case}.out"));
                    let start = Instant::now();
                    Command::new(fixture)
                        .args(&args)
                        .stdin(Stdio::null())
                        .stdout(File::create(&file)?)
                        .stderr(Stdio::null())
                        .status()?;
                    let file_arg = file.display().to_string();
                    run_capture(
                        g,
                        &[
                            "-c".into(),
                            "-a".into(),
                            "-i".into(),
                            "error|fail".into(),
                            file_arg,
                        ],
                    )?;
                    redirect_samples.push(start.elapsed().as_secs_f64() * 1000.0);
                }
                Some(stats(redirect_samples).0)
            }
            None => None,
        };
        commands.push(CommandResult {
            case: (*case).to_owned(),
            args,
            exit_code: output.status.code(),
            stdout_bytes: output.stdout.len(),
            stderr_bytes: output.stderr.len(),
            runs,
            median_ms: stats(samples).0,
            redirect_grep_median_ms,
        });
    }
    Ok(CommandReport {
        schema_version: 1,
        environment: environment(machine, tools),
        commands,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_counts_only_essential_lines_and_window() {
        let essential: BTreeSet<u64> = [2, 50_000].into_iter().collect();
        let mut out = String::from("2:first essential\n3:other\n");
        out.push_str(&"9:padding padding padding padding\n".repeat(1_000));
        out.push_str("50000:late essential\n");
        let (result, _, _) = recall_for("i", "grep", "q", out.as_bytes(), &essential);
        assert_eq!(result.essential_total, 2);
        assert_eq!(result.essential_found, 2);
        assert_eq!(result.essential_found_in_window, 1);
        assert_eq!(result.output_lines, 1_003);
    }
}
