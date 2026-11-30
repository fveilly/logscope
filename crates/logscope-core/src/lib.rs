//! Cœur du moteur LogScope.
//!
//! - [`ingest`] : sources, snapshots immuables, découpage en enregistrements, pipeline.
//! - [`formats`] : contrats de backends de format, registry, détection, backend texte.
//! - [`store`] : stockage des événements. M1 fournit un stockage simple en mémoire ; l'index
//!   colonnaire arrive en M3.
//!
//! Les modules `engine`, `profiles` et `render` arrivent à partir de M3 (spec section 3.1).

pub mod formats;
pub mod ingest;
pub mod store;

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 1;
