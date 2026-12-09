# ADR-0083: Comparison scale needs agreement; JSON values come from the message

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 8.7, 16 (M9); ADR-0025, ADR-0082

## Context

The [benchmark on incidents that defeat obvious searches](../benchmarks/2026-12-09-m13.3-hard.md) ran `compare` on the g02 pair (a checkout service whose release shortens a price cache TTL) and got a misleading result:

- **Scale.** Counts of the baseline are scaled by the median target/baseline ratio of the patterns seen at least 5 times on both sides. g02 has four such patterns: two unchanged (`request completed`, the 182 settings) and two eight times more frequent (`cache miss`, `price fetched`). With an even count the median is the upper middle value, 8.0, so the unchanged patterns were reported as `fewer` and the surge itself was not reported as `more`.
- **Values.** The numbers of a JSON Lines record were read from the whole record, so the `above_range` changes listed for the cache patterns came from the year of the `ts` field and from trace ids whose hexadecimal digits start with decimal ones.

One LogScope session trusted that comparison and missed the cause. ADR-0082 forbids tuning LogScope on the `g` incidents; a fix found there needs confirmation on other incidents.

## Decision

- **The scale needs agreement.** The median of the shared patterns is the scale only if more than half of them lie within a factor of 2 of it; otherwise counts are scaled by the event ratio, with a note that the shared patterns disagree. On g02 the scale becomes 1.714 and the comparison reports exactly two changes, `more` cache misses and `more` price fetches.
- **A JSON record is not its message.** When the message of an event is a JSON object, its numbers are read from the message field (`msg`, `message`, `MESSAGE`, `text`, `log`, `Message`, the backends' defaults); numeric fields stay tracked as attributes.

## Confirmation on the corpus

`logscope-corpus compare-eval` before and after the change, on the 30 corpus incidents and both healthy runs:

- With the shared noise: no difference.
- With the other noise: the false value changes of the three JSON Lines incidents disappear (i06 and h03 from 2 to 0, h04 from 4 to 0), and h04 shows its two essential lines on the first page instead of one. Totals: false differences on the first page 20 to 18 (development) and 12 to 7 (holdout). No other incident changes.
- The scale rule changes no corpus comparison: in all of them more than half of the shared patterns agree with the median.
- `quality --report`: no regression against the baseline (330 scores).

The holdout figures are a check of the change, not its motivation (ADR-0060).

## Rejected alternatives

- Treating long hexadecimal tokens such as `8902103422295abc` as identifiers in plain-text messages: it moves the slots of other numbers in logcat messages with window ids, and on i03 it added two false value changes and moved an essential line off the first page.
- Weighting the median by event counts: a failure that changes the rate of the dominant pattern would then set the scale.
- Reporting changed values of a setting (the TTL itself): both runs log the same setting messages the same number of times, so this needs a comparison by attribute value, a feature of its own.
