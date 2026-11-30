//! Événement produit par un parser (spec section 4.1).
//!
//! `ParsedEvent<'a>` emprunte les octets du chunk ou du tampon du parser : il ne survit pas à
//! l'appel `EventSink::accept`. Le stockage colonnaire interné (M3) copie ce qu'il conserve.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::severity::Severity;
use crate::time::EventTime;

/// Plage d'octets d'un enregistrement dans le snapshot décodé, terminaison de ligne exclue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawSpan {
    pub byte_start: u64,
    pub byte_len: u32,
    /// 0 si l'enregistrement n'est pas segmenté ; sinon rang du segment d'une ligne trop longue.
    pub segment: u16,
}

impl RawSpan {
    pub fn byte_end(&self) -> u64 {
        self.byte_start + u64::from(self.byte_len)
    }
}

/// Lignes d'origine (numérotées à partir de 1, bornes incluses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u64,
    pub end: u64,
}

impl LineRange {
    pub fn single(line: u64) -> Self {
        Self {
            start: line,
            end: line,
        }
    }
}

/// Valeur d'attribut typée, empruntée.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AttrValue<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
}

/// Qualité du parsing d'un événement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseQuality {
    /// Tous les champs attendus par le format ont été reconnus.
    Full,
    /// Format reconnu mais certains champs manquent ou sont invalides.
    Partial,
    /// Enregistrement non reconnu par le format, conservé comme texte.
    Unparsed,
    /// Backend de repli (texte générique) : aucun champ structuré attendu.
    Fallback,
}

/// Événement normalisé produit par un parser.
#[derive(Debug, Clone)]
pub struct ParsedEvent<'a> {
    pub raw: RawSpan,
    pub lines: LineRange,
    /// Octets bruts couverts par `raw` (terminaisons internes comprises pour un groupe).
    pub raw_bytes: &'a [u8],
    pub time: EventTime,
    pub severity: Option<Severity>,
    pub native_severity: Option<&'a str>,
    pub component: Option<&'a str>,
    pub process_id: Option<u32>,
    pub thread_id: Option<u32>,
    pub process_name: Option<&'a str>,
    pub thread_name: Option<&'a str>,
    /// Message, relatif à `raw_bytes`.
    pub message: Range<u32>,
    pub attributes: &'a [(&'a str, AttrValue<'a>)],
    pub parse_quality: ParseQuality,
}

impl<'a> ParsedEvent<'a> {
    /// Événement minimal : tout l'enregistrement est le message, aucun champ structuré.
    pub fn text(
        raw: RawSpan,
        lines: LineRange,
        raw_bytes: &'a [u8],
        quality: ParseQuality,
    ) -> Self {
        Self {
            raw,
            lines,
            raw_bytes,
            time: EventTime::Unknown,
            severity: None,
            native_severity: None,
            component: None,
            process_id: None,
            thread_id: None,
            process_name: None,
            thread_name: None,
            message: 0..raw.byte_len,
            attributes: &[],
            parse_quality: quality,
        }
    }

    /// Octets du message.
    pub fn message_bytes(&self) -> &'a [u8] {
        let start = self.message.start as usize;
        let end = (self.message.end as usize).min(self.raw_bytes.len());
        &self.raw_bytes[start.min(end)..end]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_event_covers_whole_record() {
        let bytes = b"hello world";
        let raw = RawSpan {
            byte_start: 7,
            byte_len: bytes.len() as u32,
            segment: 0,
        };
        let event = ParsedEvent::text(raw, LineRange::single(2), bytes, ParseQuality::Fallback);
        assert_eq!(event.message_bytes(), bytes);
        assert_eq!(event.raw.byte_end(), 18);
        assert_eq!(event.time, EventTime::Unknown);
    }
}
