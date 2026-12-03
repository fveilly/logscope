//! Server state: allowed roots, registry connection and in-memory sessions.
//!
//! An investigation lives in the registry (spec section 9.3); a session is only the
//! in-memory handle to it plus its loaded indexes. A session missing from memory (evicted,
//! or after a server restart) is rebuilt from the registry on first use.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::mapping::{TRUST_FILE, registry_with_mappings};
use logscope_core::formats::{FormatRegistry, ParserConfig};
use logscope_core::ingest::{IngestOptions, QuickKey};
use logscope_core::profiles::{ProfileSet, default_profiles_dir};
use logscope_core::store::persist::IndexCache;
use logscope_model::{CancelToken, Error, InvestigationId, Result};
use logscope_process::live::{self, Journal, LiveOptions};
use logscope_registry::{Registry, SnapshotRecord};
use serde::{Deserialize, Serialize};

/// Sessions kept in memory; older ones are dropped and reloaded on demand.
const MAX_SESSIONS: usize = 4;
/// Environment variable listing extra allowed roots (OS path-list syntax), in addition to
/// `[access] allowed_roots` of the user configuration.
pub const EXTRA_ROOTS_ENV: &str = "LOGSCOPE_ALLOWED_ROOTS";

/// A directory under which sources may be opened, in two forms: as given (for a lexical
/// check that never touches the file system) and canonical (against symlink escapes).
#[derive(Debug, Clone)]
pub struct Root {
    pub lexical: PathBuf,
    pub canonical: PathBuf,
}

/// Static configuration of the server.
#[derive(Debug, Clone)]
pub struct Config {
    pub state_dir: PathBuf,
    /// The first root is the project: investigations belong to it.
    pub roots: Vec<Root>,
    /// User profile directory (never the project: project profiles need an explicit
    /// authorisation, spec section 12).
    pub profiles_dir: Option<PathBuf>,
}

fn root(path: &Path) -> Option<Root> {
    let lexical = normalize(&std::path::absolute(path).ok()?);
    let canonical = std::fs::canonicalize(&lexical).ok()?;
    Some(Root { lexical, canonical })
}

/// Project root of this process: `CLAUDE_PROJECT_DIR` (set by Claude Code), otherwise the
/// current directory. Shared by the MCP server and `logscope run`, so that a capture and an
/// investigation of the same project carry the same registry key.
pub fn project_root_from_env() -> Result<Root> {
    let project = match std::env::var_os("CLAUDE_PROJECT_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::current_dir().map_err(|e| Error::io("<current directory>", e))?,
    };
    root(&project)
        .ok_or_else(|| Error::PermissionDenied("the project directory cannot be resolved".into()))
}

impl Root {
    /// Registry key of a project root.
    pub fn key(&self) -> String {
        self.canonical.to_string_lossy().into_owned()
    }
}

/// Registry record of a source: its snapshot and how it was opened (format, options), so
/// that the session can be rebuilt with the same parser.
pub fn source_record(
    snapshot: &logscope_core::ingest::Snapshot,
    request: &SourceRequest,
    kind: &str,
) -> Result<SnapshotRecord> {
    let key = StoredKey {
        v: 1,
        quick_key: snapshot.quick_key,
        request: request.clone(),
    };
    Ok(SnapshotRecord {
        id: snapshot.id,
        path: snapshot.path.clone(),
        byte_len: snapshot.len,
        quick_key: serde_json::to_string(&key).map_err(|e| Error::Internal(e.to_string()))?,
        source_kind: kind.into(),
    })
}

/// Directory of the capture spools in a state directory.
pub fn captures_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("captures")
}

impl Config {
    /// Project root from [`project_root_from_env`]; extra roots from [`EXTRA_ROOTS_ENV`];
    /// state under `LOGSCOPE_HOME` or the platform default.
    pub fn from_env() -> Result<Self> {
        let mut roots = vec![project_root_from_env()?];
        if let Some(extra) = std::env::var_os(EXTRA_ROOTS_ENV) {
            roots.extend(std::env::split_paths(&extra).filter_map(|p| root(&p)));
        }
        Ok(Self {
            state_dir: logscope_registry::default_state_dir()?,
            roots,
            profiles_dir: default_profiles_dir(),
        })
    }

    /// Adds allowed roots; directories that cannot be resolved are ignored.
    pub fn add_roots(&mut self, paths: &[PathBuf]) {
        self.roots.extend(paths.iter().filter_map(|p| root(p)));
    }

    pub fn project(&self) -> &Root {
        &self.roots[0]
    }

    /// Registry key of the project.
    pub fn project_key(&self) -> String {
        self.project().key()
    }

    /// Whether a canonical path is a capture spool of this installation (produced by
    /// `logscope run`, reachable only through `manage_captures`).
    pub fn is_capture_spool(&self, path: &Path) -> bool {
        match (
            std::fs::canonicalize(captures_dir(&self.state_dir)),
            std::fs::canonicalize(path),
        ) {
            (Ok(dir), Ok(path)) => is_within(&path, &dir),
            _ => false,
        }
    }

    /// Whether a canonical path is a frozen segment of a live session of this installation
    /// (reachable only through `adb_live`).
    pub fn is_live_snapshot(&self, path: &Path) -> bool {
        match (
            std::fs::canonicalize(self.state_dir.join("live")),
            std::fs::canonicalize(path),
        ) {
            (Ok(dir), Ok(path)) => is_within(&path, &dir),
            _ => false,
        }
    }

    /// Resolves a client path to a canonical file path under an allowed root.
    ///
    /// A path outside the roots yields `PERMISSION_DENIED` without revealing whether it
    /// exists: the lexical check comes before any file system access.
    pub fn resolve(&self, given: &str) -> Result<PathBuf> {
        let denied = || Error::PermissionDenied(format!("`{given}` is outside the allowed roots"));
        let candidate = Path::new(given);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.project().lexical.join(candidate)
        };
        let lexical = normalize(&candidate);
        if !self.roots.iter().any(|r| is_within(&lexical, &r.lexical)) {
            return Err(denied());
        }
        let canonical = std::fs::canonicalize(&lexical).map_err(|e| Error::io(given, e))?;
        self.check_canonical(&canonical).map_err(|_| denied())?;
        Ok(canonical)
    }

    /// Checks that an already canonical path is under an allowed root.
    pub fn check_canonical(&self, canonical: &Path) -> Result<()> {
        if self
            .roots
            .iter()
            .any(|r| is_within(canonical, &r.canonical))
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied(
                "source is outside the allowed roots".into(),
            ))
        }
    }

    /// Short display form of a source path: relative to the project when possible, the file
    /// name otherwise. Full paths are never shown.
    pub fn display(&self, canonical: &Path) -> String {
        if self.is_live_snapshot(canonical) {
            // `live_<id>/snap-NNNN/seg-NNNNNN.log`, without the `snapshots` directory.
            let parts: Vec<String> = canonical
                .components()
                .rev()
                .take(4)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if let [segment, snapshot, _, session] = parts.as_slice() {
                return format!("{session}/{snapshot}/{segment}");
            }
        }
        if self.is_capture_spool(canonical) {
            // `<capture id>/stdout.log`
            let parts: Vec<String> = canonical
                .components()
                .rev()
                .take(2)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            return parts.into_iter().rev().collect::<Vec<_>>().join("/");
        }
        match canonical.strip_prefix(&self.project().canonical) {
            Ok(rel) => rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => canonical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    /// Removes the roots' absolute paths from a message (errors may quote paths).
    pub fn scrub(&self, message: &str) -> String {
        let mut out = message.to_owned();
        for (i, r) in self.roots.iter().enumerate() {
            let label = if i == 0 { "<project>" } else { "<root>" };
            for p in [&r.canonical, &r.lexical] {
                let text = p.to_string_lossy();
                if !text.is_empty() {
                    out = out.replace(text.as_ref(), label);
                }
            }
        }
        out
    }
}

/// Lexical normalisation: drops `.` and resolves `..` without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn is_within(path: &Path, root: &Path) -> bool {
    if cfg!(windows) {
        // Windows paths are case-insensitive.
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(path).starts_with(lower(root))
    } else {
        path.starts_with(root)
    }
}

/// How a source was opened, kept in the registry so that the session can be rebuilt with
/// the same parser.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRequest {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredKey {
    v: u32,
    quick_key: QuickKey,
    #[serde(flatten)]
    request: SourceRequest,
}

/// One loaded source of a session.
#[derive(Debug)]
pub struct LoadedSource {
    /// `s1`, `s2`... in attachment order; stable for the investigation.
    pub label: String,
    pub display: String,
    pub opened: OpenedIndex,
}

#[derive(Debug)]
pub struct Session {
    pub id: InvestigationId,
    pub sources: Vec<Arc<LoadedSource>>,
    /// Number of sources attached in the registry (some may be unavailable).
    pub attached: usize,
}

/// Shared server state; every tool call runs on a blocking thread with a reference to it.
pub struct ServerState {
    pub config: Config,
    pub formats: FormatRegistry,
    /// Built-in and user profiles, loaded once at start.
    pub profiles: ProfileSet,
    cache: IndexCache,
    registry: Mutex<Option<Registry>>,
    sessions: Mutex<Vec<Arc<Session>>>,
    /// Live sessions started by this server, stopped when it exits.
    live: Mutex<Vec<LiveRun>>,
}

struct LiveRun {
    session: String,
    cancel: CancelToken,
    thread: JoinHandle<Result<Journal>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic in another call must not make the server unusable.
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ServerState {
    pub fn new(config: Config) -> Self {
        let cache = IndexCache::new(config.state_dir.join("index"));
        // Built-in formats, user mapping files and the project's trusted ones; the server
        // reads the trust store, never writes it (ADR-0037).
        let formats = registry_with_mappings(
            config.roots.first().map(|r| r.canonical.as_path()),
            Some(&config.state_dir.join(TRUST_FILE)),
        )
        .0;
        Self {
            profiles: ProfileSet::load(config.profiles_dir.as_deref()),
            config,
            formats,
            cache,
            registry: Mutex::new(None),
            sessions: Mutex::new(Vec::new()),
            live: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` with the registry, opened on first use.
    pub fn with_registry<R>(&self, f: impl FnOnce(&mut Registry) -> Result<R>) -> Result<R> {
        let mut guard = lock(&self.registry);
        if guard.is_none() {
            *guard = Some(Registry::open_in(&self.config.state_dir)?);
        }
        match guard.as_mut() {
            Some(registry) => f(registry),
            None => Err(Error::Internal("registry unavailable".into())),
        }
    }

    /// Opens (or loads from the index cache) one source file.
    pub fn open_source(
        &self,
        path: &Path,
        request: &SourceRequest,
        label: String,
        cancel: &CancelToken,
    ) -> Result<LoadedSource> {
        let options = OpenOptions {
            format: request.format.clone(),
            config: ParserConfig {
                options: request.options.clone(),
            },
            ingest: IngestOptions::default(),
            cache: Some(self.cache.clone()),
        };
        let opened = open_index(path, &self.formats, &options, cancel)?;
        Ok(LoadedSource {
            label,
            display: self.config.display(path),
            opened,
        })
    }

    /// Records a source's snapshot in the registry and attaches it to the investigation.
    pub fn attach(
        &self,
        investigation: &InvestigationId,
        source: &LoadedSource,
        request: &SourceRequest,
    ) -> Result<()> {
        let snapshot = &source.opened.snapshot;
        let kind = if self.config.is_capture_spool(&snapshot.path) {
            "capture"
        } else if self.config.is_live_snapshot(&snapshot.path) {
            "live"
        } else {
            "file"
        };
        let record = source_record(snapshot, request, kind)?;
        self.with_registry(|r| {
            r.register_snapshot(&record)?;
            r.attach_snapshot(investigation, &snapshot.id)
        })
    }

    /// Starts following a device on a thread of this server (one session at a time). Each
    /// sealed segment is indexed into the cache as the session goes on. Returns once the
    /// session's journal exists, or with the collector's error.
    pub fn start_live(&self, mut options: LiveOptions) -> Result<()> {
        let mut runs = lock(&self.live);
        if let Some(run) = runs.iter().find(|r| !r.thread.is_finished()) {
            return Err(Error::Conflict(format!(
                "session {} started by this server is still running: stop it first",
                run.session
            )));
        }
        runs.clear();
        let (sealed, to_index) = std::sync::mpsc::channel::<PathBuf>();
        options.sealed = Some(sealed);
        let formats = self.formats.clone();
        let open = OpenOptions {
            format: options.format.clone(),
            config: ParserConfig::default(),
            ingest: IngestOptions::default(),
            cache: Some(self.cache.clone()),
        };
        let indexer = std::thread::spawn(move || {
            let cancel = CancelToken::new();
            for path in to_index {
                if let Err(e) = open_index(&path, &formats, &open, &cancel) {
                    tracing::warn!(code = e.code(), "live segment not indexed");
                }
            }
        });
        let cancel = CancelToken::new();
        let session = options.session.clone();
        let journal = options.dir.join(live::JOURNAL_FILE);
        let worker_cancel = cancel.clone();
        let thread = std::thread::spawn(move || {
            let journal = live::follow(&options, &worker_cancel);
            // The sender goes with the options: the indexer ends after the last segment.
            drop(options);
            let _ = indexer.join();
            journal
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !journal.exists() && !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if thread.is_finished() && !journal.exists() {
            return match thread.join() {
                Ok(Err(e)) => Err(e),
                _ => Err(Error::Internal("the live session ended at once".into())),
            };
        }
        runs.push(LiveRun {
            session,
            cancel,
            thread,
        });
        Ok(())
    }

    /// Stops the live sessions started by this server and waits for their collectors.
    pub fn stop_live(&self) {
        let runs: Vec<LiveRun> = lock(&self.live).drain(..).collect();
        for run in &runs {
            run.cancel.cancel();
        }
        for run in runs {
            let _ = run.thread.join();
        }
    }

    /// Drops the in-memory session of an investigation: the next call rebuilds it from the
    /// registry (after sources were attached by another path).
    pub fn forget(&self, id: &InvestigationId) {
        lock(&self.sessions).retain(|s| &s.id != id);
    }

    pub fn store_session(&self, session: Arc<Session>) {
        let mut sessions = lock(&self.sessions);
        sessions.retain(|s| s.id != session.id);
        sessions.push(session);
        let excess = sessions.len().saturating_sub(MAX_SESSIONS);
        sessions.drain(..excess);
    }

    fn cached_session(&self, id: &InvestigationId) -> Option<Arc<Session>> {
        let mut sessions = lock(&self.sessions);
        let pos = sessions.iter().position(|s| &s.id == id)?;
        let session = sessions.remove(pos);
        sessions.push(session.clone());
        Some(session)
    }

    /// Session of an investigation of this project, rebuilt from the registry if needed.
    /// Returns warnings about sources that could not be reloaded.
    pub fn session(&self, id: &str, cancel: &CancelToken) -> Result<(Arc<Session>, Vec<String>)> {
        let id: InvestigationId = id.parse()?;
        if let Some(session) = self.cached_session(&id) {
            return Ok((session, Vec::new()));
        }
        let (investigation, snapshots) = self.with_registry(|r| {
            let investigation = r.investigation(&id)?;
            let snapshots = r
                .investigation_snapshots(&id)?
                .iter()
                .map(|s| r.snapshot(s))
                .collect::<Result<Vec<_>>>()?;
            Ok((investigation, snapshots))
        })?;
        if investigation.project_root != self.config.project_key() {
            return Err(Error::PermissionDenied(format!(
                "investigation {id} belongs to another project"
            )));
        }
        let mut warnings = Vec::new();
        let mut sources = Vec::new();
        for (i, record) in snapshots.iter().enumerate() {
            let label = format!("s{}", i + 1);
            match self.reload(record, label.clone(), cancel) {
                Ok(source) => sources.push(Arc::new(source)),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => warnings.push(format!(
                    "source {label} ({}) is unavailable: {}",
                    self.config.display(&record.path),
                    self.config.scrub(&e.to_string())
                )),
            }
        }
        let session = Arc::new(Session {
            id,
            attached: snapshots.len(),
            sources,
        });
        self.store_session(session.clone());
        Ok((session, warnings))
    }

    fn reload(
        &self,
        record: &SnapshotRecord,
        label: String,
        cancel: &CancelToken,
    ) -> Result<LoadedSource> {
        // Sources come from the allowed roots, this installation's capture spools or its
        // frozen live segments.
        if !self.config.is_capture_spool(&record.path)
            && !self.config.is_live_snapshot(&record.path)
        {
            self.config.check_canonical(&record.path)?;
        }
        let key: StoredKey = serde_json::from_str(&record.quick_key)
            .map_err(|e| Error::Registry(format!("unreadable source request: {e}")))?;
        let source = self.open_source(&record.path, &key.request, label, cancel)?;
        if source.opened.snapshot.id != record.id {
            return Err(Error::SourceChanged(format!(
                "content changed since snapshot {} was taken",
                record.id
            )));
        }
        Ok(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> Config {
        Config {
            state_dir: dir.join("state"),
            roots: vec![root(&dir.join("project")).unwrap()],
            profiles_dir: None,
        }
    }

    #[test]
    fn paths_outside_roots_are_denied_without_probing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("project/logs")).unwrap();
        std::fs::write(dir.path().join("project/logs/a.log"), "x\n").unwrap();
        std::fs::write(dir.path().join("secret.log"), "x\n").unwrap();
        let c = config(dir.path());
        assert!(c.resolve("logs/a.log").is_ok());
        assert!(c.resolve("./logs/../logs/a.log").is_ok());
        for outside in ["../secret.log", "../missing.log", "logs/../../secret.log"] {
            assert!(
                matches!(c.resolve(outside), Err(Error::PermissionDenied(_))),
                "{outside}"
            );
        }
        let absolute = dir.path().join("secret.log");
        assert!(matches!(
            c.resolve(&absolute.to_string_lossy()),
            Err(Error::PermissionDenied(_))
        ));
        // Inside the root, a missing file is an ordinary I/O error.
        assert!(matches!(
            c.resolve("logs/missing.log"),
            Err(Error::Io { .. })
        ));
        assert_eq!(c.display(&c.resolve("logs/a.log").unwrap()), "logs/a.log");
    }

    #[test]
    fn scrub_hides_root_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("project")).unwrap();
        let c = config(dir.path());
        let message = format!("{}/x.log: not found", c.project().lexical.display());
        assert_eq!(c.scrub(&message), "<project>/x.log: not found");
    }
}
