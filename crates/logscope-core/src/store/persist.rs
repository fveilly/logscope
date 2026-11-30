//! Persistent per-snapshot index files (spec section 6.3, ADR-0009).
//!
//! Layout: magic, cache key, JSON metadata, columns as little-endian arrays, interned
//! strings, attribute sets, then a BLAKE3 digest of everything before it. A file whose magic,
//! version, key or digest does not match is ignored and rebuilt, never partially used. Files
//! are written to a temporary name in the same directory and renamed atomically.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use logscope_model::{Error, Result, SnapshotId};
use serde::{Deserialize, Serialize};

use super::index::{Columns, EventIndex, TimeDomain};
use super::interner::Interner;
use crate::formats::ParserConfig;

const MAGIC: &[u8; 8] = b"LSIX\0\0\0\x01";
/// Version of the on-disk layout and of the index semantics. Bump on any change.
pub const INDEX_SCHEMA_VERSION: u32 = 1;

/// What the index was built from; part of the cache key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheKeyInput<'a> {
    pub index_schema: u32,
    pub logscope_version: &'a str,
    pub snapshot: String,
    pub format: Option<&'a str>,
    pub hint: Option<&'a str>,
    pub parser_config: &'a ParserConfig,
    pub max_record_len: usize,
}

/// BLAKE3 digest of the key input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheKey(pub [u8; 32]);

impl CacheKey {
    pub fn new(input: &CacheKeyInput<'_>) -> Self {
        let json = serde_json::to_vec(input).expect("cache key input serialises");
        Self(*blake3::hash(&json).as_bytes())
    }

    pub fn to_hex(&self) -> String {
        SnapshotId::from_digest(self.0).to_hex()
    }
}

/// Metadata stored with an index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexMeta {
    pub index_schema: u32,
    pub logscope_version: String,
    pub snapshot: SnapshotId,
    pub snapshot_len: u64,
    pub backend_id: String,
    pub backend_version: String,
    pub parser_config: std::collections::BTreeMap<String, String>,
    /// Ingestion report (backend selection, framing statistics, quality counts).
    pub ingest_report: serde_json::Value,
    pub domains: Vec<TimeDomain>,
}

/// Writer that hashes everything it writes.
struct HashingWriter<W: Write> {
    inner: W,
    hasher: blake3::Hasher,
}

impl<W: Write> HashingWriter<W> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.hasher.update(bytes);
        self.inner.write_all(bytes)
    }

    fn u32(&mut self, v: u32) -> std::io::Result<()> {
        self.put(&v.to_le_bytes())
    }

    fn u64(&mut self, v: u64) -> std::io::Result<()> {
        self.put(&v.to_le_bytes())
    }
}

/// Reader that hashes everything it reads.
struct HashingReader<R: Read> {
    inner: R,
    hasher: blake3::Hasher,
}

impl<R: Read> HashingReader<R> {
    fn take(&mut self, n: usize) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.inner.read_exact(&mut buf)?;
        self.hasher.update(&buf);
        Ok(buf)
    }

    fn u32(&mut self) -> std::io::Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes(b.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> std::io::Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
    }
}

macro_rules! column_io {
    ($write:ident, $read:ident, $ty:ty, $size:expr) => {
        fn $write<W: Write>(w: &mut HashingWriter<W>, values: &[$ty]) -> std::io::Result<()> {
            w.u64(values.len() as u64)?;
            let mut buf = Vec::with_capacity(64 * 1024);
            for chunk in values.chunks(64 * 1024 / $size) {
                buf.clear();
                for v in chunk {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                w.put(&buf)?;
            }
            Ok(())
        }

        fn $read<R: Read>(r: &mut HashingReader<R>, expected: Option<usize>) -> Result<Vec<$ty>> {
            let n = r.u64().map_err(corrupt)? as usize;
            if expected.is_some_and(|e| e != n) {
                return Err(Error::Internal("index column length mismatch".into()));
            }
            let mut out = Vec::with_capacity(n);
            let mut remaining = n;
            while remaining > 0 {
                let take = remaining.min(64 * 1024 / $size);
                let bytes = r.take(take * $size).map_err(corrupt)?;
                out.extend(
                    bytes
                        .chunks_exact($size)
                        .map(|c| <$ty>::from_le_bytes(c.try_into().expect("element size"))),
                );
                remaining -= take;
            }
            Ok(out)
        }
    };
}

column_io!(write_u64s, read_u64s, u64, 8);
column_io!(write_i64s, read_i64s, i64, 8);
column_io!(write_u32s, read_u32s, u32, 4);
column_io!(write_u16s, read_u16s, u16, 2);
column_io!(write_u8s, read_u8s, u8, 1);

fn corrupt(e: std::io::Error) -> Error {
    Error::Internal(format!("index file truncated or unreadable: {e}"))
}

fn write_index<W: Write>(
    w: &mut HashingWriter<W>,
    key: &CacheKey,
    meta: &IndexMeta,
    index: &EventIndex,
) -> std::io::Result<()> {
    w.put(MAGIC)?;
    w.put(&key.0)?;
    let meta_json = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
    w.u32(meta_json.len() as u32)?;
    w.put(&meta_json)?;
    let c = &index.columns;
    write_u64s(w, &c.byte_start)?;
    write_u32s(w, &c.byte_len)?;
    write_u16s(w, &c.segment)?;
    write_u32s(w, &c.line_start)?;
    write_u16s(w, &c.message_offset)?;
    write_i64s(w, &c.time_key)?;
    write_u16s(w, &c.time_domain)?;
    write_u8s(w, &c.severity)?;
    write_u8s(w, &c.quality)?;
    write_u32s(w, &c.component)?;
    write_u32s(w, &c.pid)?;
    write_u32s(w, &c.tid)?;
    write_u32s(w, &c.attr_set)?;
    w.u32(index.strings.len() as u32)?;
    for s in index.strings.strings() {
        w.u32(s.len() as u32)?;
        w.put(s.as_bytes())?;
    }
    w.u32(index.attr_sets.len() as u32)?;
    for set in &index.attr_sets {
        w.u32(set.len() as u32)?;
        for (k, v) in set.iter() {
            w.u32(*k)?;
            w.u32(*v)?;
        }
    }
    Ok(())
}

fn read_index<R: Read>(
    r: &mut HashingReader<R>,
    key: &CacheKey,
) -> Result<(IndexMeta, EventIndex)> {
    if r.take(8).map_err(corrupt)? != MAGIC {
        return Err(Error::Internal("not a LogScope index file".into()));
    }
    if r.take(32).map_err(corrupt)? != key.0 {
        return Err(Error::Internal("index file built for another key".into()));
    }
    let meta_len = r.u32().map_err(corrupt)? as usize;
    let meta: IndexMeta = serde_json::from_slice(&r.take(meta_len).map_err(corrupt)?)
        .map_err(|e| Error::Internal(format!("index metadata: {e}")))?;
    if meta.index_schema != INDEX_SCHEMA_VERSION {
        return Err(Error::Internal("index schema version mismatch".into()));
    }
    let byte_start = read_u64s(r, None)?;
    let n = Some(byte_start.len());
    let columns = Columns {
        byte_start,
        byte_len: read_u32s(r, n)?,
        segment: read_u16s(r, n)?,
        line_start: read_u32s(r, n)?,
        message_offset: read_u16s(r, n)?,
        time_key: read_i64s(r, n)?,
        time_domain: read_u16s(r, n)?,
        severity: read_u8s(r, n)?,
        quality: read_u8s(r, n)?,
        component: read_u32s(r, n)?,
        pid: read_u32s(r, n)?,
        tid: read_u32s(r, n)?,
        attr_set: read_u32s(r, n)?,
    };
    let count = r.u32().map_err(corrupt)? as usize;
    let mut strings = Vec::with_capacity(count);
    for _ in 0..count {
        let len = r.u32().map_err(corrupt)? as usize;
        let bytes = r.take(len).map_err(corrupt)?;
        strings.push(
            String::from_utf8(bytes)
                .map_err(|_| Error::Internal("index string is not UTF-8".into()))?,
        );
    }
    let sets_count = r.u32().map_err(corrupt)? as usize;
    let mut attr_sets = Vec::with_capacity(sets_count);
    for _ in 0..sets_count {
        let len = r.u32().map_err(corrupt)? as usize;
        let mut set = Vec::with_capacity(len);
        for _ in 0..len {
            set.push((r.u32().map_err(corrupt)?, r.u32().map_err(corrupt)?));
        }
        attr_sets.push(set.into_boxed_slice());
    }
    let index = EventIndex {
        snapshot: meta.snapshot,
        columns,
        strings: Interner::from_strings(strings)?,
        domains: meta.domains.clone(),
        attr_sets,
    };
    validate(&index)?;
    Ok((meta, index))
}

/// Cheap structural checks so that a loaded index can never cause an out-of-bounds access.
fn validate(index: &EventIndex) -> Result<()> {
    let bad = |what: &str| Err(Error::Internal(format!("invalid index: {what}")));
    let strings = index.strings.len() as u32;
    let c = &index.columns;
    if c.component
        .iter()
        .any(|id| *id != super::index::NONE_U32 && *id >= strings)
    {
        return bad("component id");
    }
    if c.attr_set
        .iter()
        .any(|id| *id as usize >= index.attr_sets.len())
    {
        return bad("attribute set id");
    }
    if index
        .attr_sets
        .iter()
        .flat_map(|s| s.iter())
        .any(|(k, v)| *k >= strings || *v >= strings)
    {
        return bad("attribute string id");
    }
    if c.time_domain
        .iter()
        .any(|d| *d != super::index::NONE_U16 && usize::from(*d) >= index.domains.len())
    {
        return bad("time domain id");
    }
    if c.byte_start.windows(2).any(|w| w[0] >= w[1]) {
        return bad("event order");
    }
    Ok(())
}

/// Directory of persisted indexes.
#[derive(Debug, Clone)]
pub struct IndexCache {
    dir: PathBuf,
}

/// Why a cached index was not used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status", content = "reason")]
pub enum CacheLookup {
    Hit,
    Miss,
    Rejected(String),
}

impl IndexCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!("{}.lsi", key.to_hex()))
    }

    /// Loads the index for `key`. A corrupt or mismatching file is removed and reported.
    pub fn load(
        &self,
        key: &CacheKey,
        snapshot: &SnapshotId,
    ) -> (CacheLookup, Option<(IndexMeta, EventIndex)>) {
        let path = self.path(key);
        let Ok(file) = File::open(&path) else {
            return (CacheLookup::Miss, None);
        };
        let mut reader = HashingReader {
            inner: BufReader::with_capacity(1 << 20, file),
            hasher: blake3::Hasher::new(),
        };
        let result = read_index(&mut reader, key).and_then(|loaded| {
            let digest = *reader.hasher.finalize().as_bytes();
            let mut trailer = [0u8; 32];
            reader.inner.read_exact(&mut trailer).map_err(corrupt)?;
            let mut extra = [0u8; 1];
            if trailer != digest || reader.inner.read(&mut extra).map_err(corrupt)? != 0 {
                return Err(Error::Internal("index digest mismatch".into()));
            }
            if loaded.0.snapshot != *snapshot {
                return Err(Error::Internal("index built for another snapshot".into()));
            }
            Ok(loaded)
        });
        match result {
            Ok(loaded) => (CacheLookup::Hit, Some(loaded)),
            Err(e) => {
                let _ = fs::remove_file(&path);
                (CacheLookup::Rejected(e.to_string()), None)
            }
        }
    }

    /// Stores an index atomically (temporary file + rename).
    pub fn store(&self, key: &CacheKey, meta: &IndexMeta, index: &EventIndex) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
        let path = self.path(key);
        let tmp = self.dir.join(format!(
            "{}.{}.{}.tmp",
            key.to_hex(),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let result = (|| -> std::io::Result<()> {
            let file = File::create(&tmp)?;
            let mut w = HashingWriter {
                inner: BufWriter::with_capacity(1 << 20, file),
                hasher: blake3::Hasher::new(),
            };
            write_index(&mut w, key, meta, index)?;
            let digest = *w.hasher.finalize().as_bytes();
            w.inner.write_all(&digest)?;
            let file = w.inner.into_inner().map_err(|e| e.into_error())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = result.and_then(|()| fs::rename(&tmp, &path)) {
            let _ = fs::remove_file(&tmp);
            return Err(Error::io(&path, e));
        }
        Ok(path)
    }
}
