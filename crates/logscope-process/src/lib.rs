//! Exécution explicite de commandes et capture de stdout/stderr (`logscope run`).
//!
//! M0 : squelette. Implémentation Linux en M5.1, Windows en M6.2 (spec section 11.4, ADR 0007).

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn schema_version_is_unreleased() {
        assert_eq!(super::SCHEMA_VERSION, 0);
    }
}
