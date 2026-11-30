//! Identifiants publics (ADR-0002).
//!
//! - Snapshot : empreinte BLAKE3 (32 octets) du contenu ; forme publique courte = 12 hex.
//! - Événement : `<snapshot>:<offset>[.<segment>]`, indépendant du parser et de sa config.
//! - Investigation et capture : `inv_`/`cap_` + 16 hex aléatoires (générés par le registre).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Error, Result};

/// Longueur minimale du préfixe public d'un snapshot (en caractères hexadécimaux).
pub const SNAPSHOT_PREFIX_LEN: usize = 12;

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_lower_hex(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Empreinte de contenu d'un snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SnapshotId([u8; 32]);

impl SnapshotId {
    pub fn from_digest(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Empreinte complète (64 hex).
    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    /// Forme publique courte (12 hex). Le registre l'allonge en cas de collision.
    pub fn short(&self) -> String {
        hex(&self.0[..SNAPSHOT_PREFIX_LEN / 2])
    }

    /// Vrai si `prefix` (hex minuscule) est un préfixe de l'empreinte complète.
    pub fn matches_prefix(&self, prefix: &str) -> bool {
        self.to_hex().starts_with(prefix)
    }

    pub fn parse_hex(s: &str) -> Result<Self> {
        if s.len() != 64 || !is_lower_hex(s) {
            return Err(Error::InvalidId(format!(
                "snapshot digest must be 64 lowercase hex chars, got {} chars",
                s.len()
            )));
        }
        let mut out = [0u8; 32];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            let text = std::str::from_utf8(chunk)
                .map_err(|_| Error::InvalidId("snapshot digest".into()))?;
            out[i] = u8::from_str_radix(text, 16)
                .map_err(|_| Error::InvalidId("snapshot digest".into()))?;
        }
        Ok(Self(out))
    }
}

impl fmt::Debug for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SnapshotId({})", self.short())
    }
}

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short())
    }
}

impl Serialize for SnapshotId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for SnapshotId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        SnapshotId::parse_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Identifiant complet d'un événement, résolu contre un snapshot connu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId {
    pub snapshot: SnapshotId,
    pub byte_start: u64,
    pub segment: u16,
}

impl EventId {
    pub fn new(snapshot: SnapshotId, byte_start: u64, segment: u16) -> Self {
        Self {
            snapshot,
            byte_start,
            segment,
        }
    }

    /// Référence textuelle équivalente (préfixe court).
    pub fn to_ref(&self) -> EventRef {
        EventRef {
            snapshot_prefix: self.snapshot.short(),
            byte_start: self.byte_start,
            segment: self.segment,
        }
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_ref(), f)
    }
}

/// Référence d'événement telle qu'écrite par un client : préfixe de snapshot non résolu.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventRef {
    pub snapshot_prefix: String,
    pub byte_start: u64,
    pub segment: u16,
}

impl EventRef {
    /// Vrai si cette référence désigne `id`.
    pub fn designates(&self, id: &EventId) -> bool {
        self.byte_start == id.byte_start
            && self.segment == id.segment
            && id.snapshot.matches_prefix(&self.snapshot_prefix)
    }
}

impl fmt::Display for EventRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.snapshot_prefix, self.byte_start)?;
        if self.segment > 0 {
            write!(f, ".{}", self.segment)?;
        }
        Ok(())
    }
}

impl FromStr for EventRef {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let invalid = || {
            Error::InvalidId(format!(
                "event reference must look like <snapshot>:<offset>[.<segment>] (got {} chars)",
                s.len()
            ))
        };
        let (prefix, rest) = s.split_once(':').ok_or_else(invalid)?;
        if prefix.len() < SNAPSHOT_PREFIX_LEN || prefix.len() > 64 || !is_lower_hex(prefix) {
            return Err(invalid());
        }
        let (offset, segment) = match rest.split_once('.') {
            Some((o, s)) => (o, s.parse::<u16>().map_err(|_| invalid())?),
            None => (rest, 0),
        };
        if offset.is_empty() || !offset.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let byte_start = offset.parse::<u64>().map_err(|_| invalid())?;
        Ok(EventRef {
            snapshot_prefix: prefix.to_owned(),
            byte_start,
            segment,
        })
    }
}

impl Serialize for EventRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EventRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

macro_rules! prefixed_id {
    ($name:ident, $prefix:literal) => {
        #[doc = concat!("Identifiant opaque préfixé par `", $prefix, "` (16 hex aléatoires).")]
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;

            /// Construit l'identifiant à partir de 8 octets aléatoires.
            pub fn from_random(bytes: [u8; 8]) -> Self {
                Self(format!("{}{}", $prefix, hex(&bytes)))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = Error;
            fn from_str(s: &str) -> Result<Self> {
                match s.strip_prefix($prefix) {
                    Some(rest) if rest.len() == 16 && is_lower_hex(rest) => Ok(Self(s.to_owned())),
                    _ => Err(Error::InvalidId(format!("expected {}<16 hex>", $prefix))),
                }
            }
        }

        impl TryFrom<String> for $name {
            type Error = Error;
            fn try_from(s: String) -> Result<Self> {
                s.parse()
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

prefixed_id!(InvestigationId, "inv_");
prefixed_id!(CaptureId, "cap_");

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn snap(byte: u8) -> SnapshotId {
        SnapshotId::from_digest([byte; 32])
    }

    #[test]
    fn event_id_display_matches_adr() {
        let id = EventId::new(snap(0x9f), 1_048_576, 0);
        assert_eq!(id.to_string(), "9f9f9f9f9f9f:1048576");
        let seg = EventId::new(snap(0x9f), 10, 3);
        assert_eq!(seg.to_string(), "9f9f9f9f9f9f:10.3");
    }

    #[test]
    fn event_ref_designates_only_matching_id() {
        let id = EventId::new(snap(0xab), 42, 0);
        let r: EventRef = "abababababab:42".parse().unwrap();
        assert!(r.designates(&id));
        assert!(!r.designates(&EventId::new(snap(0xab), 43, 0)));
        assert!(!r.designates(&EventId::new(snap(0xac), 42, 0)));
        assert!(!r.designates(&EventId::new(snap(0xab), 42, 1)));
    }

    #[test]
    fn rejects_malformed_refs() {
        for bad in [
            "",
            "abc:1",
            "ABABABABABAB:1",
            "abababababab:",
            "abababababab:-1",
            "abababababab:1.x",
            "abababababab:1.70000",
            "s1:e420",
        ] {
            assert!(bad.parse::<EventRef>().is_err(), "{bad}");
        }
    }

    #[test]
    fn snapshot_hex_roundtrip_and_serde() {
        let id = SnapshotId::from_digest(core::array::from_fn(|i| i as u8));
        assert_eq!(SnapshotId::parse_hex(&id.to_hex()).unwrap(), id);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<SnapshotId>(&json).unwrap(), id);
        assert!(SnapshotId::parse_hex("00").is_err());
    }

    #[test]
    fn prefixed_ids_validate() {
        let id = InvestigationId::from_random([1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(id.as_str(), "inv_0102030405060708");
        assert_eq!(id.as_str().parse::<InvestigationId>().unwrap(), id);
        assert!("cap_0102030405060708".parse::<InvestigationId>().is_err());
        assert!("inv_0102".parse::<InvestigationId>().is_err());
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<InvestigationId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<CaptureId>("\"cap_xyz\"").is_err());
    }

    proptest! {
        #[test]
        fn event_ref_roundtrips(digest in any::<[u8; 32]>(), offset in any::<u64>(), segment in any::<u16>()) {
            let id = EventId::new(SnapshotId::from_digest(digest), offset, segment);
            let parsed: EventRef = id.to_string().parse().unwrap();
            prop_assert!(parsed.designates(&id));
            prop_assert_eq!(parsed.to_string(), id.to_string());
        }
    }
}
