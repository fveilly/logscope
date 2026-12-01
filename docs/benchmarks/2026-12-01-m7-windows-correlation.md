# M7 benchmark: anomalies, related events and correlated ranking (Windows, non-reference)

- Date: 2026-12-01
- Milestone: M7 (spec section 16); design: [ADR-0018](../adr/0018-activity-anomalies.md), [ADR-0019](../adr/0019-correlation-identifiers.md)
- Status: **non-reference** platform (ADR-0007). Byte and token counts do not depend on the platform.
- Machine: AMD Ryzen 7 7800X3D, Windows 11; release build of `logscope` 0.0.1.
- Corpus: the six generated incidents (`corpus/checksums.sha256` of 2026-11-30, unchanged), 19 essential evidence lines.
- Raw data: [m7-correlation](data/2026-12-01-m7-windows-correlation.json). Command: `logscope-corpus bench-mcp --logscope target/release/logscope --machine "<description>"`.

## New strategies

| Strategy | Calls per incident |
|---|---|
| `anomalies` | `inspect view=anomalies`, first page; no query, profile or anchor |
| `symptom-related` | the first naive query in relevance order (5 rows); its first row as anchor; `inspect view=related`, depth 2 |
| `symptom-rank` | as `symptom-related` for the anchor; `rank_components` as in `rank-evidence` plus that anchor (time proximity and shared identifiers); evidence of the top 5 components |

Scoring also counts the evidence offsets of anomaly items.

## Results

Totals over the six incidents. Strategies of earlier milestones are re-run with the current server: recall is unchanged against the [M5 data](data/2026-11-30-m5-windows-timeline.json); bytes differ by a few percent (the `capabilities` added to `open_investigation` in M6, redaction changes).

| Strategy | Calls | Bytes returned | Estimated tokens | Essential found |
|---|---:|---:|---:|---:|
| `same-queries` (relevance, M4) | 22 | 49,570 | 18,278 | 14 / 19 |
| `rank-evidence` (M4) | 18 | 67,633 | 23,981 | 17 / 19 |
| `rank-timeline` (M5) | 24 | 97,884 | 34,543 | 18 / 19 |
| `symptom-timeline` (M5) | 22 | 74,087 | 26,452 | 9 / 19 |
| `anomalies` (M7) | 12 | 27,641 | 10,172 | 9 / 19 |
| `symptom-related` (M7) | 17 | 24,763 | 9,611 | 5 / 19 |
| `symptom-rank` (M7) | 24 | 76,448 | 27,400 | 17 / 19 |

## Reading

- `anomalies` is the cheapest strategy to find about half of the essential lines, without knowing what to search for. It is an entry point: it also flags distractors.
- Correlation does not raise recall on this corpus. `symptom-rank` finds the same 17 lines as `rank-evidence`, at 13 % more bytes (one more call). `symptom-related` finds 5: the naive symptom match is rarely an event that carries an identifier.
- Expansion is precise when the anchor does carry one. From the player's error of i01 (`... SocketTimeoutException: timeout (seg_00015.m4s)`), `related` returns exactly the three download failures of that segment, which are the essential cause lines (by hand: `logscope related --anchor <id>`). The Skill therefore suggests it from an error event that names a session, request or segment, not from an arbitrary first hit.
- DRM key ids (`kid=`) are masked by the redaction rules and are never used as identifiers; session ids are.
