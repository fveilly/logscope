# M5 benchmark: timelines and conservative compression (Windows, non-reference)

- Date: 2026-11-30
- Milestone: M5 (spec section 16); design: [ADR-0012](../adr/0012-compression-timelines-budgets.md)
- Status: **non-reference** platform (ADR-0007). Byte and token counts do not depend on the platform; durations are orders of magnitude.
- Machine and toolchain: as in the [M3.5 report](2026-11-30-m35-windows-mcp.md); `logscope mcp` 0.0.1, envelope `schema_version` 2, five tools.
- Corpus: digests `corpus/checksums.sha256` of 2026-11-30 (unchanged); 1 GiB noise from `logscope-corpus generate --noise-mib 1024`.
- Raw data: [m5-mcp](data/2026-11-30-m5-windows-timeline.json). Command: `logscope-corpus bench-mcp --logscope target/release/logscope --machine "<description>"`.

## New strategies

| Strategy | Calls per incident |
|---|---|
| `symptom-timeline` | the first naive query in relevance order (5 rows); its first row as anchor; `timeline` compact, then summary (60 s before, 10 s after) |
| `rank-timeline` | `rank_components` as in `rank-evidence`; the first representative event of the top component as anchor; `timeline` compact, then summary |

Scoring now counts every event reference `[offset, line, time]` of a response: rows, the last occurrence of a group, metric extremes and first zeros, transition points, first errors, gaps. A line in the middle of a group (represented only by its count) does not count.

## Results

Totals over the six incidents (19 essential evidence lines); earlier strategies unchanged since M4:

| Strategy | Calls | Bytes returned | Estimated tokens | Essential found |
|---|---:|---:|---:|---:|
| `same-queries` (relevance, M4) | 22 | 55,083 | 20,116 | 14 / 19 |
| `rank-evidence` (M4) | 18 | 66,356 | 23,555 | 17 / 19 |
| `symptom-timeline` | 22 | 72,773 | 26,015 | 8 / 19 |
| **`rank-timeline`** | 24 | **96,872** | 34,206 | **18 / 19** |
| grep, outputs cut at 30,000 characters (M0) | 16 | 187,998 | ≈ 47,000 (bytes / 4) | 12 / 19 |
| grep, full outputs (M0) | 16 | 1,356,140 | ≈ 339,000 (bytes / 4) | 15 / 19 |

`rank-timeline` per incident:

| Incident | Found | Bytes | Estimated tokens |
|---|---:|---:|---:|
| i01 playback freeze | 5/5 | 17,534 | 6,164 |
| i02 DRM renewal | 3/3 | 16,709 | 5,889 |
| i03 vendor HDCP | 3/4 | 17,439 | 6,132 |
| i04 HbbTV, INFO-only cause | 3/3 | 16,274 | 5,744 |
| i05 inconclusive (late capture) | 2/2 | 15,854 | 5,604 |
| i06 JSONL pool | 2/2 | 13,062 | 4,673 |

The i05 timeline shows the first dated line of the capture (the clue that it starts after the crash), which no search strategy surfaced. i03 still misses "video muted HDCP_FAIL": inside the window but in a group of similar vendor lines, represented by its count.

## Compression

Events represented by the first compact page of each `rank-timeline` (sum of the groups' `n`), against the page size:

| Incident | Rows | Events represented | Bytes | Events per KB |
|---|---:|---:|---:|---:|
| i01 | 16 | 881 | 5,538 | 163 |
| i02 | 16 | 1,121 | 5,554 | 207 |
| i03 | 16 | 1,189 | 5,574 | 218 |
| i04 | 13 | 1,025 | 5,503 | 191 |
| i05 | 15 | 222 | 5,535 | 41 |
| i06 | 9 | 845 | 5,410 | 160 |

Raw logcat carries about 9.6 lines per KB (107 bytes per line; JSONL 174): compact pages represent 4 to 23 times more events per byte, while keeping counts, intervals, extremes, first zeros, error codes and the references of first and last occurrences. In the 70-second window around the i01 freeze, filtered on the three relevant components, 224 events fold into 14 entries that tell the whole story (segment failures, buffer draining to its first zero at line 14817, READY to BUFFERING, decoder starving, give-up, playback error).

## 1 GiB

`noise-1024mib.log` (1,073,741,712 bytes, 10,019,366 events), index built once (6.7 s with the overview), then:

| Call | Duration (process, warm index) | Result |
|---|---:|---|
| `timeline --mode compact`, 60 s before, 10 s after | 0.65 s | 7,327 events in the window, 245 entries, first page 14 rows, 5.6 KB |
| `timeline --mode summary`, same window | 0.67 s | 28 items, 4.6 KB |
| `timeline --mode raw`, same window | 0.64 s | 7,327 entries, first page 30 rows, 6.0 KB |
| `timeline`, ±500 hours | 0.6 s | `RESOURCE_LIMIT` (exit 3): "more than 1000000 events match; narrow the time window or add filters" |

## Against the targets

| Target | Result |
|---|---|
| 15.3 Essential evidence ≥ 90 % under 12,000 estimated tokens | **18/19 = 95 %** with `rank-timeline`, at most 6,164 estimated tokens per incident (indicative: six incidents) |
| 15.3 Output cap | No response beyond its cap; property test on the renderer; per-call pages at 500 tokens tested over stdio |
| 15.3 Transmitted volume ≥ 90 % reduction vs raw logs | The six investigations return 96.9 KB for 12.9 MB of logs read (99.2 %); compact pages 4 to 23 times denser than raw lines |
| M5: 1 GiB tested or explicit limit | Both: timelines in under 0.7 s; explicit `RESOURCE_LIMIT` beyond 1,000,000 events |
| M5: compression vs grep | 18/19 for 97 KB against 15/19 for 1.36 MB (grep, full outputs) or 12/19 for 188 KB (cut outputs) |

## Limits

- Six synthetic incidents written by the author; mechanical strategies; the live Claude Code runs remain to be done ([protocol](agentic-protocol.md)).
- The estimator is not calibrated yet: `logscope-corpus token-samples` writes the samples, real counts are needed (see ADR-0012).
- A line inside a group counts as found only through the group's first or last occurrence or a referenced value; an assistant would call `read_evidence` or a narrower raw timeline for the rest.
