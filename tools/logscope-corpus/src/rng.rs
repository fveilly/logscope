//! Générateur pseudo-aléatoire déterministe et portable (SplitMix64).
//!
//! Le corpus doit être identique octet pour octet sur toutes les plateformes et versions de
//! Rust : on n'utilise ni `rand` ni de flottants pour produire les données.

#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Entier uniforme dans `[0, n)` ; `n` doit être non nul.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// Entier uniforme dans `[lo, hi]`.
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
    fn sequence_is_frozen() {
        // Valeurs de référence : toute modification casse la reproductibilité du corpus.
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
