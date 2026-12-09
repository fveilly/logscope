//! `logscope-corpus`: deterministic incident corpus, M0 baselines and the M3.5 benchmark.

#![allow(clippy::print_stdout)]

mod agentic;
mod baseline;
mod bench_hooks;
mod bench_mcp;
mod bench_scale;
mod compare_eval;
mod generate;
mod grep_check;
mod incidents;
mod logchunks;
mod loghub;
mod model;
mod noise;
mod quality;
mod render;
mod rng;
mod tokens;
mod variants;

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "logscope-corpus",
    about = "Deterministic incident corpus and M0 baselines"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Generates the incidents and the reference noise; writes the digests if asked.
    Generate {
        #[arg(long, default_value = "corpus/generated")]
        out: PathBuf,
        /// Extra noise sizes in MiB (10 is always generated).
        #[arg(long, value_delimiter = ',')]
        noise_mib: Vec<u64>,
        /// Writes the digests of the reference set to this file.
        #[arg(long)]
        write_checksums: Option<PathBuf>,
    },
    /// Regenerates the reference set and compares it with the versioned digests.
    Verify {
        #[arg(long, default_value = "corpus/generated")]
        out: PathBuf,
        #[arg(long, default_value = "corpus/checksums.sha256")]
        expected: PathBuf,
    },
    /// grep/ripgrep baseline: performance on noise and evidence recall per incident.
    BaselineGrep {
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        #[arg(long)]
        grep: Option<String>,
        #[arg(long)]
        rg: Option<String>,
        #[arg(long, value_delimiter = ',', default_value = "10,100")]
        noise_mib: Vec<u64>,
        #[arg(long, default_value_t = 5)]
        runs: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/baseline-grep.json")]
        out: PathBuf,
    },
    /// Fixture command baseline: native run and redirect + grep.
    BaselineCommands {
        #[arg(long)]
        fixture: String,
        #[arg(long)]
        grep: Option<String>,
        /// Path of the `logscope` binary: also measures `logscope run` (M5.1).
        #[arg(long)]
        logscope: Option<String>,
        #[arg(long, default_value_t = 3)]
        runs: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/baseline-commands.json")]
        out: PathBuf,
    },
    /// M8.1: per-call overhead of `logscope hook` (one process per call, as the host runs it).
    BenchHooks {
        /// Path of the `logscope` binary.
        #[arg(long)]
        logscope: String,
        #[arg(long, default_value_t = 50)]
        runs: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/m81-hooks.json")]
        out: PathBuf,
    },
    /// M9: compares every incident with a healthy run of the same scenario.
    CompareEval {
        #[arg(long, default_value = "bench-out/m9-compare.json")]
        out: PathBuf,
    },
    /// M3.5: scripted investigations of every incident through `logscope mcp`.
    BenchMcp {
        /// Path of the `logscope` binary.
        #[arg(long)]
        logscope: String,
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/m35-mcp.json")]
        out: PathBuf,
    },
    /// M13.1: profiling of repeated global ranking and snapshot verification, with 1 to N
    /// concurrent investigations through `logscope mcp` (spec section 6.4).
    BenchScale {
        /// Path of the `logscope` binary.
        #[arg(long)]
        logscope: String,
        /// Source files (repeatable).
        #[arg(long = "file", required = true)]
        files: Vec<PathBuf>,
        /// Numbers of concurrent servers.
        #[arg(long, value_delimiter = ',', default_value = "1,2,4,8")]
        concurrency: Vec<usize>,
        /// Runs of each ranking query per server.
        #[arg(long, default_value_t = 3)]
        repeats: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/m13.1-scale.json")]
        out: PathBuf,
    },
    /// M13: totals of a `bench-mcp` report per split (development, holdout) and strategy;
    /// fails on a regression against the baseline, or writes it with `--update`.
    Quality {
        #[arg(long, default_value = "bench-out/m35-mcp.json")]
        report: PathBuf,
        #[arg(long, default_value = "docs/benchmarks/data/quality-baseline.json")]
        baseline: PathBuf,
        /// Writes the report's scores as the new baseline (after review).
        #[arg(long)]
        update: bool,
    },
    /// M3.5: prepares live Claude Code runs: one prompt per incident in `<out>/prompts`, and
    /// `<out>/workdir` holding the logs only (never the annotations, which give the answers).
    AgenticPrompts {
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        #[arg(long, default_value = "bench-out/agentic")]
        out: PathBuf,
        /// Only these incident ids (repeatable; default: all), so the workdir holds no other log.
        #[arg(long = "incident")]
        incidents: Vec<String>,
    },
    /// M13.3: long-capture and healthy/failing pair variants of the conclusive development
    /// incidents, with their annotations (input of `agentic-prompts --corpus`).
    AgenticVariants {
        #[arg(long, default_value = "bench-out/agentic-variants")]
        out: PathBuf,
        /// Minutes of logcat noise before each long variant's incident.
        #[arg(long, default_value_t = 60)]
        lead_minutes: u64,
    },
    /// M13.3: incidents that defeat obvious searches (ADR-0082), with their annotations
    /// (input of `agentic-prompts --corpus` and `grep-check`).
    AgenticHard {
        #[arg(long, default_value = "bench-out/agentic-hard")]
        out: PathBuf,
    },
    /// M13.3: runs each incident's obvious searches with grep and checks that none reaches
    /// its essential lines early (ADR-0082's hardness gate).
    GrepCheck {
        #[arg(long, default_value = "bench-out/agentic-hard")]
        corpus: PathBuf,
        /// grep executable.
        #[arg(long, default_value = "grep")]
        grep: PathBuf,
        #[arg(long, default_value = "bench-out/agentic-hard/grep-check.json")]
        out: PathBuf,
    },
    /// Evaluation on the loghub 2k samples (fetched by corpus/fetch-loghub.*): parsing,
    /// grouping against the ground-truth templates, and alerts in relevance order.
    LoghubEval {
        #[arg(long, default_value = "corpus/external/loghub")]
        dir: PathBuf,
        #[arg(long, default_value = "bench-out/loghub-eval.json")]
        out: PathBuf,
    },
    /// Real failing build logs (LogChunks, fetched by corpus/fetch-logchunks.*): writes a
    /// `bench-mcp` annotation for every labelled chunk found whole in its log.
    Logchunks {
        #[arg(long, default_value = "corpus/external/logchunks")]
        dir: PathBuf,
    },
    /// M5: renders representative outputs for token counting (`tokens` left empty).
    TokenSamples {
        /// Path of the `logscope` binary.
        #[arg(long)]
        logscope: String,
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        #[arg(long, default_value = "bench-out/token-samples.jsonl")]
        out: PathBuf,
    },
    /// M5: compares the token estimator with real counts filled in the samples.
    CalibrateTokens {
        #[arg(long, default_value = "bench-out/token-samples.jsonl")]
        samples: PathBuf,
        #[arg(long, default_value = "bench-out/token-calibration.json")]
        out: PathBuf,
    },
    /// M3.5: scores one live Claude Code run from its transcript (JSONL).
    AgenticReport {
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        /// Incident id, e.g. i01-playback-freeze.
        #[arg(long)]
        incident: String,
        /// Condition label: native, grep or logscope.
        #[arg(long)]
        condition: String,
        #[arg(long)]
        transcript: PathBuf,
        /// Words of the expected cause to look for in the final answer (repeatable).
        #[arg(long = "keyword")]
        keywords: Vec<String>,
        /// Log name in the workdir, when `agentic-prompts --incident` renumbered the logs.
        #[arg(long)]
        log_name: Option<String>,
        #[arg(long)]
        out: PathBuf,
    },
}

/// Neutral file name of an incident's log in the live-run workdir: the corpus names
/// (`i06-jsonl-pool-exhaustion.jsonl`) would give the answer away.
fn neutral_log_name(position: usize, ann: &bench_mcp::Annotation) -> String {
    let ext = std::path::Path::new(&ann.log_file)
        .extension()
        .map_or("log".into(), |e| e.to_string_lossy().into_owned());
    format!("incident-{:02}.{ext}", position + 1)
}

/// Prompt of a live run: the incident question only, never its title or annotation.
fn agentic_prompt(
    log_name: &str,
    baseline: Option<&str>,
    companion: Option<&str>,
    ann: &bench_mcp::Annotation,
) -> String {
    let healthy = baseline.map_or(String::new(), |b| {
        format!(" `logs/{b}` is a healthy run of the same scenario, for comparison.")
    });
    let other = companion.map_or(String::new(), |c| {
        let note = ann.companion_note.as_deref();
        format!(
            " `logs/{c}` {}.",
            note.unwrap_or("is another log of the same incident")
        )
    });
    format!(
        "The log file `logs/{log_name}` was captured during an incident.{healthy}{other}\n\n\
         Question: {}\n\n\
         Investigate the log and answer with: the probable cause, the supporting evidence \
         (line numbers), the alternatives you ruled out and why, and what remains uncertain.\n",
        ann.question
    )
}

fn write_json(path: &PathBuf, value: &impl serde::Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    fs::write(path, text).with_context(|| path.display().to_string())?;
    println!("wrote {}", path.display());
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Cmd::Generate {
            out,
            noise_mib,
            write_checksums,
        } => {
            let sums = generate::generate_reference_set(&out)?;
            for mib in noise_mib.into_iter().filter(|m| *m != 10) {
                let path = generate::write_noise(&out.join("noise"), mib)?;
                println!("wrote {}", path.display());
            }
            if let Some(path) = write_checksums {
                fs::write(&path, &sums)?;
                println!("wrote {}", path.display());
            }
            print!("{sums}");
        }
        Cmd::Verify { out, expected } => {
            let actual = generate::generate_reference_set(&out)?;
            let expected_text = fs::read_to_string(&expected)
                .with_context(|| expected.display().to_string())?
                .replace("\r\n", "\n");
            if actual != expected_text {
                bail!(
                    "corpus differs from {}:\n--- expected\n{expected_text}--- actual\n{actual}",
                    expected.display()
                );
            }
            println!("corpus OK ({} files)", actual.lines().count());
        }
        Cmd::BaselineGrep {
            corpus,
            grep,
            rg,
            noise_mib,
            runs,
            machine,
            out,
        } => {
            let mut tools = Vec::new();
            if let Some(g) = grep {
                tools.push(("grep".to_owned(), g));
            }
            if let Some(r) = rg {
                tools.push(("rg".to_owned(), r));
            }
            if tools.is_empty() {
                bail!("give --grep and/or --rg");
            }
            let report = baseline::grep_baseline(&corpus, &tools, &noise_mib, runs, &machine)?;
            write_json(&out, &report)?;
        }
        Cmd::BaselineCommands {
            fixture,
            grep,
            logscope,
            runs,
            machine,
            out,
        } => {
            let scratch = out
                .parent()
                .map(|p| p.join("commands-scratch"))
                .unwrap_or_else(|| PathBuf::from("commands-scratch"));
            let report = baseline::command_baseline(
                &fixture,
                grep.as_deref(),
                logscope.as_deref(),
                runs,
                &machine,
                &scratch,
            )?;
            write_json(&out, &report)?;
        }
        Cmd::BenchHooks {
            logscope,
            runs,
            machine,
            out,
        } => {
            let scratch = out
                .parent()
                .map(|p| p.join("hooks-scratch"))
                .unwrap_or_else(|| PathBuf::from("hooks-scratch"));
            let report = bench_hooks::hook_benchmark(&logscope, runs.max(1), &machine, &scratch)?;
            write_json(&out, &report)?;
        }
        Cmd::BenchScale {
            logscope,
            files,
            concurrency,
            repeats,
            machine,
            out,
        } => {
            let home = out
                .parent()
                .map(|p| p.join("scale-state"))
                .unwrap_or_else(|| PathBuf::from("scale-state"));
            let report = bench_scale::scale_benchmark(
                &logscope,
                &files,
                &concurrency,
                repeats.max(1),
                &machine,
                &home,
            )?;
            write_json(&out, &report)?;
        }
        Cmd::CompareEval { out } => {
            let scratch = out
                .parent()
                .map(|p| p.join("compare-scratch"))
                .unwrap_or_else(|| PathBuf::from("compare-scratch"));
            let report = compare_eval::evaluate(&scratch)?;
            write_json(&out, &report)?;
        }
        Cmd::BenchMcp {
            logscope,
            corpus,
            machine,
            out,
        } => {
            let home = out
                .parent()
                .map(|p| p.join("m35-state"))
                .unwrap_or_else(|| PathBuf::from("m35-state"));
            let report = bench_mcp::mcp_benchmark(&logscope, &corpus, &machine, &home)?;
            for r in &report.results {
                println!(
                    "{:<34} {:<18} calls {:>2}  {:>7} B  {:>6} est. tokens  essential {}/{}",
                    r.incident,
                    r.strategy,
                    r.calls,
                    r.total_bytes,
                    r.total_estimated_tokens,
                    r.essential_found,
                    r.essential_total
                );
            }
            write_json(&out, &report)?;
        }
        Cmd::Quality {
            report,
            baseline,
            update,
        } => {
            let text = fs::read_to_string(&report).with_context(|| report.display().to_string())?;
            let current = quality::scores(&serde_json::from_str(&text)?)?;
            print!("{}", quality::totals(&current));
            if update {
                let mut scores = current;
                scores.sort_by(|a, b| (&a.incident, &a.strategy).cmp(&(&b.incident, &b.strategy)));
                write_json(
                    &baseline,
                    &quality::Baseline {
                        schema_version: 1,
                        scores,
                    },
                )?;
                return Ok(());
            }
            let text =
                fs::read_to_string(&baseline).with_context(|| baseline.display().to_string())?;
            let base: quality::Baseline = serde_json::from_str(&text)?;
            let (regressions, improvements) = quality::compare(&base.scores, &current);
            for line in &improvements {
                println!("better: {line}");
            }
            for line in &regressions {
                println!("REGRESSION: {line}");
            }
            if !regressions.is_empty() {
                bail!(
                    "{} regression(s) against {}",
                    regressions.len(),
                    baseline.display()
                );
            }
            println!(
                "no regression against {} ({} scores)",
                baseline.display(),
                base.scores.len()
            );
        }
        Cmd::AgenticPrompts {
            corpus,
            out,
            incidents,
        } => {
            let prompts = out.join("prompts");
            let logs = out.join("workdir/logs");
            fs::create_dir_all(&prompts)?;
            fs::create_dir_all(&logs)?;
            fs::create_dir_all(out.join("runs"))?;
            let mut selected = bench_mcp::annotations(&corpus)?;
            if !incidents.is_empty() {
                selected.retain(|a| incidents.contains(&a.id));
                if selected.len() != incidents.len() {
                    bail!("unknown incident among {incidents:?}");
                }
            }
            for (position, ann) in selected.iter().enumerate() {
                let name = neutral_log_name(position, ann);
                let baseline = ann.baseline_file.as_ref().map(|b| {
                    let healthy = name.replacen('.', "-healthy.", 1);
                    (corpus.join(b), healthy)
                });
                let companion = ann.companion_file.as_ref().map(|c| {
                    let ext = std::path::Path::new(c)
                        .extension()
                        .map_or("log".into(), |e| e.to_string_lossy().into_owned());
                    let stem = name.split('.').next().unwrap_or(&name);
                    (corpus.join(c), format!("{stem}-server.{ext}"))
                });
                let path = prompts.join(format!("{}.md", ann.id));
                let prompt = agentic_prompt(
                    &name,
                    baseline.as_ref().map(|b| b.1.as_str()),
                    companion.as_ref().map(|c| c.1.as_str()),
                    ann,
                );
                fs::write(&path, prompt)?;
                let log = corpus.join(&ann.log_file);
                fs::copy(&log, logs.join(&name)).with_context(|| log.display().to_string())?;
                for (src, copy) in baseline.iter().chain(&companion) {
                    fs::copy(src, logs.join(copy)).with_context(|| src.display().to_string())?;
                }
                println!("wrote {} (logs/{name})", path.display());
            }
            println!("logs copied to {}", logs.display());
        }
        Cmd::AgenticVariants { out, lead_minutes } => {
            let written = variants::write(&out, lead_minutes)?;
            println!("wrote {} files to {}", written.len(), out.display());
        }
        Cmd::AgenticHard { out } => {
            let written = variants::write_hard(&out)?;
            println!("wrote {} files to {}", written.len(), out.display());
        }
        Cmd::GrepCheck { corpus, grep, out } => {
            let report = grep_check::run(&corpus, &grep)?;
            for row in &report {
                println!(
                    "{:<40} {:<26} {:<24} matches {:>7} bytes {:>9} first essential {:>6} {}",
                    row.incident,
                    row.file,
                    row.query,
                    row.matches,
                    row.bytes,
                    row.first_essential_rank
                        .map_or("-".into(), |r| r.to_string()),
                    if row.hard { "hard" } else { "EASY" }
                );
            }
            write_json(&out, &report)?;
            if report.iter().any(|r| !r.hard) {
                bail!("an obvious search reaches essential evidence early");
            }
        }
        Cmd::Logchunks { dir } => {
            let s = logchunks::prepare(&dir)?;
            println!(
                "{} labelled chunks: {} found whole ({} lines; {} development, {} holdout), {} not found",
                s.labelled, s.found, s.essential_lines, s.development, s.holdout, s.not_found
            );
        }
        Cmd::LoghubEval { dir, out } => {
            let report = loghub::evaluate(&dir)?;
            println!(
                "{:<12} {:<7} {:>6} {:>5} {:>5} {:>5} {:>5} {:>5} {:>4}/{:<4} {:>5} {:>5}  alerts",
                "dataset",
                "format",
                "events",
                "time",
                "sev",
                "comp",
                "sevOK",
                "compOK",
                "pred",
                "true",
                "GA",
                "pure"
            );
            for d in &report.datasets {
                let f = |x: Option<f64>| x.map_or("  -  ".to_owned(), |v| format!("{v:.2}"));
                println!(
                    "{:<12} {:<7} {:>6} {:>5.2} {:>5.2} {:>5.2} {:>5} {:>5} {:>4}/{:<4} {:>5.2} {:>5.2}  {}",
                    d.dataset,
                    d.format,
                    d.events,
                    d.with_time,
                    d.with_severity,
                    d.with_component,
                    f(d.severity_agreement),
                    f(d.component_agreement),
                    d.predicted_groups,
                    d.true_templates,
                    d.grouping_accuracy,
                    d.merge_purity,
                    d.alerts.map_or(String::new(), |a| format!(
                        "{a} total, first 30: file {} / relevance {}",
                        d.alerts_in_first30_file_order.unwrap_or(0),
                        d.alerts_in_first30_relevance.unwrap_or(0)
                    ))
                );
            }
            write_json(&out, &report)?;
        }
        Cmd::TokenSamples {
            logscope,
            corpus,
            out,
        } => {
            let home = out
                .parent()
                .map(|p| p.join("token-state"))
                .unwrap_or_else(|| PathBuf::from("token-state"));
            let samples = tokens::samples(&logscope, &corpus, &home)?;
            tokens::write_samples(&out, &samples)?;
            println!(
                "wrote {} samples to {}; fill `tokens` with a real tokenizer, then run calibrate-tokens",
                samples.len(),
                out.display()
            );
        }
        Cmd::CalibrateTokens { samples, out } => {
            let report = tokens::calibrate(&samples)?;
            println!(
                "{} samples, {} underestimated, estimate/real median {:.2} (min {:.2}), safe bytes/token {:.2}",
                report.samples,
                report.underestimated,
                report.ratio_median,
                report.ratio_min,
                report.safe_bytes_per_token
            );
            write_json(&out, &report)?;
        }
        Cmd::AgenticReport {
            corpus,
            incident,
            condition,
            transcript,
            keywords,
            log_name,
            out,
        } => {
            let anns = bench_mcp::annotations(&corpus)?;
            let position = anns
                .iter()
                .position(|a| a.id == incident)
                .with_context(|| format!("unknown incident {incident}"))?;
            let ann = &anns[position];
            let log_name = log_name.unwrap_or_else(|| neutral_log_name(position, ann));
            let result = agentic::score(&transcript, ann, &log_name, &condition, &keywords)?;
            write_json(&out, &result)?;
        }
    }
    Ok(())
}
