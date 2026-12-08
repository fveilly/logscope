# ADR-0075: Redaction coverage and alpha privacy scope (M13.2)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 14, 14.1, 14.2, 16 (M13.2); ADR-0005, ADR-0054, ADR-0061

## Context

M13.2 asks for the focused privacy and safety checks needed for the alpha (section 14.2), a label on every mode not validated, and a separate list of the 1.0 gates still open. Section 14.2 asks in particular to test redaction across every adapter, multi-line and split secrets, nested payload enrichment, evidence, errors and capture metadata, and to document the limits of pattern-based detection. The public claim, "Local processing. No telemetry. Only bounded, redacted evidence is returned to the AI agent.", must come with its boundaries in user-facing documentation.

The audit of ADR-0054 checked the outputs of each command and tool on a few formats. A probe across all formats with a set of injected secrets found these leaks:

- **PEM private keys:** no rule matched them, so the base64 body passed through, both when the key is one record (a JSON string with `\n`) and when it is logged one line per event.
- **Prefixed tokens:** AWS access key ids, GitHub tokens (`ghp_...`, `github_pat_...`), Slack, Google API and Stripe live keys had no rule unless a key name such as `token=` preceded them.
- **Flag-value pairs:** `--token X`, `--password X` and `--api-key X` were left alone: the credential rule needs `=` or `:` after the name.
- **Captured command lines:** `logscope run` redacted each argument on its own. `--token` and `X` are two arguments, as are `Authorization: Bearer` and `X`, so the value of a pair was never seen next to its name. The `run` preview showed the command joined but unredacted.

## Decision

- **New built-in rules**, applied before the existing ones:
  - `key`: a PEM private key from its `BEGIN ... PRIVATE KEY-----` line to its `END` line, or to the end of the text when the `END` line is in another event. The `BEGIN` line is kept, so the reader knows a key was there.
  - `token`: AWS access key ids (`AKIA`, `ASIA`), GitHub (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`), Slack (`xox?-`), Google API (`AIza`) and Stripe live keys (`sk_live_`, `rk_live_`), with the length each format uses.
  - `credential` for options: a sensitive name after one or two dashes, then whitespace, then the value. A value starting with `-` is the next option and is left alone, as is a value starting with `[`, an earlier marker.
- **Command lines in context:** each captured argument is redacted with the two arguments before it, then the prefix is removed. A pair split over arguments is redacted like the joined text. When the prefix cannot be removed cleanly (a rule consumed part of it), the argument is redacted alone, as before. The `run` preview redacts the joined command.
- **Cross-format tests** (`privacy_audit.rs`):
  - one fixture per format family, 18 cases (logcat, syslog, text, Chromium, CRI, Docker payloads, JSONL, OTLP body and attributes, Windows events in JSONL and XML, cargo JSON, GCC, JUnit, cargo test, FFmpeg), each carrying the same set of secrets in its message or attributes;
  - each is checked through `overview`, `search`, `search -t password` (local search on raw text, redacted output) and `evidence`, and through MCP `search_events` and `read_evidence`;
  - a separate test covers PEM keys in one record and the prefixed tokens;
  - a third covers secrets spanning command arguments through `run --json`, `captures status` and `list`, and MCP `manage_captures`.
- **SECURITY.md** states the public claim, what leaves the machine and through whom, the rules and their limits, retention, a status for every mode in the alpha, and the 1.0 gates still open. Modes not validated are labelled there and in the compatibility matrix: live SSH (simulated `ssh` only), Claude Code on Linux, Linux aarch64 (never run), macOS (not supported).

## Consequences

- Every format case and the three new tests pass on Windows; the full suite passes (440 tests). The quality check against the frozen baseline gives identical scores: the new rules change no ranked or cited event in the corpus.
- **Limits kept and documented:**
  - Rules see one event at a time. A secret whose name and value are in different events, such as a header value on the next line, is not redacted. A PEM key logged one line per event is redacted only within the event holding its `BEGIN` line.
  - Values with no recognisable name or prefix are not redacted: an AWS secret access key on its own, a password in free text, a base64 blob.
  - Redaction applies to outputs. Indexes, spools and captures keep the raw text in the private state directory.
- **Open 1.0 gates** (SECURITY.md): dependency vulnerability check, signing and build provenance, coverage-guided fuzzing, full-disk and crash fault injection, live SSH against an authorised host, `wrap` against real permissions and managed policies, a full hostile-log resource check, live validation on Linux and aarch64, and secrets split across events.

## Rejected alternatives

- **Entropy-based detection of unnamed secrets:** it would also hide hashes, ids, digests and base64 payloads that investigations cite, and the corpus has no ground truth to tune a threshold against.
- **Joining consecutive events before redaction:** event boundaries decide what a page shows and cites. Redacting across them would need state per source and order, for a case the rule set cannot recognise reliably anyway (the next line may or may not be the value).
- **Redacting the whole command line once and splitting it again:** an argument can contain spaces, so the split would not give back the original arguments.
- **Grouping PEM lines in the text format:** continuation grouping is a format decision (indented lines); changing it to recognise keys would alter event ids of existing captures for one rare case.
