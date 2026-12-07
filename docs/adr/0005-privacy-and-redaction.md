# ADR-0005 — Privacy, redaction and local data

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 1.3, 14, 14.1

## Context

Logs and command outputs contain secrets (tokens, cookies, licence keys), personal data and potentially malicious instructions (prompt injection). Anything LogScope hands to the AI client may be passed on to that client's provider.

## Decision

- Local-first: no telemetry, no implicit network call, no external LLM.
- **Redaction by default in `render`**, hence for every output meant for the model: MCP responses, `text`/`json` CLI outputs, the `logscope run` preview, hook outputs. Minimum coverage from M3: `Authorization`, cookies, JWT, request secrets; extended in M5 (project rules, stable substitutions, DRM identifiers).
- Disabling redaction requires a policy in the local configuration file; a command-line option is not enough, since an assistant could add it itself.
- Log content is untrusted data: it never triggers a command, never changes a profile or the budget, and errors never automatically include a raw line.
- Local data (spool, indexes, registry) lives in a private per-user state directory (permissions 0700 on Linux, private ACLs on Windows in M6.2), with quotas, retention and explicit purge. No promise of physical erasure.
- Hooks are not a privacy boundary: the native output may have been recorded by the client before them. The documentation says so explicitly.

## Consequences

- Leak tests (M3, then M5) cover the CLI as much as MCP.
- The public corpus only contains synthetic data; anonymised real captures stay outside the repository.

## Rejected alternatives

- Redaction only on MCP output (spec v0.2): the CLI and the `run` preview also reach the model through Bash.

## Amendment (2026-12-07): the M13 audit

The M13 privacy audit ([ADR-0054](0054-privacy-audit.md)) applied this ADR to the surfaces added since M5. Fixes:

- conditions and live markers are redacted on output;
- Windows directories get a private ACL;
- the index cache is created in a private directory;
- live sessions have a retention.
