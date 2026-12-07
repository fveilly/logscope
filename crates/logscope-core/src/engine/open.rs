//! Opening a source as an indexed snapshot, reusing a persisted index when possible.

use std::path::Path;
use std::time::Instant;

use logscope_model::{CancelToken, Result};
use serde::Serialize;

use crate::formats::{FormatRegistry, IndexFormat, ParserConfig};
use crate::ingest::{IngestOptions, Snapshot, ingest};
use crate::store::index::{Built, EventIndex, IndexBuilder};
use crate::store::persist::{
    CacheKey, CacheKeyInput, CacheLookup, INDEX_SCHEMA_VERSION, IndexCache, IndexMeta,
};

/// LogScope version recorded in index metadata and cache keys.
pub const LOGSCOPE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Options for [`open_index`].
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    /// Explicit format id; `None` means detection.
    pub format: Option<String>,
    pub config: ParserConfig,
    pub ingest: IngestOptions,
    /// Directory of persisted indexes; `None` disables the cache.
    pub cache: Option<IndexCache>,
}

/// How the index was obtained.
#[derive(Debug, Clone, Serialize)]
pub struct CacheStatus {
    pub lookup: Option<CacheLookup>,
    pub stored: bool,
    pub store_error: Option<String>,
}

/// An indexed snapshot, ready for queries.
#[derive(Debug)]
pub struct OpenedIndex {
    pub snapshot: Snapshot,
    pub index: EventIndex,
    pub meta: IndexMeta,
    pub cache: CacheStatus,
    pub fingerprint_ms: u64,
    pub build_ms: Option<u64>,
    pub load_ms: Option<u64>,
}

fn cache_key(snapshot: &Snapshot, options: &OpenOptions, formats: &str) -> CacheKey {
    CacheKey::new(&CacheKeyInput {
        index_schema: INDEX_SCHEMA_VERSION,
        logscope_version: LOGSCOPE_VERSION,
        snapshot: snapshot.id.to_hex(),
        format: options.format.as_deref(),
        hint: options.ingest.hint,
        parser_config: &options.config,
        max_record_len: options.ingest.framing.max_record_len,
        formats,
    })
}

/// Fingerprints the file, then loads its index from the cache or builds (and stores) it.
pub fn open_index(
    path: &Path,
    registry: &FormatRegistry,
    options: &OpenOptions,
    cancel: &CancelToken,
) -> Result<OpenedIndex> {
    let started = Instant::now();
    let snapshot = Snapshot::from_file(path, cancel)?;
    let fingerprint_ms = started.elapsed().as_millis() as u64;
    let key = cache_key(&snapshot, options, &registry.fingerprint());

    let mut lookup = None;
    if let Some(cache) = &options.cache {
        let load_started = Instant::now();
        let (result, loaded) = cache.load(&key, &snapshot.id);
        lookup = Some(result);
        if let Some((meta, mut index)) = loaded {
            snapshot.verify_unchanged()?;
            index.format = registry.get(&meta.backend_id).map(IndexFormat);
            return Ok(OpenedIndex {
                snapshot,
                index,
                meta,
                cache: CacheStatus {
                    lookup,
                    stored: false,
                    store_error: None,
                },
                fingerprint_ms,
                build_ms: None,
                load_ms: Some(load_started.elapsed().as_millis() as u64),
            });
        }
    }

    let build_started = Instant::now();
    // With a cache, columns are spilled to disk as they are built and the index is then
    // mapped from its file, so memory stays bounded (ADR-0022). Without one, or when the
    // cache directory is not writable, the index is built in memory.
    let mut spill_error = None;
    let mut builder = match &options.cache {
        Some(cache) => {
            cache.sweep_stale();
            match IndexBuilder::spilling(snapshot.id, cache.dir()) {
                Ok(builder) => builder,
                Err(e) => {
                    spill_error = Some(format!("index built in memory: {e}"));
                    IndexBuilder::new(snapshot.id)
                }
            }
        }
        None => IndexBuilder::new(snapshot.id),
    };
    let report = ingest(
        &snapshot,
        registry,
        options.format.as_deref(),
        &options.config,
        options.ingest,
        &mut builder,
        cancel,
    )?;
    let meta = IndexMeta {
        index_schema: INDEX_SCHEMA_VERSION,
        logscope_version: LOGSCOPE_VERSION.to_owned(),
        snapshot: snapshot.id,
        snapshot_len: snapshot.len,
        backend_id: report.backend_id.to_owned(),
        backend_version: report.backend_version.to_owned(),
        parser_config: options.config.options.clone(),
        ingest_report: serde_json::to_value(&report).unwrap_or(serde_json::Value::Null),
        domains: builder.domains().to_vec(),
    };
    let (index, stored, store_error) = match (builder.finish()?, &options.cache) {
        (Built::Spilled(spilled), Some(cache)) => {
            let (index, error) = cache.store_spilled(&key, &meta, spilled)?;
            (index, error.is_none(), error)
        }
        (Built::Spilled(_), None) => unreachable!("only a cache spills"),
        (Built::Memory(index), _) => (*index, false, spill_error),
    };
    let mut index = index;
    index.format = registry.get(&meta.backend_id).map(IndexFormat);
    let build_ms = build_started.elapsed().as_millis() as u64;
    Ok(OpenedIndex {
        snapshot,
        index,
        meta,
        cache: CacheStatus {
            lookup,
            stored,
            store_error,
        },
        fingerprint_ms,
        build_ms: Some(build_ms),
        load_ms: None,
    })
}
