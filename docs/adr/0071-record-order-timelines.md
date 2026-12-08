# ADR-0071: Source-local record-order timelines (M13.1)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 8.6, 16 (M13.1); ADR-0012, ADR-0026, ADR-0060, ADR-0063, ADR-0064, ADR-0065

## Context

A timeline was a time window in the anchors' clock domain: an anchor without a timestamp was refused (`CLOCK_UNALIGNED`). Build, test and media-tool outputs often have no timestamps. On the frozen corpus, the miss classification (ADR-0063) counted four `axis` misses: i12:18, i12:89, i19:29 and h09:65. On LogChunks (ADR-0065), `timeline` refused 1822 of 1872 development calls. Section 8.6 asks for a second axis: N records before and after an anchor, in the source's own order, with no time inferred.

## Decision

- **Two axes, chosen by the request.**
  - The time axis stays the default.
  - `before_events` / `after_events` select the record axis: MCP `timeline` parameters, and CLI `--before-events` / `--after-events`.
  - When only one of the two is given, the other takes its default: 30 records before, 20 after.
  - Each bound is at most 10,000 records.
  - The record axis rejects the time options. MCP refuses `before_ms`, `after_ms`, `max_gap_ms` and `sources` with `INVALID_QUERY`. The CLI declares `--before`, `--after` and `--max-gap` as conflicting; their defaults do not count.
- **The window.**
  - It runs from `before_events` records before the first anchor (in file order) to `after_events` records after the last anchor, clamped to the source.
  - An edge that falls inside a segmented record (a line longer than the framing limit) moves outward to the whole record.
  - Filters (terms, components, severity) apply inside the window, and the anchors are always kept.
  - Anchors may be timed, untimed, or on different clocks.
  - The window never spans sources: a merged timeline (`sources`) stays a time-axis operation.
- **No time is inferred.**
  - Entries keep file order.
  - Compact mode groups repetitions without the `max_gap_ms` time rule and gives no `every_ms` interval.
  - The summary reports a gap only between two neighbouring records on the same clock. This rule also covers a mixed source.
  - Pagination, the first page near the anchor (ADR-0064), redaction and the byte cap are unchanged.
- **The response states the axis.**
  - The MCP and CLI JSON `window` gets `"axis": "records"`, `from` and `to` as event references (`[offset, line, time]`), the event count, and the two bounds. The CLI text header reads `record order -30/+20` with lines instead of times.
  - A time-axis response is unchanged, so it costs no extra bytes.
  - The time axis's refusal of an untimed anchor now names the record-order window as the alternative.
- **Benchmark.** When a timed window is refused with `CLOCK_UNALIGNED`, `bench-mcp`'s `timelines` step asks for the record-order window (30 before, 20 after), compact and then summary. An agent following the error message would make the same calls. The refused call is still recorded and counted.

## Consequences

- **Frozen corpus.**
  - Development `rank-timeline` goes from 40 to 43 of 48 essential lines: i19:29, i20:1 and i21:43.
  - Development `symptom-timeline` goes from 27 to 32: i12:18, i17:44, i18:78, i19:29 and i21:43.
  - No line is lost.
  - i12:89 is still missed: it lies outside the 30/20 window of the anchors that both strategies use.
  - i13's untimed progress lines need a media-time axis, not this one (ADR-0063).
- **Accepted regressions (ADR-0063).** Bytes rise on the untimed incidents, because the calls that were refused (about 210 bytes) now return two pages:
  - 6 to 10 KB more per strategy, 15 incident-strategy pairs;
  - i12, i13, i17 to i21, and holdout h09.

  The maintainer accepted them, and the baseline records them. The holdout figures (h09: no line gained) motivated nothing.
- **LogChunks development (ADR-0065's split, rerun).**
  - `symptom-timeline`: 367 to 1,491 lines; 271 to 351 incidents with at least one line.
  - `rank-timeline`: 230 to 954 lines; 189 to 267 incidents.
  - Bytes: 1.46 MB to 4.46 MB and 1.21 MB to 4.26 MB.
- **API.**
  - Two optional parameters and a `window.axis` field: compatible changes (docs/api.md), so no schema version changes.
  - The `Timeline` structure of the engine gains `axis`.
  - The MCP tool list grows past the 18,000-byte test budget, even after shorter timeline descriptions (18,180 bytes). The maintainer raised the budget to 18,500.

## Rejected alternatives

- **Inferring timestamps from neighbouring timed records, or from record numbers.** This would claim durations nobody logged. Section 8.6 forbids it, and the summary's gaps and compact intervals would become fiction.
- **Switching to the record axis on the time axis's refusal.** This would hide the change of meaning from the caller. The error names the alternative, and the caller chooses it.
- **A record-order merged timeline (ADR-0026).** Two sources have no common record order. Interleaving them would invent one (section 8.6).
- **Always writing `axis` in the window.** That costs bytes on every timed timeline for a value the request already implies.
