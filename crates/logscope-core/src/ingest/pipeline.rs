//! Ingestion pipeline: sample → format selection → framing → parsing → sink (spec section 6.1).

use std::io::Read;
use std::time::Instant;

use logscope_model::{CancelToken, Error, ParseQuality, ParsedEvent, Result};
use serde::Serialize;

use super::framing::{FramingOptions, FramingStats, frame};
use super::snapshot::Snapshot;
use crate::formats::{Candidate, EventSink, FormatRegistry, ParserConfig, SelectionMode};

/// Ingestion options.
#[derive(Debug, Clone, Copy)]
pub struct IngestOptions {
    pub framing: FramingOptions,
    /// Size of the sample given to format probes.
    pub sample_bytes: usize,
    /// Non-binding format hint (see `formats::hints`).
    pub hint: Option<&'static str>,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            framing: FramingOptions::default(),
            sample_bytes: 64 * 1024,
            hint: None,
        }
    }
}

/// Number of events per parse quality.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QualityCounts {
    pub full: u64,
    pub partial: u64,
    pub unparsed: u64,
    pub fallback: u64,
}

/// Ingestion report, part of the open result and of cache keys.
#[derive(Debug, Clone, Serialize)]
pub struct IngestReport {
    pub snapshot: String,
    pub backend_id: &'static str,
    pub backend_version: &'static str,
    pub parser_config: ParserConfig,
    pub selection_mode: SelectionMode,
    pub candidates: Vec<Candidate>,
    pub warning: Option<String>,
    pub framing: FramingStats,
    pub events: u64,
    pub quality: QualityCounts,
    pub duration_ms: u64,
}

/// Counts events and their parse quality before forwarding them to the real sink.
struct CountingSink<'s> {
    inner: &'s mut dyn EventSink,
    events: u64,
    quality: QualityCounts,
}

impl EventSink for CountingSink<'_> {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        self.events += 1;
        match event.parse_quality {
            ParseQuality::Full => self.quality.full += 1,
            ParseQuality::Partial => self.quality.partial += 1,
            ParseQuality::Unparsed => self.quality.unparsed += 1,
            ParseQuality::Fallback => self.quality.fallback += 1,
        }
        self.inner.accept(event)
    }
}

/// Reads a sample of complete lines from the start of the snapshot.
fn read_sample(snapshot: &Snapshot, max: usize) -> Result<Vec<u8>> {
    let mut sample = Vec::with_capacity(max.min(snapshot.len as usize));
    snapshot
        .open()?
        .take(max as u64)
        .read_to_end(&mut sample)
        .map_err(|e| Error::io(&snapshot.path, e))?;
    if sample.len() == max
        && let Some(last_newline) = memchr::memrchr(b'\n', &sample)
    {
        sample.truncate(last_newline + 1);
    }
    Ok(sample)
}

/// Ingests a snapshot. The snapshot is checked again at the end: a file modified while being
/// read yields `SOURCE_CHANGED`, and no partial result is presented as complete.
pub fn ingest(
    snapshot: &Snapshot,
    registry: &FormatRegistry,
    explicit_format: Option<&str>,
    config: &ParserConfig,
    options: IngestOptions,
    sink: &mut dyn EventSink,
    cancel: &CancelToken,
) -> Result<IngestReport> {
    let started = Instant::now();
    let sample = read_sample(snapshot, options.sample_bytes)?;
    let selection = registry.select_with_hint(&sample, explicit_format, options.hint)?;
    let mut parser = selection.backend.create_parser(config)?;
    let mut counting = CountingSink {
        inner: sink,
        events: 0,
        quality: QualityCounts::default(),
    };
    let framing = frame(
        snapshot.open()?,
        options.framing,
        cancel,
        &snapshot.path,
        |record| parser.push(&record, &mut counting),
    )?;
    parser.finish(&mut counting)?;
    snapshot.verify_unchanged()?;
    if framing.bytes != snapshot.len {
        return Err(Error::SourceChanged(format!(
            "read {} bytes but snapshot {} has {}",
            framing.bytes, snapshot.id, snapshot.len
        )));
    }
    Ok(IngestReport {
        snapshot: snapshot.id.short(),
        backend_id: selection.backend.id(),
        backend_version: selection.backend.version(),
        parser_config: config.clone(),
        selection_mode: selection.mode,
        candidates: selection.candidates,
        warning: selection.warning,
        framing,
        events: counting.events,
        quality: counting.quality,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}
