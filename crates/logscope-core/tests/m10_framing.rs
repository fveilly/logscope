//! M10c, M10d and M10e: a Windows event export is one line (wevtutil writes no line break), an
//! OTLP batch is one line with many records, a JUnit report is one document and a Cargo
//! message is a long line; the framing cuts a long line into segments, and the parsers must
//! give the same events whatever the cut.

use std::path::PathBuf;

use logscope_core::formats::{EventSink, FormatRegistry, ParserConfig};
use logscope_core::ingest::{FramingOptions, IngestOptions, Snapshot, ingest};
use logscope_model::{CancelToken, ParsedEvent, Result};

struct Spans(Vec<(u64, u32, u16, String)>);

impl EventSink for Spans {
    fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
        let message = match e.decoded_message {
            Some(m) => m.to_owned(),
            None => String::from_utf8_lossy(
                &e.raw_bytes[e.message.start as usize..e.message.end as usize],
            )
            .into_owned(),
        };
        self.0
            .push((e.raw.byte_start, e.raw.byte_len, e.raw.segment, message));
        Ok(())
    }
}

fn events(
    path: &PathBuf,
    format: &str,
    max_record_len: usize,
    chunk_size: usize,
) -> Vec<(u64, u32, u16, String)> {
    let cancel = CancelToken::new();
    let snapshot = Snapshot::from_file(path, &cancel).unwrap();
    let mut sink = Spans(Vec::new());
    ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        Some(format),
        &ParserConfig::default(),
        IngestOptions {
            framing: FramingOptions {
                chunk_size,
                max_record_len,
            },
            ..IngestOptions::default()
        },
        &mut sink,
        &cancel,
    )
    .unwrap();
    sink.0
}

#[test]
fn windows_events_survive_any_segmentation() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/winevt/system.xml");
    let whole = events(&path, "winevt", 64 * 1024, 64 * 1024);
    assert_eq!(whole.len(), 3);
    let total: u64 = whole.iter().map(|e| u64::from(e.1)).sum();
    assert_eq!(
        total,
        std::fs::metadata(&path).unwrap().len(),
        "events tile the line"
    );
    for (max, chunk) in [(97, 64), (500, 7), (1, 1)] {
        assert_eq!(
            events(&path, "winevt", max, chunk),
            whole,
            "max_record_len {max}, chunk {chunk}"
        );
    }
}

#[test]
fn otlp_records_survive_any_segmentation() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/otlp");
    for (name, records) in [("collector.jsonl", 4), ("pretty.json", 2)] {
        let path = fixtures.join(name);
        let whole = events(&path, "otlp", 64 * 1024, 64 * 1024);
        assert_eq!(whole.len(), records, "{name}");
        for (max, chunk) in [(97, 64), (500, 7), (1, 1)] {
            assert_eq!(
                events(&path, "otlp", max, chunk),
                whole,
                "{name}: max_record_len {max}, chunk {chunk}"
            );
        }
    }
}

#[test]
fn test_reports_and_cargo_messages_survive_any_segmentation() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    for (name, format, cases) in [
        ("tests/junit-ctest.xml", "junit", 4),
        ("tests/junit-suites.xml", "junit", 5),
        ("cargo-json/build-errors.jsonl", "cargo-json", 5),
        ("cargo-json/build-warnings.jsonl", "cargo-json", 7),
    ] {
        let path = fixtures.join(name);
        let whole = events(&path, format, 64 * 1024, 64 * 1024);
        assert_eq!(whole.len(), cases, "{name}");
        for (max, chunk) in [(97, 64), (500, 7), (1, 1)] {
            assert_eq!(
                events(&path, format, max, chunk),
                whole,
                "{name}: max_record_len {max}, chunk {chunk}"
            );
        }
    }
}
