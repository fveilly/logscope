//! Core of the LogScope engine.
//!
//! - [`code`]: read-only source code search in the allowed roots, with Git versions.
//! - [`ingest`]: sources, immutable snapshots, framing into records, pipeline.
//! - [`formats`]: format backend contracts, registry, detection, text/logcat/JSONL backends.
//! - [`store`]: columnar event index, its persistence, and the simple M1 reference store.
//! - [`engine`]: services shared by the adapters (open, search, overview, evidence).
//! - [`render`]: the only output path to a client (byte cap, token estimate, redaction).
//!
//! The `profiles` module and relevance ranking arrive in M4 (spec section 3.1).

pub mod code;
pub mod config;
pub mod engine;
pub mod formats;
pub mod ingest;
pub mod profiles;
pub mod render;
pub mod store;

/// Schema version of the data serialised by this component.
pub const SCHEMA_VERSION: u32 = 1;
