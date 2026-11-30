//! Immutable content snapshots (ADR-0002, spec sections 4.2 and 6.1).
//!
//! A snapshot identifies content by its BLAKE3 digest. For an external file, a quick key
//! (size, modification time, file identity) detects changes between two reads; it is not a
//! proof of identity. A change that kept the size, time and identity would go unnoticed
//! without recomputing the digest
//! ([`Snapshot::verify_content`]).

use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use logscope_model::{CancelToken, Error, Result, SnapshotId};
use serde::{Deserialize, Serialize};

const HASH_BUFFER: usize = 1 << 20;

/// Quick change-detection key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickKey {
    pub len: u64,
    /// Modification time in Unix nanoseconds, when the platform provides it.
    pub modified_nanos: Option<i128>,
    /// File identity (device, inode) on Unix.
    pub file_identity: Option<(u64, u64)>,
}

impl QuickKey {
    pub fn from_metadata(meta: &Metadata) -> Self {
        let modified_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128);
        Self {
            len: meta.len(),
            modified_nanos,
            file_identity: file_identity(meta),
        }
    }
}

#[cfg(unix)]
fn file_identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_meta: &Metadata) -> Option<(u64, u64)> {
    // Windows: the file index is not exposed by the stable standard library; handled in
    // M6.2 (ADR-0007).
    None
}

/// Frozen, verifiable content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub path: PathBuf,
    pub len: u64,
    pub quick_key: QuickKey,
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |e| Error::io(path, e)
}

fn regular_file_metadata(path: &Path) -> Result<Metadata> {
    let meta = std::fs::metadata(path).map_err(io_err(path))?;
    if !meta.is_file() {
        return Err(Error::UnsupportedFormat(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(meta)
}

/// BLAKE3 digest of a stream, with cooperative cancellation every 1 MiB block.
pub fn hash_reader(
    mut reader: impl Read,
    cancel: &CancelToken,
    path: &Path,
) -> Result<(SnapshotId, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; HASH_BUFFER];
    let mut total = 0u64;
    loop {
        cancel.check()?;
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io(path, e)),
        };
        hasher.update(&buffer[..n]);
        total += n as u64;
    }
    Ok((
        SnapshotId::from_digest(*hasher.finalize().as_bytes()),
        total,
    ))
}

impl Snapshot {
    /// Snapshots a regular file. Fails with `SOURCE_CHANGED` if the file changes while the
    /// digest is computed.
    pub fn from_file(path: impl AsRef<Path>, cancel: &CancelToken) -> Result<Self> {
        let path = path.as_ref();
        let before = QuickKey::from_metadata(&regular_file_metadata(path)?);
        let file = File::open(path).map_err(io_err(path))?;
        let (id, hashed) = hash_reader(file, cancel, path)?;
        let after = QuickKey::from_metadata(&regular_file_metadata(path)?);
        if before != after || hashed != after.len {
            return Err(Error::SourceChanged(format!(
                "{} changed while being fingerprinted",
                path.display()
            )));
        }
        Ok(Self {
            id,
            path: path.to_path_buf(),
            len: hashed,
            quick_key: after,
        })
    }

    /// Checks that the quick key has not changed.
    pub fn verify_unchanged(&self) -> Result<()> {
        let now = QuickKey::from_metadata(&regular_file_metadata(&self.path)?);
        if now != self.quick_key {
            return Err(Error::SourceChanged(format!(
                "{} was modified since snapshot {}",
                self.path.display(),
                self.id
            )));
        }
        Ok(())
    }

    /// Recomputes the full digest and compares it (strong, expensive check).
    pub fn verify_content(&self, cancel: &CancelToken) -> Result<()> {
        self.verify_unchanged()?;
        let file = File::open(&self.path).map_err(io_err(&self.path))?;
        let (id, len) = hash_reader(file, cancel, &self.path)?;
        if id != self.id || len != self.len {
            return Err(Error::SourceChanged(format!(
                "content of {} no longer matches snapshot {}",
                self.path.display(),
                self.id
            )));
        }
        Ok(())
    }

    /// Opens the content for reading after checking the quick key.
    pub fn open(&self) -> Result<File> {
        self.verify_unchanged()?;
        File::open(&self.path).map_err(io_err(&self.path))
    }

    /// Reads exactly `len` bytes from `start`. Checks the quick key before and after.
    pub fn read_range(&self, start: u64, len: u64) -> Result<Vec<u8>> {
        let end = start
            .checked_add(len)
            .filter(|end| *end <= self.len)
            .ok_or_else(|| {
                Error::EventNotFound(format!(
                    "range {start}+{len} is outside snapshot {} ({} bytes)",
                    self.id, self.len
                ))
            })?;
        let mut file = self.open()?;
        file.seek(SeekFrom::Start(start))
            .map_err(io_err(&self.path))?;
        let mut out = vec![0u8; (end - start) as usize];
        file.read_exact(&mut out).map_err(io_err(&self.path))?;
        self.verify_unchanged()?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file(content: &[u8]) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        f
    }

    #[test]
    fn identical_content_has_identical_id() {
        let a = temp_file(b"line 1\nline 2\n");
        let b = temp_file(b"line 1\nline 2\n");
        let c = temp_file(b"line 1\nline 3\n");
        let cancel = CancelToken::new();
        let sa = Snapshot::from_file(a.path(), &cancel).unwrap();
        let sb = Snapshot::from_file(b.path(), &cancel).unwrap();
        let sc = Snapshot::from_file(c.path(), &cancel).unwrap();
        assert_eq!(sa.id, sb.id);
        assert_ne!(sa.id, sc.id);
        assert_eq!(sa.len, 14);
        // BLAKE3 reference value: any drift would break the stability of public ids.
        assert_eq!(
            sa.id.to_hex(),
            blake3::hash(b"line 1\nline 2\n").to_hex().as_str()
        );
    }

    #[test]
    fn read_range_is_exact_and_bounded() {
        let f = temp_file(b"abcdefghij");
        let snap = Snapshot::from_file(f.path(), &CancelToken::new()).unwrap();
        assert_eq!(snap.read_range(2, 3).unwrap(), b"cde");
        assert_eq!(snap.read_range(10, 0).unwrap(), b"");
        assert!(matches!(
            snap.read_range(8, 3),
            Err(Error::EventNotFound(_))
        ));
        assert!(matches!(
            snap.read_range(u64::MAX, 2),
            Err(Error::EventNotFound(_))
        ));
    }

    #[test]
    fn detects_modification() {
        let mut f = temp_file(b"original");
        let snap = Snapshot::from_file(f.path(), &CancelToken::new()).unwrap();
        f.write_all(b" + appended").unwrap();
        f.flush().unwrap();
        assert!(matches!(
            snap.read_range(0, 2),
            Err(Error::SourceChanged(_))
        ));
        assert!(matches!(
            snap.verify_unchanged(),
            Err(Error::SourceChanged(_))
        ));
    }

    #[test]
    fn rejects_directories_and_honours_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Snapshot::from_file(dir.path(), &CancelToken::new()).is_err());
        let f = temp_file(b"data");
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(matches!(
            Snapshot::from_file(f.path(), &cancel),
            Err(Error::Cancelled)
        ));
    }
}
