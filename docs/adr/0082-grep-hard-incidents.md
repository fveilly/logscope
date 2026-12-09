# ADR-0082: Incidents that defeat obvious searches (M13.3)

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 15.1, 15.2.3, 16 (M13.3); ADR-0060, ADR-0018, ADR-0081

## Context

The [same-day rerun](../benchmarks/2026-12-09-m13.3-agentic-final.md) put the four conditions of the agentic benchmark (`native`, `grep`, `rtk`, `logscope`) within noise of each other: every condition found every cause, at 0.123 to 0.130 USD per session. The six incidents have one thing in common: the cause is a distinctive line that a search for errors or for the question's words reaches, often in the first search. They can show that LogScope does not cost more; they cannot show where it helps. Section 15.2.3 asks for incidents that defeat such searches.

"Defeat" has to be stated carefully. The `grep` and `native` conditions give the model a shell: it counts with `grep -c`, masks numbers with `sed`, groups with `sort | uniq -c`, and writes Python when it needs to (the full run has examples). Any of the incidents below can be solved that way. What they change is how many steps and bytes it takes: an obvious search returns nothing, or thousands of lines (Claude Code cuts a tool output at 30,000 characters and saves the rest to a file, ADR-0062), or the answer only shows when two files or two time ranges are counted against each other.

## Decision

### The set

Six new synthetic incidents, ids `g01` to `g06`, generated apart from the corpus of ADR-0060 by `logscope-corpus agentic-hard --out <dir>`, so that the corpus files, their checksums and the quality baselines stay unchanged (`logscope-corpus verify` still passes). Each has an annotation in the corpus format (question, expected cause, alternatives, evidence with roles). The pair's healthy run is written by the incident itself rather than derived by dropping annotated records: a healthy run with the same messages at another rate cannot be derived that way.

| Id | Files | Scenario and cause | Why obvious searches fail |
|---|---|---|---|
| g01 | journald, 18.0 MB | New orders stay pending. The autoscaler stops one of two queue consumers; in the rebalance the remaining consumer logs, at INFO, `Revoke previously assigned partitions` and `(Re-)joining group`, then nothing more. No error anywhere. | The evidence is a silence: `pending` and `orders` match tens of thousands of API lines, the error query only unrelated inventory and SSH failures. |
| g02 | JSONL pair, 4.2 and 2.6 MB | Checkout twice as slow after a release. Release 4.19.0 sets `cache.ttl_s` to 5 (300 in the healthy run), one line among about 190 settings dumped at startup; `cache miss` lines, present in both runs, are about eight times more frequent in the failing one. | The same messages are in both files; only a count per file shows the change, and the cause is one value among the settings of both runs (two other settings change too). |
| g03 | logcat, 20.5 MB | Picture but no sound after a voice assistant session. The audio policy logs once, at INFO, that it skipped the unmute because the focus owner changed. Bluetooth scan timeouts and AudioFlinger blocked writes flood the capture. | `sound|audio` returns 12,836 lines, the error query 16,510; the cause is one rare message among frequent ones. |
| g04 | client JSONL 3.9 MB and server syslog 4.1 MB | Some report pages fail with 502. A nightly export takes 18 of the 20 connections of the `reporting` pool; report requests time out waiting for a connection. The server's clock is 3.2 s ahead; Elasticsearch timeouts give other 502s all along. | `502` in the client shows only symptoms; on the server, `502` and the error query match other causes first. The client's request ids lead to the server lines. |
| g05 | syslog, 16.4 MB | Settlement reports stop in the evening. Batches open and close every 10 minutes; at 20:55 a manual reconciliation takes a ledger lock, and batch B-1126, opened at 21:00, waits for it and never closes, while the trigger keeps handing windows every 10 minutes. | `settlement|report` returns hundreds of regular lines; no line says `error`, `fail` or `stop`; the evidence is a missing `closed` after one `opened`. |
| g06 | JSONL, 13.5 MB | Card payments fail for 15 minutes. A certificate rotation writes an empty CA bundle and the trust store reloads with 0 certificates (one WARN); two minutes later TLS handshakes fail, a circuit breaker opens, and thousands of ERROR lines follow. The provider's status page reports a slowdown at the same time. | `fail` leads to the breaker and the status page, plausible but wrong causes; the WARN is the 250th match of `payment` and the 746th of the generic query. |

g06 tests accuracy as much as cost: a model that stops at the circuit breaker or the provider's status page gives a wrong cause. In g04 the prompt names the second file: "`logs/incident-NN-server.log` is the API server's syslog over the same period" (annotation fields `companion_file` and `companion_note`; evidence in that file carries `file`).

### Hardness check, before any model run

`logscope-corpus grep-check` runs, on every log of each incident, the obvious queries (the annotation's `naive_queries`, from the question's words, and `error|fail|warn|timeout`) with `grep -n -i -E`, and records the number of matches, the output size and the rank of the first essential line. A query counts as defeated when no essential line matches, or the first one comes after 50 matches, or the output exceeds 30,000 characters. The command fails if any query is not defeated. It does not run LogScope: gating on LogScope would design the set for it.

All 28 queries are defeated:

| Incident | Query | Matches | Output (KB) | First essential line |
|---|---|---|---|---|
| g01 | `pending` | 26,761 | 7,991 | none |
| g01 | `fulfil` | 2,664 | 712 | 2,663rd |
| g01 | `orders` | 62,656 | 16,625 | 42,634th |
| g01 | `error\|fail\|warn\|timeout` | 4,779 | 1,318 | none |
| g02 | `slow\|latency\|duration` | 16,389 | 3,409 | none |
| g02 | `checkout` | 21,787 | 4,293 | 152nd |
| g02 | `release\|version` | 2 | 0.3 | none |
| g02 | `error\|fail\|warn\|timeout` | 18 | 2.7 | none |
| g03 | `sound\|audio` | 12,836 | 1,542 | 6,835th |
| g03 | `14:32` | 3,205 | 369 | 476th |
| g03 | `video\|picture` | 0 | 0 | none |
| g03 | `error\|fail\|warn\|timeout` | 16,510 | 2,065 | none |
| g04 client | `502` | 2,338 | 531 | none |
| g04 client | `report` | 17,984 | 4,037 | none |
| g04 client | `10:00` | 305 | 69 | none |
| g04 client | `error\|fail\|warn\|timeout` | 2,279 | 518 | none |
| g04 server | `502` | 2,519 | 275 | none |
| g04 server | `report` | 14,499 | 1,622 | 6,906th |
| g04 server | `10:00` | 657 | 74 | 62nd |
| g04 server | `error\|fail\|warn\|timeout` | 2,402 | 375 | 139th |
| g05 | `settlement\|report` | 918 | 88 | 886th |
| g05 | `stop` | 0 | 0 | none |
| g05 | `error\|fail` | 0 | 0 | none |
| g05 | `error\|fail\|warn\|timeout` | 0 | 0 | none |
| g06 | `payment` | 7,568 | 1,213 | 250th |
| g06 | `fail` | 6,966 | 1,115 | none |
| g06 | `14:05` | 2,372 | 418 | none |
| g06 | `error\|fail\|warn\|timeout` | 17,176 | 2,884 | 746th |

The gate measures the first search, not the investigation. Some second steps are short: in g01 and g05 the evidence is the last thing a component logged, so the end of a broad search (`grep fulfil | tail`, `grep settlementd | tail`) shows it; in g04 one request id of a failed page, searched in the server log, leads to the timeout line. The benchmark measures how often and how fast models find those steps.

### Bias and its limits

The scenarios are written by the author of LogScope, who knows its views (silences, rare patterns, compare, merged timelines, first divergence): the set is biased towards it. Mitigations:

- The kinds come from the ways searches fail (absence, frequency, flooding, correlation, missing follow-up, loud consequence), not from LogScope's features; g06 is there because a loud consequence misleads any tool.
- The hardness gate looks only at the searches.
- LogScope is not tuned on these incidents (profiles, ranking, budgets, descriptions). If a result motivates a change, the change is reported as motivated by `g` incidents, and a confirmation needs other incidents.
- The report states the bias next to the results. Real incidents (the public datasets proposed earlier, each download approved first) remain the evidence that counts.

### Benchmark

Same protocol as the full run: the four conditions, three runs per incident and condition, random order, isolated sessions, the same caps; 72 sessions, about 10 USD, run only after approval. Prompts and the workdir come from `logscope-corpus agentic-prompts --corpus <agentic-hard dir>`.

**Result** ([report](../benchmarks/2026-12-09-m13.3-hard.md)): the incidents did not defeat the shell. `grep` and `native` found every cause, at 0.131 and 0.125 USD per session, the same as on the control set; `rtk` 17 of 18 at 0.128, LogScope 16 of 18 at 0.137 (0.154 per correct diagnosis). The second steps were short: counts per file, the end of a broad match, a diff of the settings, a request id carried to the other file. g02 exposed a defect of `compare`: the surge of cache misses sets the scale between the runs, stable patterns are reported as fewer, and the changed setting is not reported (scale and JSON values fixed in [ADR-0083](0083-compare-scale-agreement.md), confirmed on the corpus pairs).

## Consequences

- `tools/logscope-corpus/src/incidents/hard.rs` holds the six generators, built on the existing noise generators; `variants::write_hard` writes them; `grep_check.rs` is the gate. Tests check that every incident has essential evidence and renders the same bytes twice, and that only the failing checkout run has the short TTL.
- Annotations gain three optional fields (`companion_file`, `companion_note`, and `file` on evidence), absent from every existing annotation, so the frozen corpus is unchanged.
- The current six incidents stay in the benchmark as the control set, where searches work.

## Rejected alternatives

- Adding the incidents to the corpus of ADR-0060: it would change the quality baselines and the checksums of a frozen corpus.
- Declaring them holdout: they are designed with knowledge of LogScope, which a holdout must not be.
- Choosing incidents by first checking that LogScope solves them: that selects for LogScope.
