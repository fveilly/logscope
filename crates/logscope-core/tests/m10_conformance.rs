//! M10: shared conformance tests (ADR-0037). Every registered backend, built-in or declared by
//! a mapping file, is run on every fixture and on edge inputs, as an explicit format, and must
//! keep the contract of `EventParser` (spec section 5):
//! - no error and no panic, whatever the input (a parser that does not recognise a line keeps
//!   it as an event);
//! - events in increasing `(byte_start, segment)` order, inside the source, their bytes equal
//!   to the source's, their message inside them;
//! - events never overlap and together cover every byte but line terminators;
//! - the same events whatever the read chunk size.
//!
//! Probes return a score in [0, 1] on any sample.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use logscope_core::formats::mapping::MappedBackend;
use logscope_core::formats::{EventSink, FormatRegistry, ParserConfig};
use logscope_core::ingest::{FramingOptions, IngestOptions, Snapshot, ingest};
use logscope_model::{CancelToken, ParsedEvent, Result};

type Span = (u64, u32, u16, u32, u32);

struct Spans(Vec<Span>, Vec<String>);

impl EventSink for Spans {
    fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
        if e.raw_bytes.len() != e.raw.byte_len as usize {
            self.1
                .push(format!("raw bytes length at {}", e.raw.byte_start));
        }
        if e.message.start > e.message.end || e.message.end > e.raw.byte_len {
            self.1
                .push(format!("message outside the event at {}", e.raw.byte_start));
        }
        self.0.push((
            e.raw.byte_start,
            e.raw.byte_len,
            e.raw.segment,
            e.message.start,
            e.message.end,
        ));
        Ok(())
    }
}

fn registry() -> FormatRegistry {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/mapping");
    let text = std::fs::read_to_string(root.join("acme.toml")).unwrap();
    let mut r = FormatRegistry::with_builtin();
    r.register(Arc::new(MappedBackend::from_toml(&text).unwrap()))
        .unwrap();
    r
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_none_or(|e| e != "md" && e != "toml") {
            out.push(path);
        }
    }
}

fn run(registry: &FormatRegistry, path: &Path, format: &str, chunk_size: usize) -> Spans {
    let cancel = CancelToken::new();
    let snapshot = Snapshot::from_file(path, &cancel).unwrap();
    let mut sink = Spans(Vec::new(), Vec::new());
    ingest(
        &snapshot,
        registry,
        Some(format),
        &ParserConfig::default(),
        IngestOptions {
            framing: FramingOptions {
                chunk_size,
                ..FramingOptions::default()
            },
            ..IngestOptions::default()
        },
        &mut sink,
        &cancel,
    )
    .unwrap_or_else(|e| panic!("{format} on {}: {e}", path.display()));
    sink
}

/// Problems of one run, empty when the contract holds.
fn check(bytes: &[u8], spans: &Spans) -> Vec<String> {
    let mut problems = spans.1.clone();
    let mut covered = vec![false; bytes.len()];
    let mut previous: Option<(u64, u16)> = None;
    for &(start, len, segment, _, _) in &spans.0 {
        if previous.is_some_and(|p| p >= (start, segment)) {
            problems.push(format!("order at {start}:{segment}"));
        }
        previous = Some((start, segment));
        let end = start as usize + len as usize;
        if end > bytes.len() {
            problems.push(format!("event past the end at {start}"));
            continue;
        }
        for (i, c) in covered[start as usize..end].iter_mut().enumerate() {
            if *c {
                problems.push(format!("overlap at {}", start as usize + i));
                break;
            }
            *c = true;
        }
    }
    if let Some(i) = (0..bytes.len()).find(|&i| !covered[i] && !matches!(bytes[i], b'\n' | b'\r')) {
        problems.push(format!("byte {i} covered by no event"));
    }
    problems
}

#[test]
fn every_backend_keeps_the_parser_contract_on_every_fixture() {
    let registry = registry();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut paths = Vec::new();
    files(&root, &mut paths);
    paths.sort();

    // Edge inputs: empty, terminators only, binary, no final terminator, a 200 KiB line.
    let edge = std::env::temp_dir().join(format!("logscope-conformance-{}", std::process::id()));
    std::fs::create_dir_all(&edge).unwrap();
    let mut long = vec![b'x'; 200 * 1024];
    long.extend_from_slice(b"\nend");
    for (name, bytes) in [
        ("empty", Vec::new()),
        ("terminators", b"\n\r\n\n\r\n".to_vec()),
        ("binary", (0..=255u8).cycle().take(4096).collect()),
        ("unterminated", b"first\nsecond".to_vec()),
        ("long-line", long),
    ] {
        let path = edge.join(name);
        std::fs::write(&path, bytes).unwrap();
        paths.push(path);
    }

    let mut failures = Vec::new();
    for path in &paths {
        let bytes = std::fs::read(path).unwrap();
        for id in registry.ids() {
            let whole = run(&registry, path, id, 64 * 1024);
            for p in check(&bytes, &whole) {
                failures.push(format!("{id} on {}: {p}", path.display()));
            }
            if run(&registry, path, id, 7).0 != whole.0 {
                failures.push(format!(
                    "{id} on {}: depends on the chunk size",
                    path.display()
                ));
            }
            let score = registry.get(id).unwrap().probe(&bytes).score;
            if !(0.0..=1.0).contains(&score) {
                failures.push(format!("{id} on {}: score {score}", path.display()));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&edge);
    assert!(
        failures.is_empty(),
        "{} problem(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Every fixture, read once.
fn fixtures() -> &'static [Vec<u8>] {
    static FIXTURES: std::sync::OnceLock<Vec<Vec<u8>>> = std::sync::OnceLock::new();
    FIXTURES.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let mut paths = Vec::new();
        files(&root, &mut paths);
        paths.sort();
        paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
    })
}

/// One change to a fixture's bytes; positions are taken modulo the current length.
#[derive(Debug, Clone)]
enum Mutation {
    Flip(usize, u8),
    Insert(usize, Vec<u8>),
    Delete(usize, usize),
    /// A range of another fixture, inserted: formats mixed in one file.
    Splice(usize, usize, usize, usize),
    Truncate(usize),
}

fn mutation() -> impl proptest::strategy::Strategy<Value = Mutation> {
    use proptest::prelude::*;
    // Bytes that matter to the parsers: terminators, JSON and XML punctuation, digits.
    let byte = prop_oneof![
        Just(b'\n'),
        Just(b'\r'),
        Just(b'{'),
        Just(b'}'),
        Just(b'"'),
        Just(b'<'),
        Just(b'>'),
        Just(b':'),
        Just(b' '),
        b'0'..=b'9',
        any::<u8>(),
    ];
    prop_oneof![
        (any::<usize>(), any::<u8>()).prop_map(|(at, b)| Mutation::Flip(at, b)),
        (any::<usize>(), proptest::collection::vec(byte, 1..24))
            .prop_map(|(at, bytes)| Mutation::Insert(at, bytes)),
        (any::<usize>(), 1usize..200).prop_map(|(at, n)| Mutation::Delete(at, n)),
        (any::<usize>(), any::<usize>(), any::<usize>(), 1usize..400)
            .prop_map(|(at, from, start, n)| Mutation::Splice(at, from, start, n)),
        any::<usize>().prop_map(Mutation::Truncate),
    ]
}

fn mutate(mut bytes: Vec<u8>, mutations: &[Mutation]) -> Vec<u8> {
    let at = |i: usize, bytes: &Vec<u8>| if bytes.is_empty() { 0 } else { i % bytes.len() };
    for m in mutations {
        match m {
            Mutation::Flip(i, b) if !bytes.is_empty() => {
                let i = at(*i, &bytes);
                bytes[i] = *b;
            }
            Mutation::Flip(..) => {}
            Mutation::Insert(i, more) => {
                let i = at(*i, &bytes);
                bytes.splice(i..i, more.iter().copied());
            }
            Mutation::Delete(i, n) => {
                let i = at(*i, &bytes);
                let end = (i + n).min(bytes.len());
                bytes.drain(i..end);
            }
            Mutation::Splice(i, from, start, n) => {
                let other = &fixtures()[from % fixtures().len()];
                let start = if other.is_empty() {
                    0
                } else {
                    start % other.len()
                };
                let end = (start + n).min(other.len());
                let i = at(*i, &bytes);
                bytes.splice(i..i, other[start..end].iter().copied());
            }
            Mutation::Truncate(i) => {
                let i = at(*i, &bytes);
                bytes.truncate(i);
            }
        }
    }
    bytes
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    /// Fixtures damaged and mixed at random keep the contract for every backend, and the
    /// events do not depend on the read chunk size.
    #[test]
    fn every_backend_keeps_the_parser_contract_on_mutated_fixtures(
        fixture in 0usize..1000,
        mutations in proptest::collection::vec(mutation(), 1..8),
        chunk_size in 1usize..300,
    ) {
        let registry = registry();
        let bytes = mutate(fixtures()[fixture % fixtures().len()].clone(), &mutations);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mutated.log");
        std::fs::write(&path, &bytes).unwrap();
        let mut failures = Vec::new();
        for id in registry.ids() {
            let whole = run(&registry, &path, id, 64 * 1024);
            for p in check(&bytes, &whole) {
                failures.push(format!("{id}: {p}"));
            }
            if run(&registry, &path, id, chunk_size).0 != whole.0 {
                failures.push(format!("{id}: depends on the chunk size {chunk_size}"));
            }
            let score = registry.get(id).unwrap().probe(&bytes).score;
            if !(0.0..=1.0).contains(&score) {
                failures.push(format!("{id}: score {score}"));
            }
        }
        proptest::prop_assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
