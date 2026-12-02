//! M10c: a Windows event export is one line (wevtutil writes no line break); the framing cuts
//! a long line into segments, and the parser must give the same events whatever the cut.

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
    max_record_len: usize,
    chunk_size: usize,
) -> Vec<(u64, u32, u16, String)> {
    let cancel = CancelToken::new();
    let snapshot = Snapshot::from_file(path, &cancel).unwrap();
    let mut sink = Spans(Vec::new());
    ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        Some("winevt"),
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
    let whole = events(&path, 64 * 1024, 64 * 1024);
    assert_eq!(whole.len(), 3);
    let total: u64 = whole.iter().map(|e| u64::from(e.1)).sum();
    assert_eq!(
        total,
        std::fs::metadata(&path).unwrap().len(),
        "events tile the line"
    );
    for (max, chunk) in [(97, 64), (500, 7), (1, 1)] {
        assert_eq!(
            events(&path, max, chunk),
            whole,
            "max_record_len {max}, chunk {chunk}"
        );
    }
}
