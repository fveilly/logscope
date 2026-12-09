# ADR-0084: Agentic benchmark on real failing build logs (M13.3)

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 15.1, 15.2.3, 16 (M13.3); ADR-0060, ADR-0065, ADR-0082

## Context

The agentic benchmark has run on synthetic incidents only. On the six development variants the four conditions (`native`, `grep`, `rtk`, `logscope`) cost the same within noise ([same-day rerun](../benchmarks/2026-12-09-m13.3-agentic-final.md)); on six incidents built to defeat obvious searches they still did, and `grep` and `native` found every cause ([report](../benchmarks/2026-12-09-m13.3-hard.md)). Both sets were written by the author of LogScope. Real logs bring what synthetic ones lack: formats no profile was written for, unfamiliar components, noise nobody designed.

LogChunks (ADR-0065) is on disk: 652 failed Travis CI build logs whose failure chunk was labelled by its authors, before LogScope existed, split by repository into 468 development and 184 holdout incidents. Most logs are small and end with their cause: on the holdout the median log is 86 KB and 825 lines, and the first labelled line sits at 94 % of the log; 23 incidents have it in the first half.

## Decision

### Selection, by fixed rules

From the holdout only, since development incidents have motivated changes (ADR-0065's consequences):

1. Logs of at least 100 KB whose first labelled line lies before the last 10 % of the log: 22 incidents from 7 repositories.
2. One incident per repository: the one with the smallest SHA-256 of its id.
3. The six repositories whose chosen incident has the smallest hash.

| Incident | Size | Lines | Labelled lines | Position of the first one |
|---|---|---|---|---|
| `lc-c-git-git-565956904` | 440 KB | 2,975 | 967-968 | 33 % |
| `lc-lua-cmusatyalab-openface-204084152` | 227 KB | 507 | 375-483 | 74 % |
| `lc-scala-scala-scala-566726054` | 966 KB | 10,527 | 7,790-7,793 | 74 % |
| `lc-php-symfony-symfony-567140275` | 412 KB | 6,075 | 2,688-2,689 | 44 % |
| `lc-haskell-purescript-purescript-573124345` | 356 KB | 2,920 | 1,587-1,592 | 54 % |
| `lc-html-google-web-starter-kit-348096455` | 256 KB | 4,065 | 2,012-2,026 | 49 % |

The rules use the size and the labelled positions only; nothing was read in the logs, and no tool was run on them, before fixing the set. The seventh repository's incident (`lc-python-nvbn-thefuck-545320732`) is left out by rule 3.

### Protocol

The full run's: the four conditions, three runs per incident and condition, random order, isolated headless sessions, the same caps; 72 sessions, about 10 USD, run only after approval. The prompt is the annotation's question, "This Travis CI build failed. Why?", with the log under a neutral name (`agentic-prompts --corpus corpus/external/logchunks`). The labeller's keywords are not given.

### Scoring and grading

- Essential lines: the labelled chunk, as in ADR-0065; `agentic-report` counts the ones an answer cites.
- Cause keywords: the labeller's keywords (the first naive query, split on `|`), fixed before any answer is read.
- Grading against the chunk: correct when the answer names the failure the chunk shows; partial when it names a consequence or a nearby failure; wrong otherwise. The grader reads the chunk and the answers, not the rest of the log.

### Holdout rule

These are holdout incidents. A result that motivates a change of LogScope moves the incident to development (ADR-0060), and the report says so.

### Result

[Report](../benchmarks/2026-12-09-m13.3-real.md): all 72 answers are correct; `grep` 0.090, `native` 0.096, `rtk` 0.106 and LogScope 0.143 USD per session, LogScope with the most turns (7) and the largest fixed size. The symfony chunk marks a passing suite; its answers were graded against the log.

### Third-party data

The logs stay out of the repository (`corpus/external` and `bench-out` are not committed). Reports give incident ids, line numbers, counts and costs, and describe a failure in a few words without quoting log lines; no personal data from the logs is quoted.

## Consequences

- No code change: `agentic-prompts`, `agentic-run.sh` and `agentic-report` already take a LogChunks annotation.
- The set is small and the logs are short (227 KB to 966 KB): it shows how the conditions behave on real formats, not on large captures. RCAEval and ABRLog would add those, each download approved first.

## Rejected alternatives

- Development incidents: LogScope's timelines and ranking were changed after the first LogChunks run on them.
- The largest logs whatever the position: most end with their cause, where reading the end of the log answers at once.
- Choosing by first running `grep` or LogScope on candidates: it selects for or against a condition.
