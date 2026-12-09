# ADR-0081: Source labels in request order, comparison on open, compact batches (M13.3)

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 10.1, 15.2.3 (M13.3); ADR-0079, ADR-0080

## Context

After ADR-0079 and ADR-0080, the `logscope` condition of the agentic benchmark costs about as much as `grep` on the long captures but about 0.19 USD per session on the healthy/failing pairs, against 0.11 to 0.13 for the other conditions, with 9 turns instead of 5 to 7 and about 29,000 cache-write tokens instead of 14,000 to 17,000 ([report](../benchmarks/2026-12-09-m13.3-slim-schemas.md)). The pair transcripts show three things:

- **Labels did not follow the request order.** `open_investigation` labels sources in the registry's attachment order, sorted by `attached_at_ms` and then by snapshot digest. Sources attached within the same millisecond, the usual case, were labelled in digest order: in 28 of the 36 pair sessions of the four runs, the failing log, given first, was `s2`. The model reads the file names in the result, and sessions with swapped labels cost the same as the others (0.186 against 0.181 USD), but searches written for `s1` ran on the other log.
- **The comparison came late.** `inspect` view `compare` names the cause of i08 and i16 in one result of about 2 KB (the removed `AMQP_URL`, the release-candidate fraud model), but only 6 of the 18 pair sessions of the last two runs called it, after two to five other calls.
- **Batch items repeated their envelope.** Over 121 batch items of the last run, `budget`, `columns`, `tool`, `schema_version` and `investigation_id`, the same in every item, took about 32 KB, against 94 KB of rows.

## Decision

- `attach_snapshot` gives each source of an investigation an attachment time strictly after the previous one, so labels follow the order of the request. Investigations already recorded keep their order.
- `open_investigation` takes `baseline`, the path or label of a healthy run among the sources; the result then holds `compare`, the compare view of the first other source against it, with an output target of 1,200 estimated tokens (or its error body). Searches given with it that name no source run on the other sources only, the comparison covering the healthy run, with an output target of 1,500 instead of 2,000. The server instructions and the Skill say to open a healthy run with the failing one and give it as `baseline`.
- A `search_events` batch gives `budget` (the ledger after the last search) and `columns` (when every item has the same) once, at the top; items no longer carry `budget`, `columns`, `tool`, `schema_version` or `investigation_id`. Batches are not yet in a release, so this changes no published shape.

## Consequences

- With a baseline, the first call of a pair investigation returns the comparison with the overviews and first searches. Replaying the first calls of the pair rerun below on the final code gives 85.8 KB for the 9 calls instead of 101.0 KB, the comparison keeping the cause in all three cases.
- The source overviews of `open_investigation` repeat some content (`most_warnings_errors` often lists the same components as `top_components`, `quality` when every event parsed fully); they are fields of a released tool, so trimming them waits for a schema version bump.
- About 270 bytes less per batch item (estimated from the last run's transcripts).
- The tool list grows to 16,877 bytes, under the smoke test's bound of 17,000.
- Measured on a rerun of the three pairs, before the lower targets and the searches that skip the baseline ([report](../benchmarks/2026-12-09-m13.3-pairs.md)): every session passed the healthy run as `baseline`, all 9 answers were correct, and a pair session went from 0.179 to 0.151 USD and from 8.5 to 6 median turns, the turns of `grep`, `native` and `rtk` (0.120 to 0.133 USD). The difference left is the size of the session: about 24,000 cache-write tokens against 16,000 to 17,600.
- With the final code, a same-day rerun of the four conditions ([report](../benchmarks/2026-12-09-m13.3-agentic-final.md)) put a LogScope pair session at 0.135 USD against 0.132 to 0.146 for the others, and every condition within noise overall.

## Rejected alternatives

- Ordering labels by insertion row id: SQLite may renumber row ids of a table without an integer primary key on `VACUUM`, and changing the query would relabel existing investigations.
- Comparing automatically when two sources are opened: the server cannot tell a healthy run from a second capture of the same incident.
- `inspect` on every source when none is given: it would save the few back-to-back per-source calls (3 in 18 pair sessions), less than the comparison.
