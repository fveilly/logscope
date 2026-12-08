# ADR-0063: Frozen regression corpus and classification of every miss (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 5.5, 8.6, 8.7, 15, 16 (M13.1); ADR-0060

## Context

The first M13.1 item asks to "reproduce the committed M13 baseline; freeze the existing regression corpus and classify every miss (parser, discovery, ranking, axis, comparison, budget or corpus defect)".

What existed:

- The M13 corpus: 30 synthetic incidents, 21 development and 9 holdout, with digests in `corpus/checksums.sha256`.
- A baseline of 330 scores in `docs/benchmarks/data/quality-baseline.json`, checked in CI by `logscope-corpus quality`.
- ADR-0060's holdout rule: a holdout result may not motivate a change. An incident used that way moves to development.
- The next M13.1 items change parsing, timelines and comparison, so the corpus that measures them must not move with them.

## Decision

- **Baseline:** reproduced exactly on the M13 machine (330 scores, no regression).
- **Frozen regression corpus:** the 30 incidents as digested on 2026-12-07 and the 330 scores.
  - No incident, log or annotation of it is edited to make a fix pass.
  - A corpus defect is fixed in the scorer, or recorded as a known miss.
  - `quality --update` only for a reviewed run that improves a score or explains each larger output.
  - New incidents go to a separate, fresh set, never into the frozen one.
- **Classification:** each essential line missed by `rank-evidence`, `rank-timeline` or `symptom-rank`, per strategy, after checking:
  - the parsed event;
  - the ranking with the strategy's arguments;
  - the timeline around its anchor;
  - the comparison with the synthetic healthy run.
- **Result:** 22 lines of 66, 43 (line, strategy) misses:
  - ranking 6 lines;
  - parser 5;
  - axis 5;
  - budget 2;
  - comparison 2;
  - discovery 1;
  - corpus 1.

  Details: [the report](../benchmarks/2026-12-07-m13.1-miss-classification.md) and [its data](../benchmarks/data/2026-12-07-m13.1-misses.json).
- **Two defects added to M13.1, both seen on development incidents:**
  - the first timeline page starts at the window start and can end before the anchor;
  - a ranked component's representative events ignore the anchors and the terms.
- **Holdout:** the holdout misses were inspected. ADR-0060's rule applies unchanged: a fix motivated by a holdout-only cause moves that incident to development. The holdout-only causes are h02's component name match and h05's PostgreSQL severity. The fresh set of M13.1's fifth item becomes the unseen measure.

## Consequences

- M13.1 fixes are measured against an unchanged corpus; a gain cannot come from editing it.
- The order of the remaining items follows the counts:
  - ranking representatives and timeline paging: 14 misses together, 11 of them on development incidents, no new format;
  - payload enrichment: 10 misses;
  - record-order timelines: 5 misses; i13's 3 need a media-time axis instead;
  - comparison: 6 misses, which needs paired runs that the scripted strategies do not have.
- h08's container Java/GC payload is a first fixture of payload enrichment (section 5.5), so h08 moves to development when it lands; h07 moves too if its payload is used to design it. The holdout keeps 7 or 8 incidents until the fresh set exists.

## Amendment (2026-12-07): first fix, and a correction

- **Correction:** i16:1007 was first classified as a budget miss (compaction). The grouping comes from the template of OTLP messages, computed on the raw JSON record: a parser miss. The report and its data are corrected.
- **Accepted regressions:** the first-page fix ([ADR-0064](0064-timeline-first-page-near-the-anchor.md)) finds 10 more essential lines and loses 2 (i05 and i08). The maintainer accepted the trade. The baseline was updated with both losses recorded in the [report](../benchmarks/2026-12-07-m13.1-miss-classification.md#fix-the-first-timeline-page-starts-near-the-anchor). A regression is accepted only that way: by the maintainer, with its cause written next to the gain.
- **Second accepted regression:** templates on the decoded message ([ADR-0066](0066-templates-on-the-decoded-message.md)) find i16:1007 with three strategies and lose no line. i14 returns 12 to 32 % more bytes in four strategies, because its Windows event messages now form one template per service and state. The maintainer accepted it, and the baseline records it.
- **Third accepted regression:** ranking representatives near the anchors and one-off events ([ADR-0069](0069-ranking-representatives-near-anchors-and-one-off-events.md)) find 10 more essential lines (i03, i07, i12, i16 and h05) and lose none. On h07, h08 and i09, whose events form one `(none)` group, `rank-evidence` and `symptom-rank` read one or two more one-off events: 15 to 58 % more bytes for the same recall. The maintainer accepted it, and the baseline records it.
- **Fourth accepted regression, and h08 moves to development:** payload enrichment ([ADR-0070](0070-payload-enrichment.md)) finds 4 more lines of i10 and loses 1 (i10:470 with `anomalies`, now the 11th anomaly); bytes rise on h08 and i10 by 10 to 75 %. The maintainer accepted it. h08's payloads shaped the change, so it moved to development as announced above: the holdout keeps 8 incidents (18 essential lines) until the fresh set exists.
- **Fifth accepted regression:** record-order timelines ([ADR-0071](0071-record-order-timelines.md)) find 8 more development lines and lose none: i12:18, i17:44, i18:78, i19:29, i20:1 and i21:43, with `rank-timeline` or `symptom-timeline`. On the untimed incidents (i12, i13, i17 to i21, h09), the timeline calls that were refused now return pages: 6 to 10 KB more per strategy, 15 incident-strategy pairs. The maintainer accepted it, and the baseline records it.

## Rejected alternatives

- **One category per line only:** the same line can be a ranking miss for one strategy and a budget miss for another (i03, i07); the per-strategy cause is what a fix acts on.
- **Re-annotating the corpus where a scorer limit shows (i05's coverage fact):** that would move the frozen corpus; the scorer can credit it instead.
- **Classifying the eight baseline strategies:** they are reference points (naive queries, windows), not engine paths to fix.
