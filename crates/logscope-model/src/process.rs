//! Process capture contracts (spec sections 4.2.1 and 11.4).
//!
//! The manifest describes a finished `logscope run` execution. It keeps the process
//! outcome, the capture completeness and the indexing state apart: none of the three
//! implies the others.

use serde::{Deserialize, Serialize};

use crate::ids::{CaptureId, InvestigationId, SnapshotId};

/// Manifest schema version. Incremented on every incompatible change.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

/// Native outcome of the process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProcessOutcome {
    /// Normal exit with the native code.
    Exited { code: i32 },
    /// Terminated by a signal (Unix) or a translated termination code (Windows).
    Signaled { signal: i32, description: String },
    /// Stopped after the configured timeout.
    TimedOut { after_ms: u64 },
    /// Cancelled by the user or the client.
    Cancelled,
    /// The program could not start.
    FailedToStart { reason: String },
    /// Still running or unknown state (manifest written before the end).
    Unknown,
}

/// Completeness of the capture of one stream or of a whole run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureCompleteness {
    /// Every emitted byte was captured.
    Complete,
    /// Partial capture: known reasons and ranges.
    Partial {
        reasons: Vec<String>,
        missing_ranges: Vec<ByteRange>,
    },
    /// Completeness not proven (for example output imported by a hook).
    Unknown,
    /// No data available.
    Unavailable { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

/// Invocation as displayable: arguments and paths already redacted, no environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedInvocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
}

/// One captured stream, frozen as a snapshot. The receive sequence reflects the order in
/// which the collector observed chunks, not the exact write order across both streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCapture {
    pub stream: StreamKind,
    pub snapshot: Option<SnapshotId>,
    pub bytes: u64,
    pub chunks: u64,
    /// Global receive sequence (both streams together) of the first and last chunk.
    pub first_receive_seq: Option<u64>,
    pub last_receive_seq: Option<u64>,
    pub completeness: CaptureCompleteness,
    /// `text`, `binary` or `empty` (M5.1); binary streams are kept but not indexed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<String>,
    /// Format backend that indexed the stream, when indexed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
    /// `ready`, `skipped: <reason>` or `failed: <reason>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_status: Option<String>,
}

/// Versioned manifest of a capture.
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
    /// Format requested or hinted by the command (`adb logcat` -> logcat), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_hint: Option<String>,
    /// What the wrapper printed for the model (M8.1), once rendered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub printed: Option<Printed>,
    /// Run conditions declared by the user (version, device, parameters; M9), redacted.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub conditions: std::collections::BTreeMap<String, String>,
}

/// Size of what the wrapper printed, and whether it was the output itself (smaller than its
/// preview) rather than the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Printed {
    pub bytes: u64,
    pub full_output: bool,
}

impl CaptureManifest {
    /// Process-level success (exit code 0), regardless of the capture.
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
                classification: Some("text".into()),
                backend: Some("text".into()),
                events: Some(12),
                index_status: Some("ready".into()),
            }],
            completeness: CaptureCompleteness::Partial {
                reasons: vec!["stderr quota reached".into()],
                missing_ranges: vec![ByteRange { start: 10, end: 20 }],
            },
            format_hint: None,
            printed: None,
            conditions: Default::default(),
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
