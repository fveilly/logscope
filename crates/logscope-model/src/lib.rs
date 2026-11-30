//! Modèle canonique de LogScope : identifiants, temps, événements, sources, captures, erreurs.
//!
//! Ce crate ne dépend d'aucun format concret ni d'aucun stockage (ADR-0001). Il fixe les
//! contrats partagés par l'ingestion, les formats, le registre et les adaptateurs.
//! Références : spec `docs/LogScope-Technical-Design-v0.3.md` section 4, ADR-0002 et ADR-0003.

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

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 1;
