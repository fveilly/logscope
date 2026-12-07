# ADR-0065: LogChunks as a fresh real-log evaluation set (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 15, 16 (M13.1); ADR-0013, ADR-0060, ADR-0063

## Context

M13.1 asks for a fresh untuned evaluation subset with independent annotations, from real data. The frozen corpus (ADR-0063) is synthetic, and its 30 incidents were written by the people who tuned the engine. loghub (ADR-0013) is real, but its labels are templates, not the lines that explain a failure.

LogChunks (Brandt, Panichella and Beller, MSR 2020; Zenodo record 3632351, CC BY 4.0) labels, for 797 failed Travis CI builds, the chunk of the log that explains the failure and the keywords a person would search it with. The labels predate LogScope.

## Decision

- **Fetched, never committed:** `corpus/fetch-logchunks.{sh,ps1}` downloads `LogChunks.zip` from Zenodo, checks the SHA-256 pinned in `corpus/logchunks.sha256` and keeps the logs, labels, readme and repository list in `corpus/external/logchunks`. The developer cross-validation file and the log-collection scripts are not extracted. Every copy credits the authors.
- **Annotations derived mechanically:** `logscope-corpus logchunks` writes one `bench-mcp` annotation per labelled chunk found whole in its log (colour codes and carriage returns ignored, each next chunk line within 50 lines). Every chunk line is essential; the naive queries are the labeller's keywords, then `error|fail`. A chunk not found whole is left out, not approximated: 652 of 797 are kept.
- **Split by repository, fixed before the first run:** SHA-256 of `owner@name`, first byte below 77 for the holdout. 468 development incidents from 54 repositories, 184 holdout incidents from 22. The holdout rule of ADR-0060 and ADR-0063 applies: a holdout result never motivates a change, and an incident used that way moves to development.
- **A record, not a gate:** the run is not part of `quality.sh` and has no baseline. Its totals are committed with each report. The quality table gains a `hit` column (incidents with at least one essential line found), because line recall is dominated by long chunks.

## Consequences

- The first run ([report](../benchmarks/2026-12-07-m13.1-logchunks.md)) shows, on development only: timelines and time windows refused on logs without timestamps (1822 of 1872 timeline calls), no severity on plain-text lines with level words, and a component ranking that rarely surfaces a single failing line. These feed the M13.1 items on record-order timelines and ranking, and a new item on severity words.
- The keywords are the labeller's own search terms, so the symptom-first strategies get a better query than an agent usually writes. Results are not comparable with the frozen corpus.
- No healthy/failing pairs: comparison is not evaluated by this set.
- The run takes about a minute; it can become a gate later if a baseline proves stable.
