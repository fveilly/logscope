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

/// Template of a message: every alphanumeric token holding a digit becomes `#` (numbers,
/// hexadecimal ids, `seg_00015`, `a692162415ae`), so `seg_00015.m4s timeout after 5000 ms`
/// and `seg_00016.m4s timeout after 5001 ms` share a template, while words without digits
/// are kept: different words never share a template. A minus sign starting a number belongs
/// to it (`err=-110` and `err=0x1f` share a template).
///
/// Computed once per event at indexing time, on the decoded message (the body of an OTLP
/// record, not its JSON), and stored in the index: the hash (FNV-1a) must not depend on the
/// Rust release.
pub fn message_template(message: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |b: u8| {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    };
    let message = &message[..message.len().min(TEMPLATE_PREFIX)];
    let mut i = 0;
    while i < message.len() {
        let b = message[i];
        let signed = b == b'-'
            && message.get(i + 1).is_some_and(u8::is_ascii_digit)
            && (i == 0 || !message[i - 1].is_ascii_alphanumeric());
        if signed {
            i += 1;
            continue;
        }
        if b.is_ascii_alphanumeric() {
            let start = i;
            while i < message.len() && message[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let token = &message[start..i];
            if token.iter().any(u8::is_ascii_digit) {
                feed(b'#');
            } else {
                token.iter().for_each(|&b| feed(b));
            }
            // Ends the token, so that adjacent tokens never merge.
            feed(0);
        } else {
            feed(b);
            i += 1;
        }
    }
    hash
}

/// A message template keyed by component.
pub fn template_key(component: u32, template: u64) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    component.hash(&mut hasher);
    template.hash(&mut hasher);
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

    fn template_key(component: u32, message: &[u8]) -> u64 {
        super::template_key(component, message_template(message))
    }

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
        assert_eq!(template_key(1, b"err=-110"), template_key(1, b"err=0x1f"));
        assert_eq!(template_key(1, b"err=-110"), template_key(1, b"err=7"));
        // A hyphen inside a word is not a sign.
        assert_ne!(template_key(1, b"utf-8 ok"), template_key(1, b"utf8 ok"));
        // Ids starting with a letter are variables too; words are not.
        assert_eq!(
            template_key(1, b"req-38101a0b-2096 a692162415ae done"),
            template_key(1, b"req-91ab02cd-7777 b11c22d33e44 done")
        );
        assert_ne!(
            template_key(1, b"user root failed"),
            template_key(1, b"user guest failed")
        );
        assert_ne!(template_key(1, b"ab"), template_key(1, b"abc"));
        assert_ne!(template_key(1, b"ab c"), template_key(1, b"abc "));
        // Stable across builds: the value is stored in index files.
        assert_eq!(message_template(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn combine_renormalises_missing_features() {
        assert!((combine(&[(0.5, Some(1.0)), (0.5, None)]) - 1.0).abs() < 1e-9);
        assert!((combine(&[(0.5, Some(1.0)), (0.5, Some(0.0))]) - 0.5).abs() < 1e-9);
        assert_eq!(combine(&[(1.0, None)]), 0.0);
        assert!(rarity(1) > rarity(10) && rarity(10) > rarity(1000));
    }
}
