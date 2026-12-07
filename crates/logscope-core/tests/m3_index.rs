//! M3 acceptance: the columnar index and the query engine give exactly the same results as a
//! straightforward reference scan over the parsed events, on logcat, JSONL and text; pagination
//! is complete and stable; persisted indexes are reused, and corrupt ones are rebuilt.

use std::io::Write;
use std::path::{Path, PathBuf};

use logscope_core::engine::query::{
    Around, AttributeFilter, ComponentFilter, MatchMode, QuerySpec, Rest, SearchTarget, SortOrder,
    TermOperator,
};
use logscope_core::engine::{OpenOptions, open_index, search};
use logscope_core::formats::{EventSink, FormatRegistry, ParserConfig};
use logscope_core::store::index::{StoredAttr, attr_text};
use logscope_core::store::persist::{CacheLookup, IndexCache};
use logscope_model::time::REFERENCE_YEAR_NANOS;
use logscope_model::{CancelToken, EventId, EventTime, ParsedEvent, Result, Severity};
use regex::bytes::RegexBuilder;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Reference copy of one parsed event.
#[derive(Debug, Clone)]
struct RefEvent {
    id: (u64, u16),
    component: Option<String>,
    severity: Option<Severity>,
    pid: Option<u32>,
    tid: Option<u32>,
    time: EventTime,
    attrs: Vec<(String, String)>,
    raw: Vec<u8>,
    message_offset: usize,
    /// Decoded message and attribute values, for events searched on their fields.
    fields: Option<Vec<u8>>,
}

struct RefSink(Vec<RefEvent>);

impl EventSink for RefSink {
    fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
        let attrs: Vec<(String, String)> = e
            .attributes
            .iter()
            .filter(|(_, v)| {
                attr_text(v).len() <= logscope_core::store::index::MAX_INDEXED_ATTR_LEN
            })
            .map(|(k, v)| ((*k).to_owned(), StoredAttr::decode(&attr_text(v)).text()))
            .collect();
        // Decoded message, then the indexed attribute values, one per line.
        let fields = e.search_fields.then(|| {
            let mut text = e.message_bytes().to_vec();
            for (_, v) in &attrs {
                text.push(b'\n');
                text.extend_from_slice(v.as_bytes());
            }
            text
        });
        self.0.push(RefEvent {
            id: (e.raw.byte_start, e.raw.segment),
            component: e.component.map(str::to_owned),
            severity: e.severity,
            pid: e.process_id,
            tid: e.thread_id,
            time: e.time,
            attrs,
            raw: e.raw_bytes.to_vec(),
            message_offset: usize::from(u16::try_from(e.message.start).unwrap_or(u16::MAX)),
            fields,
        });
        Ok(())
    }
}

fn reference(path: &Path, config: &ParserConfig) -> Vec<RefEvent> {
    let cancel = CancelToken::new();
    let snapshot = logscope_core::ingest::Snapshot::from_file(path, &cancel).unwrap();
    let mut sink = RefSink(Vec::new());
    logscope_core::ingest::ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        None,
        config,
        Default::default(),
        &mut sink,
        &cancel,
    )
    .unwrap();
    sink.0
}

fn order_value(time: &EventTime) -> Option<((u8, u32, bool), i128)> {
    match time {
        EventTime::Unknown => None,
        EventTime::Absolute { unix_nanos } => Some(((0, 0, true), i128::from(*unix_nanos))),
        EventTime::Relative { nanos, clock } => Some(((2, clock.0, false), i128::from(*nanos))),
        EventTime::Partial(p) => Some((
            (1, p.clock.0, p.has_date),
            i128::from(p.rollover) * i128::from(REFERENCE_YEAR_NANOS)
                + i128::from(p.within_year_nanos),
        )),
    }
}

/// Plain evaluation of a query over the reference events.
fn reference_matches(events: &[RefEvent], spec: &QuerySpec) -> Vec<(u64, u16)> {
    let patterns: Vec<String> = spec
        .terms
        .iter()
        .map(|t| match spec.match_mode {
            MatchMode::Literal => regex::escape(t),
            MatchMode::Regex => t.clone(),
        })
        .collect();
    let regexes: Vec<_> = patterns
        .iter()
        .map(|p| {
            RegexBuilder::new(p)
                .case_insensitive(!spec.case_sensitive)
                .build()
                .unwrap()
        })
        .collect();
    let window = spec.around.as_ref().map(|a| {
        let anchor: logscope_model::EventRef = a.event.parse().unwrap();
        let ev = events
            .iter()
            .find(|e| e.id == (anchor.byte_start, anchor.segment))
            .unwrap();
        let (domain, v) = order_value(&ev.time).unwrap();
        (
            domain,
            v - i128::from(a.before_ms) * 1_000_000,
            v + i128::from(a.after_ms) * 1_000_000,
        )
    });
    events
        .iter()
        .filter(|e| {
            let comp = e.component.as_deref().unwrap_or("\u{0}none");
            (spec.components.include.is_empty()
                || spec.components.include.iter().any(|c| c == comp))
                && !spec.components.exclude.iter().any(|c| c == comp)
                && spec
                    .severity_min
                    .is_none_or(|min| e.severity.is_some_and(|s| s >= min))
                && (spec.pids.is_empty() || e.pid.is_some_and(|p| spec.pids.contains(&p)))
                && (spec.tids.is_empty() || e.tid.is_some_and(|t| spec.tids.contains(&t)))
                && spec
                    .attributes
                    .iter()
                    .all(|a| e.attrs.iter().any(|(k, v)| *k == a.key && *v == a.value))
                && window.as_ref().is_none_or(|(domain, from, to)| {
                    order_value(&e.time)
                        .is_some_and(|(d, v)| d == *domain && v >= *from && v <= *to)
                })
                && {
                    let message = e
                        .fields
                        .as_deref()
                        .unwrap_or(&e.raw[e.message_offset.min(e.raw.len())..]);
                    let joined;
                    let hay: &[u8] = match spec.target {
                        SearchTarget::Raw => &e.raw[..],
                        SearchTarget::Message => message,
                        SearchTarget::Component => e.component.as_deref().unwrap_or("").as_bytes(),
                        SearchTarget::MessageOrComponent => match &e.component {
                            None => message,
                            Some(c) => {
                                joined = [c.as_bytes(), b"\n", message].concat();
                                &joined
                            }
                        },
                    };
                    match spec.term_operator {
                        _ if regexes.is_empty() => true,
                        TermOperator::Any => regexes.iter().any(|r| r.is_match(hay)),
                        TermOperator::All => regexes.iter().all(|r| r.is_match(hay)),
                    }
                }
        })
        .map(|e| e.id)
        .collect()
}

/// The `rest` reported with each page describes exactly the rows of the pages after it.
fn check_rests(opened: &logscope_core::engine::OpenedIndex, pages: &[(Vec<usize>, Rest)]) {
    for (i, (_, rest)) in pages.iter().enumerate() {
        let mut expected = Rest::default();
        for (rows, _) in &pages[i + 1..] {
            for &row in rows {
                expected.add(&opened.index, row);
            }
        }
        assert_eq!(rest, &expected, "rest of page {i}");
    }
}

/// All pages of a query in the order returned.
fn pages_in_any_order(
    opened: &logscope_core::engine::OpenedIndex,
    spec: &QuerySpec,
) -> (Vec<(u64, u16)>, u64) {
    let cancel = CancelToken::new();
    let mut spec = spec.clone();
    let mut ids = Vec::new();
    let mut pages = Vec::new();
    let matched;
    loop {
        let out = search(&opened.snapshot, &opened.index, &spec, &cancel).unwrap();
        for row in &out.rows {
            let id: EventId = opened.index.event(*row).id();
            ids.push((id.byte_start, id.segment));
        }
        pages.push((out.rows.clone(), out.rest.clone()));
        if let Some(c) = out.next_cursor {
            spec.cursor = Some(c);
            continue;
        }
        matched = out.matched;
        break;
    }
    check_rests(opened, &pages);
    (ids, matched)
}

/// All pages of a query, checking order and absence of duplicates.
fn all_pages(
    opened: &logscope_core::engine::OpenedIndex,
    spec: &QuerySpec,
) -> (Vec<(u64, u16)>, u64) {
    let cancel = CancelToken::new();
    let mut spec = spec.clone();
    let mut ids = Vec::new();
    let mut pages = Vec::new();
    let mut matched = None;
    loop {
        let out = search(&opened.snapshot, &opened.index, &spec, &cancel).unwrap();
        assert!(
            matched.is_none_or(|m| m == out.matched),
            "matched count must be stable across pages"
        );
        matched = Some(out.matched);
        for row in &out.rows {
            let id: EventId = opened.index.event(*row).id();
            ids.push((id.byte_start, id.segment));
        }
        pages.push((out.rows.clone(), out.rest.clone()));
        match out.next_cursor {
            Some(c) => spec.cursor = Some(c),
            None => break,
        }
    }
    check_rests(opened, &pages);
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "pages must be ordered without duplicates"
    );
    (ids, matched.unwrap_or(0))
}

fn queries(events: &[RefEvent]) -> Vec<QuerySpec> {
    let mut out = vec![
        QuerySpec::default(),
        QuerySpec {
            terms: vec!["key".into()],
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec!["request".into(), "failed".into()],
            term_operator: TermOperator::All,
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec![r"E[a-z]+ion|time(out|d out)".into()],
            match_mode: MatchMode::Regex,
            case_sensitive: true,
            ..QuerySpec::default()
        },
        QuerySpec {
            severity_min: Some(Severity::Warn),
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec!["11-20".into()],
            target: SearchTarget::Raw,
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec!["codec".into(), "orb".into()],
            target: SearchTarget::Component,
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec!["codec".into()],
            target: SearchTarget::Message,
            ..QuerySpec::default()
        },
        QuerySpec {
            terms: vec!["^(MediaCodec|Cronet)\\n".into()],
            match_mode: MatchMode::Regex,
            ..QuerySpec::default()
        },
    ];
    let mut counts = std::collections::BTreeMap::new();
    for e in events {
        if let Some(c) = &e.component {
            *counts.entry(c.clone()).or_insert(0) += 1;
        }
    }
    if let Some((top, _)) = counts.iter().max_by_key(|(_, n)| **n) {
        out.push(QuerySpec {
            components: ComponentFilter {
                include: vec![top.clone()],
                exclude: vec![],
            },
            ..QuerySpec::default()
        });
        out.push(QuerySpec {
            components: ComponentFilter {
                include: vec![],
                exclude: vec![top.clone()],
            },
            severity_min: Some(Severity::Info),
            ..QuerySpec::default()
        });
    }
    if let Some(pid) = events.iter().find_map(|e| e.pid) {
        out.push(QuerySpec {
            pids: vec![pid],
            ..QuerySpec::default()
        });
    }
    if let Some((k, v)) = events.iter().find_map(|e| e.attrs.first().cloned()) {
        out.push(QuerySpec {
            attributes: vec![AttributeFilter { key: k, value: v }],
            ..QuerySpec::default()
        });
    }
    if let Some(anchor) = events
        .iter()
        .filter(|e| e.time != EventTime::Unknown)
        .nth(events.len() / 3)
    {
        out.push(QuerySpec {
            around: Some(Around {
                event: format!("{}:{}", "0".repeat(12), anchor.id.0), // prefix fixed below
                before_ms: 2_000,
                after_ms: 1_500,
            }),
            ..QuerySpec::default()
        });
    }
    out
}

/// Compares every query with the reference. Every page is walked when the result is small
/// enough (each page is a full scan, so walking thousands of pages would be quadratic);
/// otherwise the first page and the exact match count are compared.
fn check_file(path: &Path, config: ParserConfig, limits: &[u32]) {
    let events = reference(path, &config);
    let options = OpenOptions {
        config: config.clone(),
        ..OpenOptions::default()
    };
    let opened = open_index(
        path,
        &FormatRegistry::with_builtin(),
        &options,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(opened.index.len(), events.len(), "{}", path.display());
    let prefix = opened.snapshot.id.short();
    for mut spec in queries(&events) {
        if let Some(around) = &mut spec.around {
            around.event = format!("{prefix}:{}", around.event.split(':').nth(1).unwrap());
        }
        for &limit in limits {
            spec.limit = limit;
            let expected = reference_matches(&events, &spec);
            if expected.len() / limit as usize <= 20 {
                let (got, matched) = all_pages(&opened, &spec);
                assert_eq!(got, expected, "{} {spec:?}", path.display());
                assert_eq!(matched as usize, expected.len());
                // Relevance order: the same events, each once, in a deterministic order.
                let ranked = QuerySpec {
                    sort: SortOrder::Relevance,
                    ..spec.clone()
                };
                let (first, matched) = pages_in_any_order(&opened, &ranked);
                let (second, _) = pages_in_any_order(&opened, &ranked);
                assert_eq!(first, second, "relevance order must be deterministic");
                assert_eq!(matched as usize, expected.len());
                let mut sorted = first.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, expected, "{} {ranked:?}", path.display());
            } else {
                let out =
                    search(&opened.snapshot, &opened.index, &spec, &CancelToken::new()).unwrap();
                let got: Vec<(u64, u16)> = out
                    .rows
                    .iter()
                    .map(|r| {
                        let id = opened.index.event(*r).id();
                        (id.byte_start, id.segment)
                    })
                    .collect();
                assert_eq!(
                    got,
                    expected[..limit as usize],
                    "{} {spec:?}",
                    path.display()
                );
                assert_eq!(out.matched as usize, expected.len());
                assert!(out.next_cursor.is_some());
            }
        }
    }
}

#[test]
fn index_matches_reference_scan_on_fixtures() {
    let fixtures = repo_root().join("tests/fixtures");
    for name in [
        "logcat/threadtime.log",
        "logcat/vendor-partial.log",
        "logcat/rollover.log",
        "logcat/mixed.log",
        "jsonl/service.jsonl",
        "commands/cargo-test-fail.txt",
        "ambiguous/jsonl-with-logcat.log",
        // Detected as journald (M10a).
        "jsonl/journalctl.jsonl",
        "syslog/rfc3164.log",
        "syslog/rfc5424.log",
        "syslog/iso.log",
        "chromium/chrome_debug.log",
        "ffmpeg/encode-progress.log",
        "ffmpeg/progress-pipe.txt",
        "containers/docker-json.log",
        "containers/cri.log",
        "winevt/system.xml",
        "winevt/events.jsonl",
        "otlp/collector.jsonl",
        "otlp/pretty.json",
        "diagnostics/cargo-build.txt",
        "diagnostics/gcc.txt",
        "diagnostics/msvc.txt",
        "diagnostics/cmake-error.txt",
        "diagnostics/ninja-msvc.txt",
        "diagnostics/javac.txt",
        "diagnostics/gradle-java.txt",
        "diagnostics/gradle-continue.txt",
        "diagnostics/gradle-groovy-dsl.txt",
        "diagnostics/gradle-kotlin-dsl.txt",
        "cargo-json/build-errors.jsonl",
        "cargo-json/build-warnings.jsonl",
        "tests/cargo-test.txt",
        "tests/ctest.txt",
        "tests/junit-ctest.xml",
        "tests/junit-suites.xml",
    ] {
        check_file(&fixtures.join(name), ParserConfig::default(), &[1, 7, 100]);
    }
}

/// Deterministic logcat larger than the raw reader's 4 MiB block, with stack groups,
/// secrets-free messages and several tags.
fn generated_logcat(lines: usize) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    let tags = [
        "MediaCodec",
        "ORB",
        "Cronet",
        "vhal_dpx",
        "AndroidRuntime",
        "chatty",
    ];
    let levels = ['V', 'D', 'I', 'W', 'E'];
    let mut state: u64 = 0x9e37_79b9;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state >> 33
    };
    let mut out = String::from("--------- beginning of main\n");
    for i in 0..lines {
        let ms = i as u64 * 7;
        let (s, ms) = (ms / 1000, ms % 1000);
        let tag = tags[(next() % tags.len() as u64) as usize];
        let level = levels[(next() % levels.len() as u64) as usize];
        let pid = 1000 + next() % 5;
        let ts = format!("11-20 10:{:02}:{:02}.{ms:03}", (s / 60) % 60, s % 60);
        out.push_str(&format!(
            "{ts} {pid:5} {pid:5} {level} {tag:<8}: event {i} value={} timeout={}\n",
            next() % 1000,
            next() % 2
        ));
        if i % 997 == 0 {
            out.push_str(&format!("{ts} {pid:5} {pid:5} {level} {tag:<8}: \tat com.example.Frame.run(Frame.java:{i})\n"));
        }
    }
    f.write_all(out.as_bytes()).unwrap();
    f.flush().unwrap();
    f
}

#[test]
fn index_matches_reference_scan_across_read_blocks() {
    let file = generated_logcat(60_000);
    assert!(std::fs::metadata(file.path()).unwrap().len() > 4 << 20);
    check_file(file.path(), ParserConfig::default(), &[100]);
}

/// Every file of a cache directory (index files and any leftover temporary file).
fn index_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    files
}

/// An index file held open by another reader (another process, an antivirus or a search
/// indexer on Windows) never fails a request: it is rebuilt in memory, and the cache recovers
/// once the file is released.
#[test]
fn index_file_held_open_by_another_reader() {
    let fixture = repo_root().join("tests/fixtures/logcat/threadtime.log");
    let dir = tempfile::tempdir().unwrap();
    let registry = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let options = OpenOptions {
        cache: Some(IndexCache::new(dir.path())),
        ..OpenOptions::default()
    };
    let reference = open_index(&fixture, &registry, &OpenOptions::default(), &cancel).unwrap();
    // A mapped index is never modified in place: the corruption below happens once no
    // process maps the file (on Windows a mapped file cannot be rewritten at all).
    drop(open_index(&fixture, &registry, &options, &cancel).unwrap());
    let path = index_files(dir.path())[0].clone();
    let held = std::fs::File::open(&path).unwrap();
    // Corrupt it while it is held: the next request rejects it, then replaces or keeps it.
    let mut bytes = std::fs::read(&path).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    let during = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(during.index, reference.index);
    drop(during);
    drop(held);
    let after = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(after.index, reference.index);
    let again = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(again.cache.lookup, Some(CacheLookup::Hit));
}

#[test]
fn persisted_index_is_reused_and_corruption_is_rebuilt() {
    let fixture = repo_root().join("tests/fixtures/logcat/threadtime.log");
    let dir = tempfile::tempdir().unwrap();
    let registry = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let options = OpenOptions {
        cache: Some(IndexCache::new(dir.path())),
        ..OpenOptions::default()
    };

    let first = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(first.cache.lookup, Some(CacheLookup::Miss));
    assert!(first.cache.stored && first.build_ms.is_some());

    let second = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(second.cache.lookup, Some(CacheLookup::Hit));
    assert!(second.build_ms.is_none(), "no re-indexing on a cache hit");
    assert_eq!(second.index, first.index);
    // f32 detection scores do not round-trip exactly through JSON: compare the rest.
    assert_eq!(second.meta.snapshot, first.meta.snapshot);
    assert_eq!(second.meta.backend_id, first.meta.backend_id);
    assert_eq!(second.meta.parser_config, first.meta.parser_config);
    assert_eq!(second.meta.domains, first.meta.domains);
    assert_eq!(
        second.meta.ingest_report["framing"],
        first.meta.ingest_report["framing"]
    );
    assert_eq!(
        second.meta.ingest_report["quality"],
        first.meta.ingest_report["quality"]
    );

    // Another parser configuration has another cache key.
    let other = OpenOptions {
        config: ParserConfig::default().with("group", "none"),
        ..options.clone()
    };
    let third = open_index(&fixture, &registry, &other, &cancel).unwrap();
    assert_eq!(third.cache.lookup, Some(CacheLookup::Miss));
    assert!(third.index.len() > first.index.len());
    assert!(first.index.mapped_bytes() > 0 && second.index.mapped_bytes() > 0);
    let reference = open_index(&fixture, &registry, &OpenOptions::default(), &cancel).unwrap();
    assert_eq!(
        reference.index, first.index,
        "mapped and in-memory indexes agree"
    );
    assert_eq!(reference.index.mapped_bytes(), 0);
    drop((first, second, third));
    assert_eq!(index_files(dir.path()).len(), 2, "spill files are removed");

    // Flip one byte of every index file: each is rejected, removed and rebuilt.
    for path in index_files(dir.path()) {
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
    }
    let rebuilt = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert!(
        matches!(rebuilt.cache.lookup, Some(CacheLookup::Rejected(_))),
        "{:?}",
        rebuilt.cache.lookup
    );
    assert_eq!(rebuilt.index, reference.index);
    let again = open_index(&fixture, &registry, &options, &cancel).unwrap();
    assert_eq!(again.cache.lookup, Some(CacheLookup::Hit));
}

#[test]
fn stale_cursor_invalid_queries_and_cancellation() {
    let fixture = repo_root().join("tests/fixtures/logcat/threadtime.log");
    let opened = open_index(
        &fixture,
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    let cancel = CancelToken::new();
    let spec = QuerySpec {
        limit: 2,
        ..QuerySpec::default()
    };
    let page = search(&opened.snapshot, &opened.index, &spec, &cancel).unwrap();
    let cursor = page.next_cursor.expect("more than one page");
    let changed = QuerySpec {
        terms: vec!["key".into()],
        cursor: Some(cursor.clone()),
        ..spec.clone()
    };
    assert_eq!(
        search(&opened.snapshot, &opened.index, &changed, &cancel)
            .unwrap_err()
            .code(),
        "STALE_CURSOR"
    );
    let resized = QuerySpec {
        limit: 5,
        cursor: Some(cursor),
        ..spec.clone()
    };
    assert!(
        search(&opened.snapshot, &opened.index, &resized, &cancel).is_ok(),
        "page size may change"
    );

    let too_large = QuerySpec {
        limit: 101,
        ..QuerySpec::default()
    };
    assert_eq!(
        search(&opened.snapshot, &opened.index, &too_large, &cancel)
            .unwrap_err()
            .code(),
        "INVALID_QUERY"
    );
    let no_time_anchor = QuerySpec {
        around: Some(Around {
            event: format!("{}:0", opened.snapshot.id.short()),
            before_ms: 1,
            after_ms: 1,
        }),
        ..QuerySpec::default()
    };
    assert_eq!(
        search(&opened.snapshot, &opened.index, &no_time_anchor, &cancel)
            .unwrap_err()
            .code(),
        "CLOCK_UNALIGNED"
    );

    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(
        search(&opened.snapshot, &opened.index, &spec, &cancelled)
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    let err = open_index(
        &fixture,
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &cancelled,
    )
    .unwrap_err();
    assert_eq!(err.code(), "CANCELLED");
}

/// M8 recovery: an unwritable cache falls back to an in-memory index, and a modified source
/// gets a new index while references to the old one are refused. (An interrupted build is
/// covered by the store's unit tests.)
#[test]
fn unwritable_cache_and_modified_sources() {
    let registry = FormatRegistry::with_builtin();
    let source = generated_logcat(20_000);
    let dir = tempfile::tempdir().unwrap();
    let options = OpenOptions {
        cache: Some(IndexCache::new(dir.path().join("index"))),
        ..OpenOptions::default()
    };

    // The cache directory cannot be created (a file is in the way): built in memory.
    let blocked = OpenOptions {
        cache: Some(IndexCache::new(dir.path().join("file").join("index"))),
        ..OpenOptions::default()
    };
    std::fs::write(dir.path().join("file"), b"not a directory").unwrap();
    let cancel = CancelToken::new();
    let memory = open_index(source.path(), &registry, &blocked, &cancel).unwrap();
    assert!(!memory.cache.stored);
    assert!(memory.cache.store_error.is_some());
    assert_eq!(memory.index.mapped_bytes(), 0);
    let reference = open_index(source.path(), &registry, &OpenOptions::default(), &cancel).unwrap();
    assert_eq!(memory.index, reference.index);

    // A modified source is another snapshot: its own index, old references refused.
    let first = open_index(source.path(), &registry, &options, &cancel).unwrap();
    let old_ref = first.index.event(0).id().to_ref();
    drop(first);
    std::fs::OpenOptions::new()
        .append(true)
        .open(source.path())
        .unwrap()
        .write_all(b"11-20 23:59:59.999  1000  1000 E Late    : appended\n")
        .unwrap();
    let second = open_index(source.path(), &registry, &options, &cancel).unwrap();
    assert_eq!(second.cache.lookup, Some(CacheLookup::Miss));
    assert_eq!(second.index.len(), reference.index.len() + 1);
    assert_eq!(
        second.index.resolve(&old_ref).unwrap_err().code(),
        "SOURCE_CHANGED"
    );
}
