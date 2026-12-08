//! M13: record-order timelines (spec section 8.6). A source without timestamps (build and test
//! outputs) gets a window of N records before and after its anchors, in file order, with no
//! time inferred: no intervals, no gaps between untimed records, segmented records kept whole.

use std::io::Write;

use logscope_core::engine::query::QuerySpec;
use logscope_core::engine::timeline::{
    Timeline, TimelineAxis, TimelineMode, TimelineSpec, timeline,
};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::profiles::ProfileSet;
use logscope_model::{CancelToken, Error, Result};

fn write(content: &[u8]) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f
}

fn open(f: &tempfile::NamedTempFile) -> OpenedIndex {
    open_index(
        f.path(),
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap()
}

fn row_of(opened: &OpenedIndex, term: &str) -> usize {
    let spec = QuerySpec {
        terms: vec![term.into()],
        ..QuerySpec::default()
    };
    search(&opened.snapshot, &opened.index, &spec, &CancelToken::new())
        .unwrap()
        .rows[0]
}

fn id_of(opened: &OpenedIndex, term: &str) -> String {
    opened.index.event(row_of(opened, term)).id().to_string()
}

fn try_run(opened: &OpenedIndex, spec: &TimelineSpec) -> Result<Timeline> {
    timeline(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        spec,
        &CancelToken::new(),
    )
}

fn run(opened: &OpenedIndex, spec: &TimelineSpec) -> Timeline {
    try_run(opened, spec).unwrap()
}

fn records(anchor: String, before: Option<u32>, after: Option<u32>) -> TimelineSpec {
    TimelineSpec {
        anchors: vec![anchor],
        before_events: before,
        after_events: after,
        mode: TimelineMode::Raw,
        limit: 100,
        ..TimelineSpec::default()
    }
}

fn rows(tl: &Timeline) -> Vec<usize> {
    tl.entries.iter().map(|e| e.first).collect()
}

/// `step 0` to `step 99`, no timestamps.
fn untimed() -> tempfile::NamedTempFile {
    let text: String = (0..100).map(|i| format!("step {i} done\n")).collect();
    write(text.as_bytes())
}

#[test]
fn untimed_sources_get_a_record_window_in_file_order() {
    let f = untimed();
    let opened = open(&f);
    let anchor = id_of(&opened, "step 50 done");
    let anchor_row = row_of(&opened, "step 50 done");
    // The time axis refuses, and says what to do instead.
    match try_run(&opened, &records(anchor.clone(), None, None)) {
        Err(Error::ClockUnaligned(m)) => assert!(m.contains("record-order"), "{m}"),
        other => panic!("{other:?}"),
    }
    let tl = run(&opened, &records(anchor.clone(), Some(5), Some(3)));
    assert_eq!(tl.axis, TimelineAxis::Records);
    assert_eq!(
        rows(&tl),
        (anchor_row - 5..=anchor_row + 3).collect::<Vec<_>>()
    );
    assert_eq!(tl.window, Some((anchor_row - 5, anchor_row + 3)));
    assert_eq!(tl.anchors, vec![anchor_row]);
    assert!(
        tl.entries
            .iter()
            .all(|e| e.anchor == (e.first == anchor_row))
    );
    // One side given: the other takes its default (30 before, 20 after).
    let tl = run(&opened, &records(anchor.clone(), None, Some(0)));
    assert_eq!(tl.window, Some((anchor_row - 30, anchor_row)));
    let tl = run(&opened, &records(anchor, Some(0), None));
    assert_eq!(tl.window, Some((anchor_row, anchor_row + 20)));
}

#[test]
fn first_and_last_records_bound_the_window() {
    let f = untimed();
    let opened = open(&f);
    let last = opened.index.len() - 1;
    let tl = run(
        &opened,
        &records(id_of(&opened, "step 0 done"), Some(10), Some(2)),
    );
    assert_eq!(tl.window, Some((0, 2)));
    let tl = run(
        &opened,
        &records(id_of(&opened, "step 99 done"), Some(2), Some(10)),
    );
    assert_eq!(tl.window, Some((last - 2, last)));
    // Several anchors: from the first one's records before to the last one's records after.
    let spec = TimelineSpec {
        anchors: vec![
            id_of(&opened, "step 70 done"),
            id_of(&opened, "step 20 done"),
        ],
        ..records(String::new(), Some(1), Some(1))
    };
    let tl = run(&opened, &spec);
    let (a, b) = (
        row_of(&opened, "step 20 done"),
        row_of(&opened, "step 70 done"),
    );
    assert_eq!(tl.window, Some((a - 1, b + 1)));
    assert_eq!(tl.anchors, vec![a, b]);
}

#[test]
fn record_windows_page_completely_and_filter_without_losing_anchors() {
    let f = untimed();
    let opened = open(&f);
    let anchor = id_of(&opened, "step 50 done");
    let anchor_row = row_of(&opened, "step 50 done");
    let spec = TimelineSpec {
        limit: 3,
        ..records(anchor.clone(), Some(10), Some(10))
    };
    let first = run(&opened, &spec);
    let mut seen = Vec::new();
    let mut cursor = first.earlier_cursor.clone();
    while let Some(c) = cursor {
        let tl = run(
            &opened,
            &TimelineSpec {
                cursor: Some(c),
                ..spec.clone()
            },
        );
        seen.extend(rows(&tl));
        cursor = tl.next_cursor;
    }
    seen.extend(rows(&first));
    let mut cursor = first.next_cursor.clone();
    while let Some(c) = cursor {
        let tl = run(
            &opened,
            &TimelineSpec {
                cursor: Some(c),
                ..spec.clone()
            },
        );
        seen.extend(rows(&tl));
        cursor = tl.next_cursor;
    }
    assert_eq!(
        seen,
        (anchor_row - 10..=anchor_row + 10).collect::<Vec<_>>()
    );
    // Filters apply inside the record window; the anchor stays.
    let spec = TimelineSpec {
        query: QuerySpec {
            terms: vec!["step 4".into()],
            ..QuerySpec::default()
        },
        ..records(anchor, Some(10), Some(10))
    };
    let tl = run(&opened, &spec);
    assert_eq!(
        rows(&tl),
        vec![
            row_of(&opened, "step 40 done"),
            row_of(&opened, "step 41 done"),
            row_of(&opened, "step 42 done"),
            row_of(&opened, "step 43 done"),
            row_of(&opened, "step 44 done"),
            row_of(&opened, "step 45 done"),
            row_of(&opened, "step 46 done"),
            row_of(&opened, "step 47 done"),
            row_of(&opened, "step 48 done"),
            row_of(&opened, "step 49 done"),
            anchor_row,
        ]
    );
}

#[test]
fn a_segmented_record_at_an_edge_is_kept_whole() {
    let mut content = b"before the long line\n".to_vec();
    content.extend(std::iter::repeat_n(b'y', 200_000));
    content.extend(b"\nafter one\nafter two\n");
    let f = write(&content);
    let opened = open(&f);
    let segments: Vec<usize> = (0..opened.index.len())
        .filter(|&r| opened.index.event(r).line_start() == 2)
        .collect();
    assert!(segments.len() > 1, "the long line is segmented");
    let after = row_of(&opened, "after one");
    // One record before `after one` is the last segment: the window takes the whole line.
    let tl = run(
        &opened,
        &records(id_of(&opened, "after one"), Some(1), Some(0)),
    );
    assert_eq!(tl.window, Some((segments[0], after)));
    // One record after `before the long line` is the first segment: same.
    let tl = run(
        &opened,
        &records(id_of(&opened, "before the long line"), Some(0), Some(1)),
    );
    assert_eq!(tl.window, Some((0, *segments.last().unwrap())));
}

#[test]
fn mixed_sources_keep_file_order_and_report_only_clock_gaps() {
    let f = write(
        b"Build started\n\
          compiling a\n\
          2024-03-01 10:00:00 INFO server up\n\
          2024-03-01 10:00:05 INFO request\n\
          plain step\n\
          2024-03-01 10:00:30 ERROR failed\n\
          last plain\n",
    );
    let opened = open(&f);
    // A timed anchor still works on the time axis.
    let timed = TimelineSpec {
        anchors: vec![id_of(&opened, "failed")],
        ..TimelineSpec::default()
    };
    assert_eq!(run(&opened, &timed).axis, TimelineAxis::Time);
    let all: Vec<usize> = (0..opened.index.len()).collect();
    let anchor = id_of(&opened, "plain step");
    let tl = run(&opened, &records(anchor.clone(), Some(10), Some(10)));
    assert_eq!(rows(&tl), all, "timed and untimed records, in file order");
    // Compact groups give no interval on the record axis.
    let compact = TimelineSpec {
        mode: TimelineMode::Compact,
        ..records(anchor.clone(), Some(10), Some(10))
    };
    assert!(
        run(&opened, &compact)
            .entries
            .iter()
            .all(|e| e.every_ms.is_none())
    );
    // Summary gaps: 10:00:00 -> 10:00:05 are neighbours; 10:00:05 and 10:00:30 are not (an
    // untimed record lies between them), so no duration is claimed across it.
    let summary = TimelineSpec {
        mode: TimelineMode::Summary,
        ..records(anchor, Some(10), Some(10))
    };
    let gaps = run(&opened, &summary).summary.unwrap().gaps;
    let (up, request) = (row_of(&opened, "server up"), row_of(&opened, "request"));
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert_eq!((gaps[0].before, gaps[0].after), (up, request));
    assert!((gaps[0].ms - 5_000.0).abs() < 1e-6);
}

#[test]
fn stale_ids_and_bad_bounds_are_errors() {
    let f = untimed();
    let opened = open(&f);
    let snapshot = opened.index.event(0).id().to_string();
    let snapshot = snapshot.split(':').next().unwrap();
    assert!(matches!(
        try_run(&opened, &records("000000000000:0".into(), Some(1), None)),
        Err(Error::SourceChanged(_))
    ));
    assert!(matches!(
        try_run(&opened, &records(format!("{snapshot}:3"), Some(1), None)),
        Err(Error::EventNotFound(_))
    ));
    assert!(matches!(
        try_run(
            &opened,
            &records(format!("{snapshot}:0"), Some(10_001), None)
        ),
        Err(Error::InvalidQuery(_))
    ));
}

#[test]
fn a_compiler_failure_window_reaches_its_earlier_cause() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/diagnostics/gradle-java.txt"
    );
    let f = write(&std::fs::read(path).unwrap());
    let opened = open(&f);
    // The build summary is the symptom; the javac error it counts comes several records earlier.
    let anchor = id_of(&opened, "2 errors");
    let cause = row_of(&opened, "cannot find symbol");
    assert!(cause < row_of(&opened, "2 errors"));
    let tl = run(&opened, &records(anchor, Some(10), Some(2)));
    assert!(rows(&tl).contains(&cause), "{:?}", rows(&tl));
}
