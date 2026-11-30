//! Pipeline d'ingestion : échantillon → sélection du format → découpage → parsing → sink.

use std::io::Read;
use std::time::Instant;

use logscope_model::{CancelToken, Result};
use serde::Serialize;

use super::framing::{FramingOptions, FramingStats, frame};
use super::snapshot::Snapshot;
use crate::formats::{Candidate, EventSink, FormatRegistry, ParserConfig, SelectionMode};

/// Options d'ingestion.
#[derive(Debug, Clone, Copy)]
pub struct IngestOptions {
    pub framing: FramingOptions,
    /// Taille de l'échantillon soumis aux sondes de format.
    pub sample_bytes: usize,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            framing: FramingOptions::default(),
            sample_bytes: 64 * 1024,
        }
    }
}

/// Compte rendu d'ingestion, inclus dans le résultat d'ouverture et les clés de cache.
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
    pub duration_ms: u64,
}

/// Compte les événements transmis au sink réel.
struct CountingSink<'s> {
    inner: &'s mut dyn EventSink,
    events: u64,
}

impl EventSink for CountingSink<'_> {
    fn accept(&mut self, event: &logscope_model::ParsedEvent<'_>) -> Result<()> {
        self.events += 1;
        self.inner.accept(event)
    }
}

/// Lit un échantillon de lignes complètes au début du snapshot.
fn read_sample(snapshot: &Snapshot, max: usize) -> Result<Vec<u8>> {
    let mut sample = Vec::with_capacity(max.min(snapshot.len as usize));
    snapshot
        .open()?
        .take(max as u64)
        .read_to_end(&mut sample)
        .map_err(|e| logscope_model::Error::io(&snapshot.path, e))?;
    if sample.len() == max
        && let Some(last_newline) = memchr::memrchr(b'\n', &sample)
    {
        sample.truncate(last_newline + 1);
    }
    Ok(sample)
}

/// Ingère un snapshot. Le snapshot est revérifié à la fin : un fichier modifié pendant la
/// lecture produit `SOURCE_CHANGED` et aucun résultat partiel n'est présenté comme complet.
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
    let selection = registry.select(&sample, explicit_format)?;
    let mut parser = selection.backend.create_parser(config)?;
    let mut counting = CountingSink {
        inner: sink,
        events: 0,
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
        return Err(logscope_model::Error::SourceChanged(format!(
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
        duration_ms: started.elapsed().as_millis() as u64,
    })
}
