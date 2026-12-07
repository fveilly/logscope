# ADR-0064: The first timeline page starts near the anchor (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 8.6, 10.1, 16 (M13.1); ADR-0012, ADR-0063

## Context

Spec section 8.6 says a timeline keeps, within the window and subject to budget, its anchors and their neighbouring messages. The M13.1 miss classification ([report](../benchmarks/2026-12-07-m13.1-miss-classification.md)) found that it did not:

- The entries of a timeline are in time order, and the first page started at the window start.
- The byte cap then cut the page from its end. With the usual window (60 s before, 10 s after) on a dense logcat or syslog source, the page shown ended 0.3 to 32 s into the 70 s window, before the anchor.
- `rank-timeline` missed 5 essential lines this way, on h01, h02, i03 and i07, all of them within a second of the anchor.

## Decision

- **First page:** without a cursor, the page starts `limit / 4` entries before the entry of the earliest anchor (7 at the default 30). With limit 1 it is the anchor itself.
- **The anchor is always shown:** when the byte cap would cut the page before the anchor, the entries before it are dropped one by one until it fits (`fit_timeline_page`, shared by the CLI and the MCP server).
- **Nothing becomes unreachable:**
  - `earlier_cursor`, with `earlier` (the count), pages through the entries before the page shown, up to it. Its cursor is `t2.<hash>.<start>.<end>`, and its pages stop at `end`.
  - `next_cursor` continues after the page as before (`t1.<hash>.<pos>`).
  - `complete` is true only when neither remains.
- **Compatibility:** `earlier_cursor` and `earlier` are new fields. The existing fields keep their meaning: `next_cursor` continues after the page. So the CLI and MCP schema versions do not change (docs/api.md). Only the content of a first page changes.
- **Summary mode** is unchanged: it covers the whole window.

## Consequences

- On the frozen benchmark, the timeline strategies find 10 more essential lines and return 7 % fewer bytes. `rank-timeline` goes from 35/46 to 37/46 on development and from 15/20 to 16/20 on the holdout.
- Two lines are lost, and the maintainer accepted the trade (ADR-0063 amendment):
  - i05: the first dated line was only on a page from the window start.
  - i08: the cause is a minute before a late symptom anchor.
  
  Both stay behind `earlier_cursor`. The Skill says to follow it, or to use `summary`, when the cause may be earlier.
- A client that paged forward from the first page to read the whole window must now also follow `earlier_cursor`.

## Rejected alternatives

- **Centring the anchor in the page:** the byte cap cuts from the end, so a centred anchor is the first thing lost on a dense source.
- **A lead proportional to `before_ms / (before_ms + after_ms)`:** with 60 s before and 10 s after, six sevenths of the page would come before the anchor, which the cap would then drop.
- **A first page made of the window start and the anchor's neighbourhood:** two ranges in one page break the rule that a page is one contiguous run of entries that cursors continue.
- **Choosing the lead on the benchmark:** that would tune on the corpus. A quarter of the page is a fixed rule, and the anchor-keeping fit protects it from the cap.
