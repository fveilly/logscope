//! M4: component ranking and relevance ordering on small deterministic logs.

use std::io::Write;

use logscope_core::engine::query::{QuerySpec, SortOrder};
use logscope_core::engine::rank::{GroupBy, RankSpec, rank};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::profiles::ProfileSet;
use logscope_model::{CancelToken, Severity};

/// A noisy log: `Chatty` repeats one timeout message all the time, `bt_noise` logs errors
/// unrelated to the symptom, `vendor_x` (unknown to every profile) logs a few rare HDCP
/// failures around 10:00:30, `MediaCodec` logs a single dequeue timeout.
fn write_log() -> tempfile::NamedTempFile {
    let mut out = String::new();
    for i in 0..600u32 {
        let t = format!("11-20 10:00:{:02}.{:03}", (i / 10) % 60, (i % 10) * 100);
        let line = match i {
            300 => format!("{t}  700  701 E vendor_x: HDCP authentication failed code=3"),
            302 => format!("{t}  700  701 W vendor_x: hdmi link unstable, retrying HDCP"),
            305 => format!("{t}  700  701 W vendor_x: video mute requested reason=HDCP_FAIL"),
            310 => format!("{t}  500  501 W MediaCodec: dequeueOutputBuffer timed out"),
            i if i % 3 == 0 => format!("{t}  100  101 I Chatty  : request timeout after {i} ms"),
            i if i % 3 == 1 => format!("{t}  200  201 E bt_noise: hci event failed status={i}"),
            i => format!("{t}  300  301 I Steady  : heartbeat {i}"),
        };
        out.push_str(&line);
        out.push('\n');
    }
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(out.as_bytes()).unwrap();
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

fn run(opened: &OpenedIndex, spec: &RankSpec) -> Vec<(String, bool, f64)> {
    rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        spec,
        &CancelToken::new(),
    )
    .unwrap()
    .groups
    .into_iter()
    .map(|g| (g.key, g.exploratory, g.score))
    .collect()
}

fn position(groups: &[(String, bool, f64)], key: &str) -> usize {
    groups
        .iter()
        .position(|g| g.0 == key)
        .unwrap_or_else(|| panic!("{key} missing from {groups:?}"))
}

#[test]
fn rare_diverse_evidence_beats_chatty_and_noisy_components() {
    let f = write_log();
    let opened = open(&f);
    let spec = RankSpec {
        terms: vec!["black screen".into(), "timeout".into()],
        profiles: vec!["android.hdmi".into()],
        top_k: 5,
        ..RankSpec::default()
    };
    let groups = run(&opened, &spec);
    let vendor = position(&groups, "vendor_x");
    // Chatty matches "timeout" 200 times with one template: capped, it must not win.
    assert!(vendor < position(&groups, "Chatty"), "{groups:?}");
    // 200 errors unrelated to the terms do not make bt_noise relevant.
    assert!(
        groups.iter().all(|g| g.0 != "bt_noise") || vendor < position(&groups, "bt_noise"),
        "{groups:?}"
    );
    // Deterministic.
    assert_eq!(groups, run(&opened, &spec));
}

#[test]
fn exploratory_reserve_names_its_clue() {
    let f = write_log();
    let opened = open(&f);
    // Playback profile only: vendor_x is unknown to it and has nothing to do with it, but
    // it has errors: it may only appear as an exploratory candidate, with its reason.
    let spec = RankSpec {
        profiles: vec!["android.playback".into()],
        top_k: 5,
        ..RankSpec::default()
    };
    let outcome = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(outcome.groups.len(), 5);
    assert_eq!(outcome.groups[0].key, "MediaCodec");
    let exploratory: Vec<_> = outcome.groups.iter().filter(|g| g.exploratory).collect();
    assert_eq!(exploratory.len(), 1, "20 % of 5");
    assert!(exploratory[0].profiles.is_empty());
    assert!(exploratory[0].reasons[0].starts_with("exploratory: unknown to the profiles"));
    assert!(exploratory[0].error + exploratory[0].warn + exploratory[0].matched_events > 0);
    let without = RankSpec {
        include_unknown: false,
        ..spec
    };
    assert!(run(&opened, &without).iter().all(|g| !g.1));
}

#[test]
fn anchors_raise_components_concentrated_around_them() {
    let f = write_log();
    let opened = open(&f);
    let anchor = {
        let spec = QuerySpec {
            terms: vec!["dequeueOutputBuffer".into()],
            ..QuerySpec::default()
        };
        let out = search(&opened.snapshot, &opened.index, &spec, &CancelToken::new()).unwrap();
        opened.index.event(out.rows[0]).id().to_string()
    };
    let spec = RankSpec {
        anchors: vec![anchor],
        window_ms: 2_000,
        include_unknown: false,
        top_k: 5,
        ..RankSpec::default()
    };
    let outcome = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    let top = &outcome.groups[0];
    assert!(
        ["vendor_x", "MediaCodec"].contains(&top.key.as_str()),
        "{:?}",
        outcome.groups
    );
    assert!(top.features.contains_key("temporal"));
    assert!(
        outcome
            .groups
            .iter()
            .all(|g| !g.features.contains_key("content"))
    );
}

#[test]
fn group_by_process_and_validation() {
    let f = write_log();
    let opened = open(&f);
    let spec = RankSpec {
        terms: vec!["HDCP".into()],
        group_by: GroupBy::Pid,
        top_k: 3,
        include_unknown: false,
        ..RankSpec::default()
    };
    let outcome = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(outcome.groups[0].key, "700");
    assert_eq!(outcome.groups[0].components, ["vendor_x"]);
    for bad in [
        RankSpec {
            top_k: 0,
            ..RankSpec::default()
        },
        RankSpec {
            profiles: vec!["nope".into()],
            ..RankSpec::default()
        },
        RankSpec {
            anchors: vec!["000000000000:1".into()],
            ..RankSpec::default()
        },
    ] {
        assert!(
            rank(
                &opened.snapshot,
                &opened.index,
                &ProfileSet::builtin(),
                &bad,
                &CancelToken::new()
            )
            .is_err()
        );
    }
}

/// Bytes of compact rows (pages of 30, common attributes hoisted) over the raw bytes of the
/// same events, newline included.
fn row_ratio(opened: &OpenedIndex) -> f64 {
    use logscope_core::engine::views::{compact_row, hoist_common_attributes};
    use logscope_core::render::Redactions;
    let formats = FormatRegistry::with_builtin();
    let mut redactions = Redactions::default();
    let (mut rows_bytes, mut raw_bytes) = (0usize, 0usize);
    let n = opened.index.len();
    for start in (0..n).step_by(30) {
        let mut page: Vec<serde_json::Value> = (start..(start + 30).min(n))
            .map(|r| compact_row(&formats, opened, r, &mut redactions).unwrap())
            .collect();
        hoist_common_attributes(&mut page);
        rows_bytes += page.iter().map(|r| r.to_string().len() + 1).sum::<usize>();
        raw_bytes += (start..(start + 30).min(n))
            .map(|r| opened.index.event(r).byte_len() as usize + 1)
            .sum::<usize>();
    }
    rows_bytes as f64 / raw_bytes as f64
}

#[test]
fn compact_rows_stay_close_to_the_raw_line_size() {
    let f = write_log();
    let ratio = row_ratio(&open(&f));
    assert!(
        ratio <= 1.3,
        "compact rows are {ratio:.2} times the raw bytes"
    );
}

/// Measures the row/raw ratio on the generated corpus, when present:
/// `cargo test -p logscope-core --test m4_rank -- --ignored --nocapture`.
#[test]
#[ignore = "needs the generated corpus"]
fn compact_row_ratio_on_the_corpus() {
    let logs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/generated/logs");
    let mut files: Vec<_> = std::fs::read_dir(&logs)
        .expect("run `logscope-corpus generate` first")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    files.sort();
    for path in files {
        let opened = open_index(
            &path,
            &FormatRegistry::with_builtin(),
            &OpenOptions::default(),
            &CancelToken::new(),
        )
        .unwrap();
        eprintln!(
            "{}: {:.2}",
            path.file_name().unwrap().to_string_lossy(),
            row_ratio(&opened)
        );
    }
}

#[test]
fn relevance_order_puts_rare_severe_first_occurrences_first() {
    let f = write_log();
    let opened = open(&f);
    let spec = QuerySpec {
        terms: vec!["timeout|timed out|HDCP".into()],
        match_mode: logscope_core::engine::query::MatchMode::Regex,
        sort: SortOrder::Relevance,
        limit: 5,
        ..QuerySpec::default()
    };
    let out = search(&opened.snapshot, &opened.index, &spec, &CancelToken::new()).unwrap();
    let first: Vec<(Option<Severity>, Option<&str>)> = out
        .rows
        .iter()
        .map(|r| {
            let v = opened.index.event(*r);
            (v.severity(), v.component())
        })
        .collect();
    // The 200 identical Chatty timeouts come after the rare vendor and codec events.
    assert!(
        first[..4].iter().all(|(_, c)| *c != Some("Chatty")),
        "{first:?}"
    );
    assert_eq!(first[0], (Some(Severity::Error), Some("vendor_x")));
    // File order is still available and unchanged.
    let file = QuerySpec {
        sort: SortOrder::File,
        ..spec
    };
    let out = search(&opened.snapshot, &opened.index, &file, &CancelToken::new()).unwrap();
    assert_eq!(opened.index.event(out.rows[0]).component(), Some("Chatty"));
}
