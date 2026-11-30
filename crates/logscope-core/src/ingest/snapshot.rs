//! Snapshots immuables d'un contenu (ADR-0002, spec sections 4.2 et 6.1).
//!
//! Un snapshot identifie un contenu par son empreinte BLAKE3. Pour un fichier externe, une clé
//! rapide (taille, date de modification, identité de fichier) détecte les modifications entre
//! deux lectures ; elle n'est pas une preuve d'identité. Une modification qui conserverait
//! taille, date et identité ne serait pas détectée sans recalcul de l'empreinte
//! ([`Snapshot::verify_content`]).

use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use logscope_model::{CancelToken, Error, Result, SnapshotId};
use serde::{Deserialize, Serialize};

const HASH_BUFFER: usize = 1 << 20;

/// Clé rapide de détection de modification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickKey {
    pub len: u64,
    /// Date de modification en nanosecondes Unix, si la plateforme la fournit.
    pub modified_nanos: Option<i128>,
    /// Identité de fichier (périphérique, inode) sous Unix.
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
    // Windows : l'index de fichier n'est pas exposé par la bibliothèque standard stable ;
    // traité en M6.2 (ADR-0007).
    None
}

/// Contenu figé et vérifiable.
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

/// Empreinte BLAKE3 d'un flux, avec annulation coopérative par bloc de 1 MiB.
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
    /// Crée le snapshot d'un fichier régulier. Échoue avec `SOURCE_CHANGED` si le fichier
    /// change pendant le calcul de l'empreinte.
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

    /// Vérifie que la clé rapide n'a pas changé.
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

    /// Recalcule l'empreinte complète et la compare (vérification forte, coûteuse).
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

    /// Ouvre le contenu en lecture après vérification de la clé rapide.
    pub fn open(&self) -> Result<File> {
        self.verify_unchanged()?;
        File::open(&self.path).map_err(io_err(&self.path))
    }

    /// Lit exactement `len` octets à partir de `start`. Vérifie la clé rapide avant et après.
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
        // Valeur de référence BLAKE3 : toute dérive casserait la stabilité des IDs publics.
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
