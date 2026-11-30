//! Default redaction of secrets in every output meant for the model (spec section 14,
//! ADR-0005). The rules cannot guarantee that every secret is caught; they cover the common
//! forms: Authorization headers, cookies, JWTs, secrets in query strings and `key=value`
//! credentials. Each replacement keeps the field name so that the evidence stays readable.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

struct Rule {
    name: &'static str,
    regex: Regex,
    /// Number of the capture group to keep before the replacement marker (0 = none).
    keep_group: usize,
}

fn rule(name: &'static str, pattern: &str, keep_group: usize) -> Rule {
    Rule {
        name,
        regex: Regex::new(pattern).expect("built-in redaction pattern"),
        keep_group,
    }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // `Authorization: Bearer abc`, `"authorization":"Basic xyz"`
        rule(
            "auth",
            r#"(?i)(\bauthorization["']?\s*[:=]\s*["']?(?:bearer|basic|token|digest)?\s*)[^\s"',;]+"#,
            1,
        ),
        // `Cookie: a=b; c=d`, `Set-Cookie: ...` (to the end of the line or JSON string)
        rule(
            "cookie",
            r#"(?i)(\b(?:set-)?cookie["']?\s*[:=]\s*["']?)[^"\r\n]+"#,
            1,
        ),
        // JSON Web Tokens
        rule(
            "jwt",
            r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
            0,
        ),
        // Secrets in query strings
        rule(
            "query",
            r"(?i)([?&](?:access_token|refresh_token|id_token|token|api_key|apikey|key|secret|password|passwd|pwd|signature|sig|auth|session)=)[^&\s#'\x22]+",
            1,
        ),
        // `password=...`, `"api_key": "..."`, `client_secret: ...`
        rule(
            "credential",
            r#"(?i)(\b(?:password|passwd|pwd|secret|client_secret|api[_-]?key|access[_-]?token|refresh[_-]?token|private[_-]?key)["']?\s*[:=]\s*["']?)[^\s"',;&]+"#,
            1,
        ),
    ]
});

/// Redacts `text`, returning the redacted text and the number of replacements.
pub fn redact(text: &str) -> (Cow<'_, str>, usize) {
    let mut current: Cow<'_, str> = Cow::Borrowed(text);
    let mut count = 0;
    for rule in RULES.iter() {
        if !rule.regex.is_match(&current) {
            continue;
        }
        let replaced = rule
            .regex
            .replace_all(&current, |caps: &regex::Captures<'_>| {
                count += 1;
                let kept = if rule.keep_group > 0 {
                    caps.get(rule.keep_group).map_or("", |m| m.as_str())
                } else {
                    ""
                };
                format!("{kept}[REDACTED:{}]", rule.name)
            })
            .into_owned();
        current = Cow::Owned(replaced);
    }
    (current, count)
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn redacts_common_secret_forms() {
        let cases = [
            (
                "Authorization: Bearer abc.def-123",
                "Authorization: Bearer [REDACTED:auth]",
            ),
            (
                r#"{"authorization":"Basic dXNlcjpwYXNz"}"#,
                r#"{"authorization":"Basic [REDACTED:auth]"}"#,
            ),
            ("Cookie: sid=42; theme=dark", "Cookie: [REDACTED:cookie]"),
            (
                "GET /v1/events?ch=12&token=s3cr3t&x=1",
                "GET /v1/events?ch=12&token=[REDACTED:query]&x=1",
            ),
            (
                "password=hunter2 user=bob",
                "password=[REDACTED:credential] user=bob",
            ),
            (
                r#"{"api_key": "AKIA123"}"#,
                r#"{"api_key": "[REDACTED:credential]"}"#,
            ),
        ];
        for (input, expected) in cases {
            let (out, n) = redact(input);
            assert_eq!(out, expected, "{input}");
            assert!(n >= 1);
        }
        let jwt = "token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c end";
        let (out, _) = redact(jwt);
        assert!(!out.contains("eyJhbGci"), "{out}");
        assert!(out.ends_with(" end"));
    }

    #[test]
    fn leaves_ordinary_text_untouched() {
        let text = "11-20 10:42:15.220 W MediaDrmBridge: Waiting for key (key status changed)";
        let (out, n) = redact(text);
        assert_eq!(n, 0);
        assert!(matches!(out, std::borrow::Cow::Borrowed(_)));
    }
}
