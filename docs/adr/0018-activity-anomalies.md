# ADR-0018: Activity histograms and explainable anomalies (M7, first part)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 7.3, 8.4, 10.1 (`inspect activity` and `anomalies`), 16 (M7); ADR-0011, ADR-0012, ADR-0015

## Context

Until M7 the only activity signal was a burstiness feature in `rank_components` (peak over mean of 10 s buckets). Section 8.4 asks for activity level changes with robust measures, new patterns, bursts and periods without an expected event, as observations rather than proofs, with comparable baselines and capture quality taken into account. `inspect` declared the `activity` and `anomalies` views as unavailable.

## Decision

### Frame

- Times are bucketed on the dominant clock: the group of comparable time domains (same kind, clock and date presence) holding the most events. Events without time or on another clock are counted and reported, never placed.
- The bucket width adapts to the span: the smallest round width from 1 ms to 7 days (1, 2, 5, 10, 20, 50... ms; 1, 2, 5, 10, 15, 30 s; 1, 2, 5, 10, 15, 30 min; 1, 2, 3, 6, 12 h; 1, 2, 7 days) giving at most the requested number of buckets (60 by default; 10 to 120 over MCP, 500 in the CLI). Buckets are aligned on multiples of the width. A bucket is a time range shown as an offset from the origin event, never as an invented instant.

### Anomalies

Each anomaly carries its kind, component, bucket range, observed and baseline rates (events per bucket), a strength in [0, 1] (never a probability of causality), its evidence events and a plain-language reason. Components with at least 20 timed events are examined, the 2,000 busiest at most; the others are counted as skipped.

- **Burst**: buckets at or above `max(10, 3 x median, median + 6 sigma)`, where `sigma = max(1.4826 x MAD, sqrt(median), 1)` over the component's active span; consecutive buckets are merged. Not computed with fewer than 10 buckets of span, or when the component is active in less than 30 % of them (occasional clusters have no baseline).
- **Rate change**: the split of the source's span (at least 5 buckets, or 10 %, on each side) that maximises the component's rate ratio relative to the rest of the source, kept when that relative ratio is at least 4 (or at most 1/4) and the observed count after the split is at least 5 standard deviations from the count expected from the before rate and the source's own change (Poisson approximation). A global verbosity change therefore raises nothing (base-rate correction). Splits where either side is empty belong to silence or new patterns.
- **Silence**: a run of empty buckets of a component that was active in at least 60 % (and 8) of its buckets before the run, longer than `max(5, 3 x (longest earlier gap + 1))` buckets, during which other components logged in at least 80 % of the buckets. A capture that stops or pauses for everyone is not a silence. The reason says whether the component resumed or stayed silent until the end of the capture, and that a log level change can also explain it.
- **New pattern**: a message template (the masking of ADR-0012, per component and severity) first seen after the first quarter of the span; kept when it is a warning or worse, or a new message of a component already active in the first quarter. At most 30, strongest first (severity, then rarity), with a warning when more exist.

### Interfaces

- `inspect view=activity`: rows `[from_s, events, warn, error, first_event]` for every bucket (one page unless the budget cuts it), the origin event and time, the width, and an ASCII chart (` .:-=+*#`, one character per bucket, any non-zero bucket at least `.`). `components` restricts the histogram.
- `inspect view=anomalies`: one object per anomaly with evidence offsets, the redacted first evidence message (160 characters), the reason, and a note that these are observations, not causes. Paginated with a cursor bound to the snapshot and the bucket count.
- CLI `logscope activity <file> [-c component] [--buckets N]` (a histogram with `#` bars) and `logscope anomalies <file>`, text or `--json`.

## Consequences

- On the six annotated incidents, anomalies alone point at 9 of 19 essential lines with at most 9 observations per incident, and flag 6 of 7 distractors ([report](../benchmarks/2026-12-01-m7-windows-anomalies.md)): a query-free entry point, not a filter. On 100 MiB (1.3 million events, cached index) `activity` takes about 0.1 s and `anomalies` 0.25 s on the development machine.
- On real excerpts spanning weeks (loghub samples), new patterns are common; results are ordered by strength and paginated.
- Not done in this part of M7: sequences and critical transitions beyond profiles, the correlation-identifier index and bounded expansion, and using these anomalies as `rank_components` features (its burstiness feature is unchanged, so M4 rankings and benchmarks stay comparable).

## Rejected alternatives

- Z-scores on mean and standard deviation: a single burst inflates the deviation it is measured against; median and MAD do not.
- A fixed bucket width: seconds are too fine for a day of logs and too coarse for a 10-second test output.
- Reporting a silence whenever a component stops: a truncated capture, the end of a test or a normally sparse component would all look like crashes.
- Placing aggregates at the bucket's centre time: section 8.5 forbids fictitious instants; offsets and evidence events are used instead.
