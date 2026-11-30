//! Calibration of the token estimator (spec section 9.1, M5).
//!
//! `token-samples` renders representative outputs (search pages, timelines, summaries,
//! rankings, raw log excerpts) with the real `logscope` binary and writes them as JSON Lines
//! with `"tokens": null`. The operator fills `tokens` with a real tokenizer (for example the
//! token counting endpoint of the model provider): this tool never calls a network
//! service. `calibrate-tokens` then compares the estimator with the real counts.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bench_mcp::annotations;

/// Bytes per token of the `conservative-v1` estimator (logscope-core `render`).
pub const CONSERVATIVE_V1_BYTES_PER_TOKEN: f64 = 3.0;

#[derive(Debug, Serialize, Deserialize)]
pub struct Sample {
    pub id: String,
    pub kind: String,
    pub bytes: usize,
    pub text: String,
    /// Real token count, filled by the operator.
    pub tokens: Option<u64>,
}

fn run_json(logscope: &str, home: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(logscope)
        .args(args)
        .env("LOGSCOPE_HOME", home)
        .env("LOGSCOPE_CONFIG", home.join("no-config.toml"))
        .env("LOGSCOPE_PROFILES_DIR", home.join("no-profiles"))
        .output()
        .with_context(|| format!("run {logscope}"))?;
    if !out.status.success() {
        bail!(
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Renders the samples of every incident.
pub fn samples(logscope: &str, corpus: &Path, home: &Path) -> Result<Vec<Sample>> {
    std::fs::create_dir_all(home)?;
    let mut out = Vec::new();
    let mut push = |id: String, kind: &str, text: String| {
        out.push(Sample {
            id,
            kind: kind.to_owned(),
            bytes: text.len(),
            text,
            tokens: None,
        });
    };
    for ann in annotations(corpus)? {
        let file = corpus.join(&ann.log_file);
        let file = file.to_string_lossy().into_owned();
        let symptom = &ann.naive_queries[0];
        let search = run_json(
            logscope,
            home,
            &[
                "search",
                &file,
                "-t",
                symptom,
                "--regex",
                "--sort",
                "relevance",
                "--json",
            ],
        )?;
        let anchor = serde_json::from_str::<Value>(&search)?["data"][0]["id"]
            .as_str()
            .map(str::to_owned);
        push(format!("{}/search", ann.id), "search_json", search);
        let text = run_json(
            logscope,
            home,
            &[
                "search",
                &file,
                "-t",
                symptom,
                "--regex",
                "--sort",
                "relevance",
            ],
        )?;
        push(format!("{}/search-text", ann.id), "search_text", text);
        push(
            format!("{}/rank", ann.id),
            "rank_json",
            run_json(logscope, home, &["rank", &file, "-t", symptom, "--json"])?,
        );
        if let Some(anchor) = anchor {
            for mode in ["compact", "summary"] {
                push(
                    format!("{}/timeline-{mode}", ann.id),
                    &format!("timeline_{mode}"),
                    run_json(
                        logscope,
                        home,
                        &[
                            "timeline", &file, "--anchor", &anchor, "--before", "60s", "--mode",
                            mode, "--json",
                        ],
                    )?,
                );
            }
        }
        // A raw excerpt of the log itself (what native tools would return).
        let raw = std::fs::read(corpus.join(&ann.log_file))?;
        let start = raw.len() / 2;
        let end = (start + 6_000).min(raw.len());
        push(
            format!("{}/raw", ann.id),
            "raw_log",
            String::from_utf8_lossy(&raw[start..end]).into_owned(),
        );
    }
    Ok(out)
}

pub fn write_samples(path: &Path, samples: &[Sample]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    for s in samples {
        serde_json::to_writer(&mut f, s)?;
        f.write_all(b"\n")?;
    }
    f.flush()?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct KindStats {
    pub kind: String,
    pub samples: usize,
    /// Real bytes per token.
    pub bytes_per_token_min: f64,
    pub bytes_per_token_median: f64,
    pub bytes_per_token_max: f64,
}

#[derive(Debug, Serialize)]
pub struct Calibration {
    pub estimator: &'static str,
    pub estimator_bytes_per_token: f64,
    pub samples: usize,
    /// Samples whose estimate is below the real count.
    pub underestimated: usize,
    /// Estimate / real: 1.0 is exact, above 1.0 is conservative.
    pub ratio_min: f64,
    pub ratio_median: f64,
    pub ratio_max: f64,
    /// Largest bytes-per-token that never underestimates these samples.
    pub safe_bytes_per_token: f64,
    pub by_kind: Vec<KindStats>,
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Compares `conservative-v1` with the real counts of the samples that have one.
pub fn calibrate(path: &Path) -> Result<Calibration> {
    let file = std::fs::File::open(path).with_context(|| path.display().to_string())?;
    let mut counted: Vec<(String, f64, f64)> = Vec::new();
    for line in std::io::BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let s: Sample = serde_json::from_str(&line)?;
        if let Some(t) = s.tokens.filter(|t| *t > 0) {
            counted.push((s.kind, s.text.len() as f64, t as f64));
        }
    }
    if counted.is_empty() {
        bail!("no sample has a real `tokens` count; fill them first");
    }
    let mut ratios: Vec<f64> = counted
        .iter()
        .map(|(_, bytes, real)| (bytes / CONSERVATIVE_V1_BYTES_PER_TOKEN).ceil() / real)
        .collect();
    let underestimated = ratios.iter().filter(|r| **r < 1.0).count();
    let safe = counted
        .iter()
        .map(|(_, bytes, real)| bytes / real)
        .fold(f64::INFINITY, f64::min);
    let mut kinds: Vec<String> = counted.iter().map(|c| c.0.clone()).collect();
    kinds.sort();
    kinds.dedup();
    let by_kind = kinds
        .into_iter()
        .map(|kind| {
            let mut bpt: Vec<f64> = counted
                .iter()
                .filter(|c| c.0 == kind)
                .map(|c| c.1 / c.2)
                .collect();
            let med = median(&mut bpt);
            KindStats {
                kind,
                samples: bpt.len(),
                bytes_per_token_min: bpt[0],
                bytes_per_token_median: med,
                bytes_per_token_max: bpt[bpt.len() - 1],
            }
        })
        .collect();
    let ratio_median = median(&mut ratios);
    Ok(Calibration {
        estimator: "conservative-v1",
        estimator_bytes_per_token: CONSERVATIVE_V1_BYTES_PER_TOKEN,
        samples: ratios.len(),
        underestimated,
        ratio_min: ratios[0],
        ratio_median,
        ratio_max: ratios[ratios.len() - 1],
        safe_bytes_per_token: safe,
        by_kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_reports_underestimates_and_safe_ratio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let samples = [
            Sample {
                id: "a".into(),
                kind: "k".into(),
                bytes: 300,
                text: "x".repeat(300),
                tokens: Some(80), // 3.75 bytes/token: estimate 100, conservative
            },
            Sample {
                id: "b".into(),
                kind: "k".into(),
                bytes: 300,
                text: "y".repeat(300),
                tokens: Some(150), // 2 bytes/token: estimate 100, under
            },
            Sample {
                id: "c".into(),
                kind: "k".into(),
                bytes: 10,
                text: "z".repeat(10),
                tokens: None,
            },
        ];
        write_samples(&path, &samples).unwrap();
        let c = calibrate(&path).unwrap();
        assert_eq!(c.samples, 2);
        assert_eq!(c.underestimated, 1);
        assert!((c.safe_bytes_per_token - 2.0).abs() < 1e-9);
        let empty = dir.path().join("e.jsonl");
        write_samples(&empty, &samples[2..]).unwrap();
        assert!(calibrate(&empty).is_err());
    }
}
