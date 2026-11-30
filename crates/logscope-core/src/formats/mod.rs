//! Backends de format, registry et détection (spec sections 5 et 5.1).
//!
//! Ajouter un format = implémenter [`FormatBackend`] et l'enregistrer dans un
//! [`FormatRegistry`] ; aucun service (classement, requêtes, MCP) n'est modifié.

pub mod text;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use logscope_model::{Error, ParsedEvent, Result};
use serde::Serialize;

use crate::ingest::InputRecord;

/// Résultat d'une sonde de format.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DetectionResult {
    /// Confiance dans [0, 1].
    pub score: f32,
    pub reasons: Vec<String>,
    /// Variante détectée (par exemple `threadtime`).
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

/// Configuration d'un parser : options textuelles propres au backend. Ordonnée, donc
/// hachable de façon stable pour les clés de cache (spec section 6.3).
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

    /// Refuse les options inconnues : une faute de frappe ne doit pas passer inaperçue.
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

/// Reçoit les événements d'un parser. L'événement emprunté n'est valide que pendant l'appel.
pub trait EventSink {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()>;
}

/// Parser à état : il peut retenir des enregistrements (continuations multilignes) et doit
/// tout émettre dans [`EventParser::finish`].
pub trait EventParser: Send {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()>;
    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()>;
}

/// Backend de format, enregistré statiquement.
pub trait FormatBackend: Send + Sync {
    fn id(&self) -> &'static str;
    fn version(&self) -> &'static str;
    /// Évalue un échantillon de lignes complètes.
    fn probe(&self, sample: &[u8]) -> DetectionResult;
    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>>;
}

/// Comment le backend a été choisi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    Explicit,
    Detected,
    /// Aucun candidat suffisamment sûr : texte générique, signalé.
    Fallback,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: &'static str,
    pub version: &'static str,
    pub detection: DetectionResult,
}

/// Choix de backend, avec les candidats évalués.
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

/// Seuils de sélection automatique (spec section 5.1).
#[derive(Debug, Clone, Copy)]
pub struct DetectionThresholds {
    pub min_score: f32,
    pub min_margin: f32,
}

impl Default for DetectionThresholds {
    fn default() -> Self {
        Self {
            min_score: 0.5,
            min_margin: 0.15,
        }
    }
}

/// Identifiant du backend de repli, toujours enregistré par [`FormatRegistry::with_builtin`].
pub const FALLBACK_FORMAT: &str = text::TEXT_FORMAT_ID;

/// Registre des backends.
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
    /// Registre vide (tests, intégrations sur mesure).
    pub fn empty() -> Self {
        Self {
            backends: Vec::new(),
            thresholds: DetectionThresholds::default(),
        }
    }

    /// Registre avec les backends intégrés. M1 : texte générique.
    pub fn with_builtin() -> Self {
        let mut registry = Self::empty();
        registry
            .register(Arc::new(text::TextBackend))
            .expect("builtin backends have unique ids");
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

    /// Évalue tous les backends ; tri par score décroissant puis par identifiant.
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

    /// Choisit un backend : explicite si `explicit` est donné, sinon par détection avec
    /// seuils de score et de marge, sinon repli texte signalé.
    pub fn select(&self, sample: &[u8], explicit: Option<&str>) -> Result<Selection> {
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
        let best = candidates.iter().find(|c| c.id != FALLBACK_FORMAT);
        let runner_up = best.and_then(|b| {
            candidates
                .iter()
                .find(|c| c.id != FALLBACK_FORMAT && c.id != b.id)
        });
        if let Some(best) = best {
            let margin = best.detection.score - runner_up.map_or(0.0, |r| r.detection.score);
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
                "no format detected with enough confidence (best: {} at {:.2}); using generic text. Use --format to choose explicitly.",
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

    /// Backend de test : reconnaît les lignes commençant par `FAKE `.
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
    fn explicit_override_and_unknown_format() {
        let r = registry_with(&[("fake", 0.9)]);
        let s = r.select(b"FAKE line\n", Some("text")).unwrap();
        assert_eq!(s.backend.id(), "text");
        assert_eq!(s.mode, SelectionMode::Explicit);
        let err = r.select(b"x", Some("nope")).unwrap_err();
        assert_eq!(err.code(), "UNSUPPORTED_FORMAT");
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
