//! Declarative line formats (M10, ADR-0037): a TOML file describes a line format with one
//! regular expression, and becomes a format backend without code.
//!
//! ```toml
//! schema_version = 1
//! id = "acme-service"
//! name = "Acme service log"
//! line = '^(?P<time>\S+ \S+) \[(?P<severity>\w+)\] (?P<component>[\w.]+): (?P<message>.*)$'
//! unmatched = "continuation"   # or "separate" (the default)
//!
//! [severity]
//! E = "error"
//! W = "warn"
//! ```
//!
//! - **Groups:** `time` (read with the timestamp layouts of generic text, ADR-0013), `severity`
//!   (the `[severity]` table, then the usual level words), `component`, `pid`, `tid`,
//!   `message` (to the end of the event; the whole line without it); any other named group is
//!   a text attribute.
//! - **Unmatched lines:** with `unmatched = "continuation"`, joined to the previous event (a
//!   stack trace); otherwise, and before the first match, unparsed events.
//! - **Detection:** 0.9 times the share of matching lines (doubled, up to 1, with
//!   continuations).
//! - **Origin and trust:** user files (`LOGSCOPE_FORMATS_DIR`, or `formats` in the
//!   configuration directory) are loaded like user profiles. Files of the project
//!   (`.logscope/formats/*.toml`) are loaded only when the user trusted that file with that
//!   content: the trust store, in the private state directory, pins each file to its BLAKE3
//!   digest, and any change needs a new trust. Nothing is ever executed; the regular
//!   expression is bounded in size.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use logscope_model::time::RolloverTracker;
use logscope_model::{
    AttrValue, Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};
use regex::bytes::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::header::{event_time, parse_header, severity_word};
use super::{DetectionResult, EventParser, EventSink, FormatBackend, FormatRegistry, ParserConfig};
use crate::ingest::InputRecord;

pub const MAPPING_SCHEMA_VERSION: u32 = 1;
/// Environment variable naming the user directory of mapping files.
pub const FORMATS_DIR_ENV: &str = "LOGSCOPE_FORMATS_DIR";
/// Directory of a project's mapping files, relative to its root.
pub const PROJECT_FORMATS_DIR: &str = ".logscope/formats";
/// Name of the trust store in the state directory.
pub const TRUST_FILE: &str = "trusted-formats.json";
const MAX_MAPPING_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 64;
const MAX_PATTERN_LEN: usize = 2048;
const MAX_SEVERITY_ENTRIES: usize = 64;
const REGEX_SIZE_LIMIT: usize = 1 << 20;
const MAX_GROUP_LEN: usize = 1024 * 1024;
const FIELDS: [&str; 6] = ["time", "severity", "component", "pid", "tid", "message"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Unmatched {
    #[default]
    Separate,
    Continuation,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MappingSpec {
    schema_version: u32,
    id: String,
    #[serde(default)]
    name: String,
    line: String,
    #[serde(default)]
    unmatched: Unmatched,
    #[serde(default)]
    severity: BTreeMap<String, String>,
}

/// A compiled mapping.
#[derive(Debug)]
struct Mapping {
    line: Regex,
    unmatched: Unmatched,
    severity: BTreeMap<String, Severity>,
}

fn severity_named(name: &str) -> Option<Severity> {
    Some(match name {
        "trace" => Severity::Trace,
        "debug" => Severity::Debug,
        "info" => Severity::Info,
        "warn" => Severity::Warn,
        "error" => Severity::Error,
        "fatal" => Severity::Fatal,
        _ => return None,
    })
}

/// Static strings for backend ids and versions, each kept once per process.
fn intern(s: String) -> &'static str {
    static STRINGS: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut strings = STRINGS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = strings.get(s.as_str()) {
        return found;
    }
    let leaked: &'static str = Box::leak(s.into_boxed_str());
    strings.insert(leaked);
    leaked
}

/// BLAKE3 digest of a mapping file, in hex.
pub fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Parses and validates a mapping file.
fn parse_mapping(text: &str, digest: &str) -> Result<MappedBackend> {
    let invalid = |m: String| Error::InvalidQuery(m);
    let spec: MappingSpec =
        toml::from_str(text).map_err(|e| invalid(format!("invalid mapping: {e}")))?;
    if spec.schema_version != MAPPING_SCHEMA_VERSION {
        return Err(invalid(format!(
            "mapping `{}`: schema_version must be {MAPPING_SCHEMA_VERSION}",
            spec.id
        )));
    }
    let id_ok = (2..=40).contains(&spec.id.len())
        && spec.id.starts_with(|c: char| c.is_ascii_lowercase())
        && spec
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !id_ok {
        return Err(invalid(format!(
            "mapping id `{}` must be 2 to 40 characters: a lowercase letter, then lowercase \
             letters, digits or `-`",
            spec.id
        )));
    }
    if spec.line.len() > MAX_PATTERN_LEN {
        return Err(invalid(format!(
            "mapping `{}`: `line` is longer than {MAX_PATTERN_LEN} bytes",
            spec.id
        )));
    }
    let line = RegexBuilder::new(&spec.line)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| invalid(format!("mapping `{}`: invalid `line`: {e}", spec.id)))?;
    if spec.severity.len() > MAX_SEVERITY_ENTRIES {
        return Err(invalid(format!(
            "mapping `{}`: more than {MAX_SEVERITY_ENTRIES} severity entries",
            spec.id
        )));
    }
    let mut severity = BTreeMap::new();
    for (native, name) in &spec.severity {
        let s = severity_named(name).ok_or_else(|| {
            invalid(format!(
                "mapping `{}`: severity `{name}` must be trace, debug, info, warn, error or fatal",
                spec.id
            ))
        })?;
        severity.insert(native.clone(), s);
    }
    Ok(MappedBackend {
        id: intern(spec.id),
        version: intern(format!("mapping-{}", &digest[..16])),
        name: spec.name,
        mapping: Arc::new(Mapping {
            line,
            unmatched: spec.unmatched,
            severity,
        }),
    })
}

/// A format backend described by a mapping file.
#[derive(Debug, Clone)]
pub struct MappedBackend {
    id: &'static str,
    version: &'static str,
    pub name: String,
    mapping: Arc<Mapping>,
}

impl MappedBackend {
    /// Reads a mapping from its text (tests and validation).
    pub fn from_toml(text: &str) -> Result<Self> {
        parse_mapping(text, &digest(text.as_bytes()))
    }
}

impl FormatBackend for MappedBackend {
    fn id(&self) -> &'static str {
        self.id
    }

    fn version(&self) -> &'static str {
        self.version
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let (mut total, mut matched) = (0u32, 0u32);
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if self.mapping.line.is_match(line) {
                matched += 1;
            }
        }
        if matched == 0 {
            return DetectionResult::new(0.0, "no line matches the mapping");
        }
        let mut share = matched as f32 / total as f32;
        if self.mapping.unmatched == Unmatched::Continuation {
            share = (2.0 * share).min(1.0);
        }
        DetectionResult::new(
            0.9 * share,
            format!("{matched}/{total} lines match the mapping"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(self.id, &[])?;
        Ok(Box::new(MappedParser {
            mapping: self.mapping.clone(),
            tracker: RolloverTracker::default(),
            group: None,
        }))
    }
}

struct Group {
    start: u64,
    bytes: Vec<u8>,
    first_len: usize,
    lines: LineRange,
    last_terminator: u8,
}

struct MappedParser {
    mapping: Arc<Mapping>,
    tracker: RolloverTracker,
    group: Option<Group>,
}

impl MappedParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(g) = self.group.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: g.start,
            byte_len: u32::try_from(g.bytes.len())
                .map_err(|_| Error::ResourceLimit("mapped event too large".into()))?,
            segment: 0,
        };
        let mut event = ParsedEvent::text(raw, g.lines, &g.bytes, ParseQuality::Full);
        let Some(caps) = self.mapping.line.captures(&g.bytes[..g.first_len]) else {
            return out.accept(&event);
        };
        let text = |name: &str| {
            caps.name(name)
                .and_then(|m| std::str::from_utf8(m.as_bytes()).ok())
        };
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        if let Some(t) = text("time").and_then(|t| parse_header(t.as_bytes())) {
            let (time, year) = event_time(t.time, &mut self.tracker);
            event.time = time;
            if let Some(y) = year {
                attributes.push(("time.year", AttrValue::Int(i64::from(y))));
            }
        }
        if let Some(native) = text("severity") {
            event.native_severity = Some(native);
            event.severity = self
                .mapping
                .severity
                .get(native)
                .copied()
                .or_else(|| severity_word(native));
        }
        event.component = text("component").filter(|c| !c.is_empty());
        event.process_id = text("pid").and_then(|p| p.parse().ok());
        event.thread_id = text("tid").and_then(|t| t.parse().ok());
        if let Some(m) = caps.name("message") {
            event.message = m.start() as u32..raw.byte_len;
        }
        for name in self.mapping.line.capture_names().flatten() {
            if !FIELDS.contains(&name)
                && let Some(value) = text(name)
            {
                attributes.push((name, AttrValue::Str(value)));
            }
        }
        event.attributes = &attributes;
        out.accept(&event)
    }
}

impl EventParser for MappedParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let matched = record.span.segment == 0 && self.mapping.line.is_match(line);
        if !matched {
            if record.span.segment == 0
                && self.mapping.unmatched == Unmatched::Continuation
                && let Some(g) = self.group.as_mut()
                && g.bytes.len() + line.len() + 2 <= MAX_GROUP_LEN
            {
                match g.last_terminator {
                    2 => g.bytes.extend_from_slice(b"\r\n"),
                    1 => g.bytes.push(b'\n'),
                    _ => {}
                }
                g.bytes.extend_from_slice(line);
                g.lines.end = record.line;
                g.last_terminator = record.terminator_len;
                return Ok(());
            }
            self.flush(out)?;
            let quality = if record.span.segment > 0 {
                ParseQuality::Partial
            } else {
                ParseQuality::Unparsed
            };
            return out.accept(&ParsedEvent::text(
                record.span,
                LineRange::single(record.line),
                line,
                quality,
            ));
        }
        self.flush(out)?;
        self.group = Some(Group {
            start: record.span.byte_start,
            bytes: line.to_vec(),
            first_len: line.len(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
        });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

/// A trusted project mapping file: its canonical path and the digest it was trusted with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustEntry {
    pub path: PathBuf,
    pub digest: String,
    pub trusted_at_unix_ms: u64,
}

/// The user's trust decisions for project mapping files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustStore {
    pub v: u32,
    pub entries: Vec<TrustEntry>,
}

impl TrustStore {
    /// Reads the store; a missing file is an empty store.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| Error::InvalidQuery(format!("trust store {}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                v: 1,
                entries: Vec::new(),
            }),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    /// Writes the store through a temporary file, so a reader never sees half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(|e| Error::Internal(e.to_string()))?;
        std::fs::write(&tmp, json).map_err(|e| Error::io(&tmp, e))?;
        std::fs::rename(&tmp, path).map_err(|e| Error::io(path, e))
    }

    /// The digest `path` was trusted with, if any.
    pub fn digest_of(&self, path: &Path) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.digest.as_str())
    }

    /// Trusts `path` with `digest`, replacing an earlier decision for the same file.
    pub fn trust(&mut self, path: PathBuf, digest: String, now_unix_ms: u64) {
        self.v = 1;
        self.entries.retain(|e| e.path != path);
        self.entries.push(TrustEntry {
            path,
            digest,
            trusted_at_unix_ms: now_unix_ms,
        });
    }

    /// Withdraws the trust of `path`; `false` if it was not trusted.
    pub fn untrust(&mut self, path: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.path != path);
        self.entries.len() != before
    }
}

/// Where a mapping file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingOrigin {
    User,
    Project,
}

/// What became of a mapping file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingStatus {
    Loaded,
    /// A project file the user never trusted.
    Untrusted,
    /// A project file whose content changed since the user trusted it.
    Changed,
    Invalid,
    /// Its id is already taken (a built-in format or an earlier file).
    Duplicate,
}

/// A mapping file found while loading, with its status.
#[derive(Debug, Clone, Serialize)]
pub struct MappingFile {
    pub path: PathBuf,
    pub origin: MappingOrigin,
    pub digest: Option<String>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub status: MappingStatus,
    pub error: Option<String>,
}

/// Default user directory of mapping files: `LOGSCOPE_FORMATS_DIR`, otherwise `formats` in
/// the configuration directory.
pub fn default_formats_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(FORMATS_DIR_ENV).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    crate::config::config_dir().map(|d| d.join("formats"))
}

/// The `*.toml` files of `dir`, sorted, at most [`MAX_FILES`].
fn toml_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml") && p.is_file())
        .collect();
    files.sort();
    files.truncate(MAX_FILES);
    files
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let len = std::fs::metadata(path)
        .map_err(|e| Error::io(path, e))?
        .len();
    if len > MAX_MAPPING_BYTES {
        return Err(Error::ResourceLimit(format!(
            "mapping file larger than {MAX_MAPPING_BYTES} bytes"
        )));
    }
    std::fs::read(path).map_err(|e| Error::io(path, e))
}

/// Reads a mapping file: its canonical path, digest and backend.
pub fn read_mapping(path: &Path) -> Result<(PathBuf, String, MappedBackend)> {
    let canonical = std::fs::canonicalize(path).map_err(|e| Error::io(path, e))?;
    let bytes = read_bounded(&canonical)?;
    let digest = digest(&bytes);
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::InvalidQuery("mapping file is not UTF-8".into()))?;
    let backend = parse_mapping(text, &digest)?;
    Ok((canonical, digest, backend))
}

/// Registers the mapping files of the user directory, then the trusted ones of the project,
/// after the backends already in `registry`. Problems never fail the load: each file reports
/// its status.
pub fn load_mappings(
    registry: &mut FormatRegistry,
    user_dir: Option<&Path>,
    project_root: Option<&Path>,
    trust: &TrustStore,
) -> Vec<MappingFile> {
    let mut files = Vec::new();
    let sources = [
        (user_dir.map(Path::to_path_buf), MappingOrigin::User),
        (
            project_root.map(|r| r.join(PROJECT_FORMATS_DIR)),
            MappingOrigin::Project,
        ),
    ];
    for (dir, origin) in sources {
        let Some(dir) = dir else { continue };
        for path in toml_files(&dir) {
            let mut file = MappingFile {
                path: path.clone(),
                origin,
                digest: None,
                id: None,
                name: None,
                status: MappingStatus::Invalid,
                error: None,
            };
            match read_mapping(&path) {
                Err(e) => file.error = Some(e.to_string()),
                Ok((canonical, digest, backend)) => {
                    file.path = canonical.clone();
                    file.id = Some(backend.id.to_owned());
                    file.name = Some(backend.name.clone()).filter(|n| !n.is_empty());
                    let trusted = trust.digest_of(&canonical);
                    file.status = match origin {
                        MappingOrigin::Project if trusted.is_none() => MappingStatus::Untrusted,
                        MappingOrigin::Project if trusted != Some(digest.as_str()) => {
                            MappingStatus::Changed
                        }
                        _ => match registry.register(Arc::new(backend)) {
                            Ok(()) => MappingStatus::Loaded,
                            Err(e) => {
                                file.error = Some(e.to_string());
                                MappingStatus::Duplicate
                            }
                        },
                    };
                    file.digest = Some(digest);
                }
            }
            files.push(file);
        }
    }
    files
}

/// The built-in backends, then the mapping files of the user directory and the trusted ones
/// of `project_root`, trusted as recorded in the store at `trust_path`. An unreadable store
/// trusts nothing; its error is returned with the files.
pub fn registry_with_mappings(
    project_root: Option<&Path>,
    trust_path: Option<&Path>,
) -> (FormatRegistry, Vec<MappingFile>, Option<String>) {
    let (trust, error) = match trust_path.map(TrustStore::load) {
        None => (TrustStore::default(), None),
        Some(Ok(store)) => (store, None),
        Some(Err(e)) => (TrustStore::default(), Some(e.to_string())),
    };
    let mut registry = FormatRegistry::with_builtin();
    let files = load_mappings(
        &mut registry,
        default_formats_dir().as_deref(),
        project_root,
        &trust,
    );
    (registry, files, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACME: &str = r#"
schema_version = 1
id = "acme"
name = "Acme"
line = '^(?P<time>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z) (?P<severity>[EWID]) (?P<component>[\w.]+)\[(?P<pid>\d+)\] (?:req=(?P<request>\S+) )?(?P<message>.*)$'
unmatched = "continuation"

[severity]
E = "error"
W = "warn"
I = "info"
D = "debug"
"#;

    #[test]
    fn validation() {
        let b = MappedBackend::from_toml(ACME).unwrap();
        assert_eq!(b.id(), "acme");
        assert!(b.version().starts_with("mapping-"));
        for (bad, why) in [
            (
                ACME.replace("schema_version = 1", "schema_version = 2"),
                "schema",
            ),
            (ACME.replace("id = \"acme\"", "id = \"Acme\""), "id"),
            (ACME.replace("\"warn\"", "\"warning\""), "severity"),
            (ACME.replace("(?P<time>", "(?P<time"), "regex"),
            (format!("{ACME}\nextra = 1\n"), "unknown key"),
        ] {
            assert!(MappedBackend::from_toml(&bad).is_err(), "{why}");
        }
    }

    #[test]
    fn probe_scores_matching_lines() {
        let b = MappedBackend::from_toml(ACME).unwrap();
        let sample = b"2026-12-02T10:00:00.000Z E net.Http[42] req=a1 timeout\n\tat x\n";
        assert!((b.probe(sample).score - 0.9).abs() < 1e-6);
        assert_eq!(b.probe(b"plain text\n").score, 0.0);
    }

    #[test]
    fn trust_store_round_trip() {
        let mut store = TrustStore::default();
        store.trust(PathBuf::from("/p/a.toml"), "d1".into(), 1);
        store.trust(PathBuf::from("/p/a.toml"), "d2".into(), 2);
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.digest_of(Path::new("/p/a.toml")), Some("d2"));
        assert!(store.untrust(Path::new("/p/a.toml")));
        assert!(!store.untrust(Path::new("/p/a.toml")));
    }
}
