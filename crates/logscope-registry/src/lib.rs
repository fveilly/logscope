//! Registre local interprocessus (SQLite) : investigations, captures, budget, associations.
//!
//! M0 : squelette. Implémentation en M1 (spec sections 9.3 et 11.6, ADR 0006).

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn schema_version_is_unreleased() {
        assert_eq!(super::SCHEMA_VERSION, 0);
    }
}
