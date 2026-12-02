//! M10: fallback tests for every backend (spec section 5.1). An output where a format is a
//! minority, among lines of plain prose, is not declared that format: detection falls back to
//! generic text with a warning, and nothing is lost. The format's content comes from the
//! fixtures the golden cases detect as that format; prose is at least three times its lines
//! and its bytes, either interleaved line by line or around it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use logscope_core::formats::{FormatRegistry, SelectionMode};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Fixtures of each backend, from the golden cases where detection chose it.
fn fixtures_by_backend() -> BTreeMap<String, Vec<PathBuf>> {
    let mut map: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for entry in std::fs::read_dir(root().join("tests/golden")).unwrap() {
        let path = entry.unwrap().path();
        let golden: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let report = &golden["report"];
        if report["selection_mode"] != "detected" {
            continue;
        }
        let backend = report["backend"].as_str().unwrap().to_owned();
        let fixture = root()
            .join("tests/fixtures")
            .join(golden["fixture"].as_str().unwrap());
        let list = map.entry(backend).or_default();
        if !list.contains(&fixture) {
            list.push(fixture);
        }
    }
    map
}

const PROSE: [&str; 6] = [
    "Release notes for the next sprint were reviewed by the whole team",
    "The meeting moved to Thursday afternoon because of the holiday",
    "Remember to update the onboarding guide before the new hires arrive",
    "Coffee machine on the third floor is working again",
    "Quarterly planning draft is ready for comments in the shared folder",
    "Please water the plants near the window while I am away",
];

/// Prose of at least three times `lines` lines and `bytes` bytes.
fn prose(prose: &mut impl Iterator<Item = &'static str>, lines: usize, bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = 0;
    while n < 3 * lines || out.len() < 3 * bytes {
        out.extend_from_slice(prose.next().unwrap().as_bytes());
        out.push(b'\n');
        n += 1;
    }
    out
}

fn lines(fixture: &[u8]) -> Vec<&[u8]> {
    fixture
        .split(|b| *b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
        .collect()
}

/// Each line of the fixture followed by prose.
fn interleaved(fixture: &[u8]) -> Vec<u8> {
    let mut text = PROSE.iter().copied().cycle();
    let mut out = Vec::new();
    for line in lines(fixture) {
        out.extend_from_slice(line);
        out.push(b'\n');
        out.extend(prose(&mut text, 1, line.len()));
    }
    out
}

/// The fixture whole, with prose before and after it.
fn surrounded(fixture: &[u8]) -> Vec<u8> {
    let mut text = PROSE.iter().copied().cycle();
    let half = lines(fixture).len().div_ceil(2);
    let mut out = prose(&mut text, half, fixture.len().div_ceil(2));
    out.extend_from_slice(fixture);
    if !fixture.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend(prose(&mut text, half, fixture.len().div_ceil(2)));
    out
}

/// One line per sample not read as text: backend, fixture, choice and best scores.
fn not_text(layout: fn(&[u8]) -> Vec<u8>, skip: &[&str]) -> (usize, usize, Vec<String>) {
    let registry = FormatRegistry::with_builtin();
    let fixtures = fixtures_by_backend();
    let mut problems = Vec::new();
    let mut checked = 0;
    for (backend, paths) in fixtures.iter().filter(|(b, _)| !skip.contains(&b.as_str())) {
        for path in paths {
            let sample = layout(&std::fs::read(path).unwrap());
            let selection = registry.select(&sample, None).unwrap();
            checked += 1;
            if selection.mode != SelectionMode::Fallback || selection.warning.is_none() {
                let scores: Vec<String> = selection
                    .candidates
                    .iter()
                    .take(3)
                    .map(|c| format!("{}={:.3}", c.id, c.detection.score))
                    .collect();
                problems.push(format!(
                    "{backend} ({}): {} {:?} [{}]",
                    path.file_name().unwrap().to_string_lossy(),
                    selection.backend.id(),
                    selection.mode,
                    scores.join(" ")
                ));
            }
        }
    }
    (fixtures.len(), checked, problems)
}

#[test]
fn format_lines_among_prose_fall_back_to_text() {
    // Text between the elements of a JUnit report is character data of the document, which
    // stays a report (see `prose_inside_a_junit_report_keeps_its_test_cases`).
    let (backends, checked, problems) = not_text(interleaved, &["junit"]);
    assert!(backends >= 17, "every structured backend has a fixture");
    assert!(
        problems.is_empty(),
        "{} of {checked} samples not read as text:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn a_format_block_inside_prose_falls_back_to_text() {
    let (_, checked, problems) = not_text(surrounded, &[]);
    assert!(
        problems.is_empty(),
        "{} of {checked} samples not read as text:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn prose_inside_a_junit_report_keeps_its_test_cases() {
    let registry = FormatRegistry::with_builtin();
    let fixture = std::fs::read(root().join("tests/fixtures/tests/junit-suites.xml")).unwrap();
    let selection = registry.select(&interleaved(&fixture), None).unwrap();
    assert_eq!(selection.backend.id(), "junit");
    assert_eq!(selection.mode, SelectionMode::Detected);
    // The same report followed by prose is not.
    let mut after = fixture.clone();
    after.extend(prose(&mut PROSE.iter().copied().cycle(), 1, fixture.len()));
    let selection = registry.select(&after, None).unwrap();
    assert_eq!(selection.mode, SelectionMode::Fallback);
}

#[test]
fn prose_alone_is_generic_text_for_every_backend() {
    let registry = FormatRegistry::with_builtin();
    let prose = prose(&mut PROSE.iter().copied().cycle(), 2, 0);
    for candidate in registry.detect(&prose) {
        if candidate.id != "text" {
            assert_eq!(candidate.detection.score, 0.0, "{}", candidate.id);
        }
    }
}
