//! M13.3: variants of the conclusive development incidents for the agentic benchmark,
//! written apart from the frozen corpus (spec section 15.2.3 asks for long captures and
//! healthy/failing pairs):
//!
//! - `<id>-long`: a logcat incident behind a lead-in of logcat noise, so the capture covers
//!   more than an hour before the incident and is too large to read whole;
//! - `<id>-pair`: the incident with a healthy run of the same scenario (its records without
//!   the essential, supporting and consequence ones, on other noise, as `compare-eval`'s
//!   `other` baseline).
//!
//! The annotations keep the incident's cause and evidence roles; their line numbers are
//! those of the variant's log.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::compare_eval::healthy;
use crate::generate::annotation_for;
use crate::incidents::{self, Incident};
use crate::model::{Annotation, Body, Record};
use crate::noise::LogcatNoise;
use crate::render::{Clock, render};
use crate::rng::with_variant;

const LEAD_SEED: u64 = 0x001E_AD1A;

/// The incident behind `lead_ms` of logcat noise; the buffer headers stay first.
fn long(incident: &Incident, lead_ms: u64) -> Result<(Clock, Vec<Record>)> {
    let start_ms_of_day = incident
        .clock
        .start_ms_of_day
        .checked_sub(lead_ms)
        .with_context(|| format!("{}: lead-in starts before midnight", incident.id))?;
    let headers = incident
        .records
        .iter()
        .take_while(|r| matches!(&r.body, Body::Raw(s) if s.starts_with("--------- beginning of")))
        .count();
    let mut records = incident.records[..headers].to_vec();
    records.extend(LogcatNoise::new(LEAD_SEED, 0).until(lead_ms));
    records.extend(incident.records[headers..].iter().cloned().map(|mut r| {
        r.t_ms += lead_ms;
        r
    }));
    let clock = Clock {
        start_ms_of_day,
        ..incident.clock
    };
    Ok((clock, records))
}

fn write_file(dir: &Path, name: &str, bytes: &[u8], written: &mut Vec<PathBuf>) -> Result<()> {
    let path = dir.join(name);
    fs::write(&path, bytes).with_context(|| path.display().to_string())?;
    written.push(path);
    Ok(())
}

fn write_annotation(dir: &Path, ann: &Annotation, written: &mut Vec<PathBuf>) -> Result<()> {
    let text = toml::to_string(ann).context("serialize annotation")?;
    write_file(dir, &format!("{}.toml", ann.id), text.as_bytes(), written)
}

pub fn write(out: &Path, lead_minutes: u64) -> Result<Vec<PathBuf>> {
    let logs = out.join("logs");
    let annotations = out.join("annotations");
    fs::create_dir_all(&logs)?;
    fs::create_dir_all(&annotations)?;
    let mut written = Vec::new();
    let others = with_variant(1, incidents::all);
    for (incident, other) in incidents::all().iter().zip(&others) {
        if incidents::split(incident.id) != "development" || !incident.conclusive {
            continue;
        }
        let ext = incident.extension();

        if incident.format.starts_with("logcat") {
            let (clock, records) = long(incident, lead_minutes * 60_000)?;
            let (bytes, evidence) = render(&clock, &records);
            let mut ann = annotation_for(incident, &bytes, evidence);
            ann.id = format!("{}-long", incident.id);
            ann.log_file = format!("logs/{}.{ext}", ann.id);
            write_file(&logs, &format!("{}.{ext}", ann.id), &bytes, &mut written)?;
            write_annotation(&annotations, &ann, &mut written)?;
        }

        let (bytes, evidence) = render(&incident.clock, &incident.records);
        let (healthy_bytes, _) = render(&other.clock, &healthy(other));
        let mut ann = annotation_for(incident, &bytes, evidence);
        ann.id = format!("{}-pair", incident.id);
        ann.log_file = format!("logs/{}.{ext}", ann.id);
        let baseline = format!("{}-healthy.{ext}", ann.id);
        ann.baseline_file = Some(format!("logs/{baseline}"));
        write_file(&logs, &format!("{}.{ext}", ann.id), &bytes, &mut written)?;
        write_file(&logs, &baseline, &healthy_bytes, &mut written)?;
        write_annotation(&annotations, &ann, &mut written)?;
    }
    Ok(written)
}

/// Writes the hard incidents of ADR-0082 (`g01` to `g06`) and their second files: a healthy
/// run (`baseline_file`) or a companion log of the same incident (`companion_file`).
pub fn write_hard(out: &Path) -> Result<Vec<PathBuf>> {
    let logs = out.join("logs");
    let annotations = out.join("annotations");
    fs::create_dir_all(&logs)?;
    fs::create_dir_all(&annotations)?;
    let mut written = Vec::new();
    for hard in incidents::hard::all() {
        let incident = &hard.incident;
        let (bytes, evidence) = render(&incident.clock, &incident.records);
        let mut ann = annotation_for(incident, &bytes, evidence);
        write_file(
            &logs,
            &format!("{}.{}", incident.id, incident.extension()),
            &bytes,
            &mut written,
        )?;
        if let Some(second) = &hard.second {
            let name = format!("{}-{}.{}", incident.id, second.suffix, second.ext);
            let (bytes, evidence) = render(&second.clock, &second.records);
            let path = format!("logs/{name}");
            if second.note.is_some() {
                ann.evidence.extend(evidence.into_iter().map(|mut e| {
                    e.file = Some(path.clone());
                    e
                }));
                ann.companion_file = Some(path);
                ann.companion_note = second.note.map(str::to_owned);
            } else {
                ann.baseline_file = Some(path);
            }
            write_file(&logs, &name, &bytes, &mut written)?;
        }
        write_annotation(&annotations, &ann, &mut written)?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_variant_keeps_headers_first_and_shifts_the_incident() {
        let incident = incidents::all().remove(0);
        let lead = 60_000;
        let (clock, records) = long(&incident, lead).unwrap();
        assert_eq!(clock.start_ms_of_day + lead, incident.clock.start_ms_of_day);
        assert!(matches!(&records[0].body, Body::Raw(_)));
        assert!(matches!(&records[1].body, Body::Raw(_)));
        assert!(records.windows(2).all(|w| w[0].t_ms <= w[1].t_ms));
        let annotated = |rs: &[Record]| rs.iter().filter(|r| r.annotation.is_some()).count();
        assert_eq!(annotated(&records), annotated(&incident.records));
        assert!(records.len() > incident.records.len() + 1000);
    }
}
