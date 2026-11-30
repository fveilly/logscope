# ADR-0004 — Resource limits and output budgets

- Status: Accepted (values to calibrate in M5)
- Date: 2026-11-30
- Spec: sections 1.3, 9, 14

## Context

LogScope exists to keep unbounded volumes out of the model's context. But a hard stop in the middle of an investigation costs more than a slight, reported overrun. The engine does not know the client's tokenizer.

## Decision

- **Per call, strict**: target 2,000 estimated tokens, cap at 4,000 estimated tokens **and** 16 KiB serialised, 100 events per page. The byte cap is measured on the final rendering (escapes and metadata included) and does not depend on the estimator.
- **Per investigation, soft**: 40,000 estimated tokens, warnings at 50/80/100 %, switch to `summary` mode beyond that. A hard cap only through local configuration.
- A tool call can never raise the policy; only the local configuration can.
- Versioned estimator (`conservative-v1`); its method and version appear in every response; it is never presented as a billing measurement.
- Explicit resource limits (bytes, events, time, compiled regexes, JSON depth, sessions); exceeding one yields a typed error or a labelled partial result, never a silent omission.

## Consequences

- The `render` module alone carries these rules (ADR-0001).
- Already transmitted items are rendered as short references, not hidden (robust to conversation compaction).
- The M0 baseline shows what is at stake: on incident i01, naive grep queries produce 181 KB (about 45,000 rough tokens), and half of the essential evidence falls outside a 30,000-character window (docs/benchmarks/2026-11-30-m0-windows-baseline.md).

## Rejected alternatives

- A hard investigation budget of 12,000 tokens (spec v0.2): about six calls, premature stops likely.
- A token-only limit: not guaranteed without an exact tokenizer.
