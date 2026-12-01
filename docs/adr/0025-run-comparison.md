# ADR-0025: Comparison of two runs (M9, part 1)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 11.7 and 16 (M9); ADR-0011, ADR-0012, ADR-0014, ADR-0018

## Context

An investigation often has a good run and a failing one: the same playback on two firmware versions, or a test before and after a fix (section 11.7). Reading both sources separately makes the assistant spend its budget on everything they share. M9 asks for a comparison by patterns, states, latencies, new errors and metrics, with evidence from both sides, and for before and after captures driven by their ids.

## Decision

### Patterns as the unit of comparison

Each source is reduced, in one pass, to patterns keyed by:

- the component name;
- the severity;
- the message template (numbers and identifiers replaced, ADR-0011).

The key never uses an index's own string ids, so patterns line up across two snapshots. Each pattern keeps its count and its first and last events. The comparison filters (components, minimum severity, terms) apply to both sides.

### Scale

Two runs rarely have the same length. Baseline counts are multiplied by a scale before being compared with the target. The scale is the median, over the patterns seen at least 5 times on both sides, of the target count divided by the baseline count, when there are at least 3 such patterns; otherwise it is the ratio of matching events.

The median resists a flood of errors in one run, which would distort the event ratio. When the event ratio and the scale differ by more than a factor of 2, the comparison says so.

### Changes

| Kind | Rule |
|---|---|
| `new` | pattern absent from the baseline |
| `missing` | baseline pattern expected at least 3 times in the target (scaled count) and absent from it |
| `more` / `fewer` | in both, target count at least 4 times above or below the expected count, and differing by at least 5 events |

Each change carries:

- its kind, severity, component and the message of its first occurrence (target side when present);
- the count and the first and last event ids on each side;
- the expected count;
- a deterministic score. The score weighs severity first, then the strength of the change. A routine message that stops gets at least the weight of an information line, because its silence can be the symptom.

Changes are ordered by score, then kind, then position.

The comparison also gives:

- the components that are new or missing, or whose errors or volume changed beyond the same thresholds;
- the first event of a new warning-or-worse pattern in the target, as a place to start reading;
- notes on comparability: a scale taken from the event ratio, a scale far from that ratio, different formats.

It names differences, never causes.

### Interfaces

- **CLI:** `logscope compare <baseline> <target>` takes files or captures. A capture is `cap_<id>` for its stdout or `cap_<id>:stderr`, and only captures of the current project are accepted.
  - For a capture, the header adds its command, outcome and completeness, plus the M8.1 outcome line for Cargo.
  - Options: `--component`, `--severity-min`, `--term`, `--limit`, `--json`.
- **MCP:** `inspect view=compare` takes `source` (the run to explain) and `baseline`, both labels of the investigation. It uses the same filters and pages with a cursor. No new tool is added.
- **Event ids:** every change gives full event ids (`<snapshot>:<offset>`), readable with `evidence` or `read_evidence` on either side.

### Evaluation

`logscope-corpus compare-eval` compares each incident with a healthy run of the same scenario: the incident without its essential, supporting and consequence records. The distractors stay in both runs, as they would in a real pair.

- Over the 6 incidents, the top 5 changes show 13 of the 19 essential lines and the top 15 show 15 of them.
- No distractor appears.
- The first new problem is an essential line in 4 incidents.
- The missed lines are changes inside patterns both runs share (a buffer value reaching zero, a timeout whose template already occurs), or a property of the capture itself (where it starts). Comparing metrics and states is the next part.

See the [report](../benchmarks/2026-12-01-m9-compare.md).

## Consequences

- A failing run can be read through what it does differently: one call instead of two full explorations.
- Before and after captures of a test are compared by id, with their exit codes and outcome lines.
- Both runs of the evaluation share their noise, which favours the comparison: real runs also differ by their noise, where `new` information patterns will be more numerous (they rank below new warnings and errors).
- Not done in this part:
  - comparing metrics and state transitions (`MetricSeries`, `TransitionSeries` of the timeline summary);
  - latencies;
  - a multi-source timeline across clock domains;
  - alignment by anchors;
  - recording run conditions (versions, devices).

## Rejected alternatives

- **Diffing lines** (`diff` of the two files): timestamps, identifiers and interleaving make almost every line differ.
- **Event-ratio scaling only**: a flood of errors in the target makes every routine pattern look `fewer`.
- **A separate MCP tool**: the spec asks for a typed view without multiplying tools; `inspect` already selects sources and pages results.
- **Reporting rare patterns of the baseline as missing**: a pattern seen once is absent from most runs by chance; it must be expected at least 3 times.
