//! Core of the LogScope engine.
//!
//! - [`ingest`]: sources, immutable snapshots, framing into records, pipeline.
//! - [`formats`]: format backend contracts, registry, detection, text/logcat/JSONL backends.
//! - [`store`]: event storage. M1 provides a simple in-memory store; the columnar index
//!   arrives in M3.
//!
//! The `engine`, `profiles` and `render` modules arrive from M3 (spec section 3.1).

pub mod formats;
pub mod ingest;
pub mod store;

/// Schema version of the data serialised by this component.
pub const SCHEMA_VERSION: u32 = 1;
