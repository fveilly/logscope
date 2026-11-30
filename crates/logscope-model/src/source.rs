//! Description des sources (spec sections 2 et 5).
//!
//! Toute source finie se matérialise en un snapshot immuable avant parsing : fichier régulier
//! vérifié, stdin copié dans un spool, flux de processus déjà capturé. L'ouverture d'une source
//! de processus ne relance jamais le processus.

use serde::{Deserialize, Serialize};

use crate::ids::CaptureId;
use crate::process::StreamKind;

/// Nature d'une source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceKind {
    File,
    Stdin,
    /// Flux stdout ou stderr d'une capture `logscope run` déjà terminée.
    ProcessStream {
        capture: CaptureId,
        stream: StreamKind,
    },
}

/// Ce qu'une source permet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCapabilities {
    /// Lecture par offsets après matérialisation.
    pub random_access: bool,
    /// La source a une fin connue.
    pub finite: bool,
    /// La source continue de produire des données (collecte live, M12).
    pub live: bool,
}

impl SourceCapabilities {
    pub const FINITE_SNAPSHOT: Self = Self {
        random_access: true,
        finite: true,
        live: false,
    };
}

/// Descripteur d'une source. `display_name` est destiné aux sorties et doit déjà être
/// redacted par l'appelant (pas de chemin sensible en clair).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDescriptor {
    pub kind: SourceKind,
    pub display_name: String,
}
