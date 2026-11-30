//! Contrats de capture de processus (spec sections 4.2.1 et 11.4).
//!
//! Le manifeste décrit une exécution déjà terminée de `logscope run`. Il distingue le succès
//! d'exécution du processus, la complétude de la capture et l'état d'indexation : aucun des
//! trois n'implique les autres.

use serde::{Deserialize, Serialize};

use crate::ids::{CaptureId, InvestigationId, SnapshotId};

/// Version du schéma de manifeste. Incrémentée à chaque changement incompatible.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

/// Résultat natif du processus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProcessOutcome {
    /// Fin normale avec le code natif.
    Exited { code: i32 },
    /// Terminaison par signal (Unix) ou code de terminaison traduit (Windows).
    Signaled { signal: i32, description: String },
    /// Arrêt après dépassement du délai configuré.
    TimedOut { after_ms: u64 },
    /// Annulation demandée par l'utilisateur ou le client.
    Cancelled,
    /// Le programme n'a pas pu démarrer.
    FailedToStart { reason: String },
    /// Exécution en cours ou état inconnu (manifeste écrit avant la fin).
    Unknown,
}

/// Complétude de la capture d'un flux ou d'une exécution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureCompleteness {
    /// Tous les octets émis ont été capturés.
    Complete,
    /// Capture partielle : motifs et plages connues.
    Partial {
        reasons: Vec<String>,
        missing_ranges: Vec<ByteRange>,
    },
    /// Complétude non prouvée (par exemple sortie importée par un hook).
    Unknown,
    /// Aucune donnée disponible.
    Unavailable { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

/// Invocation telle qu'affichable : arguments et chemins déjà redacted, aucun environnement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedInvocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
}

/// Un flux capturé, figé en snapshot. La séquence de réception reflète l'ordre d'observation
/// par le collecteur, pas l'ordre exact des écritures du processus entre les deux flux.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCapture {
    pub stream: StreamKind,
    pub snapshot: Option<SnapshotId>,
    pub bytes: u64,
    pub chunks: u64,
    /// Séquence de réception globale (deux flux confondus) du premier et du dernier chunk.
    pub first_receive_seq: Option<u64>,
    pub last_receive_seq: Option<u64>,
    pub completeness: CaptureCompleteness,
}

/// Manifeste versionné d'une capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureManifest {
    pub schema_version: u32,
    pub capture_id: CaptureId,
    pub investigation_id: Option<InvestigationId>,
    pub invocation: RedactedInvocation,
    pub started_at_unix_ms: i64,
    pub finished_at_unix_ms: Option<i64>,
    pub outcome: ProcessOutcome,
    pub streams: Vec<StreamCapture>,
    pub completeness: CaptureCompleteness,
}

impl CaptureManifest {
    /// Succès d'exécution au sens du processus (code 0), indépendamment de la capture.
    pub fn process_succeeded(&self) -> bool {
        matches!(self.outcome, ProcessOutcome::Exited { code: 0 })
    }

    pub fn stream(&self, kind: StreamKind) -> Option<&StreamCapture> {
        self.streams.iter().find(|s| s.stream == kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> CaptureManifest {
        CaptureManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            capture_id: CaptureId::from_random([9; 8]),
            investigation_id: None,
            invocation: RedactedInvocation {
                program: "cargo".into(),
                args: vec!["test".into()],
                cwd: "<project>".into(),
            },
            started_at_unix_ms: 1,
            finished_at_unix_ms: Some(2),
            outcome: ProcessOutcome::Exited { code: 101 },
            streams: vec![StreamCapture {
                stream: StreamKind::Stdout,
                snapshot: Some(SnapshotId::from_digest([1; 32])),
                bytes: 429,
                chunks: 1,
                first_receive_seq: Some(0),
                last_receive_seq: Some(0),
                completeness: CaptureCompleteness::Complete,
            }],
            completeness: CaptureCompleteness::Partial {
                reasons: vec!["stderr quota reached".into()],
                missing_ranges: vec![ByteRange { start: 10, end: 20 }],
            },
        }
    }

    #[test]
    fn manifest_roundtrips_and_keeps_outcome_distinct_from_completeness() {
        let m = manifest();
        let json = serde_json::to_string(&m).unwrap();
        let back: CaptureManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
        assert!(!m.process_succeeded());
        assert!(m.stream(StreamKind::Stdout).is_some());
        assert!(m.stream(StreamKind::Stderr).is_none());
        assert!(json.contains("\"kind\":\"exited\""));
    }
}
