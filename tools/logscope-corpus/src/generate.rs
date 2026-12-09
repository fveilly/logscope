//! Writes the corpus to disk and computes reproducibility digests.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::incidents::{self, Incident};
use crate::model::Annotation;
use crate::noise::{LogcatNoise, buffer_headers};
use crate::render::{Clock, render};

/// Seed of the baseline noise (combined with the size in MiB).
pub const NOISE_SEED: u64 = 0x1065_C09E;

pub fn noise_file_name(mib: u64) -> String {
    format!("noise-{mib}mib.log")
}

pub fn annotation_for(
    incident: &Incident,
    bytes: &[u8],
    evidence: Vec<crate::model::Evidence>,
) -> Annotation {
    let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    Annotation {
        id: incident.id.to_owned(),
        split: incidents::split(incident.id).to_owned(),
        title: incident.title.to_owned(),
        format: incident.format.to_owned(),
        log_file: format!("logs/{}.{}", incident.id, incident.extension()),
        baseline_file: None,
        companion_file: None,
        companion_note: None,
        question: incident.question.to_owned(),
        status: if incident.conclusive {
            "conclusive"
        } else {
            "inconclusive"
        }
        .to_owned(),
        expected_cause: incident.expected_cause.to_owned(),
        alternatives: to_vec(incident.alternatives),
        relevant_components: to_vec(incident.relevant_components),
        distractor_components: to_vec(incident.distractor_components),
        unknown_to_profiles: to_vec(incident.unknown_to_profiles),
        media_position_ms: incident.media_position_ms,
        naive_queries: to_vec(incident.naive_queries),
        line_count: bytes.iter().filter(|b| **b == b'\n').count() as u64,
        byte_count: bytes.len() as u64,
        evidence,
    }
}

/// Writes the incidents: `logs/` (given to the system under test) and `annotations/` (never given).
pub fn write_incidents(out: &Path) -> Result<Vec<PathBuf>> {
    let logs = out.join("logs");
    let annotations = out.join("annotations");
    fs::create_dir_all(&logs)?;
    fs::create_dir_all(&annotations)?;
    let mut written = Vec::new();
    for incident in incidents::all() {
        let (bytes, evidence) = render(&incident.clock, &incident.records);
        let essential = evidence
            .iter()
            .filter(|e| e.role == crate::model::Role::Essential)
            .count();
        if essential == 0 {
            bail!("incident {} has no essential evidence", incident.id);
        }
        let annotation = annotation_for(&incident, &bytes, evidence);
        let log_path = logs.join(format!("{}.{}", incident.id, incident.extension()));
        fs::write(&log_path, &bytes).with_context(|| log_path.display().to_string())?;
        let ann_path = annotations.join(format!("{}.toml", incident.id));
        let text = toml::to_string(&annotation).context("serialize annotation")?;
        fs::write(&ann_path, text).with_context(|| ann_path.display().to_string())?;
        written.push(log_path);
        written.push(ann_path);
    }
    Ok(written)
}

/// Writes logcat noise of at most `mib` MiB (complete lines only).
pub fn write_noise(out: &Path, mib: u64) -> Result<PathBuf> {
    fs::create_dir_all(out)?;
    let target = mib * 1024 * 1024;
    let clock = Clock {
        month: 11,
        day: 20,
        year: 2026,
        start_ms_of_day: 8 * 3_600_000,
    };
    let mut generator = LogcatNoise::new(NOISE_SEED ^ mib, 0);
    let mut bytes = render(&clock, &buffer_headers()).0;
    bytes.reserve(target as usize);
    loop {
        let (line, _) = render(&clock, &[generator.next_record()]);
        if (bytes.len() + line.len()) as u64 > target {
            break;
        }
        bytes.extend_from_slice(&line);
    }
    let path = out.join(noise_file_name(mib));
    fs::write(&path, &bytes).with_context(|| path.display().to_string())?;
    Ok(path)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Digests as `sha256  relative/path`, sorted by path, with `/` separators.
pub fn checksums(root: &Path, files: &[PathBuf]) -> Result<String> {
    let mut entries = BTreeMap::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap_or(file)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        entries.insert(rel, sha256_file(file)?);
    }
    Ok(entries
        .into_iter()
        .map(|(path, digest)| format!("{digest}  {path}\n"))
        .collect())
}

/// Generates the set verified in CI: incidents + 10 MiB of noise.
pub fn generate_reference_set(out: &Path) -> Result<String> {
    let mut files = write_incidents(out)?;
    files.push(write_noise(&out.join("noise"), 10)?);
    checksums(out, &files)
}
