# M3.5 benchmark — MCP vertical slice, scripted investigations (Windows, non-reference)

- Date: 2026-11-30
- Milestone: M3.5 (spec section 16)
- Status: **non-reference** platform (ADR-0007). Byte and token counts do not depend on the platform; durations are not reported.
- Machine: AMD Ryzen 7 7800X3D, Windows 11 Home (build 26200); Rust 1.100.1 (`stable-x86_64-pc-windows-msvc`), `--release`
- System under test: `logscope mcp` 0.0.1 (tools `open_investigation`, `search_events`, `read_evidence`), default limits: 2,000 estimated tokens per call (6,000 bytes), 4,000 at most (12,000 bytes), estimator `conservative-v1` (bytes / 3, rounded up).
- Corpus: digests `corpus/checksums.sha256` of 2026-11-30 (unchanged since M0).
- Raw data: [m35-mcp](data/2026-11-30-m35-windows-mcp.json) (every call, its arguments, size, matches and the essential evidence it surfaced). Comparison: [M0 grep baseline](2026-11-30-m0-windows-baseline.md).
- Command: `logscope-corpus bench-mcp --logscope target/release/logscope --machine "<description>"`

## What is measured

A minimal MCP client starts `logscope mcp` with the corpus as project directory and replays fixed strategies on the six incidents, each strategy in a fresh investigation. Every response is scored: an essential evidence line counts as found when it appears in a response (a search item's line range, an evidence excerpt or one of its context lines). Sizes are the exact bytes of the tool results; tokens are the server's own conservative estimate (the per-call debit recorded in the registry).

The strategies are mechanical. They stand in for an assistant that would only run the M0 naive queries, so that the slice can be compared with grep on the same queries. They do not measure Claude's reasoning: live runs are covered by the [agentic protocol](agentic-protocol.md).

| Strategy | Calls per incident |
|---|---|
| `same-queries` | `open_investigation`, then every naive query as a regex `search_events`, first page only |
| `same-queries-warn` | the same, with `severity_min: warn` |
| `same-queries-exhaustive` | the same queries, every page (`limit` 100, `max_tokens` 4,000), at most 30 pages per query |
| `symptom-window` | the first naive query (warn and above); its first match as anchor; warnings from 60 s before to 10 s after it (3 pages); `read_evidence` on the anchor |

## Results

Totals over the six incidents (19 essential evidence lines):

| Strategy | Calls | Bytes returned | Estimated tokens | Essential found |
|---|---:|---:|---:|---:|
| `same-queries` | 22 | 50,468 | 18,579 | **10 / 19** |
| `same-queries-warn` | 22 | 44,362 | 16,541 | 8 / 19 |
| `same-queries-exhaustive` | 112 | 542,584 | 189,576 | 11 / 19 |
| `symptom-window` | 33 | 125,340 | 44,413 | 3 / 19 |
| M0 grep, same queries, each output cut at 30,000 characters | 16 | 187,998 | ≈ 47,000 (bytes / 4) | 12 / 19 |
| M0 grep, same queries, full outputs | 16 | 1,356,140 | ≈ 339,000 (bytes / 4) | 15 / 19 |

Per incident, `same-queries` against grep within its window: i01 3/5 vs 3/5, i02 2/3 vs 3/3, i03 2/4 vs 2/4, i04 2/3 vs 2/3, i05 1/2 vs 1/2, i06 0/2 vs 1/2. The six `open_investigation` calls cost 1.7 to 2.0 KB each (11.6 KB of the 50.5 KB); the tool list costs 5,515 bytes once per session.

## Reading

1. **Bounded output works.** No response exceeded its cap; the same queries cost about a quarter of the bytes grep puts in the window (50 KB against 188 KB), and no call can flood the context. Redaction and the seen history cost nothing visible here.
2. **File-order pages miss what comes late.** A broad query returns its first matches in file order: the symptom query of i01 matches 1,514 events and the first page (20 items) shows the noise of the first minutes, not the buffer lines at line 14,817. The same holds for i03 (2,693 matches) and i06 (3,991). Exhaustive paging does not fix it: 189,576 estimated tokens, more than the window-cut grep, for one more piece of evidence, and the 30-page cap still stops before the end of the i01, i03 and i06 queries.
3. **Anchoring on the first match is worse than nothing.** `symptom-window` takes the first match as the symptom. In i01, i03 and i06 it is an early, unrelated event, and the 70-second window around it holds no evidence; in i02 and i04 the anchor is right, but the warning-only window misses causes logged at INFO or earlier (3/19 overall). An agent needs the *relevant* match first: ordering by severity, rarity and proximity to anchors (M4) is the lever, not more pages.
4. **Items are 2.4 times larger than the line they describe.** A search item costs 258 bytes on average against 107 bytes for a logcat line (174 for a JSON line): field names, the id and the line range are repeated in every item. At equal budget, a page carries 2.4 times fewer events than the raw text would. A compact row rendering is needed before deduplication and templates (M5) can pay off.
5. **The default search target misses component names.** `hdmi` (i03) and `codec` (i05) match hundreds of lines with grep because they appear in the tag, but match the message of 1 and 2 events only. Matching terms against the component as well, or saying so in the Skill, is needed.
6. **Severity filters hurt causes logged at INFO**: `same-queries-warn` loses the i04 cause (INFO) and the i05 codec restart, as the incidents were designed to show.

These results motivate the decision recorded in [ADR-0010](../adr/0010-m35-decision.md).

## Limits

- Mechanical strategies, naive queries written by the author of the scenarios (known bias, see [benchmarks.md](../benchmarks.md)); six synthetic incidents.
- The live Claude Code runs (three conditions, tokens actually observed, evidence cited in the answer) are specified in the [agentic protocol](agentic-protocol.md) and have not been run yet: they need a `claude` CLI and consume the user's model usage.
- Bytes / 3 and bytes / 4 are estimates, not tokenizer measurements; the comparison is made in bytes.
- The 30,000-character window approximates the truncation of Claude Code's Bash tool; it is not a measurement of the client.
