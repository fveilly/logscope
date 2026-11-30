//! Critères d'acceptation de M1 (spec section 16) :
//! - fichier arbitraire parcouru sans perte silencieuse ;
//! - event IDs identiques entre deux exécutions et entre deux configurations de parser ;
//! - accès ligne/octet reproductible ;
//! - un parser de test s'enregistre sans modifier les services ;
//! - timestamps inconnus préservés ;
//! - fichier modifié détecté.

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Arc;

use logscope_core::formats::{
    DetectionResult, EventParser, EventSink, FormatBackend, FormatRegistry, ParserConfig,
    SelectionMode,
};
use logscope_core::ingest::{FramingOptions, IngestOptions, InputRecord, Snapshot, ingest};
use logscope_core::store::{EventStore, MemoryStore};
use logscope_model::{
    CancelToken, EventId, EventRef, EventTime, LineRange, ParseQuality, ParsedEvent, Result,
};

/// Contenu adverse : CRLF, lignes vides, UTF-8 invalide, NUL, `\r` isolé, ligne très longue,
/// continuations indentées et dernière ligne sans terminaison.
fn adversarial_content() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"--------- beginning of main\n");
    data.extend_from_slice(b"first line\r\n");
    data.extend_from_slice(b"\n");
    data.extend_from_slice(b"invalid \xff\xfe utf8 and NUL \x00 here\n");
    data.extend_from_slice(b"java.lang.IllegalStateException: boom\n");
    data.extend_from_slice(b"\tat com.example.A.run(A.java:10)\n");
    data.extend_from_slice(b"    at com.example.B.call(B.java:20)\r\n");
    data.extend_from_slice(b"lone \r carriage return\n");
    data.extend_from_slice(&vec![b'L'; 10_000]);
    data.push(b'\n');
    for i in 0..500 {
        data.extend_from_slice(format!("line {i} value={}\n", i * 7).as_bytes());
    }
    data.extend_from_slice(b"no trailing newline");
    data
}

fn write_temp(content: &[u8]) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f
}

fn small_records() -> IngestOptions {
    IngestOptions {
        framing: FramingOptions {
            chunk_size: 777,
            max_record_len: 4096,
        },
        sample_bytes: 64 * 1024,
    }
}

fn run(
    snapshot: &Snapshot,
    registry: &FormatRegistry,
    format: Option<&str>,
    config: &ParserConfig,
) -> (MemoryStore, logscope_core::ingest::IngestReport) {
    let mut store = MemoryStore::new(snapshot.id);
    let report = ingest(
        snapshot,
        registry,
        format,
        config,
        small_records(),
        &mut store,
        &CancelToken::new(),
    )
    .unwrap();
    (store, report)
}

/// Reconstitue le fichier à partir des preuves relues, en n'autorisant entre deux événements
/// que des terminaisons de ligne.
fn assert_lossless(content: &[u8], snapshot: &Snapshot, store: &MemoryStore) {
    let mut cursor = 0u64;
    for event in store.events() {
        let gap = &content[cursor as usize..event.id.byte_start as usize];
        assert!(
            gap.is_empty() || gap == b"\n" || gap == b"\r\n",
            "unexpected gap {gap:?} before {}",
            event.id
        );
        let evidence = store.read_evidence(snapshot, event).unwrap();
        let end = event.id.byte_start + u64::from(event.byte_len);
        assert_eq!(
            evidence,
            &content[event.id.byte_start as usize..end as usize]
        );
        cursor = end;
    }
    let tail = &content[cursor as usize..];
    assert!(
        tail.is_empty() || tail == b"\n" || tail == b"\r\n",
        "unexpected tail {tail:?}"
    );
}

#[test]
fn arbitrary_file_is_ingested_without_silent_loss() {
    let content = adversarial_content();
    let file = write_temp(&content);
    let snapshot = Snapshot::from_file(file.path(), &CancelToken::new()).unwrap();
    let registry = FormatRegistry::with_builtin();
    for config in [
        ParserConfig::default(),
        ParserConfig::default().with("continuation", "indented"),
    ] {
        let (store, report) = run(&snapshot, &registry, None, &config);
        assert_eq!(report.framing.bytes, content.len() as u64);
        assert_eq!(report.events, store.len() as u64);
        assert_eq!(report.backend_id, "text");
        assert_eq!(report.selection_mode, SelectionMode::Fallback);
        assert!(report.warning.is_some(), "fallback must be reported");
        assert_eq!(report.framing.segmented_lines, 1);
        assert_eq!(report.framing.invalid_utf8_records, 1);
        assert!(report.framing.unterminated_last_line);
        assert_lossless(&content, &snapshot, &store);
        // Timestamps inconnus : préservés comme inconnus, jamais inventés.
        assert!(store.events().iter().all(|e| e.time == EventTime::Unknown));
    }
}

#[test]
fn event_ids_are_stable_across_runs_and_parser_configs() {
    let content = adversarial_content();
    let file = write_temp(&content);
    let cancel = CancelToken::new();
    let registry = FormatRegistry::with_builtin();

    let snap_a = Snapshot::from_file(file.path(), &cancel).unwrap();
    let snap_b = Snapshot::from_file(file.path(), &cancel).unwrap();
    assert_eq!(snap_a.id, snap_b.id);

    let ids =
        |store: &MemoryStore| -> Vec<EventId> { store.events().iter().map(|e| e.id).collect() };
    let (flat_a, _) = run(&snap_a, &registry, None, &ParserConfig::default());
    let (flat_b, _) = run(&snap_b, &registry, None, &ParserConfig::default());
    assert_eq!(ids(&flat_a), ids(&flat_b), "two runs");

    // Avec regroupement des continuations, les événements regroupés disparaissent mais tous
    // les identifiants restants désignent exactement le même début d'enregistrement.
    let (grouped, _) = run(
        &snap_a,
        &registry,
        None,
        &ParserConfig::default().with("continuation", "indented"),
    );
    let flat: BTreeSet<EventId> = ids(&flat_a).into_iter().collect();
    let grouped_ids = ids(&grouped);
    assert!(grouped_ids.len() < flat.len());
    assert!(grouped_ids.iter().all(|id| flat.contains(id)));
    let exception = grouped
        .events()
        .iter()
        .find(|e| e.message.starts_with(b"java.lang.IllegalStateException"))
        .unwrap();
    assert_eq!(exception.lines, LineRange { start: 5, end: 7 });
    // L'identifiant du début de l'exception est le même dans les deux configurations.
    assert!(flat.contains(&exception.id));
}

#[test]
fn references_resolve_to_exact_bytes_and_lines() {
    let content = adversarial_content();
    let file = write_temp(&content);
    let snapshot = Snapshot::from_file(file.path(), &CancelToken::new()).unwrap();
    let (store, _) = run(
        &snapshot,
        &FormatRegistry::with_builtin(),
        None,
        &ParserConfig::default(),
    );
    let lines: Vec<&[u8]> = content.split(|b| *b == b'\n').collect();
    for event in store.events() {
        let text = event.id.to_string();
        let reference: EventRef = text.parse().unwrap();
        let resolved = store.resolve(&reference).unwrap();
        assert_eq!(resolved, event);
        if event.id.segment == 0 {
            let line = lines[(event.lines.start - 1) as usize];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            assert!(line.starts_with(&store.read_evidence(&snapshot, event).unwrap()));
        }
    }
    // Les segments d'une ligne trop longue sont adressables séparément.
    assert!(store.events().iter().any(|e| e.id.segment > 0));
    // Offset qui n'est pas un début d'événement : erreur explicite, jamais une autre ligne.
    let first = store.events()[1].id;
    let off_by_one = EventRef {
        byte_start: first.byte_start + 1,
        ..first.to_ref()
    };
    assert_eq!(
        store.resolve(&off_by_one).unwrap_err().code(),
        "EVENT_NOT_FOUND"
    );
    let other_snapshot: EventRef = format!("{}:{}", "0".repeat(12), first.byte_start)
        .parse()
        .unwrap();
    assert_eq!(
        store.resolve(&other_snapshot).unwrap_err().code(),
        "SOURCE_CHANGED"
    );
}

#[test]
fn modified_file_is_detected_before_and_after_ingest() {
    let mut file = write_temp(b"a\nb\n");
    let snapshot = Snapshot::from_file(file.path(), &CancelToken::new()).unwrap();
    file.write_all(b"c\n").unwrap();
    file.flush().unwrap();
    let mut store = MemoryStore::new(snapshot.id);
    let err = ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        None,
        &ParserConfig::default(),
        IngestOptions::default(),
        &mut store,
        &CancelToken::new(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "SOURCE_CHANGED");
}

#[test]
fn cancellation_stops_ingestion() {
    let file = write_temp(&adversarial_content());
    let snapshot = Snapshot::from_file(file.path(), &CancelToken::new()).unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut store = MemoryStore::new(snapshot.id);
    let err = ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        None,
        &ParserConfig::default(),
        IngestOptions::default(),
        &mut store,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(err.code(), "CANCELLED");
}

// --- Un backend de test s'enregistre sans modifier les services. ---

struct KvBackend;
struct KvParser;

impl FormatBackend for KvBackend {
    fn id(&self) -> &'static str {
        "test_kv"
    }
    fn version(&self) -> &'static str {
        "1"
    }
    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let lines: Vec<&[u8]> = sample
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .collect();
        let matching = lines
            .iter()
            .filter(|l| l.starts_with(b"component="))
            .count();
        let score = if lines.is_empty() {
            0.0
        } else {
            matching as f32 / lines.len() as f32
        };
        DetectionResult::new(
            score,
            format!("{matching}/{} lines start with component=", lines.len()),
        )
    }
    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown("test_kv", &[])?;
        Ok(Box::new(KvParser))
    }
}

impl EventParser for KvParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let text = std::str::from_utf8(record.bytes).ok();
        let parsed = text
            .and_then(|t| t.strip_prefix("component="))
            .and_then(|rest| rest.split_once(' '));
        let mut event = ParsedEvent::text(
            record.span,
            LineRange::single(record.line),
            record.bytes,
            ParseQuality::Unparsed,
        );
        if let Some((component, message)) = parsed {
            event.component = Some(component);
            let offset = (record.bytes.len() - message.len()) as u32;
            event.message = offset..record.span.byte_len;
            event.parse_quality = ParseQuality::Full;
        }
        out.accept(&event)
    }
    fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_test_backend_registers_without_touching_services() {
    let content = b"component=player started\ncomponent=drm waiting for key\ngarbage line\ncomponent=net ok\n";
    let file = write_temp(content);
    let snapshot = Snapshot::from_file(file.path(), &CancelToken::new()).unwrap();
    let mut registry = FormatRegistry::with_builtin();
    registry.register(Arc::new(KvBackend)).unwrap();
    let (store, report) = run(&snapshot, &registry, None, &ParserConfig::default());
    assert_eq!(report.backend_id, "test_kv");
    assert_eq!(report.selection_mode, SelectionMode::Detected);
    let components: Vec<Option<&str>> = store
        .events()
        .iter()
        .map(|e| e.component.as_deref())
        .collect();
    assert_eq!(components, [Some("player"), Some("drm"), None, Some("net")]);
    assert_eq!(store.events()[1].message, b"waiting for key");
    // La ligne non reconnue reste accessible, marquée comme telle.
    assert_eq!(store.events()[2].parse_quality, ParseQuality::Unparsed);
    assert_lossless(content, &snapshot, &store);
    // Les IDs ne dépendent pas du backend : mêmes offsets qu'avec le texte générique.
    let (text_store, _) = run(&snapshot, &registry, Some("text"), &ParserConfig::default());
    let a: Vec<EventId> = store.events().iter().map(|e| e.id).collect();
    let b: Vec<EventId> = text_store.events().iter().map(|e| e.id).collect();
    assert_eq!(a, b);
}
