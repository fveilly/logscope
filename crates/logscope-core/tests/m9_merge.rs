//! M9 merged timeline: clocks are aligned only with a justification (explicit offset, event
//! pairs, UTC, shared identifiers), unaligned sources are reported, rows are ordered on the
//! aligned axis and close rows of uncertain order are flagged.

use std::io::Write;

use logscope_core::engine::merge::{AlignMethod, HostClock, MergeSource, MergeSpec, merge};
use logscope_core::engine::query::QuerySpec;
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_model::{CancelToken, Error};

fn open(text: &str, ext: &str) -> (tempfile::NamedTempFile, OpenedIndex) {
    let mut f = tempfile::Builder::new().suffix(ext).tempfile().unwrap();
    f.write_all(text.as_bytes()).unwrap();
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

/// Logcat time of `ms` after 10:00:00 on 11-20.
fn logcat_time(ms: i64) -> String {
    format!(
        "11-20 10:{:02}:{:02}.{:03}",
        ms / 60_000,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// The device sends 20 requests (one every 2 s); the server, whose clock is 3.2 s ahead,
/// logs each one 40 ms later. Both name the request id.
fn device_and_server(server_skew_ms: i64) -> (String, String) {
    let mut device = String::new();
    let mut server = String::new();
    for i in 0..20i64 {
        let t = 1_000 + i * 2_000;
        device.push_str(&format!(
            "{}  100  200 I Http: send request req-7f3a{i:04} to api\n",
            logcat_time(t)
        ));
        device.push_str(&format!(
            "{}  100  200 D Ticker: tick\n",
            logcat_time(t + 500)
        ));
        server.push_str(&format!(
            "{}  900  901 I Api: handled req-7f3a{i:04} in 12 ms\n",
            logcat_time(t + 40 + server_skew_ms)
        ));
    }
    (device, server)
}

fn spec() -> MergeSpec {
    MergeSpec {
        query: QuerySpec::default(),
        use_ids: true,
        around: None,
        before_ms: 0,
        after_ms: 0,
        limit: 200,
        start: 0,
    }
}

fn source(opened: &OpenedIndex) -> MergeSource<'_> {
    MergeSource {
        opened,
        offset_ns: None,
        pairs: Vec::new(),
        query: None,
        host_clock: None,
    }
}

#[test]
fn shared_identifiers_align_two_local_clocks() {
    let (d, s) = device_and_server(3_200);
    let (_a, device) = open(&d, ".log");
    let (_b, server) = open(&s, ".log");
    let m = merge(
        &[source(&device), source(&server)],
        &spec(),
        &CancelToken::new(),
    )
    .unwrap();
    let a = &m.alignments[1];
    assert_eq!(a.method, AlignMethod::Ids);
    assert_eq!(a.pairs, 20);
    // Server time + offset = device time: -3.2 s - 40 ms of latency.
    assert_eq!(a.offset_ns, -3_240_000_000);
    assert_eq!(m.rows_total, 60);
    // Each request is followed by its handling, then by the tick.
    let order: Vec<usize> = m.rows.iter().take(6).map(|r| r.source).collect();
    assert_eq!(order, [0, 1, 0, 0, 1, 0]);
    assert!((m.rows[1].at_ms - 0.0).abs() < 1.0, "{:?}", m.rows[1]);
    // All 20 latencies are equal: the uncertainty is the 1 ms floor.
    assert_eq!(a.uncertainty_ns, 1_000_000);
}

#[test]
fn explicit_offsets_pairs_and_unaligned_sources() {
    let (d, s) = device_and_server(3_200);
    let (_a, device) = open(&d, ".log");
    let (_b, server) = open(&s, ".log");
    let cancel = CancelToken::new();

    // Without identifiers, two local clocks stay apart.
    let no_ids = MergeSpec {
        use_ids: false,
        ..spec()
    };
    let m = merge(&[source(&device), source(&server)], &no_ids, &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Unaligned);
    assert_eq!(m.rows_total, 40, "only the first source is placed");
    assert_eq!(m.rows_per_source, [40, 0]);

    // An explicit offset.
    let explicit = MergeSource {
        offset_ns: Some(-3_200_000_000),
        ..source(&server)
    };
    let m = merge(&[source(&device), explicit], &no_ids, &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Explicit);
    assert_eq!(m.rows_total, 60);

    // Two pairs of simultaneous events: rows 0 and 2 of the device, 0 and 1 of the server.
    let paired = MergeSource {
        pairs: vec![(0, 0), (2, 1)],
        ..source(&server)
    };
    let m = merge(&[source(&device), paired], &no_ids, &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Anchors);
    assert_eq!(m.alignments[1].offset_ns, -3_240_000_000);
    assert_eq!(m.alignments[1].pairs, 2);

    // A window of 1.5 s after the third request of the device.
    let window = MergeSpec {
        around: Some((0, 4)),
        before_ms: 0,
        after_ms: 1_500,
        ..spec()
    };
    let m = merge(&[source(&device), source(&server)], &window, &cancel).unwrap();
    assert_eq!(m.rows_total, 3, "{:?}", m.rows);

    // One source is not enough; a page is bounded.
    assert!(matches!(
        merge(&[source(&device)], &spec(), &cancel),
        Err(Error::InvalidQuery(_))
    ));
    let page = MergeSpec {
        limit: 10,
        ..spec()
    };
    let m = merge(&[source(&device), source(&server)], &page, &cancel).unwrap();
    assert_eq!((m.rows.len(), m.next_start), (10, Some(10)));
}

#[test]
fn utc_sources_and_different_kinds_of_clock() {
    let json = |skew_ms: i64| -> String {
        (0..10)
            .map(|i| {
                format!(
                    "{{\"ts\":\"2026-11-20T10:00:{:02}.{:03}Z\",\"level\":\"info\",\"logger\":\"api\",\"msg\":\"job {i} done\"}}\n",
                    (i * 2 + skew_ms / 1000) % 60,
                    skew_ms % 1000
                )
            })
            .collect()
    };
    let (_a, a) = open(&json(0), ".jsonl");
    let (_b, b) = open(&json(500), ".jsonl");
    let cancel = CancelToken::new();
    let m = merge(&[source(&a), source(&b)], &spec(), &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Utc);
    assert_eq!(m.rows_total, 20);

    // A logcat source and a UTC source share nothing: unaligned, and an offset is refused.
    let (d, _) = device_and_server(0);
    let (_c, device) = open(&d, ".log");
    let m = merge(&[source(&a), source(&device)], &spec(), &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Unaligned);
    let offset = MergeSource {
        offset_ns: Some(0),
        ..source(&device)
    };
    assert!(matches!(
        merge(&[source(&a), offset], &spec(), &cancel),
        Err(Error::InvalidQuery(_))
    ));
}

#[test]
fn close_rows_of_uncertain_order_are_flagged() {
    // The server logs each request between 0 and 900 ms after the device: the identifiers
    // align the clocks with a large uncertainty.
    let mut device = String::new();
    let mut server = String::new();
    for i in 0..12i64 {
        let t = 1_000 + i * 5_000;
        device.push_str(&format!(
            "{}  100  200 I Http: send req-9c1d{i:04}\n",
            logcat_time(t)
        ));
        server.push_str(&format!(
            "{}  900  901 I Api: got req-9c1d{i:04}\n",
            logcat_time(t + (i * 83) % 900)
        ));
    }
    let (_a, a) = open(&device, ".log");
    let (_b, b) = open(&server, ".log");
    let m = merge(&[source(&a), source(&b)], &spec(), &CancelToken::new()).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Ids);
    assert!(m.alignments[1].uncertainty_ns > 100_000_000);
    assert!(m.rows.iter().any(|r| r.uncertain_order), "{:?}", m.rows);
}

#[test]
fn per_source_filters() {
    let (d, s) = device_and_server(3_200);
    let (_a, device) = open(&d, ".log");
    let (_b, server) = open(&s, ".log");
    // Only the Http lines of the device; every server line.
    let http = MergeSource {
        query: Some(QuerySpec {
            components: logscope_core::engine::query::ComponentFilter {
                include: vec!["Http".into()],
                exclude: Vec::new(),
            },
            ..QuerySpec::default()
        }),
        ..source(&device)
    };
    let m = merge(&[http, source(&server)], &spec(), &CancelToken::new()).unwrap();
    assert_eq!(m.rows_per_source, [20, 20]);
}

/// Two hosts probed over SSH (ADR-0055): their local times differ by their clock offsets and
/// by their UTC offsets. A host clock against an unprobed local time is not enough.
#[test]
fn probed_host_clocks_align_local_times() {
    // The server's clock is 3.2 s ahead of the device's, and its zone 30 minutes ahead.
    let (d, s) = device_and_server(3_200 + 1_800_000);
    let (_a, device) = open(&d, ".log");
    let (_b, server) = open(&s, ".log");
    let cancel = CancelToken::new();
    let no_ids = MergeSpec {
        use_ids: false,
        ..spec()
    };
    let host = |offset_ms: i128, uncertainty_ms: i128, zone: Option<i32>, remote: bool| HostClock {
        offset_ns: offset_ms * 1_000_000,
        uncertainty_ns: uncertainty_ms * 1_000_000,
        utc_offset_secs: zone,
        remote,
    };
    let device_side = MergeSource {
        host_clock: Some(host(1_000, 20, Some(3_600), true)),
        ..source(&device)
    };
    let server_side = MergeSource {
        host_clock: Some(host(4_200, 30, Some(5_400), true)),
        ..source(&server)
    };
    let m = merge(&[device_side, server_side], &no_ids, &cancel).unwrap();
    let a = &m.alignments[1];
    assert_eq!(a.method, AlignMethod::HostClock);
    assert_eq!(a.offset_ns, -1_803_200_000_000);
    assert_eq!(a.uncertainty_ns, 50_000_000);
    assert_eq!(m.rows_total, 60);

    // This machine's UTC offset is not known: its local times cannot be aligned that way.
    let local = MergeSource {
        host_clock: Some(host(0, 0, None, false)),
        ..source(&device)
    };
    let server_side = MergeSource {
        host_clock: Some(host(4_200, 30, Some(5_400), true)),
        ..source(&server)
    };
    let m = merge(&[local, server_side], &no_ids, &cancel).unwrap();
    assert_eq!(m.alignments[1].method, AlignMethod::Unaligned);
    assert!(
        m.warnings.iter().any(|w| w.contains("not the UTC offset")),
        "{:?}",
        m.warnings
    );
}
