//! LogScope canonical model: identifiers, time, events, sources, captures, errors.
//!
//! This crate depends on no concrete format and no storage (ADR-0001). It defines the
//! contracts shared by ingestion, formats, the registry and the adapters.
//! References: spec `docs/LogScope-Technical-Design-v0.4.md` section 4, ADR-0002 and ADR-0003.

pub mod cancel;
pub mod error;
pub mod event;
pub mod ids;
pub mod process;
pub mod severity;
pub mod source;
pub mod time;

pub use cancel::CancelToken;
pub use error::{Error, Result};
pub use event::{AttrValue, LineRange, ParseQuality, ParsedEvent, RawSpan};
pub use ids::{CaptureId, EventId, EventRef, InvestigationId, SnapshotId};
pub use severity::Severity;
pub use time::{ClockId, EventTime, PartialTime, RolloverTracker};

/// Schema version of the data serialised by this component.
pub const SCHEMA_VERSION: u32 = 1;
