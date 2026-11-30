//! Source descriptions (spec sections 2 and 5).
//!
//! Every finite source is materialised as an immutable snapshot before parsing: a checked
//! regular file, stdin copied into a spool, an already captured process stream. Opening a
//! process source never runs the process again.

use serde::{Deserialize, Serialize};

use crate::ids::CaptureId;
use crate::process::StreamKind;

/// Kind of source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceKind {
    File,
    Stdin,
    /// stdout or stderr stream of a finished `logscope run` capture.
    ProcessStream {
        capture: CaptureId,
        stream: StreamKind,
    },
}

/// What a source allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCapabilities {
    /// Reading by offsets after materialisation.
    pub random_access: bool,
    /// The source has a known end.
    pub finite: bool,
    /// The source keeps producing data (live collection, M12).
    pub live: bool,
}

impl SourceCapabilities {
    pub const FINITE_SNAPSHOT: Self = Self {
        random_access: true,
        finite: true,
        live: false,
    };
}

/// Source descriptor. `display_name` is meant for outputs and must already be redacted by
/// the caller (no sensitive path in clear).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDescriptor {
    pub kind: SourceKind,
    pub display_name: String,
}
