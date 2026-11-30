//! Sources finies (spec sections 2, 4.2.1 et 6.1).
//!
//! Toute source se matérialise en [`Snapshot`] immuable avant parsing. Ouvrir une source de
//! processus relit une capture déjà terminée : elle ne relance jamais le processus.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use logscope_model::process::StreamKind;
use logscope_model::source::{SourceCapabilities, SourceDescriptor, SourceKind};
use logscope_model::{CancelToken, CaptureId, Error, Result, SnapshotId};

use super::snapshot::Snapshot;

/// Source finie matérialisable en snapshot.
pub trait LogSource {
    fn descriptor(&self) -> SourceDescriptor;
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::FINITE_SNAPSHOT
    }
    /// Produit le snapshot immuable de la source.
    fn snapshot(&mut self, cancel: &CancelToken) -> Result<Snapshot>;
}

/// Fichier régulier. `display_name` doit être fourni redacted par l'appelant.
#[derive(Debug, Clone)]
pub struct FileSource {
    pub path: PathBuf,
    pub display_name: String,
}

impl LogSource for FileSource {
    fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            kind: SourceKind::File,
            display_name: self.display_name.clone(),
        }
    }

    fn snapshot(&mut self, cancel: &CancelToken) -> Result<Snapshot> {
        Snapshot::from_file(&self.path, cancel)
    }
}

/// Flux fini (stdin) copié dans un spool privé borné, puis figé. Les offsets se rapportent
/// au contenu copié.
pub struct StdinSource<R> {
    reader: Option<R>,
    spool_dir: PathBuf,
    max_bytes: u64,
}

impl<R: Read> StdinSource<R> {
    pub fn new(reader: R, spool_dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            reader: Some(reader),
            spool_dir: spool_dir.into(),
            max_bytes,
        }
    }
}

/// Crée un fichier de spool exclusif. Sous Unix, permissions 0600.
fn create_spool_file(dir: &Path) -> Result<(PathBuf, File)> {
    fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    for attempt in 0..16u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(
            "stdin-{}-{nanos:09}-{attempt}.spool",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::io(&path, e)),
        }
    }
    Err(Error::Internal(
        "could not create a unique spool file".into(),
    ))
}

impl<R: Read> LogSource for StdinSource<R> {
    fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            kind: SourceKind::Stdin,
            display_name: "<stdin>".into(),
        }
    }

    fn snapshot(&mut self, cancel: &CancelToken) -> Result<Snapshot> {
        let mut reader = self
            .reader
            .take()
            .ok_or_else(|| Error::Conflict("stdin source can only be materialized once".into()))?;
        let (path, mut file) = create_spool_file(&self.spool_dir)?;
        let result = (|| {
            let mut buffer = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                cancel.check()?;
                let n = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(Error::io("<stdin>", e)),
                };
                total += n as u64;
                if total > self.max_bytes {
                    return Err(Error::ResourceLimit(format!(
                        "stdin exceeds the spool limit of {} bytes",
                        self.max_bytes
                    )));
                }
                file.write_all(&buffer[..n])
                    .map_err(|e| Error::io(&path, e))?;
            }
            file.sync_all().map_err(|e| Error::io(&path, e))?;
            drop(file);
            Snapshot::from_file(&path, cancel)
        })();
        if result.is_err() {
            // Une capture incomplète n'est jamais présentée comme un snapshot valide.
            let _ = fs::remove_file(&path);
        }
        result
    }
}

/// Flux stdout/stderr d'une capture terminée. Le contenu doit correspondre à l'empreinte
/// enregistrée dans le manifeste, sinon `SOURCE_CHANGED`.
#[derive(Debug, Clone)]
pub struct ProcessStreamSource {
    pub capture: CaptureId,
    pub stream: StreamKind,
    pub spool_path: PathBuf,
    pub expected: SnapshotId,
}

impl LogSource for ProcessStreamSource {
    fn descriptor(&self) -> SourceDescriptor {
        let stream = match self.stream {
            StreamKind::Stdout => "stdout",
            StreamKind::Stderr => "stderr",
        };
        SourceDescriptor {
            kind: SourceKind::ProcessStream {
                capture: self.capture.clone(),
                stream: self.stream,
            },
            display_name: format!("{}:{stream}", self.capture),
        }
    }

    fn snapshot(&mut self, cancel: &CancelToken) -> Result<Snapshot> {
        let snapshot = Snapshot::from_file(&self.spool_path, cancel)?;
        if snapshot.id != self.expected {
            return Err(Error::SourceChanged(format!(
                "capture {} stream does not match its manifest",
                self.capture
            )));
        }
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdin_is_spooled_and_fingerprinted() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = StdinSource::new(&b"hello\nworld\n"[..], dir.path(), 1024);
        let snap = source.snapshot(&CancelToken::new()).unwrap();
        assert_eq!(snap.len, 12);
        assert_eq!(snap.read_range(6, 5).unwrap(), b"world");
        assert!(source.snapshot(&CancelToken::new()).is_err(), "single use");
    }

    #[test]
    fn stdin_over_limit_is_rejected_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![b'x'; 2048];
        let mut source = StdinSource::new(&data[..], dir.path(), 1024);
        let err = source.snapshot(&CancelToken::new()).unwrap_err();
        assert_eq!(err.code(), "RESOURCE_LIMIT");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn process_stream_must_match_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cap.stdout");
        fs::write(&path, b"out\n").unwrap();
        let good = Snapshot::from_file(&path, &CancelToken::new()).unwrap().id;
        let capture = CaptureId::from_random([1; 8]);
        let mut ok = ProcessStreamSource {
            capture: capture.clone(),
            stream: StreamKind::Stdout,
            spool_path: path.clone(),
            expected: good,
        };
        assert!(ok.snapshot(&CancelToken::new()).is_ok());
        assert!(ok.descriptor().display_name.ends_with(":stdout"));
        let mut bad = ProcessStreamSource {
            expected: SnapshotId::from_digest([0; 32]),
            ..ok
        };
        assert_eq!(
            bad.snapshot(&CancelToken::new()).unwrap_err().code(),
            "SOURCE_CHANGED"
        );
    }
}
