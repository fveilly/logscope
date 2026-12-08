//! M2 acceptance: golden fixtures for the logcat, JSONL and text backends.
//!
//! For every case the test checks that:
//! - ingestion is lossless and every event's id resolves to exactly its bytes in the file;
//! - the normalised result (report summary + events) matches `tests/golden/<case>.json`.
//!
//! Regenerate after an intentional change with `LOGSCOPE_UPDATE_GOLDEN=1`, then review the
//! diff of `tests/golden/`.

use std::io::Write;
use std::path::PathBuf;

use logscope_core::formats::{EventSink, FormatRegistry, ParserConfig};
use logscope_core::ingest::{IngestOptions, IngestReport, Snapshot, ingest};
use logscope_model::{AttrValue, CancelToken, EventId, ParsedEvent, Result, SnapshotId};
use serde_json::{Map, Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Byte transformation applied to a fixture before ingestion.
#[derive(Clone, Copy)]
enum Transform {
    None,
    /// Every `\n` becomes `\r\n`.
    Crlf,
    /// Appends a logcat line with invalid UTF-8 in the tag and the message.
    InvalidUtf8Logcat,
    /// Replaces the content with an empty file.
    Empty,
}

struct Case {
    name: &'static str,
    fixture: &'static str,
    format: Option<&'static str>,
    options: &'static [(&'static str, &'static str)],
    hint: Option<&'static str>,
    transform: Transform,
}

const fn case(name: &'static str, fixture: &'static str) -> Case {
    Case {
        name,
        fixture,
        format: None,
        options: &[],
        hint: None,
        transform: Transform::None,
    }
}

fn cases() -> Vec<Case> {
    vec![
        case("logcat-threadtime", "logcat/threadtime.log"),
        Case {
            transform: Transform::Crlf,
            ..case("logcat-threadtime-crlf", "logcat/threadtime.log")
        },
        Case {
            transform: Transform::InvalidUtf8Logcat,
            ..case("logcat-threadtime-invalid-utf8", "logcat/threadtime.log")
        },
        Case {
            options: &[("group", "none")],
            ..case("logcat-threadtime-ungrouped", "logcat/threadtime.log")
        },
        case("logcat-time", "logcat/time.log"),
        case("logcat-brief", "logcat/brief.log"),
        case("logcat-year-usec", "logcat/year-usec.log"),
        case("logcat-rollover", "logcat/rollover.log"),
        case("logcat-vendor-partial", "logcat/vendor-partial.log"),
        case("logcat-mixed", "logcat/mixed.log"),
        case("logcat-chromium-payload", "logcat/chromium-payload.log"),
        Case {
            format: Some("logcat"),
            options: &[("variant", "raw")],
            ..case("logcat-raw-explicit", "logcat/brief.log")
        },
        case("jsonl-service", "jsonl/service.jsonl"),
        Case {
            transform: Transform::Crlf,
            ..case("jsonl-service-crlf", "jsonl/service.jsonl")
        },
        Case {
            options: &[
                ("time_field", "__REALTIME_TIMESTAMP"),
                ("time_unit", "us"),
                ("severity_field", "PRIORITY"),
                ("severity_scale", "syslog"),
                ("component_field", "SYSLOG_IDENTIFIER"),
                ("pid_field", "_PID"),
            ],
            format: Some("jsonl"),
            ..case("jsonl-journalctl", "jsonl/journalctl.jsonl")
        },
        case("journald-journalctl", "jsonl/journalctl.jsonl"),
        case("syslog-rfc3164", "syslog/rfc3164.log"),
        case("syslog-rfc5424", "syslog/rfc5424.log"),
        case("syslog-iso", "syslog/iso.log"),
        case("chromium-debug", "chromium/chrome_debug.log"),
        case("ffmpeg-encode-progress", "ffmpeg/encode-progress.log"),
        case("ffmpeg-progress-pipe", "ffmpeg/progress-pipe.txt"),
        case("docker-json", "containers/docker-json.log"),
        case("cri", "containers/cri.log"),
        case("cri-payloads", "containers/cri-payloads.log"),
        case("docker-payloads", "containers/docker-payloads.log"),
        case("winevt-xml", "winevt/system.xml"),
        case("winevt-json", "winevt/events.jsonl"),
        case("otlp-collector", "otlp/collector.jsonl"),
        case("otlp-pretty", "otlp/pretty.json"),
        case("diagnostics-cargo", "diagnostics/cargo-build.txt"),
        case("diagnostics-gcc", "diagnostics/gcc.txt"),
        case("diagnostics-msvc", "diagnostics/msvc.txt"),
        case("diagnostics-cmake", "diagnostics/cmake-error.txt"),
        case("diagnostics-ninja-msvc", "diagnostics/ninja-msvc.txt"),
        case("diagnostics-javac", "diagnostics/javac.txt"),
        case("diagnostics-gradle-java", "diagnostics/gradle-java.txt"),
        case(
            "diagnostics-gradle-continue",
            "diagnostics/gradle-continue.txt",
        ),
        case(
            "diagnostics-gradle-groovy-dsl",
            "diagnostics/gradle-groovy-dsl.txt",
        ),
        case(
            "diagnostics-gradle-kotlin-dsl",
            "diagnostics/gradle-kotlin-dsl.txt",
        ),
        case("cargo-json-errors", "cargo-json/build-errors.jsonl"),
        case("cargo-json-warnings", "cargo-json/build-warnings.jsonl"),
        case("tests-libtest", "tests/cargo-test.txt"),
        case("tests-ctest", "tests/ctest.txt"),
        case("tests-junit-ctest", "tests/junit-ctest.xml"),
        case("tests-junit-suites", "tests/junit-suites.xml"),
        case("command-cargo-test", "commands/cargo-test-fail.txt"),
        case("command-ffmpeg-stderr", "commands/ffmpeg-stderr.txt"),
        case("command-adb-logcat-no-hint", "commands/adb-logcat-d.log"),
        Case {
            hint: Some("logcat"),
            ..case("command-adb-logcat-hinted", "commands/adb-logcat-d.log")
        },
        case("text-ci-levels", "text/ci-levels.log"),
        case("ambiguous-mostly-text", "ambiguous/mostly-text.log"),
        case(
            "ambiguous-jsonl-with-logcat",
            "ambiguous/jsonl-with-logcat.log",
        ),
        case("ambiguous-syslog-minority", "ambiguous/syslog-minority.log"),
        Case {
            transform: Transform::Empty,
            ..case("ambiguous-empty", "ambiguous/mostly-text.log")
        },
    ]
}

fn load(case: &Case) -> Vec<u8> {
    let path = repo_root().join("tests/fixtures").join(case.fixture);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    match case.transform {
        Transform::None => bytes,
        Transform::Crlf => {
            let mut out = Vec::with_capacity(bytes.len() * 11 / 10);
            for b in bytes {
                if b == b'\n' {
                    out.push(b'\r');
                }
                out.push(b);
            }
            out
        }
        Transform::InvalidUtf8Logcat => {
            let mut out = bytes;
            out.extend_from_slice(
                b"11-20 10:42:17.000     1     1 I bad\xfftag: message \xfe\xff end\n",
            );
            out
        }
        Transform::Empty => Vec::new(),
    }
}

/// Collects every field of every event, as JSON.
struct GoldenSink {
    snapshot: SnapshotId,
    events: Vec<Value>,
    spans: Vec<(EventId, u64, u32)>,
}

fn attr_json(value: &AttrValue<'_>) -> Value {
    match value {
        AttrValue::Str(s) => json!(s),
        AttrValue::Int(i) => json!(i),
        AttrValue::Float(f) => json!(f),
        AttrValue::Bool(b) => json!(b),
        AttrValue::Null => Value::Null,
    }
}

impl EventSink for GoldenSink {
    fn accept(&mut self, e: &ParsedEvent<'_>) -> Result<()> {
        let id = EventId::new(self.snapshot, e.raw.byte_start, e.raw.segment);
        self.spans.push((id, e.raw.byte_start, e.raw.byte_len));
        let mut attributes = Map::new();
        for (k, v) in e.attributes {
            attributes.insert((*k).to_owned(), attr_json(v));
        }
        let mut event = Map::new();
        let offset = match e.raw.segment {
            0 => e.raw.byte_start.to_string(),
            s => format!("{}.{s}", e.raw.byte_start),
        };
        event.insert("at".into(), json!(offset));
        event.insert("len".into(), json!(e.raw.byte_len));
        event.insert("lines".into(), json!([e.lines.start, e.lines.end]));
        event.insert(
            "quality".into(),
            serde_json::to_value(e.parse_quality).unwrap(),
        );
        event.insert("time".into(), serde_json::to_value(e.time).unwrap());
        event.insert("severity".into(), serde_json::to_value(e.severity).unwrap());
        event.insert("native_severity".into(), json!(e.native_severity));
        event.insert("component".into(), json!(e.component));
        event.insert("pid".into(), json!(e.process_id));
        event.insert("tid".into(), json!(e.thread_id));
        event.insert(
            "message".into(),
            json!(String::from_utf8_lossy(e.message_bytes())),
        );
        if !attributes.is_empty() {
            event.insert("attributes".into(), Value::Object(attributes));
        }
        self.events.push(Value::Object(event));
        Ok(())
    }
}

fn report_json(report: &IngestReport) -> Value {
    let candidates: Vec<Value> = report
        .candidates
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                // Rounded so that float formatting never makes the golden files flaky.
                "score": format!("{:.3}", c.detection.score),
                "variant": c.detection.variant,
            })
        })
        .collect();
    json!({
        "backend": report.backend_id,
        "backend_version": report.backend_version,
        "selection_mode": report.selection_mode,
        "warning": report.warning.is_some(),
        "candidates": candidates,
        "framing": report.framing,
        "events": report.events,
        "quality": report.quality,
    })
}

fn run_case(case: &Case) -> Value {
    let content = load(case);
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&content).unwrap();
    file.flush().unwrap();
    let cancel = CancelToken::new();
    let snapshot = Snapshot::from_file(file.path(), &cancel).unwrap();
    let mut config = ParserConfig::default();
    for (k, v) in case.options {
        config = config.with(k, v);
    }
    let options = IngestOptions {
        hint: case.hint,
        ..IngestOptions::default()
    };
    let mut sink = GoldenSink {
        snapshot: snapshot.id,
        events: Vec::new(),
        spans: Vec::new(),
    };
    let report = ingest(
        &snapshot,
        &FormatRegistry::with_builtin(),
        case.format,
        &config,
        options,
        &mut sink,
        &cancel,
    )
    .unwrap_or_else(|e| panic!("{}: {e}", case.name));

    // Lossless: between events only line terminators; each id resolves to its exact bytes.
    let mut cursor = 0u64;
    for (id, start, len) in &sink.spans {
        let gap = &content[cursor as usize..*start as usize];
        assert!(
            gap.is_empty() || gap == b"\n" || gap == b"\r\n",
            "{}: gap {gap:?} before {id}",
            case.name
        );
        let end = start + u64::from(*len);
        assert_eq!(
            snapshot.read_range(*start, u64::from(*len)).unwrap(),
            &content[*start as usize..end as usize]
        );
        assert_eq!(
            id.to_string()
                .parse::<logscope_model::EventRef>()
                .unwrap()
                .byte_start,
            *start
        );
        cursor = end;
    }
    let tail = &content[cursor as usize..];
    assert!(
        tail.is_empty() || tail == b"\n" || tail == b"\r\n",
        "{}: tail {tail:?}",
        case.name
    );

    json!({
        "case": case.name,
        "fixture": case.fixture,
        "report": report_json(&report),
        "events": sink.events,
    })
}

#[test]
fn golden_fixtures() {
    let update = std::env::var_os("LOGSCOPE_UPDATE_GOLDEN").is_some();
    let golden_dir = repo_root().join("tests/golden");
    let mut failures = Vec::new();
    for case in cases() {
        let actual = serde_json::to_string_pretty(&run_case(&case)).unwrap() + "\n";
        let path = golden_dir.join(format!("{}.json", case.name));
        if update {
            std::fs::create_dir_all(&golden_dir).unwrap();
            std::fs::write(&path, &actual).unwrap();
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(expected) if expected.replace("\r\n", "\n") == actual => {}
            Ok(_) => failures.push(format!(
                "{}: output differs from {}",
                case.name,
                path.display()
            )),
            Err(_) => failures.push(format!("{}: missing {}", case.name, path.display())),
        }
    }
    assert!(
        failures.is_empty(),
        "golden mismatches (regenerate with LOGSCOPE_UPDATE_GOLDEN=1 and review the diff):\n{}",
        failures.join("\n")
    );
}
