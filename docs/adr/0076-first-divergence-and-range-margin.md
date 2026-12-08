# ADR-0076: First divergence, landmark alignment and a range margin in comparisons (M13.1)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 8.7, 16 (M13.1); ADR-0025

## Context

The M9 comparison (ADR-0025) lists the patterns that are new, missing, more or less frequent in a failing run, and the numbers of shared patterns that reach zero or leave their range. It orders them by score and gives one place to start: `first_new_problem`, the first target event of a new warning-or-worse pattern.

Section 8.7 asks to find the first meaningful divergence in comparable windows, to align phases by anchors or milestones rather than line numbers, to keep evidence ids on both sides, alignment confidence and alternatives, and to treat a missing event as evidence of absence only within a covered interval. It also asks to report first-divergence accuracy and false differences separately.

`compare-eval` built each healthy run from the incident without its annotated records, with exactly the same noise. On the 22 development incidents:

- `first_new_problem` is absent in 9 of 22: the cause is logged at info level, or the format has no severity (syslog, build outputs).
- Every change shows an annotated line except for one incident, so false differences cannot be measured: real runs also differ in their noise.

## Decision

- **First divergence.** Among the 15 highest-scored changes (about one page), the candidates are the point changes: `new`, `missing`, `reaches_zero`, `above_range` and `below_range`. Rate changes (`more`, `fewer`) and `shifted` have no single point. The first divergence is the candidate that comes first in the target. Up to three more follow as alternatives. Each gives its rank in the change list, kind, message, `target_at` and `baseline_at` ids. It is chosen without regard to severity: an info line that is new can be where two runs part.
- **Landmarks.** Patterns seen exactly once on each side, kept in the longest chain that has the same order on both sides, align the two runs (`landmarks`: their number).
- **Missing patterns.** A missing pattern is placed after the landmark that precedes its first baseline occurrence, at the same distance: in time when both sides have timestamps, in events (scaled) otherwise. It is `covered` only if the target lasts that long. An uncovered one cannot be the first divergence, and a note says the target capture stops earlier.
- **Range margin.** `above_range` and `below_range` also need the new extreme to lie beyond half the baseline's spread from its range. Values drawn from a wide range reach new extremes in any run: a latency spread over 100 to 9,900 ms whose minimum falls from 106 to 3 ms is not a change. `reaches_zero` is unchanged. A buffer that drains to 0.24 s in the good run and to 0 in the failing one sits as close to its range as a noise counter that reaches 0 from 1, so a margin cannot separate them.
- **Output.** CLI `compare --json` and MCP `inspect view=compare` add `first_divergence`, `divergence_alternatives`, `landmarks`, and `covered` on `missing` items. The text output adds a `first divergence:` line. `first_new_problem` stays. The fields are additions, so no schema version changes.
- **Evaluation with other noise.** `compare-eval` also builds each healthy run from another run of the scenario: every generator of the corpus is reseeded (`rng::with_variant`; variant 0 is the reference corpus, whose digests are unchanged). Both runs then differ by their noise. For each baseline it reports:
  - essential lines shown by the top 5 and top 15 changes;
  - false differences: top changes that show no essential, supporting or consequence line;
  - the annotated role of the first divergence.

  Totals are given per split.

## Consequences

Development, 22 incidents, 47 essential lines ([report](../benchmarks/2026-12-08-m13.1-divergence.md)):

- **Same noise:**
  - The first divergence lands on an annotated line in 19 of 22 incidents: 9 essential, 10 supporting, a precursor such as the start of a nightly job.
  - It is absent where the comparison finds no change (i13, h08). On i14 it is a distractor: the scorer counts no essential line for that XML incident at all.
  - `first_new_problem` is essential in 10 and absent in 9.
  - The change lists are unchanged.
- **Other noise:**
  - The range margin cuts false differences from 26 to 20 in the top 5 and from 75 to 36 in the top 15.
  - Essential lines in the top 15 rise from 27 to 33, as many as with the same noise.
  - The first divergence is unannotated in 4 of 22 incidents, against 6 without the margin.
  - The remaining false differences come from:
    - noise counters that reach zero;
    - messages that one run's noise produced and the other's did not, such as a key code or a test name.
- **No ranking or search change:** the frozen quality baseline is unchanged (330 scores).
- The holdout totals are recorded in the data file and motivated nothing.
- **Not validated on real pairs.** No authorised real healthy/failing pair exists in the corpus, so first-divergence accuracy on real runs is unknown. The M13.1 item on real captures and pairs stays open.

## Rejected alternatives

- **Severity-first divergence:** it is what `first_new_problem` already does, and it finds nothing when the cause is at info level or the format has no severity.
- **Earliest change of any kind:** rate changes have no point. Patterns present from the start would always come first.
- **Aligning by line number or elapsed time from the start:** two runs rarely start at the same moment or log at the same rate. Landmarks follow what both runs actually did.
- **A statistical test on value distributions:** heavier, and harder to explain in one line of output than a margin on the baseline's spread.
- **A margin on `reaches_zero`:** it removed the essential buffer-empty change of i01 on development data.
