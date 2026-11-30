//! String interning for repeated values (components, attribute keys and values).

use std::collections::HashMap;

use logscope_model::{Error, Result};

/// Interned strings, addressed by dense `u32` ids in insertion order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interner {
    strings: Vec<Box<str>>,
    ids: HashMap<Box<str>, u32>,
}

impl Interner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds an interner from its strings, in id order (used when loading an index).
    pub fn from_strings(strings: Vec<String>) -> Result<Self> {
        let mut interner = Self::new();
        for s in strings {
            let before = interner.len();
            interner.intern(&s)?;
            if interner.len() == before {
                return Err(Error::Internal("duplicate string in interner table".into()));
            }
        }
        Ok(interner)
    }

    /// Returns the id of `s`, adding it if needed.
    pub fn intern(&mut self, s: &str) -> Result<u32> {
        if let Some(id) = self.ids.get(s) {
            return Ok(*id);
        }
        let id = u32::try_from(self.strings.len())
            .ok()
            .filter(|id| *id != u32::MAX)
            .ok_or_else(|| Error::ResourceLimit("too many distinct strings".into()))?;
        let boxed: Box<str> = s.into();
        self.strings.push(boxed.clone());
        self.ids.insert(boxed, id);
        Ok(id)
    }

    pub fn lookup(&self, s: &str) -> Option<u32> {
        self.ids.get(s).copied()
    }

    pub fn get(&self, id: u32) -> &str {
        &self.strings[id as usize]
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }

    pub fn strings(&self) -> impl Iterator<Item = &str> {
        self.strings.iter().map(|s| &**s)
    }

    /// Approximate heap usage: each string is stored twice (table and map key), plus
    /// per-entry overhead.
    pub fn heap_bytes(&self) -> usize {
        let text: usize = self.strings.iter().map(|s| s.len()).sum();
        2 * text + self.strings.capacity() * 16 + self.ids.capacity() * 32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_stable_and_deduplicated() {
        let mut i = Interner::new();
        let a = i.intern("MediaCodec").unwrap();
        let b = i.intern("ORB").unwrap();
        assert_eq!(i.intern("MediaCodec").unwrap(), a);
        assert_ne!(a, b);
        assert_eq!(i.get(b), "ORB");
        assert_eq!(i.lookup("ORB"), Some(b));
        assert_eq!(i.lookup("nope"), None);
        let rebuilt = Interner::from_strings(i.strings().map(str::to_owned).collect()).unwrap();
        assert_eq!(rebuilt, i);
        assert!(Interner::from_strings(vec!["x".into(), "x".into()]).is_err());
    }
}
