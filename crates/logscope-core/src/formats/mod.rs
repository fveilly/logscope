//! Format backends, registry and detection (spec sections 5 and 5.1).
//!
//! Adding a format means implementing [`FormatBackend`] and registering it in a
//! [`FormatRegistry`]; no service (ranking, queries, MCP) changes.

pub mod cargo_json;
pub mod chromium;
pub mod cri;
pub mod ctest;
pub mod diagnostics;
pub mod docker;
pub mod ffmpeg;
pub mod ffmpeg_progress;
pub mod header;
pub mod hints;
pub mod journald;
pub mod jsonl;
pub mod junit;
pub mod libtest;
pub mod logcat;
pub mod mapping;
pub mod otlp;
pub mod payload;
pub mod syslog;
pub mod text;
pub mod winevt;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use logscope_model::{Error, ParsedEvent, Result};
use serde::Serialize;

use crate::ingest::InputRecord;

/// Result of a format probe.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DetectionResult {
    /// Confidence in [0, 1].
    pub score: f32,
    pub reasons: Vec<String>,
    /// Detected variant (for example `threadtime`).
    pub variant: Option<String>,
}

impl DetectionResult {
    pub fn new(score: f32, reason: impl Into<String>) -> Self {
        Self {
            score: score.clamp(0.0, 1.0),
            reasons: vec![reason.into()],
            variant: None,
        }
    }
}

/// Parser configuration: backend-specific textual options. Ordered, so it hashes stably for
/// cache keys (spec section 6.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct ParserConfig {
    pub options: BTreeMap<String, String>,
}

impl ParserConfig {
    pub fn with(mut self, key: &str, value: &str) -> Self {
        self.options.insert(key.to_owned(), value.to_owned());
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }

    /// Rejects unknown options: a typo must not go unnoticed.
    pub fn reject_unknown(&self, backend: &str, known: &[&str]) -> Result<()> {
        match self.options.keys().find(|k| !known.contains(&k.as_str())) {
            Some(key) => Err(Error::InvalidQuery(format!(
                "unknown option `{key}` for format `{backend}` (known: {})",
                known.join(", ")
            ))),
            None => Ok(()),
        }
    }
}

/// Receives the events of a parser. A borrowed event is only valid during the call.
pub trait EventSink {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()>;
}

/// Stateful parser: it may hold records back (multi-line continuations) and must emit
/// everything in [`EventParser::finish`]. Events must be emitted in increasing
/// `(byte_start, segment)` order.
pub trait EventParser: Send {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()>;
    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()>;
}

/// Format backend, registered statically.
pub trait FormatBackend: Send + Sync {
    fn id(&self) -> &'static str;
    fn version(&self) -> &'static str;
    /// Scores a sample made of complete lines.
    fn probe(&self, sample: &[u8]) -> DetectionResult;
    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>>;
    /// For the events this backend marks `search_fields`: the decoded message of one event,
    /// computed from its own bytes, which search matches with the attribute values. (An OTLP
    /// record's bytes do not hold its resource and scope, so it cannot be parsed again
    /// alone.)
    fn search_message(&self, _raw: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

/// The backend that built an index, kept with it to locate messages at query time.
#[derive(Clone)]
pub struct IndexFormat(pub Arc<dyn FormatBackend>);

impl fmt::Debug for IndexFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.id())
    }
}

impl PartialEq for IndexFormat {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }
}

/// How the backend was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    Explicit,
    Detected,
    /// A non-binding hint (for example from the command that produced the output) was
    /// confirmed by the content.
    Hinted,
    /// No confident candidate: generic text, reported as a warning.
    Fallback,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: &'static str,
    pub version: &'static str,
    pub detection: DetectionResult,
}

/// Selected backend, with every evaluated candidate.
#[derive(Clone)]
pub struct Selection {
    pub backend: Arc<dyn FormatBackend>,
    pub mode: SelectionMode,
    pub candidates: Vec<Candidate>,
    pub warning: Option<String>,
}

impl fmt::Debug for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Selection")
            .field("backend", &self.backend.id())
            .field("mode", &self.mode)
            .field("candidates", &self.candidates)
            .field("warning", &self.warning)
            .finish()
    }
}

/// Automatic selection thresholds (spec section 5.1).
#[derive(Debug, Clone, Copy)]
pub struct DetectionThresholds {
    pub min_score: f32,
    pub min_margin: f32,
    /// Minimum score for a hinted format to be accepted without the margin rule.
    pub min_hint_score: f32,
}

impl Default for DetectionThresholds {
    fn default() -> Self {
        Self {
            min_score: 0.5,
            min_margin: 0.15,
            min_hint_score: 0.3,
        }
    }
}

/// Fallback backend, always registered by [`FormatRegistry::with_builtin`].
pub const FALLBACK_FORMAT: &str = text::TEXT_FORMAT_ID;

/// Backend registry.
#[derive(Clone)]
pub struct FormatRegistry {
    backends: Vec<Arc<dyn FormatBackend>>,
    pub thresholds: DetectionThresholds,
}

impl fmt::Debug for FormatRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<_> = self.backends.iter().map(|b| b.id()).collect();
        f.debug_struct("FormatRegistry")
            .field("backends", &ids)
            .finish()
    }
}

impl FormatRegistry {
    /// Empty registry (tests, custom integrations).
    pub fn empty() -> Self {
        Self {
            backends: Vec::new(),
            thresholds: DetectionThresholds::default(),
        }
    }

    /// Registry with the built-in backends: generic text, Android logcat, JSON Lines,
    /// journald JSON, syslog, Chromium, FFmpeg, Docker json-file, Kubernetes CRI and Windows
    /// events (XML and JSON), OpenTelemetry logs (OTLP JSON), compiler diagnostics, test
    /// reports (Rust test harness, CTest, JUnit XML), Cargo/rustc JSON messages and FFmpeg's
    /// `-progress` output.
    pub fn with_builtin() -> Self {
        let mut registry = Self::empty();
        for backend in [
            Arc::new(text::TextBackend) as Arc<dyn FormatBackend>,
            Arc::new(logcat::LogcatBackend),
            Arc::new(jsonl::JsonlBackend),
            Arc::new(journald::JournaldBackend),
            Arc::new(syslog::SyslogBackend),
            Arc::new(chromium::ChromiumBackend),
            Arc::new(ffmpeg::FfmpegBackend),
            Arc::new(docker::DockerBackend),
            Arc::new(cri::CriBackend),
            Arc::new(winevt::WinevtBackend),
            Arc::new(winevt::WinevtJsonBackend),
            Arc::new(otlp::OtlpBackend),
            Arc::new(diagnostics::DiagnosticsBackend),
            Arc::new(libtest::LibtestBackend),
            Arc::new(ctest::CtestBackend),
            Arc::new(junit::JunitBackend),
            Arc::new(cargo_json::CargoJsonBackend),
            Arc::new(ffmpeg_progress::FfmpegProgressBackend),
        ] {
            registry
                .register(backend)
                .expect("built-in backends have unique ids");
        }
        registry
    }

    pub fn register(&mut self, backend: Arc<dyn FormatBackend>) -> Result<()> {
        if self.get(backend.id()).is_some() {
            return Err(Error::Conflict(format!(
                "format `{}` is already registered",
                backend.id()
            )));
        }
        self.backends.push(backend);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn FormatBackend>> {
        self.backends.iter().find(|b| b.id() == id).cloned()
    }

    pub fn ids(&self) -> Vec<&'static str> {
        self.backends.iter().map(|b| b.id()).collect()
    }

    /// Every backend as `id@version`: part of the index cache key, so that a mapping file
    /// added, removed or changed (its version is its digest) never reuses a stale index.
    pub fn fingerprint(&self) -> String {
        self.backends
            .iter()
            .map(|b| format!("{}@{}", b.id(), b.version()))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Scores every backend; sorted by decreasing score, then by id.
    pub fn detect(&self, sample: &[u8]) -> Vec<Candidate> {
        let mut candidates: Vec<Candidate> = self
            .backends
            .iter()
            .map(|b| Candidate {
                id: b.id(),
                version: b.version(),
                detection: b.probe(sample),
            })
            .collect();
        candidates.sort_by(|a, b| {
            b.detection
                .score
                .total_cmp(&a.detection.score)
                .then_with(|| a.id.cmp(b.id))
        });
        candidates
    }

    /// Chooses a backend without a hint. See [`FormatRegistry::select_with_hint`].
    pub fn select(&self, sample: &[u8], explicit: Option<&str>) -> Result<Selection> {
        self.select_with_hint(sample, explicit, None)
    }

    /// Chooses a backend:
    /// 1. `explicit` wins if given (unknown id is an error);
    /// 2. a non-binding `hint` is used if the content scores at least `min_hint_score` for
    ///    it and no other structured format scores higher;
    /// 3. otherwise detection with score and margin thresholds;
    /// 4. otherwise the generic text fallback, with a warning.
    pub fn select_with_hint(
        &self,
        sample: &[u8],
        explicit: Option<&str>,
        hint: Option<&str>,
    ) -> Result<Selection> {
        let candidates = self.detect(sample);
        if let Some(id) = explicit {
            let backend = self.get(id).ok_or_else(|| {
                Error::UnsupportedFormat(format!(
                    "unknown format `{id}` (available: {})",
                    self.ids().join(", ")
                ))
            })?;
            return Ok(Selection {
                backend,
                mode: SelectionMode::Explicit,
                candidates,
                warning: None,
            });
        }
        let structured: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| c.id != FALLBACK_FORMAT)
            .collect();
        let best = structured.first().copied();

        if let Some(hint) = hint
            && let Some(hinted) = structured.iter().find(|c| c.id == hint)
            && hinted.detection.score >= self.thresholds.min_hint_score
            && best.is_some_and(|b| b.detection.score <= hinted.detection.score)
            && let Some(backend) = self.get(hinted.id)
        {
            return Ok(Selection {
                backend,
                mode: SelectionMode::Hinted,
                candidates,
                warning: None,
            });
        }

        if let Some(best) = best {
            let runner_up = structured.get(1).map_or(0.0, |r| r.detection.score);
            let margin = best.detection.score - runner_up;
            if best.detection.score >= self.thresholds.min_score
                && margin >= self.thresholds.min_margin
            {
                let backend = self
                    .get(best.id)
                    .ok_or_else(|| Error::Internal("registry lost a backend".into()))?;
                return Ok(Selection {
                    backend,
                    mode: SelectionMode::Detected,
                    candidates,
                    warning: None,
                });
            }
        }
        let backend = self.get(FALLBACK_FORMAT).ok_or_else(|| {
            Error::UnsupportedFormat(
                "no format matched and the text fallback is not registered".into(),
            )
        })?;
        let warning = match best {
            Some(b) => format!(
                "no format detected with enough confidence (best: {} at {:.2}); using generic text. Choose a format explicitly to override.",
                b.id, b.detection.score
            ),
            None => "using generic text (no structured format registered)".to_owned(),
        };
        Ok(Selection {
            backend,
            mode: SelectionMode::Fallback,
            candidates,
            warning: Some(warning),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logscope_model::{LineRange, ParseQuality};

    /// Test backend: recognises lines starting with `FAKE `.
    struct FakeBackend {
        id: &'static str,
        score: f32,
    }

    struct FakeParser;

    impl EventParser for FakeParser {
        fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
            let mut event = ParsedEvent::text(
                record.span,
                LineRange::single(record.line),
                record.bytes,
                ParseQuality::Full,
            );
            event.component = Some("fake");
            out.accept(&event)
        }
        fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
            Ok(())
        }
    }

    impl FormatBackend for FakeBackend {
        fn id(&self) -> &'static str {
            self.id
        }
        fn version(&self) -> &'static str {
            "0"
        }
        fn probe(&self, sample: &[u8]) -> DetectionResult {
            if sample.starts_with(b"FAKE ") {
                DetectionResult::new(self.score, "starts with FAKE")
            } else {
                DetectionResult::new(0.0, "no FAKE prefix")
            }
        }
        fn create_parser(&self, _config: &ParserConfig) -> Result<Box<dyn EventParser>> {
            Ok(Box::new(FakeParser))
        }
    }

    fn registry_with(backends: &[(&'static str, f32)]) -> FormatRegistry {
        let mut r = FormatRegistry::with_builtin();
        for (id, score) in backends {
            r.register(Arc::new(FakeBackend { id, score: *score }))
                .unwrap();
        }
        r
    }

    #[test]
    fn builtin_backends_are_registered() {
        assert_eq!(
            FormatRegistry::with_builtin().ids(),
            [
                "text",
                "logcat",
                "jsonl",
                "journald",
                "syslog",
                "chromium",
                "ffmpeg",
                "docker",
                "cri",
                "winevt",
                "winevt-json",
                "otlp",
                "diagnostics",
                "libtest",
                "ctest",
                "junit",
                "cargo-json",
                "ffmpeg-progress"
            ]
        );
    }

    #[test]
    fn detects_confident_backend() {
        let r = registry_with(&[("fake", 0.9)]);
        let s = r.select(b"FAKE line\n", None).unwrap();
        assert_eq!(s.backend.id(), "fake");
        assert_eq!(s.mode, SelectionMode::Detected);
        assert!(s.warning.is_none());
    }

    #[test]
    fn falls_back_with_warning_when_ambiguous_or_weak() {
        let ambiguous = registry_with(&[("fake_a", 0.8), ("fake_b", 0.75)]);
        let s = ambiguous.select(b"FAKE line\n", None).unwrap();
        assert_eq!(s.mode, SelectionMode::Fallback);
        assert_eq!(s.backend.id(), FALLBACK_FORMAT);
        assert!(s.warning.as_deref().unwrap().contains("fake_a"));

        let weak = registry_with(&[("fake", 0.3)]);
        assert_eq!(
            weak.select(b"FAKE x\n", None).unwrap().mode,
            SelectionMode::Fallback
        );
    }

    #[test]
    fn hint_resolves_ambiguity_but_never_overrides_content() {
        let ambiguous = registry_with(&[("fake_a", 0.8), ("fake_b", 0.8)]);
        let s = ambiguous
            .select_with_hint(b"FAKE line\n", None, Some("fake_b"))
            .unwrap();
        assert_eq!((s.backend.id(), s.mode), ("fake_b", SelectionMode::Hinted));

        // Hinted format absent from the content: detection or fallback, never the hint.
        let r = registry_with(&[("fake", 0.9)]);
        let s = r.select_with_hint(b"plain\n", None, Some("fake")).unwrap();
        assert_eq!(s.mode, SelectionMode::Fallback);

        // Another format clearly matches better: the hint is ignored.
        let r = registry_with(&[("strong", 0.95), ("weak", 0.4)]);
        let s = r.select_with_hint(b"FAKE x\n", None, Some("weak")).unwrap();
        assert_eq!(s.backend.id(), "strong");
    }

    #[test]
    fn explicit_override_and_unknown_format() {
        let r = registry_with(&[("fake", 0.9)]);
        let s = r.select(b"FAKE line\n", Some("text")).unwrap();
        assert_eq!(s.backend.id(), "text");
        assert_eq!(s.mode, SelectionMode::Explicit);
        let err = r.select(b"x", Some("nope")).unwrap_err();
        assert_eq!(err.code(), "UNSUPPORTED_FORMAT");
    }

    #[test]
    fn specialised_json_lines_beat_generic_jsonl() {
        let r = FormatRegistry::with_builtin();
        let otlp = concat!(
            r#"{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"body":{"stringValue":"a"}}]}]}]}"#,
            "\n",
            r#"{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"body":{"stringValue":"b"}}]}]}]}"#,
            "\n"
        );
        assert_eq!(
            r.select(otlp.as_bytes(), None).unwrap().backend.id(),
            "otlp"
        );
        let cargo = concat!(
            r#"{"reason":"compiler-message","message":{"level":"warning","message":"m","spans":[]}}"#,
            "\n",
            r#"{"reason":"build-finished","success":true}"#,
            "\n"
        );
        assert_eq!(
            r.select(cargo.as_bytes(), None).unwrap().backend.id(),
            "cargo-json"
        );
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let mut r = FormatRegistry::with_builtin();
        assert!(r.register(Arc::new(text::TextBackend)).is_err());
    }

    #[test]
    fn unknown_parser_options_are_rejected() {
        let config = ParserConfig::default().with("continuaton", "indented");
        assert!(config.reject_unknown("text", &["continuation"]).is_err());
    }
}
