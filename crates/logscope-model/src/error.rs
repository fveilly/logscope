//! Shared typed errors (spec section 10.2).
//!
//! No error message ever includes the raw content of a log line automatically.

use std::path::PathBuf;

/// LogScope result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// LogScope error. The stable code exposed to clients is given by [`Error::code`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid query: {0}")]
    InvalidQuery(String),
    #[error("invalid identifier: {0}")]
    InvalidId(String),
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("source changed: {0}")]
    SourceChanged(String),
    #[error("event not found: {0}")]
    EventNotFound(String),
    #[error("clocks are not aligned: {0}")]
    ClockUnaligned(String),
    #[error("budget exhausted: {used} of {limit} estimated tokens used")]
    BudgetExhausted { used: u64, limit: u64 },
    #[error("resource limit reached: {0}")]
    ResourceLimit(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("stale cursor")]
    StaleCursor,
    #[error("expired: {0}")]
    Expired(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("registry error: {0}")]
    Registry(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl Error {
    /// Stable code, independent of the message.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidQuery(_) => "INVALID_QUERY",
            Error::InvalidId(_) => "INVALID_ID",
            Error::UnsupportedFormat(_) => "UNSUPPORTED_FORMAT",
            Error::SourceChanged(_) => "SOURCE_CHANGED",
            Error::EventNotFound(_) => "EVENT_NOT_FOUND",
            Error::ClockUnaligned(_) => "CLOCK_UNALIGNED",
            Error::BudgetExhausted { .. } => "BUDGET_EXHAUSTED",
            Error::ResourceLimit(_) => "RESOURCE_LIMIT",
            Error::PermissionDenied(_) => "PERMISSION_DENIED",
            Error::Cancelled => "CANCELLED",
            Error::StaleCursor => "STALE_CURSOR",
            Error::Expired(_) => "EXPIRED",
            Error::NotFound(_) => "NOT_FOUND",
            Error::Conflict(_) => "CONFLICT",
            Error::Io { .. } => "IO_ERROR",
            Error::Registry(_) => "REGISTRY_ERROR",
            Error::Internal(_) => "INTERNAL",
        }
    }

    /// Builds an I/O error attached to a path.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        assert_eq!(Error::Cancelled.code(), "CANCELLED");
        assert_eq!(
            Error::BudgetExhausted { used: 2, limit: 1 }.code(),
            "BUDGET_EXHAUSTED"
        );
        assert_eq!(Error::SourceChanged("x".into()).code(), "SOURCE_CHANGED");
    }
}
