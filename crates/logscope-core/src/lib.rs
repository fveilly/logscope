//! Cœur du moteur : ingestion, formats, stockage, requêtes, profils et rendu.
//!
//! M0 : squelette. Les modules `ingest`, `formats`, `store`, `engine`, `profiles` et `render`
//! sont introduits à partir de M1 (spec section 3.1, ADR 0001). `render` sera le seul chemin
//! de sortie vers un client (budget, redaction, sérialisation).

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn schema_version_is_unreleased() {
        assert_eq!(super::SCHEMA_VERSION, 0);
    }
}
