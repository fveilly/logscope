//! Ingestion : sources, snapshots, découpage et pipeline (spec section 6.1).

pub mod framing;
pub mod pipeline;
pub mod snapshot;
pub mod source;

pub use framing::{FramingOptions, FramingStats, InputRecord, frame};
pub use pipeline::{IngestOptions, IngestReport, ingest};
pub use snapshot::{QuickKey, Snapshot};
pub use source::{FileSource, LogSource, ProcessStreamSource, StdinSource};
