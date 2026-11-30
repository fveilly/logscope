//! Deterministic relevance features shared by search ordering and component ranking (spec
//! section 7.3).
//!
//! Every feature is in [0, 1] and computed from the snapshot alone, so the same snapshot and
//! query always give the same order. None of them is a probability of causality.

use std::hash::{Hash, Hasher};

use logscope_model::Severity;

use crate::store::index::severity_from_code;

/// Bytes of a message considered for its template.
const TEMPLATE_PREFIX: usize = 256;

/// Template of a message: digit runs, and the hexadecimal characters glued to them, become
/// `#`, so `seg_00015.m4s timeout after 5000 ms` and `seg_00016.m4s timeout after 5001 ms`
/// share a template. Keyed by component as well.
pub fn template_key(component: u32, message: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    component.hash(&mut hasher);
    let message = &message[..message.len().min(TEMPLATE_PREFIX)];
    let mut i = 0;
    while i < message.len() {
        let b = message[i];
        if b.is_ascii_digit() {
            b'#'.hash(&mut hasher);
            while i < message.len()
                && (message[i].is_ascii_hexdigit() || matches!(message[i], b'x' | b'X'))
            {
                i += 1;
            }
        } else {
            b.hash(&mut hasher);
            i += 1;
        }
    }
    hasher.finish()
}

/// Weight of a severity code: errors matter, but a component's volume of errors does not.
pub fn severity_weight(code: u8) -> f64 {
    match severity_from_code(code) {
        Some(Severity::Fatal) => 1.0,
        Some(Severity::Error) => 0.85,
        Some(Severity::Warn) => 0.6,
        Some(Severity::Info) | None => 0.3,
        Some(Severity::Debug) => 0.15,
        Some(Severity::Trace) => 0.1,
    }
}

/// Rarity of something seen `count` times: 1 for a single occurrence, decreasing slowly.
pub fn rarity(count: u64) -> f64 {
    1.0 / (1.0 + (count.max(1) as f64).ln())
}

/// Weighted mean over the available features only (`None` = not computable, not zero).
pub fn combine(features: &[(f64, Option<f64>)]) -> f64 {
    let (mut sum, mut weights) = (0.0, 0.0);
    for (w, f) in features {
        if let Some(f) = f {
            sum += w * f.clamp(0.0, 1.0);
            weights += w;
        }
    }
    if weights == 0.0 { 0.0 } else { sum / weights }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_ignore_numbers_but_not_words() {
        let a = template_key(1, b"seg_00015.m4s timeout after 5000 ms");
        let b = template_key(1, b"seg_00016.m4s timeout after 5001 ms");
        let c = template_key(1, b"seg_00016.m4s reset after 5001 ms");
        let d = template_key(2, b"seg_00015.m4s timeout after 5000 ms");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(
            template_key(1, b"addr 0x7f3a21"),
            template_key(1, b"addr 0x1")
        );
    }

    #[test]
    fn combine_renormalises_missing_features() {
        assert!((combine(&[(0.5, Some(1.0)), (0.5, None)]) - 1.0).abs() < 1e-9);
        assert!((combine(&[(0.5, Some(1.0)), (0.5, Some(0.0))]) - 0.5).abs() < 1e-9);
        assert_eq!(combine(&[(1.0, None)]), 0.0);
        assert!(rarity(1) > rarity(10) && rarity(10) > rarity(1000));
    }
}
