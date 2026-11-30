//! Modèle canonique, identifiants, erreurs et capacités de LogScope.
//!
//! M0 : squelette. Le contenu (`ParsedEvent`, `EventTime`, `EventId`, ...) arrive en M1 ;
//! voir `docs/LogScope-Technical-Design-v0.3.md` section 4 et les ADR 0002 et 0003.

/// Version du schéma des données sérialisées de ce composant.
pub const SCHEMA_VERSION: u32 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn schema_version_is_unreleased() {
        assert_eq!(super::SCHEMA_VERSION, 0);
    }
}
