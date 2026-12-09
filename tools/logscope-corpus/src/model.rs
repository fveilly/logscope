//! Shared types: generated records, evidence roles and annotations.

use serde::Serialize;

/// Role of a record injected into an incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Evidence needed for the diagnosis (counted in the evidence recall).
    Essential,
    /// Useful but non-essential context.
    Supporting,
    /// A consequence of the problem, not its cause.
    Consequence,
    /// Misleading signal, with no causal link to the incident.
    Distractor,
}

/// Content of a record.
#[derive(Debug, Clone)]
pub enum Body {
    Logcat {
        pid: u32,
        tid: u32,
        level: char,
        tag: String,
        msg: String,
    },
    /// Complete JSON object, serialised on one line (sorted keys, hence deterministic).
    Json(serde_json::Value),
    /// Raw line (logcat buffer separators, for example).
    Raw(String),
    /// Line of another format, with the time placeholders of `Clock::fill`. `component` is
    /// what the format's backend reads as the component (empty when it has none).
    Line { component: String, text: String },
    /// Like `Line`, without a line terminator: the next record continues the same line
    /// (the `<Event>` elements of a wevtutil export, for example).
    Inline { component: String, text: String },
}

/// A record timestamped in milliseconds since the start of the incident.
#[derive(Debug, Clone)]
pub struct Record {
    pub t_ms: u64,
    pub body: Body,
    pub annotation: Option<(Role, String)>,
}

impl Record {
    pub fn noise(t_ms: u64, body: Body) -> Self {
        Self {
            t_ms,
            body,
            annotation: None,
        }
    }

    pub fn component(&self) -> String {
        match &self.body {
            Body::Logcat { tag, .. } => tag.clone(),
            Body::Json(v) => v
                .get("logger")
                .and_then(|l| l.as_str())
                .unwrap_or_default()
                .to_owned(),
            Body::Raw(_) => String::new(),
            Body::Line { component, .. } | Body::Inline { component, .. } => component.clone(),
        }
    }
}

/// Annotated evidence, located exactly in the generated file.
#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    /// Line number (starting at 1) of the record.
    pub line: u64,
    /// Byte offset of the start of the record: its line, or its element inside the line.
    pub byte_offset: u64,
    /// Length of the record, without the `\n`.
    pub byte_len: u64,
    pub component: String,
    pub role: Role,
    pub summary: String,
    /// File holding the record, when it is not the incident's log (a companion log).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// Annotation of an incident. It is written to a directory separate from the logs and must
/// never be given to the system under test (spec section 15.1).
#[derive(Debug, Clone, Serialize)]
pub struct Annotation {
    pub id: String,
    /// `development` or `holdout` (ADR-0060).
    pub split: String,
    pub title: String,
    pub format: String,
    pub log_file: String,
    /// Healthy run of the same scenario, given with the log (agentic pair variants only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_file: Option<String>,
    /// Another log of the same incident, given with the log (hard incidents, ADR-0082).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion_file: Option<String>,
    /// What the prompt says of the companion log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion_note: Option<String>,
    pub question: String,
    /// `conclusive` or `inconclusive`.
    pub status: String,
    pub expected_cause: String,
    pub alternatives: Vec<String>,
    pub relevant_components: Vec<String>,
    pub distractor_components: Vec<String>,
    /// Components absent from every planned profile (recall of unknown tags).
    pub unknown_to_profiles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_position_ms: Option<u64>,
    /// Naive grep queries derived from the question only, used by the baseline.
    pub naive_queries: Vec<String>,
    pub line_count: u64,
    pub byte_count: u64,
    pub evidence: Vec<Evidence>,
}
