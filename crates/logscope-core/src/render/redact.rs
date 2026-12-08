//! Default redaction of secrets in every output meant for the model (spec section 14,
//! ADR-0005, ADR-0012). The rules cannot guarantee that every secret is caught; they cover
//! the common forms: Authorization headers, cookies, JWTs, secrets in query strings,
//! `key=value` credentials, DRM key ids and PSSH boxes, device identifiers, e-mail and MAC
//! addresses. Each replacement keeps the field name so that the evidence stays readable.
//!
//! A process installs its policy once ([`install`]): extra rules from the user
//! configuration and the project (they can only add masking), and a private salt that makes
//! markers stable (`[REDACTED:auth#3f9a12]`: the same value always gets the same marker, so
//! evidence can be correlated without disclosing it). Without an installed policy, markers
//! are plain (`[REDACTED:auth]`).

use std::borrow::Cow;
use std::sync::{LazyLock, OnceLock};

use regex::{Regex, RegexBuilder};

use crate::config::RuleConfig;

const MAX_RULE_PATTERN: usize = 512;
const RULE_REGEX_LIMIT: usize = 1 << 20;

pub struct Rule {
    name: String,
    regex: Regex,
    /// Number of the capture group to keep before the replacement marker (0 = none).
    keep_group: usize,
}

fn rule(name: &'static str, pattern: &str, keep_group: usize) -> Rule {
    Rule {
        name: name.to_owned(),
        regex: Regex::new(pattern).expect("built-in redaction pattern"),
        keep_group,
    }
}

/// Compiles a configured rule: name of 1 to 32 characters among a-z 0-9 _ -, bounded
/// pattern, existing kept group.
pub fn compile_rule(config: &RuleConfig) -> Result<Rule, String> {
    let name_ok = !config.name.is_empty()
        && config.name.len() <= 32
        && config
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !name_ok {
        return Err(format!(
            "redaction rule name `{}` must be 1 to 32 characters among a-z 0-9 _ -",
            config.name
        ));
    }
    if config.pattern.len() > MAX_RULE_PATTERN {
        return Err(format!(
            "redaction rule `{}`: pattern longer than {MAX_RULE_PATTERN} bytes",
            config.name
        ));
    }
    let regex = RegexBuilder::new(&config.pattern)
        .size_limit(RULE_REGEX_LIMIT)
        .dfa_size_limit(RULE_REGEX_LIMIT)
        .build()
        .map_err(|e| format!("redaction rule `{}`: {e}", config.name))?;
    if config.keep_group >= regex.captures_len() {
        return Err(format!(
            "redaction rule `{}`: keep_group {} does not exist",
            config.name, config.keep_group
        ));
    }
    Ok(Rule {
        name: config.name.clone(),
        regex,
        keep_group: config.keep_group,
    })
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // A PEM private key within one event: its body up to the END line, or to the end of
        // the text when the END line is in another event.
        rule(
            "key",
            r"(?s)(-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----).*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
            1,
        ),
        // Tokens recognised by their prefix: AWS access key ids, GitHub, Slack, Google API
        // and Stripe live keys.
        rule(
            "token",
            r"\b(?:(?:AKIA|ASIA)[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36,255}|github_pat_[A-Za-z0-9_]{22,255}|xox[abposr]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{35}|[rs]k_live_[0-9A-Za-z]{16,})\b",
            0,
        ),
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
        // `password=...`, `"api_key": "..."`, `client_secret: ...`, `token=...`,
        // `auth_token: ...`. A value starting with `[` is left alone: it is a marker of an
        // earlier rule.
        rule(
            "credential",
            r#"(?i)(\b(?:password|passwd|pwd|secret|client_secret|api[_-]?key|access[_-]?token|refresh[_-]?token|private[_-]?key|(?:[a-z]+[_-])?token)["']?\s*[:=]\s*["']?)[^\s"',;&\[][^\s"',;&]*"#,
            1,
        ),
        // Command-line options whose value is the next word: `--password x`, `--token x`,
        // `-api-key x`. A value starting with `-` is the next option.
        rule(
            "credential",
            r"(?i)(\s-{1,2}(?:password|passwd|secret|client[_-]?secret|api[_-]?key|access[_-]?token|auth[_-]?token|token)\s+)[^\s\-\['][^\s']*",
            1,
        ),
        // DRM key ids (`kid=...`, `key_id: ...`) and PSSH boxes.
        rule(
            "drm",
            r#"(?i)(\b(?:kid|key_?id|keyid|default_kid)["']?\s*[:=]\s*["']?)[0-9a-f][0-9a-f-]{7,}"#,
            1,
        ),
        rule(
            "drm",
            r#"(?i)(\bpssh["']?\s*[:=]\s*["']?)[A-Za-z0-9+/=]{16,}"#,
            1,
        ),
        // Device identifiers: IMEI, serial numbers, Android id.
        rule(
            "device",
            r#"(?i)(\b(?:imei|meid)["']?\s*[:=]\s*["']?)[0-9]{14,16}\b"#,
            1,
        ),
        rule(
            "device",
            r#"(?i)(\b(?:ro\.)?(?:serial(?:no|_?number)?|android_?id)["']?\s*[:=]\s*["']?)[A-Za-z0-9]{6,}"#,
            1,
        ),
        // E-mail addresses.
        rule(
            "email",
            r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b",
            0,
        ),
        // MAC addresses (Bluetooth, Wi-Fi).
        rule("mac", r"\b(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}\b", 0),
    ]
});

/// Process-wide redaction policy.
#[derive(Default)]
pub struct Policy {
    pub extra: Vec<Rule>,
    /// Salt of stable markers; plain markers without it.
    pub salt: Option<[u8; 32]>,
}

static POLICY: OnceLock<Policy> = OnceLock::new();

/// Installs the process-wide policy (first call wins). Returns false if one was already
/// installed.
pub fn install(policy: Policy) -> bool {
    POLICY.set(policy).is_ok()
}

fn policy() -> &'static Policy {
    POLICY.get_or_init(Policy::default)
}

fn marker(name: &str, secret: &str, salt: Option<&[u8; 32]>) -> String {
    match salt {
        Some(salt) => {
            let mut hasher = blake3::Hasher::new_keyed(salt);
            hasher.update(name.as_bytes());
            hasher.update(&[0]);
            hasher.update(secret.as_bytes());
            let digest = hasher.finalize();
            let tag: String = digest.as_bytes()[..3]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            format!("[REDACTED:{name}#{tag}]")
        }
        None => format!("[REDACTED:{name}]"),
    }
}

fn apply<'a>(
    current: Cow<'a, str>,
    rule: &Rule,
    salt: Option<&[u8; 32]>,
    count: &mut usize,
) -> Cow<'a, str> {
    if !rule.regex.is_match(&current) {
        return current;
    }
    let replaced = rule
        .regex
        .replace_all(&current, |caps: &regex::Captures<'_>| {
            *count += 1;
            let whole = caps.get(0).map_or("", |m| m.as_str());
            let kept = if rule.keep_group > 0 {
                caps.get(rule.keep_group).map_or("", |m| m.as_str())
            } else {
                ""
            };
            let secret = whole.strip_prefix(kept).unwrap_or(whole);
            format!("{kept}{}", marker(&rule.name, secret, salt))
        })
        .into_owned();
    Cow::Owned(replaced)
}

/// Redacts `text` with the built-in rules and the installed policy, returning the redacted
/// text and the number of replacements.
pub fn redact(text: &str) -> (Cow<'_, str>, usize) {
    let policy = policy();
    let salt = policy.salt.as_ref();
    let mut current: Cow<'_, str> = Cow::Borrowed(text);
    let mut count = 0;
    for rule in RULES.iter().chain(policy.extra.iter()) {
        current = apply(current, rule, salt, &mut count);
    }
    (current, count)
}

/// Redacts with an explicit policy (tests and tools).
pub fn redact_with(text: &str, policy: &Policy) -> (String, usize) {
    let mut current: Cow<'_, str> = Cow::Borrowed(text);
    let mut count = 0;
    for rule in RULES.iter().chain(policy.extra.iter()) {
        current = apply(current, rule, policy.salt.as_ref(), &mut count);
    }
    (current.into_owned(), count)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                "key expired token=SECRETTOKEN9 auth_token: abc123 tokens=5",
                "key expired token=[REDACTED:credential] auth_token: [REDACTED:credential] tokens=5",
            ),
            (
                "GET /x?password=hunter2",
                "GET /x?password=[REDACTED:query]",
            ),
            (
                r#"{"api_key": "AKIA123"}"#,
                r#"{"api_key": "[REDACTED:credential]"}"#,
            ),
            (
                "onKeyStatusChange sessionId=3f9a0c12 kid=a1b2c3d4 status=EXPIRED",
                "onKeyStatusChange sessionId=3f9a0c12 kid=[REDACTED:drm] status=EXPIRED",
            ),
            (
                "init data pssh=AAAAW3Bzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAADsIARIQ",
                "init data pssh=[REDACTED:drm]",
            ),
            (
                "device imei=356938035643809 ok",
                "device imei=[REDACTED:device] ok",
            ),
            ("ro.serialno=R58M12ABCDE", "ro.serialno=[REDACTED:device]"),
            (
                "mail to jane.doe@example.com now",
                "mail to [REDACTED:email] now",
            ),
            (
                "connect to 00:1A:7D:DA:71:13 failed",
                "connect to [REDACTED:mac] failed",
            ),
            (
                "loaded -----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAu1SU1LfV\n-----END RSA PRIVATE KEY-----\nnext",
                "loaded -----BEGIN RSA PRIVATE KEY-----[REDACTED:key]\nnext",
            ),
            (
                "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF",
                "-----BEGIN PRIVATE KEY-----[REDACTED:key]",
            ),
            (
                "using AKIAIOSFODNN7EXAMPLE and ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789 now",
                "using [REDACTED:token] and [REDACTED:token] now",
            ),
            (
                concat!(
                    "slack xoxb-123456789012-abcdefABCDEF stripe sk_",
                    "live_4eC39HqLyjWDarjtT1zdp7dc"
                ),
                "slack [REDACTED:token] stripe [REDACTED:token]",
            ),
            (
                concat!("maps AIza", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q done"),
                "maps [REDACTED:token] done",
            ),
            (
                "curl --token s3cr3t -u bob --password hunter2 --api-key=k1 -v",
                "curl --token [REDACTED:credential] -u bob --password [REDACTED:credential] --api-key=[REDACTED:credential] -v",
            ),
        ];
        let plain = Policy::default();
        for (input, expected) in cases {
            let (out, n) = redact_with(input, &plain);
            assert_eq!(out, expected, "{input}");
            assert!(n >= 1);
        }
        let jwt = "token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c end";
        let (out, _) = redact_with(jwt, &plain);
        assert!(!out.contains("eyJhbGci"), "{out}");
        assert!(out.ends_with(" end"));
    }

    #[test]
    fn leaves_ordinary_text_untouched() {
        for text in [
            "11-20 10:42:15.220 W MediaDrmBridge: Waiting for key (key status changed)",
            "doSomeWork positionUs=29240000 bufferedDurationUs=0 state=READY",
            "Display 0 HWC layers: 35 client composition: 0",
            "time 10:42:15.220 and version 1.2.3.4",
            "tool --token --verbose and the token expired",
            "sha256 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 ok",
        ] {
            let (out, n) = redact(text);
            assert_eq!(n, 0, "{out}");
            assert!(matches!(out, Cow::Borrowed(_)));
        }
    }

    #[test]
    fn stable_markers_depend_on_value_and_salt() {
        let salted = Policy {
            extra: Vec::new(),
            salt: Some([7; 32]),
        };
        let (a, _) = redact_with("password=one", &salted);
        let (b, _) = redact_with("password=one other", &salted);
        let (c, _) = redact_with("password=two", &salted);
        let tag = |s: &str| s.split('#').nth(1).unwrap()[..6].to_owned();
        assert!(a.starts_with("password=[REDACTED:credential#"));
        assert_eq!(tag(&a), tag(&b), "same value, same marker");
        assert_ne!(tag(&a), tag(&c));
        let other_salt = Policy {
            extra: Vec::new(),
            salt: Some([8; 32]),
        };
        let (d, _) = redact_with("password=one", &other_salt);
        assert_ne!(
            tag(&a),
            tag(&d),
            "markers are not comparable across installations"
        );
        assert!(!a.contains("one"));
    }

    #[test]
    fn extra_rules_only_add_masking() {
        let extra = compile_rule(&RuleConfig {
            name: "ticket".into(),
            pattern: r"(ticket=)[A-Z]+-[0-9]+".into(),
            keep_group: 1,
        })
        .unwrap();
        let policy = Policy {
            extra: vec![extra],
            salt: None,
        };
        let (out, n) = redact_with("ticket=OPS-42 password=x", &policy);
        assert_eq!(
            out,
            "ticket=[REDACTED:ticket] password=[REDACTED:credential]"
        );
        assert_eq!(n, 2);
        for bad in [("Bad", "a", 0), ("ok", "(", 0), ("ok", "a(b)", 3)] {
            assert!(
                compile_rule(&RuleConfig {
                    name: bad.0.into(),
                    pattern: bad.1.into(),
                    keep_group: bad.2,
                })
                .is_err()
            );
        }
    }
}
