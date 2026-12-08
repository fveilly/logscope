//! Deterministic, portable pseudo-random generator (SplitMix64).
//!
//! The corpus must be identical byte for byte on every platform and Rust version: neither
//! `rand` nor floating point is used to produce data.

use std::cell::Cell;

thread_local! {
    static VARIANT: Cell<u64> = const { Cell::new(0) };
}

/// Runs `f` with every generator created in it seeded for another run of the same scenarios:
/// variant 0 is the reference corpus.
pub fn with_variant<T>(variant: u64, f: impl FnOnce() -> T) -> T {
    let before = VARIANT.replace(variant);
    let out = f();
    VARIANT.set(before);
    out
}

#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ VARIANT.get().wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform integer in `[0, n)`; `n` must be non-zero.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// Uniform integer in `[lo, hi]`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::Rng;

    #[test]
    fn a_variant_changes_the_sequence_and_variant_0_does_not() {
        let first = |v| super::with_variant(v, || Rng::new(42).next_u64());
        assert_eq!(first(0), Rng::new(42).next_u64());
        assert_ne!(first(1), first(0));
    }

    #[test]
    fn sequence_is_frozen() {
        // Reference values: any change breaks the reproducibility of the corpus.
        let mut rng = Rng::new(42);
        let values: Vec<u64> = (0..3).map(|_| rng.next_u64()).collect();
        assert_eq!(
            values,
            [
                13679457532755275413,
                2949826092126892291,
                5139283748462763858
            ]
        );
    }
}
