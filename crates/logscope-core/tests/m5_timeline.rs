//! M5: timelines and conservative compression. Adversarial cases: repetitions, changing error
//! codes, values reaching zero or peaking, transitions, huge messages, anchors, gaps,
//! pagination, clocks and limits. Grouping must never lose an occurrence nor provenance.

use std::io::Write;

use logscope_core::engine::query::{QuerySpec, matching_rows};
use logscope_core::engine::timeline::{TimelineMode, TimelineSpec, timeline};
use logscope_core::engine::views::{summary_items, timeline_row};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::profiles::ProfileSet;
use logscope_core::render::Redactions;
use logscope_model::{CancelToken, Error};

/// 10:00:00 to 10:01:40, one event every 100 ms per stream:
/// - `Player` doSomeWork with bufferedDurationUs decreasing to 0 at 10:00:50, then a peak;
/// - `Net` errors whose code changes (`-110`, `-104`, `0x1f`) and one rare code;
/// - `Player` state changes READY -> BUFFERING -> READY;
/// - one huge message; a 20-second silence of `Tick` in the middle.
fn write_log() -> tempfile::NamedTempFile {
    let mut out = String::new();
    let t = |ms: u64| {
        format!(
            "11-20 10:{:02}:{:02}.{:03}",
            ms / 60_000,
            (ms / 1000) % 60,
            ms % 1000
        )
    };
    for i in 0..1000u64 {
        let ms = i * 100;
        let buffered = if i < 500 {
            (500 - i) * 10_000
        } else if i == 700 {
            99_000_000 // spike
        } else {
            (i - 500) * 1_000
        };
        out.push_str(&format!(
            "{}  100   101 D Player  : doSomeWork positionUs={} bufferedDurationUs={buffered}\n",
            t(ms),
            i * 100_000
        ));
        if i % 50 == 0 {
            let code = match i {
                350 => "0x1f".to_owned(),
                600 => "-999".to_owned(),
                i if i % 100 == 0 => "-110".to_owned(),
                _ => "-104".to_owned(),
            };
            out.push_str(&format!(
                "{}  200   201 E Net     : request failed err={code}\n",
                t(ms + 10)
            ));
        }
        if !(400..600).contains(&i) {
            out.push_str(&format!(
                "{}  300   301 I Tick    : heartbeat\n",
                t(ms + 20)
            ));
        }
        match i {
            0 => out.push_str(&format!(
                "{}  100   101 I Player  : state=READY\n",
                t(ms + 30)
            )),
            500 => out.push_str(&format!(
                "{}  100   101 I Player  : state change READY -> BUFFERING\n",
                t(ms + 30)
            )),
            800 => out.push_str(&format!(
                "{}  100   101 I Player  : state change BUFFERING -> READY\n",
                t(ms + 30)
            )),
            650 => out.push_str(&format!(
                "{}  100   101 W Player  : huge {}\n",
                t(ms + 40),
                "x".repeat(200_000)
            )),
            _ => {}
        }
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

fn id_of(opened: &OpenedIndex, term: &str) -> String {
    let spec = QuerySpec {
        terms: vec![term.into()],
        ..QuerySpec::default()
    };
    let out = search(&opened.snapshot, &opened.index, &spec, &CancelToken::new()).unwrap();
    opened.index.event(out.rows[0]).id().to_string()
}

fn run(opened: &OpenedIndex, spec: &TimelineSpec) -> logscope_core::engine::timeline::Timeline {
    timeline(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        spec,
        &CancelToken::new(),
    )
    .unwrap()
}

/// Every entry in time order: the pages before the first page, then the first page and
/// the pages after it.
fn all_entries(
    opened: &OpenedIndex,
    spec: &TimelineSpec,
) -> Vec<logscope_core::engine::timeline::Entry> {
    let first = run(opened, spec);
    let mut out = Vec::new();
    let mut cursor = first.earlier_cursor.clone();
    while let Some(c) = cursor {
        let tl = run(
            opened,
            &TimelineSpec {
                cursor: Some(c),
                ..spec.clone()
            },
        );
        out.extend(tl.entries.clone());
        cursor = tl.next_cursor;
    }
    out.extend(first.entries.clone());
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor {
        let tl = run(
            opened,
            &TimelineSpec {
                cursor: Some(c),
                ..spec.clone()
            },
        );
        out.extend(tl.entries.clone());
        cursor = tl.next_cursor;
    }
    out
}

fn wide(anchor: String) -> TimelineSpec {
    TimelineSpec {
        anchors: vec![anchor],
        before_ms: 200_000,
        after_ms: 200_000,
        limit: 7,
        ..TimelineSpec::default()
    }
}

#[test]
fn compact_mode_keeps_every_occurrence_and_provenance() {
    let f = write_log();
    let opened = open(&f);
    let anchor = id_of(&opened, "READY -> BUFFERING");
    let spec = wide(anchor.clone());
    let entries = all_entries(&opened, &spec);
    let raw = run(&opened, &spec);
    let total: u64 = entries.iter().map(|e| e.count).sum();
    assert_eq!(total, raw.events, "grouping must not lose occurrences");
    assert_eq!(raw.events as usize, opened.index.len());
    assert!(
        entries.len() < opened.index.len() / 20,
        "{} entries",
        entries.len()
    );
    // Every entry's first and last events are real, ordered events.
    for e in &entries {
        assert!(e.first <= e.last || e.count == 1);
    }
    // The anchor stands alone.
    let anchor_entries: Vec<_> = entries.iter().filter(|e| e.anchor).collect();
    assert_eq!(anchor_entries.len(), 1);
    assert_eq!(anchor_entries[0].count, 1);
    assert_eq!(
        opened.index.event(anchor_entries[0].first).id().to_string(),
        anchor
    );
}

#[test]
fn varying_values_keep_zero_and_peak() {
    let f = write_log();
    let opened = open(&f);
    let spec = TimelineSpec {
        max_gap_ms: 60_000,
        ..wide(id_of(&opened, "READY -> BUFFERING"))
    };
    let entries = all_entries(&opened, &spec);
    let player = entries
        .iter()
        .find(|e| e.count > 100 && opened.index.event(e.first).component() == Some("Player"))
        .expect("doSomeWork group");
    let buffered = player
        .values
        .iter()
        .find(|v| v.slot == 1)
        .expect("buffered slot");
    assert_eq!(buffered.min.0, 0.0);
    assert_eq!(buffered.max.0, 99_000_000.0, "the spike stays visible");
    let zero = buffered.first_zero.expect("first zero");
    let line = opened.index.event(zero).line_start();
    assert!(
        opened
            .snapshot
            .read_range(opened.index.event(zero).byte_start(), 200)
            .is_ok(),
        "provenance resolves"
    );
    assert!(line > 0);
    // The row shows the values with their events.
    let mut redactions = Redactions::default();
    let row = timeline_row(
        &FormatRegistry::with_builtin(),
        &opened,
        player,
        &mut redactions,
    )
    .unwrap();
    let extra = &row[8];
    assert!(extra["n"].as_u64().unwrap() > 100);
    assert_eq!(extra["similar"], true);
    assert!(extra["values"].to_string().contains("\"zero\""));
}

#[test]
fn changing_error_codes_stay_visible() {
    let f = write_log();
    let opened = open(&f);
    let spec = TimelineSpec {
        max_gap_ms: 60_000,
        query: QuerySpec {
            components: logscope_core::engine::query::ComponentFilter {
                include: vec!["Net".into()],
                exclude: vec![],
            },
            ..QuerySpec::default()
        },
        ..wide(id_of(&opened, "READY -> BUFFERING"))
    };
    let entries = all_entries(&opened, &spec);
    let errors: Vec<_> = entries.iter().filter(|e| !e.anchor).collect();
    assert_eq!(errors.len(), 1, "one group for one kind of error");
    let codes = &errors[0].codes;
    assert_eq!(codes.len(), 1);
    let values: Vec<&str> = codes[0].values.iter().map(|(t, _)| t.as_str()).collect();
    for code in ["-110", "-104", "0x1f", "-999"] {
        assert!(values.contains(&code), "{code} missing from {values:?}");
    }
    // The rare code points to its own event.
    let (_, row) = codes[0].values.iter().find(|(t, _)| t == "-999").unwrap();
    let raw = opened
        .snapshot
        .read_range(
            opened.index.event(*row).byte_start(),
            u64::from(opened.index.event(*row).byte_len()),
        )
        .unwrap();
    assert!(String::from_utf8_lossy(&raw).contains("err=-999"));
}

#[test]
fn summary_reports_metrics_transitions_gaps_and_first_errors() {
    let f = write_log();
    let opened = open(&f);
    let spec = TimelineSpec {
        mode: TimelineMode::Summary,
        profiles: vec!["android.playback".into()],
        ..wide(id_of(&opened, "READY -> BUFFERING"))
    };
    let tl = run(&opened, &spec);
    let summary = tl.summary.as_ref().unwrap();
    let buffered = summary
        .metrics
        .iter()
        .find(|m| m.name == "buffered_duration")
        .unwrap();
    assert_eq!(buffered.points, 1000);
    assert_eq!(buffered.min.0, 0.0);
    assert_eq!(buffered.max.0, 99_000_000.0);
    assert!(buffered.first_zero.is_some());
    assert_eq!(buffered.trend, "mixed");
    let state = summary
        .transitions
        .iter()
        .find(|t| t.name == "player_state")
        .unwrap();
    let values: Vec<&str> = state.changes.iter().map(|c| c.1.as_str()).collect();
    assert_eq!(values, ["READY", "BUFFERING", "READY"]);
    // M7: entering BUFFERING is a critical transition of the playback profile.
    let critical: Vec<&str> = state.critical.iter().map(|c| c.1.as_str()).collect();
    assert_eq!((critical, state.critical_total), (vec!["BUFFERING"], 1));
    // The peak after the zero is a break of at least half the range; no sign change.
    assert!(!buffered.breaks.is_empty(), "{buffered:?}");
    assert!(buffered.breaks.iter().any(|b| b.2 == 99_000_000.0));
    assert_eq!(buffered.first_sign_change, None);
    assert_eq!(buffered.first_critical, None, "no threshold in the profile");
    assert_eq!(summary.first_errors.len(), 1, "one per error template");
    // Tick is silent for 20 s, but other streams go on: the largest gap is small.
    assert!(summary.gaps.is_empty() || summary.gaps[0].ms < 2_100.0);
    let mut redactions = Redactions::default();
    let items = summary_items(
        &FormatRegistry::with_builtin(),
        &opened,
        summary,
        &mut redactions,
    )
    .unwrap();
    assert_eq!(items[0]["kind"], "severity");
    assert_eq!(items[1]["kind"], "metric");
}

#[test]
fn huge_messages_are_cut_in_rows_but_kept_in_the_snapshot() {
    let f = write_log();
    let opened = open(&f);
    let anchor = id_of(&opened, "huge");
    let spec = TimelineSpec {
        anchors: vec![anchor.clone()],
        before_ms: 0,
        after_ms: 0,
        mode: TimelineMode::Raw,
        ..TimelineSpec::default()
    };
    let tl = run(&opened, &spec);
    let entry = tl.entries.iter().find(|e| e.anchor).unwrap();
    let mut redactions = Redactions::default();
    let row = timeline_row(
        &FormatRegistry::with_builtin(),
        &opened,
        entry,
        &mut redactions,
    )
    .unwrap();
    assert!(row.to_string().len() < 1_000);
    assert_eq!(row[8]["truncated"], true);
    // The line itself (possibly segmented in the index) is intact in the snapshot.
    let view = opened.index.event(entry.first);
    let raw = opened
        .snapshot
        .read_range(view.byte_start(), 200_100)
        .unwrap();
    assert!(raw.windows(1_000).any(|w| w.iter().all(|b| *b == b'x')));
    assert!(view.byte_len() > 1_000);
}

#[test]
fn gaps_split_groups_and_pages_are_complete() {
    let f = write_log();
    let opened = open(&f);
    let anchor = id_of(&opened, "READY -> BUFFERING");
    let tick = |gap: u64| {
        let spec = TimelineSpec {
            max_gap_ms: gap,
            query: QuerySpec {
                terms: vec!["heartbeat".into()],
                ..QuerySpec::default()
            },
            ..wide(anchor.clone())
        };
        all_entries(&opened, &spec)
            .into_iter()
            .filter(|e| !e.anchor)
            .count()
    };
    assert_eq!(
        tick(10_000),
        2,
        "the 20 s silence splits the heartbeat group"
    );
    assert_eq!(tick(30_000), 1);

    // Pages cover every entry once; a cursor is bound to its timeline.
    let spec = wide(anchor);
    let one_page = TimelineSpec {
        limit: 100,
        ..spec.clone()
    };
    let paged = all_entries(&opened, &spec);
    assert_eq!(paged, all_entries(&opened, &one_page));
    assert_eq!(paged.len(), run(&opened, &one_page).entries_total);
    let first = run(&opened, &spec);
    let cursors: Vec<String> = [first.next_cursor, first.earlier_cursor]
        .into_iter()
        .flatten()
        .collect();
    assert!(!cursors.is_empty());
    for cursor in cursors {
        let other = TimelineSpec {
            max_gap_ms: 1,
            cursor: Some(cursor),
            ..spec.clone()
        };
        assert!(matches!(
            timeline(
                &opened.snapshot,
                &opened.index,
                &ProfileSet::builtin(),
                &other,
                &CancelToken::new()
            ),
            Err(Error::StaleCursor)
        ));
    }
}

#[test]
fn the_first_page_starts_near_the_anchor_and_earlier_entries_stay_reachable() {
    let f = write_log();
    let opened = open(&f);
    let anchor = id_of(&opened, "READY -> BUFFERING");
    let spec = TimelineSpec {
        mode: TimelineMode::Raw,
        ..wide(anchor.clone())
    };
    let first = run(&opened, &spec);
    // A quarter of the page (7 / 4 = 1 entry) before the anchor, then the anchor.
    assert!(first.entries[1].anchor, "{:?}", first.entries[1]);
    assert_eq!(
        opened.index.event(first.entries[1].first).id().to_string(),
        anchor
    );
    assert!(first.earlier > 0);
    assert_eq!(first.positions[0], first.earlier);
    // The earlier pages end where the first page starts, and never go past it.
    let mut earlier = Vec::new();
    let mut cursor = first.earlier_cursor.clone();
    while let Some(c) = cursor {
        let tl = run(
            &opened,
            &TimelineSpec {
                cursor: Some(c),
                ..spec.clone()
            },
        );
        assert!(tl.earlier_cursor.is_none());
        earlier.extend(tl.positions.clone());
        cursor = tl.next_cursor;
    }
    assert_eq!(earlier, (0..first.earlier).collect::<Vec<_>>());
    assert_eq!(all_entries(&opened, &spec).len(), first.entries_total);
}

#[test]
fn patterns_count_everything_and_page_in_both_orders() {
    use logscope_core::engine::patterns::{PatternOrder, PatternsSpec, patterns};
    let f = write_log();
    let opened = open(&f);
    let cancel = CancelToken::new();
    let all = |order| {
        let mut spec = PatternsSpec {
            order,
            limit: 3,
            ..PatternsSpec::default()
        };
        let mut out = Vec::new();
        loop {
            let p = patterns(&opened.snapshot, &opened.index, &spec, &cancel).unwrap();
            out.extend(p.entries.clone());
            match p.next_cursor {
                Some(c) => spec.cursor = Some(c),
                None => return (out, p.events),
            }
        }
    };
    let (frequent, events) = all(PatternOrder::Frequent);
    assert_eq!(events as usize, opened.index.len());
    assert_eq!(frequent.iter().map(|e| e.count).sum::<u64>(), events);
    assert!(frequent.windows(2).all(|w| w[0].count >= w[1].count));
    // The doSomeWork lines are one pattern despite their numbers.
    assert_eq!(frequent[0].count, 1000);
    assert!(!frequent[0].exact);
    let (rare, _) = all(PatternOrder::Rare);
    assert_eq!(rare.len(), frequent.len());
    assert_eq!(rare[0].count, 1);
    let stale = PatternsSpec {
        order: PatternOrder::Rare,
        cursor: Some(
            patterns(
                &opened.snapshot,
                &opened.index,
                &PatternsSpec {
                    limit: 1,
                    ..PatternsSpec::default()
                },
                &cancel,
            )
            .unwrap()
            .next_cursor
            .unwrap(),
        ),
        ..PatternsSpec::default()
    };
    assert!(matches!(
        patterns(&opened.snapshot, &opened.index, &stale, &cancel),
        Err(Error::StaleCursor)
    ));
}

#[test]
fn limits_and_clocks_are_explicit_errors() {
    let f = write_log();
    let opened = open(&f);
    let cancel = CancelToken::new();
    assert!(matches!(
        matching_rows(
            &opened.snapshot,
            &opened.index,
            &QuerySpec::default(),
            &cancel,
            10
        ),
        Err(Error::ResourceLimit(_))
    ));
    let mut text = tempfile::NamedTempFile::new().unwrap();
    text.write_all(b"no time here\nnor here\n").unwrap();
    text.flush().unwrap();
    let plain = open(&text);
    let id = plain.index.event(0).id().to_string();
    let spec = TimelineSpec {
        anchors: vec![id],
        ..TimelineSpec::default()
    };
    assert!(matches!(
        timeline(
            &plain.snapshot,
            &plain.index,
            &ProfileSet::builtin(),
            &spec,
            &cancel
        ),
        Err(Error::ClockUnaligned(_))
    ));
    for bad in [
        TimelineSpec::default(),
        TimelineSpec {
            anchors: vec!["x".into(); 11],
            ..TimelineSpec::default()
        },
        TimelineSpec {
            limit: 0,
            ..wide(id_of(&opened, "heartbeat"))
        },
    ] {
        assert!(
            timeline(
                &opened.snapshot,
                &opened.index,
                &ProfileSet::builtin(),
                &bad,
                &cancel
            )
            .is_err()
        );
    }
}
