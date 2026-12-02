//! M10: declarative line formats and the trust of project mapping files (ADR-0037).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use logscope_core::formats::mapping::{
    MappedBackend, MappingStatus, PROJECT_FORMATS_DIR, TrustStore, digest, load_mappings,
};
use logscope_core::formats::{EventSink, FormatRegistry, ParserConfig};
use logscope_core::ingest::{IngestOptions, Snapshot, ingest};
use logscope_model::{AttrValue, CancelToken, EventTime, ParsedEvent, Result, Severity};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/mapping")
}

#[derive(Debug)]
struct Row {
    lines: (u64, u64),
    severity: Option<Severity>,
    native: Option<String>,
    component: Option<String>,
    pid: Option<u32>,
    tid: Option<u32>,
    timed: bool,
    message: String,
    request: Option<String>,
}

struct Rows(Vec<Row>);

impl EventSink for Rows {
    fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
        let request = e.attributes.iter().find_map(|(k, v)| match (k, v) {
            (&"request", AttrValue::Str(s)) => Some((*s).to_owned()),
            _ => None,
        });
        self.0.push(Row {
            lines: (e.lines.start, e.lines.end),
            severity: e.severity,
            native: e.native_severity.map(str::to_owned),
            component: e.component.map(str::to_owned),
            pid: e.process_id,
            tid: e.thread_id,
            timed: e.time != EventTime::Unknown,
            message: String::from_utf8_lossy(
                &e.raw_bytes[e.message.start as usize..e.message.end as usize],
            )
            .into_owned(),
            request,
        });
        Ok(())
    }
}

fn parse(registry: &FormatRegistry, path: &Path, format: Option<&str>) -> (String, Vec<Row>) {
    let cancel = CancelToken::new();
    let snapshot = Snapshot::from_file(path, &cancel).unwrap();
    let mut rows = Rows(Vec::new());
    let report = ingest(
        &snapshot,
        registry,
        format,
        &ParserConfig::default(),
        IngestOptions::default(),
        &mut rows,
        &cancel,
    )
    .unwrap();
    (report.backend_id.to_owned(), rows.0)
}

fn acme_registry() -> FormatRegistry {
    let text = std::fs::read_to_string(fixtures().join("acme.toml")).unwrap();
    let mut registry = FormatRegistry::with_builtin();
    registry
        .register(Arc::new(MappedBackend::from_toml(&text).unwrap()))
        .unwrap();
    registry
}

#[test]
fn a_mapping_reads_its_format() {
    let (backend, rows) = parse(&acme_registry(), &fixtures().join("acme.log"), None);
    assert_eq!(backend, "acme", "detected");
    assert_eq!(rows.len(), 7);
    // The banner before the first match stays unparsed.
    assert_eq!((rows[0].lines, rows[0].severity), ((1, 1), None));
    let warn = &rows[3];
    assert_eq!(
        (
            warn.severity,
            warn.native.as_deref(),
            warn.component.as_deref(),
            warn.pid,
            warn.tid,
            warn.timed,
            warn.request.as_deref(),
        ),
        (
            Some(Severity::Warn),
            Some("W"),
            Some("net.Pool"),
            Some(812),
            Some(7),
            true,
            Some("r-1001")
        )
    );
    assert_eq!(warn.message, "slow query: 920 ms");
    // The stack trace joins its error, inside the message.
    let error = &rows[4];
    assert_eq!(
        (error.lines, error.severity),
        ((5, 7), Some(Severity::Error))
    );
    assert!(
        error.message.ends_with("(Router.java:41)"),
        "{}",
        error.message
    );
    assert_eq!(rows[1].request, None, "optional group");
    // An unknown level keeps its native value and gets no severity.
    let last = &rows[6];
    assert_eq!((last.native.as_deref(), last.severity), (Some("X"), None));
}

#[test]
fn project_mappings_need_a_trust_pinned_to_their_digest() {
    let base = std::env::temp_dir().join(format!("logscope-m10-mapping-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("project");
    let user = base.join("user");
    std::fs::create_dir_all(project.join(PROJECT_FORMATS_DIR)).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    let acme = std::fs::read_to_string(fixtures().join("acme.toml")).unwrap();
    let file = project.join(PROJECT_FORMATS_DIR).join("acme.toml");
    std::fs::write(&file, &acme).unwrap();
    // A user file with the id of a built-in format is refused.
    std::fs::write(
        user.join("logcat.toml"),
        acme.replace("id = \"acme\"", "id = \"logcat\""),
    )
    .unwrap();
    std::fs::write(user.join("broken.toml"), "schema_version = 1\n").unwrap();

    let load = |trust: &TrustStore| {
        let mut registry = FormatRegistry::with_builtin();
        let files = load_mappings(&mut registry, Some(&user), Some(&project), trust);
        let status = |name: &str| {
            files
                .iter()
                .find(|f| f.path.file_name().is_some_and(|n| n == name))
                .map(|f| f.status)
        };
        (
            registry.get("acme").is_some(),
            status("acme.toml"),
            status("logcat.toml"),
            status("broken.toml"),
            registry.fingerprint(),
        )
    };

    let mut trust = TrustStore::default();
    let (loaded, acme_status, dup, broken, untrusted_fp) = load(&trust);
    assert!(!loaded);
    assert_eq!(acme_status, Some(MappingStatus::Untrusted));
    assert_eq!(dup, Some(MappingStatus::Duplicate));
    assert_eq!(broken, Some(MappingStatus::Invalid));

    let canonical = std::fs::canonicalize(&file).unwrap();
    trust.trust(canonical.clone(), digest(acme.as_bytes()), 1);
    let (loaded, acme_status, _, _, trusted_fp) = load(&trust);
    assert!(loaded);
    assert_eq!(acme_status, Some(MappingStatus::Loaded));
    assert_ne!(trusted_fp, untrusted_fp, "the cache key sees the mapping");

    // Any change to the file withdraws it until it is trusted again.
    std::fs::write(&file, format!("{acme}\n# edited\n")).unwrap();
    let (loaded, acme_status, _, _, _) = load(&trust);
    assert!(!loaded);
    assert_eq!(acme_status, Some(MappingStatus::Changed));

    // The store survives a round trip on disk.
    let store = base.join("trusted-formats.json");
    trust.save(&store).unwrap();
    assert_eq!(TrustStore::load(&store).unwrap(), trust);
    assert!(
        TrustStore::load(&base.join("missing.json"))
            .unwrap()
            .entries
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(&base);
}
