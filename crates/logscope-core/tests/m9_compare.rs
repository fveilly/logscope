//! M9 comparison of a good run (baseline) with a failing one (target): new, missing, more
//! and fewer patterns, scaling robust to a flood, components, and the first new problem.

use std::io::Write;

use logscope_core::engine::compare::{ChangeKind, compare};
use logscope_core::engine::query::QuerySpec;
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_model::{CancelToken, Error};

fn open(lines: &[(char, &str, String)]) -> (tempfile::NamedTempFile, OpenedIndex) {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    for (i, (level, tag, msg)) in lines.iter().enumerate() {
        let ms = i * 10;
        writeln!(
            f,
            "11-20 10:{:02}:{:02}.{:03}  100  200 {level} {tag}: {msg}",
            ms / 60_000,
            (ms / 1000) % 60,
            ms % 1000
        )
        .unwrap();
    }
    f.flush().unwrap();
    let opened = open_index(
        f.path(),
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    (f, opened)
}

/// A playback session: segments downloaded and decoded, heartbeats, a periodic cleanup.
/// `bad` adds a DRM error, stops the decoder's "frame rendered" lines after the error, and
/// adds 200 retries; it also logs twice as long (the scale must absorb that).
fn run(bad: bool) -> Vec<(char, &'static str, String)> {
    let mut lines = Vec::new();
    let rounds = if bad { 400 } else { 200 };
    for i in 0..rounds {
        lines.push((
            'I',
            "Net",
            format!("segment seg_{i:05}.m4s downloaded in {} ms", 20 + i % 7),
        ));
        lines.push(('D', "Heartbeat", format!("alive t={i}")));
        if !bad || i < 50 {
            lines.push(('I', "Decoder", format!("frame {i} rendered")));
        }
        if i % 25 == 0 {
            lines.push(('I', "Cleanup", format!("removed {} stale entries", i % 3)));
        }
        if bad && i == 50 {
            lines.push((
                'E',
                "MediaDrm",
                "key request failed: status=403 session=3f9a0c12".to_owned(),
            ));
        }
        if bad && i > 50 && i <= 250 {
            lines.push(('W', "Net", format!("retry {} for license server", i - 50)));
        }
    }
    lines
}

#[test]
fn finds_new_missing_and_more_with_a_robust_scale() {
    let (_g, good) = open(&run(false));
    let (_b, bad) = open(&run(true));
    let cancel = CancelToken::new();
    let c = compare(&good, &bad, &QuerySpec::default(), &cancel).unwrap();

    // Net, Heartbeat and Cleanup double: the scale is 2, from the shared patterns.
    assert!(c.scale_from_shared_patterns, "{c:?}");
    assert!((c.scale - 2.0).abs() < 0.01, "scale {}", c.scale);

    let kinds: Vec<(ChangeKind, Option<&str>)> = c
        .changes
        .iter()
        .map(|ch| (ch.kind, ch.component.as_deref()))
        .collect();
    // The DRM error is new and comes first; the retries are new warnings.
    assert_eq!(kinds[0], (ChangeKind::New, Some("MediaDrm")), "{kinds:?}");
    assert!(kinds.contains(&(ChangeKind::New, Some("Net"))), "{kinds:?}");
    // Frames rendered: 400 expected at scale 2, 50 seen: fewer.
    assert!(
        kinds.contains(&(ChangeKind::Fewer, Some("Decoder"))),
        "{kinds:?}"
    );
    // Nothing else changed.
    assert_eq!(c.changes.len(), 3, "{kinds:?}");
    let drm = &c.changes[0];
    assert_eq!(drm.target.unwrap().count, 1);
    assert!(drm.baseline.is_none());
    assert_eq!(c.first_new_problem, Some(drm.target.unwrap().first));

    // Components: MediaDrm is new; Net gains warnings, not errors; Decoder shrinks.
    let names: Vec<&str> = c.components.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names[0], "MediaDrm", "{names:?}");
    assert!(names.contains(&"Decoder"), "{names:?}");
    assert!(!names.contains(&"Heartbeat"), "{names:?}");
    assert!(c.notes.is_empty(), "{:?}", c.notes);
}

#[test]
fn missing_patterns_need_enough_expected_occurrences() {
    // The good run has a periodic `sync done` (40 times) and a single `boot ok`; the bad run
    // has neither. Only the periodic one is reported missing.
    let mut good = run(false);
    for i in 0..40 {
        good.push(('I', "Sync", format!("sync done in {i} ms")));
    }
    good.push(('I', "Boot", "boot ok".to_owned()));
    let (_g, good) = open(&good);
    let (_b, bad) = open(&run(true));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    let missing: Vec<&str> = c
        .changes
        .iter()
        .filter(|ch| ch.kind == ChangeKind::Missing)
        .filter_map(|ch| ch.component.as_deref())
        .collect();
    assert_eq!(missing, ["Sync"]);
    assert_eq!(c.changes_by_kind.get("missing"), Some(&1));
}

#[test]
fn filters_apply_to_both_sides_and_the_same_snapshot_is_refused() {
    let (_g, good) = open(&run(false));
    let (_b, bad) = open(&run(true));
    let errors_only = QuerySpec {
        severity_min: Some(logscope_model::Severity::Warn),
        ..QuerySpec::default()
    };
    let c = compare(&good, &bad, &errors_only, &CancelToken::new()).unwrap();
    assert_eq!(c.baseline.events, 0);
    assert!(c.changes.iter().all(|ch| ch.kind == ChangeKind::New));
    assert!(
        !c.notes.is_empty(),
        "no shared pattern: the scale falls back"
    );
    assert!(matches!(
        compare(&good, &good, &QuerySpec::default(), &CancelToken::new()),
        Err(Error::InvalidQuery(_))
    ));
}

/// A buffer that drains to zero and a latency that spikes, in patterns both runs share.
fn playback(bad: bool) -> Vec<(char, &'static str, String)> {
    let mut lines = Vec::new();
    for i in 0..100u32 {
        let buffer = if bad && i >= 60 {
            f64::from(100 - i) * 0.1 - 2.0
        } else {
            5.0 + f64::from(i % 5) * 0.5
        }
        .max(0.0);
        lines.push(('I', "Player", format!("buffer level {buffer:.2}s")));
        let latency = if bad && i == 70 { 4_000 } else { 80 + i % 20 };
        lines.push(('I', "Net", format!("request done in {latency} ms")));
        lines.push(('I', "Decoder", format!("frame {i} rendered")));
    }
    lines
}

#[test]
fn value_changes_of_shared_patterns() {
    let (_g, good) = open(&playback(false));
    let (_b, bad) = open(&playback(true));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    let kinds: Vec<(ChangeKind, Option<&str>)> = c
        .changes
        .iter()
        .map(|ch| (ch.kind, ch.component.as_deref()))
        .collect();
    assert!(
        kinds.contains(&(ChangeKind::ReachesZero, Some("Player"))),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(ChangeKind::AboveRange, Some("Net"))),
        "{kinds:?}"
    );
    // The frame counter moves on both sides but is not a change.
    assert!(!kinds.iter().any(|k| k.1 == Some("Decoder")), "{kinds:?}");
    let zero = c
        .changes
        .iter()
        .find(|ch| ch.kind == ChangeKind::ReachesZero)
        .unwrap();
    let v = zero.values.clone().unwrap();
    assert_eq!(v.target.first_zero, Some(v.target_row));
    assert!(v.baseline.min.0 > 0.0);
    assert!(bad.index.event(v.target_row).line_start() > 0);
    let spike = c
        .changes
        .iter()
        .find(|ch| ch.kind == ChangeKind::AboveRange)
        .unwrap()
        .values
        .clone()
        .unwrap();
    assert_eq!(spike.target.max.0, 4_000.0);
}

fn open_jsonl(lines: &[String]) -> (tempfile::NamedTempFile, OpenedIndex) {
    let mut f = tempfile::Builder::new()
        .suffix(".jsonl")
        .tempfile()
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
    f.flush().unwrap();
    let opened = open_index(
        f.path(),
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    (f, opened)
}

/// Numbers held in structured attributes are compared by name.
#[test]
fn numeric_attributes_of_shared_patterns() {
    let run = |bad: bool| -> Vec<String> {
        (0..40u32)
            .map(|i| {
                let active = if bad && i >= 20 { 20 } else { 2 + i % 4 };
                format!(
                    "{{\"ts\":\"2026-11-20T10:00:{:02}.000Z\",\"level\":\"info\",\"logger\":\"db.pool\",\"msg\":\"pool status\",\"active\":{active},\"max\":20}}",
                    i % 60
                )
            })
            .collect()
    };
    let (_g, good) = open_jsonl(&run(false));
    let (_b, bad) = open_jsonl(&run(true));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    let change = c
        .changes
        .iter()
        .find(|ch| ch.kind == ChangeKind::AboveRange)
        .unwrap_or_else(|| panic!("{:?}", c.changes));
    let v = change.values.clone().unwrap();
    assert_eq!(v.attribute.as_deref(), Some("active"));
    assert_eq!(v.target.max.0, 20.0);
    // `max` is 20 on both sides: no change.
    assert_eq!(c.changes.len(), 1, "{:?}", c.changes);
}

/// Process ids, thread ids and version numbers differ between two runs without any change
/// being reported.
#[test]
fn reused_pids_and_versions_are_not_changes() {
    let run = |pid: u32, version: &str| -> Vec<(char, &'static str, String)> {
        let mut lines = vec![(
            'I',
            "App",
            format!("app version {version} started pid={pid}"),
        )];
        for i in 0..50 {
            lines.push(('I', "Net", format!("request {i} done in {} ms", 20 + i % 5)));
        }
        lines
    };
    let (_g, good) = open(&run(4_242, "1.2.3"));
    let (_b, bad) = open(&run(9_001, "1.3.0"));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    assert!(c.changes.is_empty(), "{:?}", c.changes);
}

#[test]
fn first_divergence_is_the_earliest_point_change() {
    let (_g, good) = open(&run(false));
    let (_b, bad) = open(&run(true));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    // The DRM error (i = 50) comes before the first retry (i = 51); fewer frames is a rate
    // change with no point, so it is not a candidate.
    let first = c.first_divergence.unwrap();
    assert_eq!(
        c.changes[first.change].component.as_deref(),
        Some("MediaDrm")
    );
    assert_eq!(
        first.target_row,
        c.changes[first.change].target.unwrap().first
    );
    assert_eq!(first.baseline_row, None);
    let alternatives: Vec<(ChangeKind, Option<&str>)> = c
        .divergence_alternatives
        .iter()
        .map(|d| {
            (
                c.changes[d.change].kind,
                c.changes[d.change].component.as_deref(),
            )
        })
        .collect();
    assert_eq!(alternatives, [(ChangeKind::New, Some("Net"))]);
}

/// A session that boots, becomes ready, then syncs periodically (good only); `stop` ends the
/// capture early.
fn session(good: bool, stop: usize) -> Vec<(char, &'static str, String)> {
    let mut lines = vec![('I', "Boot", "boot ok".to_owned())];
    for i in 0..100 {
        if i == 40 {
            lines.push(('I', "App", "ready".to_owned()));
        }
        lines.push(('D', "Heartbeat", format!("alive t={i}")));
        if good && i >= 60 {
            lines.push(('I', "Sync", format!("sync done in {} ms", 5 + i % 3)));
        }
    }
    lines.truncate(stop);
    lines
}

#[test]
fn missing_patterns_are_placed_after_their_landmark_when_covered() {
    let (_g, good) = open(&session(true, usize::MAX));
    let (_b, bad) = open(&session(false, usize::MAX));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    assert_eq!(c.landmarks, 2, "boot ok and ready");
    let first = c.first_divergence.unwrap();
    let change = &c.changes[first.change];
    assert_eq!(change.kind, ChangeKind::Missing);
    assert_eq!(change.covered, Some(true));
    // Expected after `ready` (row 41 of the bad run), 20 events later.
    let ready = bad
        .index
        .events()
        .position(|e| e.component() == Some("App"))
        .unwrap();
    assert!(first.target_row > ready, "{first:?} ready {ready}");
    assert_eq!(first.baseline_row, Some(change.baseline.unwrap().first));
    assert!(
        !c.notes.iter().any(|n| n.contains("stops earlier")),
        "{:?}",
        c.notes
    );
}

#[test]
fn a_shorter_target_does_not_make_a_pattern_missing_evidence() {
    let (_g, good) = open(&session(true, usize::MAX));
    // The bad capture stops 10 events after `ready`, before the first sync was due.
    let (_b, bad) = open(&session(false, 52));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    let sync = c
        .changes
        .iter()
        .find(|ch| ch.component.as_deref() == Some("Sync"))
        .unwrap_or_else(|| panic!("{:?}", c.changes));
    assert_eq!(sync.kind, ChangeKind::Missing);
    assert_eq!(sync.covered, Some(false));
    assert!(c.first_divergence.is_none(), "{:?}", c.first_divergence);
    assert!(
        c.notes.iter().any(|n| n.contains("stops earlier")),
        "{:?}",
        c.notes
    );
}

/// Values spread over a wide range reach new extremes in any run: not a range change.
#[test]
fn new_extremes_inside_a_wide_spread_are_not_range_changes() {
    let run = |low: u32| -> Vec<(char, &'static str, String)> {
        (0..100u32)
            .map(|i| {
                let v = if i == 50 { low } else { 100 + (i * 97) % 9_800 };
                ('I', "Net", format!("request done in {v} ms"))
            })
            .collect()
    };
    let (_g, good) = open(&run(150));
    let (_b, bad) = open(&run(3));
    let c = compare(&good, &bad, &QuerySpec::default(), &CancelToken::new()).unwrap();
    assert!(c.changes.is_empty(), "{:?}", c.changes);
}
