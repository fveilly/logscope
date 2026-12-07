//! Persistent per-snapshot index files (spec section 6.3, ADR-0009, ADR-0022).
//!
//! Layout (version 2): magic, cache key, JSON metadata, interned strings, attribute sets, the
//! row count, then the 13 columns as little-endian arrays, each starting at a multiple of 8
//! bytes, and a BLAKE3 digest of everything before it. A file whose magic, version, key,
//! structure or digest does not match is ignored and rebuilt, never partially used. Files
//! are written to a temporary name in the same directory and renamed atomically.
//!
//! Loading streams the file once to check its digest and the ids of its columns, then maps
//! the same open handle read-only: columns are paged in by the OS on use instead of being
//! copied into memory.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use logscope_model::{Error, Result, SnapshotId};
use serde::{Deserialize, Serialize};

use super::index::{
    COLUMN_SIZES, Columns, EventIndex, NONE_U16, NONE_U32, SpilledIndex, TimeDomain,
};
use super::interner::Interner;
use super::mmap::Mmap;
use crate::formats::ParserConfig;

const MAGIC: &[u8; 8] = b"LSIX\0\0\0\x04";
/// Version of the on-disk layout and of the index semantics. Bump on any change.
pub const INDEX_SCHEMA_VERSION: u32 = 4;
/// Temporary files (spills, unfinished index files) older than this are left over by an
/// interrupted process and removed.
pub const STALE_TMP_AGE: Duration = Duration::from_secs(24 * 3600);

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
    /// [`crate::formats::FormatRegistry::fingerprint`].
    pub formats: &'a str,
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

fn padding(pos: u64) -> usize {
    ((8 - pos % 8) % 8) as usize
}

/// Writer that hashes everything it writes and counts its position.
struct HashingWriter<W: Write> {
    inner: W,
    hasher: blake3::Hasher,
    pos: u64,
}

impl<W: Write> HashingWriter<W> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.hasher.update(bytes);
        self.pos += bytes.len() as u64;
        self.inner.write_all(bytes)
    }

    fn u32(&mut self, v: u32) -> std::io::Result<()> {
        self.put(&v.to_le_bytes())
    }

    fn u64(&mut self, v: u64) -> std::io::Result<()> {
        self.put(&v.to_le_bytes())
    }

    fn pad(&mut self) -> std::io::Result<()> {
        let n = padding(self.pos);
        self.put(&[0u8; 8][..n])
    }
}

/// Reader that hashes everything it reads and counts its position.
struct HashingReader<R: Read> {
    inner: R,
    hasher: blake3::Hasher,
    pos: u64,
    len: u64,
}

impl<R: Read> HashingReader<R> {
    fn fill(&mut self, buf: &mut [u8]) -> Result<()> {
        self.inner.read_exact(buf).map_err(corrupt)?;
        self.hasher.update(buf);
        self.pos += buf.len() as u64;
        Ok(())
    }

    /// `n` bytes; refused when the file cannot hold them, so a corrupt length never causes a
    /// huge allocation.
    fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        if n as u64 > self.len.saturating_sub(self.pos) {
            return Err(Error::Internal("index file truncated".into()));
        }
        let mut buf = vec![0u8; n];
        self.fill(&mut buf)?;
        Ok(buf)
    }

    fn u32(&mut self) -> Result<u32> {
        let mut b = [0u8; 4];
        self.fill(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn u64(&mut self) -> Result<u64> {
        let mut b = [0u8; 8];
        self.fill(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn skip_pad(&mut self) -> Result<()> {
        let n = padding(self.pos);
        let mut b = [0u8; 8];
        self.fill(&mut b[..n])
    }
}

fn corrupt(e: std::io::Error) -> Error {
    Error::Internal(format!("index file truncated or unreadable: {e}"))
}

/// Everything before the columns.
fn write_head<W: Write>(
    w: &mut HashingWriter<W>,
    key: &CacheKey,
    meta: &IndexMeta,
    strings: &Interner,
    attr_sets: &[Box<[(u32, u32)]>],
    rows: usize,
) -> std::io::Result<()> {
    w.put(MAGIC)?;
    w.put(&key.0)?;
    let meta_json = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
    w.u32(meta_json.len() as u32)?;
    w.put(&meta_json)?;
    w.u32(strings.len() as u32)?;
    for s in strings.strings() {
        w.u32(s.len() as u32)?;
        w.put(s.as_bytes())?;
    }
    w.u32(attr_sets.len() as u32)?;
    for set in attr_sets {
        w.u32(set.len() as u32)?;
        for (k, v) in set.iter() {
            w.u32(*k)?;
            w.u32(*v)?;
        }
    }
    w.u64(rows as u64)?;
    w.pad()
}

/// What a verified file holds besides its columns, and where the columns start.
struct Verified {
    meta: IndexMeta,
    strings: Vec<String>,
    attr_sets: Vec<Box<[(u32, u32)]>>,
    rows: usize,
    offsets: [usize; 14],
}

/// Reads the whole file once: digest, structure, and the ids every column may hold, so that
/// a mapped index can never cause an out-of-bounds access or a wrong answer from a corrupt
/// file.
fn verify<R: Read>(r: &mut HashingReader<R>, key: &CacheKey) -> Result<Verified> {
    let bad = |what: &str| Error::Internal(format!("invalid index: {what}"));
    if r.take(8)? != MAGIC {
        return Err(Error::Internal("not a LogScope index file".into()));
    }
    if r.take(32)? != key.0 {
        return Err(Error::Internal("index file built for another key".into()));
    }
    let meta_len = r.u32()? as usize;
    let meta: IndexMeta = serde_json::from_slice(&r.take(meta_len)?)
        .map_err(|e| Error::Internal(format!("index metadata: {e}")))?;
    if meta.index_schema != INDEX_SCHEMA_VERSION {
        return Err(Error::Internal("index schema version mismatch".into()));
    }
    let count = r.u32()? as usize;
    let mut strings = Vec::new();
    for _ in 0..count {
        let len = r.u32()? as usize;
        strings.push(
            String::from_utf8(r.take(len)?)
                .map_err(|_| Error::Internal("index string is not UTF-8".into()))?,
        );
    }
    let sets_count = r.u32()? as usize;
    let mut attr_sets = Vec::new();
    for _ in 0..sets_count {
        let len = r.u32()? as usize;
        let bytes = r.take(len * 8)?;
        let set: Box<[(u32, u32)]> = bytes
            .as_chunks::<4>()
            .0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[k, v]| (u32::from_le_bytes(*k), u32::from_le_bytes(*v)))
            .collect();
        if set
            .iter()
            .any(|(k, v)| *k as usize >= count || *v as usize >= count)
        {
            return Err(bad("attribute string id"));
        }
        attr_sets.push(set);
    }
    let rows = usize::try_from(r.u64()?).map_err(|_| bad("row count"))?;
    let needed = COLUMN_SIZES
        .iter()
        .try_fold(0u64, |acc, size| {
            acc.checked_add((rows as u64).checked_mul(*size as u64)?)
        })
        .ok_or_else(|| bad("row count"))?;
    if needed > r.len.saturating_sub(r.pos) {
        return Err(Error::Internal("index file truncated".into()));
    }
    r.skip_pad()?;

    let strings_len = count as u32;
    let domains = meta.domains.len();
    let mut offsets = [0usize; 14];
    let mut buf = vec![0u8; 1 << 20];
    let mut previous_start: Option<u64> = None;
    for (i, size) in COLUMN_SIZES.iter().enumerate() {
        offsets[i] = r.pos as usize;
        let mut remaining = rows * size;
        while remaining > 0 {
            let n = remaining.min(buf.len());
            let chunk = &mut buf[..n];
            r.fill(chunk)?;
            remaining -= n;
            let invalid = match i {
                0 => chunk
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .any(|c| {
                        let v = u64::from_le_bytes(*c);
                        let out_of_order = previous_start.is_some_and(|p| p >= v);
                        previous_start = Some(v);
                        out_of_order
                    })
                    .then_some("event order"),
                6 => chunk
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .any(|c| {
                        let v = u16::from_le_bytes(*c);
                        v != NONE_U16 && usize::from(v) >= domains
                    })
                    .then_some("time domain id"),
                9 => chunk
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|c| {
                        let v = u32::from_le_bytes(*c);
                        v != NONE_U32 && v >= strings_len
                    })
                    .then_some("component id"),
                12 => chunk
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|c| u32::from_le_bytes(*c) as usize >= sets_count)
                    .then_some("attribute set id"),
                _ => None,
            };
            if let Some(what) = invalid {
                return Err(bad(what));
            }
        }
        r.skip_pad()?;
    }
    Ok(Verified {
        meta,
        strings,
        attr_sets,
        rows,
        offsets,
    })
}

/// Column offsets of a file whose columns start at `start` (already 8-aligned).
fn column_offsets(start: u64, rows: usize) -> [usize; 14] {
    let mut offsets = [0usize; 14];
    let mut pos = start;
    for (i, size) in COLUMN_SIZES.iter().enumerate() {
        offsets[i] = pos as usize;
        pos += (rows * size) as u64;
        pos += padding(pos) as u64;
    }
    offsets
}

/// Directory of persisted indexes, with its quota and retention (ADR-0023).
#[derive(Debug, Clone)]
pub struct IndexCache {
    dir: PathBuf,
    max_bytes: u64,
    retention: Option<Duration>,
}

/// Size of the index cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheUsage {
    pub files: usize,
    pub bytes: u64,
    pub max_bytes: u64,
    pub retention_days: Option<u64>,
}

/// What a quota, retention or purge pass removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Eviction {
    pub removed: usize,
    pub freed_bytes: u64,
    /// Files that should have gone but could not be removed (mapped by another process on
    /// Windows); they are retried on the next pass.
    pub kept_in_use: usize,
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
    /// A cache with the quota and retention of the installed configuration (`[index]`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let c = &crate::config::current().index;
        Self {
            dir: dir.into(),
            max_bytes: c.max_cache_bytes,
            retention: (c.retention_days > 0)
                .then(|| Duration::from_secs(c.retention_days * 86_400)),
        }
    }

    /// Other limits than the configured ones.
    pub fn with_limits(mut self, max_bytes: u64, retention: Option<Duration>) -> Self {
        self.max_bytes = max_bytes;
        self.retention = retention;
        self
    }

    /// Index files with their size and last use (modification time, refreshed on each hit),
    /// least recently used first.
    fn index_files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<(PathBuf, u64, SystemTime)> = entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "lsi"))
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((e.path(), m.len(), m.modified().ok()?))
            })
            .collect();
        files.sort_by(|a, b| a.2.cmp(&b.2).then(a.0.cmp(&b.0)));
        files
    }

    pub fn usage(&self) -> CacheUsage {
        let files = self.index_files();
        CacheUsage {
            files: files.len(),
            bytes: files.iter().map(|f| f.1).sum(),
            max_bytes: self.max_bytes,
            retention_days: self.retention.map(|r| r.as_secs() / 86_400),
        }
    }

    /// Removes the index files unused for longer than the retention, then the least recently
    /// used ones until the cache fits under its quota. `keep` (the index just written) is never
    /// removed, even when it alone exceeds the quota.
    pub fn enforce(&self, keep: Option<&Path>) -> Eviction {
        let now = SystemTime::now();
        let mut files = self.index_files();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let mut out = Eviction::default();
        files.retain(|f| keep != Some(f.0.as_path()));
        for (path, len, used) in files {
            let expired = self
                .retention
                .is_some_and(|r| now.duration_since(used).unwrap_or_default() > r);
            if !expired && total <= self.max_bytes {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                out.removed += 1;
                out.freed_bytes += len;
                total -= len;
            } else {
                out.kept_in_use += 1;
            }
        }
        out
    }

    /// Removes the index files not used for at least `older_than` (every file with zero).
    pub fn purge(&self, older_than: Duration) -> Eviction {
        let now = SystemTime::now();
        let mut out = Eviction::default();
        for (path, len, used) in self.index_files() {
            if now.duration_since(used).unwrap_or_default() < older_than {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                out.removed += 1;
                out.freed_bytes += len;
            } else {
                out.kept_in_use += 1;
            }
        }
        out
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!("{}.lsi", key.to_hex()))
    }

    fn tmp_path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!(
            "{}.{}.{}.tmp",
            key.to_hex(),
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    /// Removes temporary files left by interrupted builds (older than [`STALE_TMP_AGE`]) and
    /// index files of an older layout (their key can never be looked up again). Files still
    /// in use are younger, or cannot be removed (Windows): both are kept.
    pub fn sweep_stale(&self) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let remove = match path.extension().and_then(|e| e.to_str()) {
                Some("tmp") => entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > STALE_TMP_AGE),
                Some("lsi") => {
                    let mut magic = [0u8; 8];
                    File::open(&path)
                        .and_then(|mut f| f.read_exact(&mut magic))
                        .is_ok_and(|()| magic[..4] == MAGIC[..4] && magic != *MAGIC)
                }
                _ => false,
            };
            if remove && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Loads the index for `key`, mapped read-only. A corrupt or mismatching file is removed
    /// and reported.
    pub fn load(
        &self,
        key: &CacheKey,
        snapshot: &SnapshotId,
    ) -> (CacheLookup, Option<(IndexMeta, EventIndex)>) {
        let path = self.path(key);
        let Ok(file) = File::open(&path) else {
            return (CacheLookup::Miss, None);
        };
        match load_file(&file, key, snapshot) {
            Ok(loaded) => {
                // Last use, for the least-recently-used quota. Best effort.
                let _ = File::options()
                    .write(true)
                    .open(&path)
                    .and_then(|f| f.set_modified(SystemTime::now()));
                (CacheLookup::Hit, Some(loaded))
            }
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&path);
                (CacheLookup::Rejected(e.to_string()), None)
            }
        }
    }

    /// Stores an in-memory index atomically (temporary file + rename).
    pub fn store(&self, key: &CacheKey, meta: &IndexMeta, index: &EventIndex) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
        let path = self.path(key);
        let tmp = self.tmp_path(key);
        let result = write_file(&tmp, |w| {
            write_head(w, key, meta, &index.strings, &index.attr_sets, index.len())?;
            for i in 0..COLUMN_SIZES.len() {
                index.columns.write_column(i, &mut |bytes| w.put(bytes))?;
                w.pad()?;
            }
            Ok(())
        });
        if let Err(e) = result.and_then(|file| {
            drop(file);
            fs::rename(&tmp, &path)
        }) {
            let _ = fs::remove_file(&tmp);
            return Err(Error::io(&path, e));
        }
        self.enforce(Some(&path));
        Ok(path)
    }

    /// Assembles the spilled columns of a build into an index file, stores it atomically and
    /// returns the index mapped from it. When the final name cannot be replaced (another
    /// process maps it on Windows), the new file is used under its temporary name and left
    /// for [`IndexCache::sweep_stale`]. The second element reports that failure.
    pub fn store_spilled(
        &self,
        key: &CacheKey,
        meta: &IndexMeta,
        spilled: SpilledIndex,
    ) -> Result<(EventIndex, Option<String>)> {
        let path = self.path(key);
        let tmp = self.tmp_path(key);
        let rows = spilled.rows;
        let mut columns_start = 0;
        let written = write_file(&tmp, |w| {
            write_head(w, key, meta, &spilled.strings, &spilled.attr_sets, rows)?;
            columns_start = w.pos;
            let mut buf = vec![0u8; 1 << 20];
            for (i, spill_path) in spilled.spill.paths.iter().enumerate() {
                let mut source = File::open(spill_path)?;
                let expected = (rows * COLUMN_SIZES[i]) as u64;
                if source.metadata()?.len() != expected {
                    return Err(std::io::Error::other("spilled column has the wrong size"));
                }
                loop {
                    let n = source.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    w.put(&buf[..n])?;
                }
                w.pad()?;
            }
            Ok(())
        });
        let file = match written {
            Ok(file) => file,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(Error::io(&tmp, e));
            }
        };
        drop(spilled.spill);
        let store_error = fs::rename(&tmp, &path)
            .err()
            .map(|e| format!("index kept under a temporary name: {e}"));
        if store_error.is_none() {
            self.enforce(Some(&path));
        }
        let map = Mmap::map(&file).map_err(|e| Error::io(&path, e))?;
        drop(file);
        #[cfg(unix)]
        if store_error.is_some() {
            // The mapping keeps the unlinked inode alive.
            let _ = fs::remove_file(&tmp);
        }
        let index = EventIndex {
            snapshot: spilled.snapshot,
            columns: Columns::mapped(&Arc::new(map), &column_offsets(columns_start, rows), rows),
            strings: spilled.strings,
            domains: spilled.domains,
            attr_sets: spilled.attr_sets,
            format: None,
        };
        Ok((index, store_error))
    }
}

/// Writes a file through a hashing writer, appends the digest, syncs it, and returns the
/// handle, open for reading and writing.
fn write_file(
    tmp: &Path,
    body: impl FnOnce(&mut HashingWriter<BufWriter<&File>>) -> std::io::Result<()>,
) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(tmp)?;
    {
        let mut w = HashingWriter {
            inner: BufWriter::with_capacity(1 << 20, &file),
            hasher: blake3::Hasher::new(),
            pos: 0,
        };
        body(&mut w)?;
        let digest = *w.hasher.finalize().as_bytes();
        w.inner.write_all(&digest)?;
        w.inner.flush()?;
    }
    file.sync_all()?;
    Ok(file)
}

fn load_file(
    file: &File,
    key: &CacheKey,
    snapshot: &SnapshotId,
) -> Result<(IndexMeta, EventIndex)> {
    let len = file.metadata().map_err(corrupt)?.len();
    let mut reader = HashingReader {
        inner: BufReader::with_capacity(1 << 20, file),
        hasher: blake3::Hasher::new(),
        pos: 0,
        len,
    };
    let verified = verify(&mut reader, key)?;
    let digest = *reader.hasher.finalize().as_bytes();
    let mut trailer = [0u8; 32];
    reader.inner.read_exact(&mut trailer).map_err(corrupt)?;
    let mut extra = [0u8; 1];
    if trailer != digest || reader.inner.read(&mut extra).map_err(corrupt)? != 0 {
        return Err(Error::Internal("index digest mismatch".into()));
    }
    if verified.meta.snapshot != *snapshot {
        return Err(Error::Internal("index built for another snapshot".into()));
    }
    let map = Mmap::map(file).map_err(corrupt)?;
    if map.len() as u64 != len {
        return Err(Error::Internal("index file changed while loading".into()));
    }
    let index = EventIndex {
        snapshot: verified.meta.snapshot,
        columns: Columns::mapped(&Arc::new(map), &verified.offsets, verified.rows),
        strings: Interner::from_strings(verified.strings)?,
        domains: verified.meta.domains.clone(),
        attr_sets: verified.attr_sets,
        format: None,
    };
    Ok((verified.meta, index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::EventSink;
    use crate::store::index::{Built, IndexBuilder};
    use logscope_model::{
        AttrValue, EventTime, LineRange, ParseQuality, ParsedEvent, RawSpan, Severity,
    };

    fn feed(builder: &mut IndexBuilder, events: usize) {
        let attrs = [("k", AttrValue::Int(3))];
        for i in 0..events {
            let mut e = ParsedEvent::text(
                RawSpan {
                    byte_start: i as u64 * 10,
                    byte_len: 9,
                    segment: 0,
                },
                LineRange::single(i as u64 + 1),
                b"message",
                ParseQuality::Full,
            );
            e.component = Some(["A", "B", "C"][i % 3]);
            e.severity = (i % 4 == 0).then_some(Severity::Error);
            e.process_id = Some(i as u32);
            e.time = EventTime::Absolute {
                unix_nanos: i as i64 * 1_000,
            };
            if i % 5 == 0 {
                e.attributes = &attrs;
            }
            builder.accept(&e).unwrap();
        }
    }

    fn meta(snapshot: SnapshotId, domains: &[TimeDomain]) -> IndexMeta {
        IndexMeta {
            index_schema: INDEX_SCHEMA_VERSION,
            logscope_version: "test".into(),
            snapshot,
            snapshot_len: 1_000,
            backend_id: "text".into(),
            backend_version: "1".into(),
            parser_config: Default::default(),
            ingest_report: serde_json::Value::Null,
            domains: domains.to_vec(),
        }
    }

    #[test]
    fn spilled_index_round_trips_through_a_mapped_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = IndexCache::new(dir.path());
        let snapshot = SnapshotId::from_digest([3; 32]);
        let key = CacheKey([9; 32]);

        let mut memory = IndexBuilder::new(snapshot);
        feed(&mut memory, 50);
        let memory = memory.finish_in_memory().unwrap();

        // 7 rows per flush: 7 full batches and a partial one.
        let mut spilling = IndexBuilder::spilling(snapshot, dir.path())
            .unwrap()
            .with_spill_rows(7);
        feed(&mut spilling, 50);
        let meta = meta(snapshot, spilling.domains());
        let Built::Spilled(spilled) = spilling.finish().unwrap() else {
            panic!("spilling builder");
        };
        let (mapped, error) = cache.store_spilled(&key, &meta, spilled).unwrap();
        assert!(error.is_none(), "{error:?}");
        assert_eq!(mapped, memory);
        assert!(mapped.heap_bytes() < memory.heap_bytes());
        assert!(mapped.mapped_bytes() >= 50 * 48);
        let files: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(files.len(), 1, "only the index file remains");

        let (lookup, loaded) = cache.load(&key, &snapshot);
        assert_eq!(lookup, CacheLookup::Hit);
        assert_eq!(loaded.unwrap().1, memory);
        drop(mapped);

        // The in-memory store writes the same file.
        let other = CacheKey([8; 32]);
        cache.store(&other, &meta, &memory).unwrap();
        let a = fs::read(cache.path(&other)).unwrap();
        let b = fs::read(cache.path(&key)).unwrap();
        assert_eq!(a.len(), b.len());
        assert_eq!(
            a[40..a.len() - 32],
            b[40..b.len() - 32],
            "same layout after the key"
        );
    }

    #[test]
    fn an_interrupted_build_leaves_no_spill_file() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = SnapshotId::from_digest([2; 32]);
        let mut spilling = IndexBuilder::spilling(snapshot, dir.path())
            .unwrap()
            .with_spill_rows(4);
        feed(&mut spilling, 30);
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            COLUMN_SIZES.len(),
            "one file per column"
        );
        // A cancelled or failed ingestion drops the builder without finishing it.
        drop(spilling);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn truncated_wrong_ids_and_stale_files_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        let cache = IndexCache::new(dir.path());
        let snapshot = SnapshotId::from_digest([4; 32]);
        let key = CacheKey([5; 32]);
        let mut builder = IndexBuilder::new(snapshot);
        feed(&mut builder, 20);
        let meta = meta(snapshot, builder.domains());
        let index = builder.finish_in_memory().unwrap();
        let path = cache.store(&key, &meta, &index).unwrap();
        let bytes = fs::read(&path).unwrap();

        fs::write(&path, &bytes[..bytes.len() - 40]).unwrap();
        let (lookup, loaded) = cache.load(&key, &snapshot);
        assert!(matches!(lookup, CacheLookup::Rejected(_)), "{lookup:?}");
        assert!(loaded.is_none() && !path.exists(), "a bad file is removed");

        // Another snapshot's index under this key is refused.
        cache.store(&key, &meta, &index).unwrap();
        let (lookup, _) = cache.load(&key, &SnapshotId::from_digest([6; 32]));
        assert!(matches!(lookup, CacheLookup::Rejected(r) if r.contains("another snapshot")));

        // A leftover temporary file is swept once old, never while recent.
        let stale = dir.path().join("spill.1.2.0.tmp");
        fs::write(&stale, b"x").unwrap();
        assert_eq!(cache.sweep_stale(), 0);
        let old = SystemTime::now() - STALE_TMP_AGE - Duration::from_secs(60);
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(cache.sweep_stale(), 1);
        assert!(!stale.exists());

        // An index of the previous layout is removed; the current one is kept.
        cache.store(&key, &meta, &index).unwrap();
        let v1 = dir.path().join(format!("{}.lsi", "ab".repeat(32)));
        fs::write(&v1, b"LSIX\0\0\0\x01rest").unwrap();
        fs::write(dir.path().join("notes.lsi"), b"other").unwrap();
        assert_eq!(cache.sweep_stale(), 1);
        assert!(!v1.exists() && path.exists());
    }

    /// A damaged byte range of an index file: overwritten, cut, or followed by extra bytes.
    #[derive(Debug, Clone)]
    enum Damage {
        Overwrite(usize, Vec<u8>),
        Truncate(usize),
        Append(Vec<u8>),
    }

    fn damage() -> impl proptest::strategy::Strategy<Value = Damage> {
        use proptest::prelude::*;
        prop_oneof![
            (
                any::<usize>(),
                proptest::collection::vec(any::<u8>(), 1..16)
            )
                .prop_map(|(at, bytes)| Damage::Overwrite(at, bytes)),
            any::<usize>().prop_map(Damage::Truncate),
            proptest::collection::vec(any::<u8>(), 1..64).prop_map(Damage::Append),
        ]
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(300))]

        /// Whatever the damage, a load never panics. With the digest left as it is, a damaged
        /// file is always refused and removed. With a digest recomputed over the damaged
        /// bytes, only the structural checks stand between the file and the mapped columns:
        /// an accepted index must then be readable in full without an out-of-bounds access.
        #[test]
        fn a_damaged_index_file_is_refused_or_safe(damage in damage(), rehash in proptest::bool::ANY) {
            let dir = tempfile::tempdir().unwrap();
            let cache = IndexCache::new(dir.path());
            let snapshot = SnapshotId::from_digest([4; 32]);
            let key = CacheKey([5; 32]);
            let mut builder = IndexBuilder::new(snapshot);
            feed(&mut builder, 20);
            let meta = meta(snapshot, builder.domains());
            let index = builder.finish_in_memory().unwrap();
            let path = cache.store(&key, &meta, &index).unwrap();
            let original = fs::read(&path).unwrap();
            let mut bytes = original.clone();
            match &damage {
                Damage::Overwrite(at, new) => {
                    let at = at % bytes.len();
                    let end = (at + new.len()).min(bytes.len());
                    bytes[at..end].copy_from_slice(&new[..end - at]);
                }
                Damage::Truncate(at) => bytes.truncate(at % bytes.len()),
                Damage::Append(more) => bytes.extend_from_slice(more),
            }
            if rehash && bytes.len() >= 32 {
                let body = bytes.len() - 32;
                let digest = *blake3::hash(&bytes[..body]).as_bytes();
                bytes[body..].copy_from_slice(&digest);
            }
            fs::write(&path, &bytes).unwrap();
            let (lookup, loaded) = cache.load(&key, &snapshot);
            match loaded {
                Some((_, loaded)) => {
                    proptest::prop_assert_eq!(&lookup, &CacheLookup::Hit);
                    proptest::prop_assert!(rehash || bytes == original, "{:?}", damage);
                    for e in loaded.events() {
                        let _ = (e.id(), e.byte_len(), e.line_start(), e.message_offset());
                        let _ = (e.severity(), e.quality(), e.component(), e.pid(), e.tid());
                        let _ = e.time();
                        let _ = e.attributes().count();
                    }
                }
                None => {
                    proptest::prop_assert!(matches!(lookup, CacheLookup::Rejected(_)), "{:?}", lookup);
                    proptest::prop_assert!(!path.exists(), "a refused file is removed");
                }
            }
        }
    }
}

#[cfg(test)]
mod quota_tests {
    use super::*;
    use crate::formats::EventSink;
    use crate::store::index::IndexBuilder;
    use logscope_model::{LineRange, ParseQuality, ParsedEvent, RawSpan};

    fn small_index(snapshot: SnapshotId) -> (IndexMeta, EventIndex) {
        let mut b = IndexBuilder::new(snapshot);
        for i in 0..20u64 {
            let e = ParsedEvent::text(
                RawSpan {
                    byte_start: i * 10,
                    byte_len: 9,
                    segment: 0,
                },
                LineRange::single(i + 1),
                b"message",
                ParseQuality::Full,
            );
            b.accept(&e).unwrap();
        }
        let meta = IndexMeta {
            index_schema: INDEX_SCHEMA_VERSION,
            logscope_version: "test".into(),
            snapshot,
            snapshot_len: 200,
            backend_id: "text".into(),
            backend_version: "1".into(),
            parser_config: Default::default(),
            ingest_report: serde_json::Value::Null,
            domains: Vec::new(),
        };
        (meta, b.finish_in_memory().unwrap())
    }

    fn age(path: &Path, days: u64) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(days * 86_400))
            .unwrap();
    }

    #[test]
    fn quota_retention_and_purge() {
        let dir = tempfile::tempdir().unwrap();
        let unlimited = IndexCache::new(dir.path()).with_limits(u64::MAX, None);
        let mut paths = Vec::new();
        for n in 0..3u8 {
            let snapshot = SnapshotId::from_digest([n; 32]);
            let (meta, index) = small_index(snapshot);
            paths.push((
                unlimited.store(&CacheKey([n; 32]), &meta, &index).unwrap(),
                snapshot,
            ));
        }
        let size = fs::metadata(&paths[0].0).unwrap().len();
        // Used 3, 2 and 1 days ago; a hit refreshes the oldest one.
        for (i, (path, _)) in paths.iter().enumerate() {
            age(path, 3 - i as u64);
        }
        let (lookup, _) = unlimited.load(&CacheKey([0; 32]), &paths[0].1);
        assert_eq!(lookup, CacheLookup::Hit);
        assert_eq!(unlimited.usage().files, 3);

        // Room for two files: the least recently used (now index 1) goes.
        let quota = IndexCache::new(dir.path()).with_limits(2 * size, None);
        let evicted = quota.enforce(None);
        assert_eq!(evicted.removed, 1);
        assert!(!paths[1].0.exists() && paths[0].0.exists() && paths[2].0.exists());

        // Retention: unused for more than 1 day.
        let retention =
            IndexCache::new(dir.path()).with_limits(u64::MAX, Some(Duration::from_secs(86_400)));
        let evicted = retention.enforce(None);
        assert_eq!(evicted.removed, 1, "{evicted:?}");
        assert!(!paths[2].0.exists() && paths[0].0.exists());

        // The file just written is kept even beyond the quota.
        let tiny = IndexCache::new(dir.path()).with_limits(1, None);
        assert_eq!(tiny.enforce(Some(&paths[0].0)).removed, 0);
        assert_eq!(
            tiny.purge(Duration::from_secs(3_600)).removed,
            0,
            "used just now"
        );
        let all = tiny.purge(Duration::ZERO);
        assert_eq!((all.removed, all.freed_bytes), (1, size));
        assert_eq!(tiny.usage().bytes, 0);
    }
}
