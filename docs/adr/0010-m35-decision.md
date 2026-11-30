# ADR-0010 — M3.5 decision: continue with M4 and M5, refocused

- Status: Accepted (scripted measurements; to be amended with the live Claude Code runs)
- Date: 2026-11-30
- Spec: sections 7, 8, 9, 10.1, 15.2.1, 16 (M3.5, M4, M5)

## Context

M3.5 is the decision point before investing in ranking (M4) and compression (M5). The vertical slice is in place: `logscope mcp` serves `open_investigation`, `search_events` and `read_evidence` over the M3 index, with the common envelope, a strict per-call cap, redaction, the registry-backed soft budget and the `seen` history, and a minimal plugin with an `investigate` Skill.

The [M3.5 benchmark](../benchmarks/2026-11-30-m35-windows-mcp.md) replayed the M0 naive queries through MCP on the six corpus incidents (19 essential evidence lines):

| | Bytes returned | Essential found |
|---|---:|---:|
| LogScope, same queries, first page each | 50,468 | 10 |
| LogScope, same queries, every page (≤ 30 per query) | 542,584 | 11 |
| LogScope, first match as anchor + time window | 125,340 | 3 |
| grep, same queries, outputs cut at 30,000 characters | 187,998 | 12 |
| grep, same queries, full outputs | 1,356,140 | 15 |

Findings: output stays bounded and costs about a quarter of grep's for nearly the same recall on precise queries; but pages in file order show the earliest matches of a broad query, not the relevant ones, and paging further is more expensive than grep; anchoring on the first match fails; an item costs 258 bytes against 107 for the raw logcat line; terms are not matched against component names, which grep matches as part of the line.

The live Claude Code runs (three conditions, [protocol](../benchmarks/agentic-protocol.md)) have not been run yet: they need a `claude` CLI and consume the operator's model usage.

## Decision

**Go: continue with M4 and M5 as planned, with the following changes of order and content.**

1. **M4 starts with relevance ordering of events, before TOML profiles.** `search_events` gains an ordering by relevance (severity, rarity of the message template, burstiness, proximity to anchors), keeping file order available; `rank_components` follows. Profiles come after, as score inputs. Target, measured with `logscope-corpus bench-mcp` on the same corpus: the first page of each naive query finds at least 14 of the 19 essential lines for at most 60 KB returned in total.
2. **Compact rows are brought forward from M5 to the start of M4.** Search items get a compact rendering (shared field header, short positional rows, ids and line numbers kept) with a target of at most 1.3 times the bytes of the raw line per event. The full JSON item stays available for `read_evidence`. Deduplication and templates stay in M5.
3. **Terms also match component names** by default (an explicit `target` keeps message-only and raw-only searches). Done at the start of M4 with the compact rows.
4. **Already done in M3.5 and removed from M5:** the `seen` history with short references, the soft investigation budget with its warnings and reduced output, and the debits in the registry ledger. The hard cap stays configurable later (no configuration file yet).
5. **M5.1 (command capture) is not reordered**: it is independent of ranking and can proceed in parallel, as planned.
6. **The live runs stay part of M3.5's acceptance.** If they contradict the scripted results (for example if Claude's own query choices make file order sufficient), this ADR is amended before M4 work goes beyond item 1.

## Consequences

- The M3.5 tools are kept and extended (spec section 16); `logscope-corpus bench-mcp` becomes the regression benchmark for M4 and M5, with a new strategy per feature.
- The per-call cap and the item format change in M4: the MCP envelope `schema_version` is bumped when compact rows land, and the Skill is updated at the same time.
- The quality targets of section 15.3 are still assessed on six synthetic incidents only; the corpus has to grow before they mean much (section 15.1).

## Rejected alternatives

- **Stop or reduce the scope**: the slice already returns about a quarter of grep's bytes for comparable recall on precise queries, and never floods the context; the recall gap has an identified cause and lever.
- **Exhaustive pagination instead of ranking**: measured at 189,576 estimated tokens for one more evidence line, more than the window-cut grep.
- **Compression before ranking**: deduplication shrinks pages but does not bring late, relevant events to the first page; only the compact row format, which is cheap, is brought forward.
- **Capture (M5.1) before M4**: possible in parallel, but the value of a capture also depends on finding its relevant lines, which is the measured gap.
