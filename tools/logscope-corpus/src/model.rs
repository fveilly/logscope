//! Types communs : enregistrements générés, rôles des preuves et annotations.

use serde::Serialize;

/// Rôle d'un enregistrement injecté dans un incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Preuve nécessaire au diagnostic (comptée dans l'evidence recall).
    Essential,
    /// Contexte utile mais non indispensable.
    Supporting,
    /// Conséquence du problème, pas sa cause.
    Consequence,
    /// Signal trompeur, sans lien causal avec l'incident.
    Distractor,
}

/// Contenu d'un enregistrement.
#[derive(Debug, Clone)]
pub enum Body {
    Logcat {
        pid: u32,
        tid: u32,
        level: char,
        tag: String,
        msg: String,
    },
    /// Objet JSON complet, sérialisé sur une ligne (clés triées, donc déterministe).
    Json(serde_json::Value),
    /// Ligne brute (séparateurs de buffer logcat, par exemple).
    Raw(String),
}

/// Un enregistrement daté en millisecondes depuis le début de l'incident.
#[derive(Debug, Clone)]
pub struct Record {
    pub t_ms: u64,
    pub body: Body,
    pub annotation: Option<(Role, String)>,
}

impl Record {
    pub fn noise(t_ms: u64, body: Body) -> Self {
        Self {
            t_ms,
            body,
            annotation: None,
        }
    }

    pub fn component(&self) -> String {
        match &self.body {
            Body::Logcat { tag, .. } => tag.clone(),
            Body::Json(v) => v
                .get("logger")
                .and_then(|l| l.as_str())
                .unwrap_or_default()
                .to_owned(),
            Body::Raw(_) => String::new(),
        }
    }
}

/// Preuve annotée, localisée exactement dans le fichier généré.
#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    /// Numéro de ligne (à partir de 1).
    pub line: u64,
    /// Offset d'octet du début de la ligne.
    pub byte_offset: u64,
    /// Longueur de la ligne, sans le `\n`.
    pub byte_len: u64,
    pub component: String,
    pub role: Role,
    pub summary: String,
}

/// Annotation d'un incident. Elle est écrite dans un répertoire distinct des logs et ne doit
/// jamais être fournie au système évalué (spec section 15.1).
#[derive(Debug, Clone, Serialize)]
pub struct Annotation {
    pub id: String,
    pub title: String,
    pub format: String,
    pub log_file: String,
    pub question: String,
    /// `conclusive` ou `inconclusive`.
    pub status: String,
    pub expected_cause: String,
    pub alternatives: Vec<String>,
    pub relevant_components: Vec<String>,
    pub distractor_components: Vec<String>,
    /// Composants absents de tous les profils prévus (rappel des tags inconnus).
    pub unknown_to_profiles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_position_ms: Option<u64>,
    /// Requêtes grep naïves dérivées de la seule question, utilisées par la baseline.
    pub naive_queries: Vec<String>,
    pub line_count: u64,
    pub byte_count: u64,
    pub evidence: Vec<Evidence>,
}
