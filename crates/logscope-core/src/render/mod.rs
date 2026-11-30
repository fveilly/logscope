//! The only output path to a client (ADR-0001, ADR-0004, ADR-0005).
//!
//! Every response meant for the model — MCP or CLI, JSON or text — goes through this module:
//! fields are redacted, long messages are truncated, and pages are cut so that the final
//! serialised output never exceeds the byte cap, with the omission reported.

pub mod redact;
pub mod time;

use serde::Serialize;
use serde_json::{Map, Value, json};

pub use redact::redact;
pub use time::format_time;

/// Name and version of the token estimator, reported in every response.
pub const ESTIMATOR: &str = "conservative-v1";
/// Strict per-call caps (spec section 9.1); a request can lower them, never raise them.
pub const POLICY_MAX_BYTES: usize = 16 * 1024;
pub const POLICY_MAX_TOKENS: u64 = 4_000;
/// Default per-call target.
pub const DEFAULT_TARGET_TOKENS: u64 = 2_000;
/// Bytes per token assumed by the conservative estimator.
const BYTES_PER_TOKEN: u64 = 3;
/// Maximum message length in a list item before truncation.
pub const MAX_ITEM_MESSAGE_BYTES: usize = 600;
const MAX_WARNINGS: usize = 5;
const MAX_WARNING_BYTES: usize = 240;

/// Conservative token estimate: one token per 3 bytes, rounded up. It over-estimates typical
/// English and log text (≈ 4 bytes per token), which keeps the budget on the safe side; it is
/// not a tokenizer and never a billing measurement.
pub fn estimate_tokens(text: &str) -> u64 {
    estimate_tokens_for_len(text.len())
}

/// [`estimate_tokens`] for a text of `len` bytes.
pub fn estimate_tokens_for_len(len: usize) -> u64 {
    (len as u64).div_ceil(BYTES_PER_TOKEN)
}

/// Output limits of one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_tokens: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self::resolve(None, None)
    }
}

impl Limits {
    /// Requested limits, clamped to the policy caps. Without a token request, the default
    /// target applies.
    pub fn resolve(requested_bytes: Option<usize>, requested_tokens: Option<u64>) -> Self {
        Self {
            max_bytes: requested_bytes
                .unwrap_or(POLICY_MAX_BYTES)
                .clamp(256, POLICY_MAX_BYTES),
            max_tokens: requested_tokens
                .unwrap_or(DEFAULT_TARGET_TOKENS)
                .clamp(64, POLICY_MAX_TOKENS),
        }
    }

    /// Effective byte cap: the smaller of the byte limit and the token limit.
    pub fn byte_cap(&self) -> usize {
        self.max_bytes
            .min((self.max_tokens * BYTES_PER_TOKEN) as usize)
    }
}

/// Truncates `s` to at most `max` bytes on a character boundary, marking the cut.
pub fn truncate(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_owned(), false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{} …[+{} bytes]", &s[..end], s.len() - end), true)
}

/// Accumulates redaction counts while building output fields.
#[derive(Debug, Default)]
pub struct Redactions(pub usize);

impl Redactions {
    /// Redacts and returns an owned string.
    pub fn clean(&mut self, text: &str) -> String {
        let (out, n) = redact(text);
        self.0 += n;
        out.into_owned()
    }
}

/// A rendered page.
#[derive(Debug, Clone)]
pub struct Page {
    pub text: String,
    pub included: usize,
    pub omitted: usize,
    pub estimated_tokens: u64,
}

fn budget_value(estimated_tokens: u64, bytes: usize, limits: &Limits) -> Value {
    json!({
        "estimated_tokens": estimated_tokens,
        "bytes": bytes,
        "byte_cap": limits.byte_cap(),
        "estimator": ESTIMATOR,
    })
}

/// Bounded warnings list.
pub fn bounded_warnings(warnings: &[String], redactions: &mut Redactions) -> Vec<String> {
    warnings
        .iter()
        .take(MAX_WARNINGS)
        .map(|w| truncate(&redactions.clean(w), MAX_WARNING_BYTES).0)
        .collect()
}

/// Renders a JSON envelope with as many `items` as fit in the byte cap. Adds `data`,
/// `returned`, `omitted_for_budget` and `budget` to `envelope`. The output is compact JSON.
pub fn json_page(envelope: Map<String, Value>, items: Vec<Value>, limits: &Limits) -> Page {
    json_page_reserving(envelope, items, limits, 0)
}

/// Like [`json_page`], but leaves `reserve` bytes free under the cap for fields the caller
/// adds after rendering (for example the investigation budget, known only once the call has
/// been debited).
pub fn json_page_reserving(
    mut envelope: Map<String, Value>,
    items: Vec<Value>,
    limits: &Limits,
    reserve: usize,
) -> Page {
    let cap = limits.byte_cap().saturating_sub(reserve);
    let placeholder = |e: &mut Map<String, Value>, data: Value| {
        e.insert("data".into(), data);
        e.insert("returned".into(), json!(u32::MAX));
        e.insert("omitted_for_budget".into(), json!(u32::MAX));
        e.insert(
            "budget".into(),
            budget_value(u64::from(u32::MAX), usize::MAX >> 1, limits),
        );
    };
    placeholder(&mut envelope, Value::Array(Vec::new()));
    let base = serde_json::to_string(&envelope)
        .map(|s| s.len())
        .unwrap_or(0);
    let mut used = base;
    let mut keep = 0;
    for (i, item) in items.iter().enumerate() {
        let len = serde_json::to_string(item)
            .map(|s| s.len())
            .unwrap_or(usize::MAX / 2);
        let extra = len + usize::from(i > 0);
        if used + extra > cap {
            break;
        }
        used += extra;
        keep += 1;
    }
    let total = items.len();
    let kept: Vec<Value> = items.into_iter().take(keep).collect();
    placeholder(&mut envelope, Value::Array(kept));
    let upper = serde_json::to_string(&envelope).unwrap_or_default();
    let estimated = estimate_tokens(&upper);
    envelope.insert("returned".into(), json!(keep));
    envelope.insert("omitted_for_budget".into(), json!(total - keep));
    envelope.insert(
        "budget".into(),
        budget_value(estimated, upper.len(), limits),
    );
    let text = serde_json::to_string(&envelope).unwrap_or_default();
    Page {
        estimated_tokens: estimated,
        included: keep,
        omitted: total - keep,
        text,
    }
}

/// Renders text lines: `header`, then as many `items` as fit, then a footer reporting the
/// omission. Every line ends with `\n`.
pub fn text_page(header: &[String], items: &[String], footer: &[String], limits: &Limits) -> Page {
    let cap = limits.byte_cap();
    let reserve = 120; // room for the omission line
    let mut text = String::new();
    for line in header {
        text.push_str(line);
        text.push('\n');
    }
    let mut keep = 0;
    for item in items {
        if text.len() + item.len() + 1 + reserve > cap {
            break;
        }
        text.push_str(item);
        text.push('\n');
        keep += 1;
    }
    let omitted = items.len() - keep;
    if omitted > 0 {
        text.push_str(&format!(
            "… {omitted} more item(s) omitted to stay under {cap} bytes\n"
        ));
    }
    for line in footer {
        if text.len() + line.len() + 1 > cap {
            break;
        }
        text.push_str(line);
        text.push('\n');
    }
    if text.len() > cap {
        let (cut, _) = truncate(&text, cap.saturating_sub(24));
        text = cut;
        text.push('\n');
    }
    Page {
        estimated_tokens: estimate_tokens(&text),
        included: keep,
        omitted,
        text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_never_exceed_policy() {
        let l = Limits::resolve(Some(1 << 30), Some(1 << 30));
        assert_eq!(l.max_bytes, POLICY_MAX_BYTES);
        assert_eq!(l.max_tokens, POLICY_MAX_TOKENS);
        assert_eq!(l.byte_cap(), 12_000);
        assert_eq!(Limits::default().byte_cap(), 6_000);
        assert_eq!(Limits::resolve(Some(1000), None).byte_cap(), 1000);
    }

    #[test]
    fn json_page_respects_cap_and_reports_omissions() {
        let limits = Limits::resolve(Some(1000), None);
        let items: Vec<Value> = (0..100)
            .map(|i| json!({"id": i, "message": "x".repeat(50)}))
            .collect();
        let mut env = Map::new();
        env.insert("schema_version".into(), json!(1));
        let page = json_page(env, items, &limits);
        assert!(page.text.len() <= 1000, "{}", page.text.len());
        assert!(page.included > 0 && page.omitted > 0);
        let v: Value = serde_json::from_str(&page.text).unwrap();
        assert_eq!(v["returned"], json!(page.included));
        assert_eq!(v["omitted_for_budget"], json!(page.omitted));
        assert_eq!(v["data"].as_array().unwrap().len(), page.included);
    }

    #[test]
    fn text_page_respects_cap() {
        let limits = Limits::resolve(Some(500), None);
        let items: Vec<String> = (0..100)
            .map(|i| format!("line {i} {}", "y".repeat(40)))
            .collect();
        let page = text_page(&["header".into()], &items, &["footer".into()], &limits);
        assert!(page.text.len() <= 500);
        assert!(page.text.contains("more item(s) omitted"));
    }

    proptest::proptest! {
        /// The cap holds for any items, limits and reserve (spec section 9.2, M5 acceptance).
        #[test]
        fn json_pages_never_exceed_the_cap(
            sizes in proptest::collection::vec(0usize..3_000, 0..60),
            max_bytes in 256usize..20_000,
            max_tokens in 64u64..5_000,
            reserve in 0usize..400,
            text in "[a-zé\"\\\\\n ]{0,40}",
        ) {
            let limits = Limits::resolve(Some(max_bytes), Some(max_tokens));
            let items: Vec<Value> = sizes
                .iter()
                .map(|n| json!({"t": format!("{text}{}", "x".repeat(*n))}))
                .collect();
            let mut env = Map::new();
            env.insert("schema_version".into(), json!(1));
            env.insert("warnings".into(), json!([text.clone()]));
            let page = json_page_reserving(env, items, &limits, reserve);
            // With items, the page always leaves the reserved room.
            proptest::prop_assert!(page.included == 0 || page.text.len() + reserve <= limits.byte_cap());
            // Without reserve, even an empty page fits (the envelope is smaller than the
            // smallest cap).
            if reserve == 0 {
                proptest::prop_assert!(page.text.len() <= limits.byte_cap());
            }
            proptest::prop_assert_eq!(page.included + page.omitted, sizes.len());
            let v: Value = serde_json::from_str(&page.text).unwrap();
            proptest::prop_assert_eq!(v["data"].as_array().unwrap().len(), page.included);
        }
    }

    #[test]
    fn truncation_is_char_safe() {
        let (t, cut) = truncate("ééééé", 3);
        assert!(cut);
        assert!(t.starts_with('é'));
        assert_eq!(truncate("short", 10), ("short".to_owned(), false));
    }
}
