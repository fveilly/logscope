# M13 benchmark: holdout corpus, regressions and limitations (Windows, non-reference)

- Date: 2026-12-07
- Milestone: M13 (spec section 16); design: [ADR-0060](../adr/0060-holdout-corpus-and-quality-baseline.md)
- Status: **non-reference** platform (ADR-0007). Two runs on this machine gave the same bytes and evidence for all 330 scores; durations are not reported.
- Machine: AMD Ryzen 7 7800X3D, Windows 11 Home (build 26300); Rust 1.100.1 (`stable-x86_64-pc-windows-msvc`), `--release`; `logscope` 0.0.1, MCP envelope `schema_version` 2, default tools only (`adb_live` and `source_live` off).
- Corpus: 30 incidents, 21 development and 9 holdout; digests `corpus/checksums.sha256` of 2026-12-07. The development logs are unchanged; their annotations gain a `split` field.
- Raw data: [m13-mcp](data/2026-12-07-m13-windows-mcp.json) (every call), [m13-compare](data/2026-12-07-m13-compare.json), and the baseline [quality-baseline.json](data/quality-baseline.json). The tables below are from the first run; the baseline holds the run after the [fix](#fix-ranking-with-an-untimed-anchor) of the one defect found.
- Command: `bash docs/benchmarks/scripts/quality.sh "<description>"` (corpus check, `bench-mcp`, `compare-eval`, then `quality`).

## Holdout incidents

Written after the profiles, ranking weights, budgets and strategies were frozen, run once, and never used to tune them (ADR-0060):

| Incident | Format | Scenario | Essential lines |
|---|---|---|---:|
| h01 | logcat | An app crashes at launch after its update: native library missing | 2 |
| h02 | logcat | No sound after the TV wakes from standby: EDID read fails, no HDMI audio output | 3 |
| h03 | JSON Lines | Checkout fails: retries without backoff against a rate-limited provider, circuit breaker | 3 |
| h04 | JSON Lines | No search results for 20 % of users: a flag routes them to an empty index (INFO-only cause) | 2 |
| h05 | syslog | Database stops writing: logrotate skips a log that fills `/var` | 2 |
| h06 | journald | Nightly backup does not run: NFS mount timeout, dependency failure | 3 |
| h07 | Docker json-file | API hangs: an import geocodes inline and gunicorn workers time out | 2 |
| h08 | Kubernetes CRI | A Java service restarts: an unbounded cache, then full GC pauses | 2 |
| h09 | libtest | Storage tests fail on new CI runners: an environment variable is not set | 1 |

## Results

Essential evidence found, by group. M0 is the six incidents of the earlier reports; M10 the fifteen incidents added with the M10 formats. Estimated tokens are totals over the group.

| Strategy | M0 (6 incidents) | M10 (15) | Holdout (9) |
|---|---:|---:|---:|
| `same-queries` (relevance order) | 14/19, 18,781 tok | 14/27, 49,695 tok | 15/20, 26,779 tok |
| `same-queries-exhaustive` (every page) | 15/19, 233,206 tok | 15/27, 170,629 tok | 15/20, 181,337 tok |
| `rank-evidence` | 17/19, 24,018 tok | 19/27, 43,879 tok | 15/20, 28,483 tok |
| `rank-timeline` | **18/19**, 34,583 tok | **17/27**, 44,932 tok | **15/20**, 39,019 tok |
| `symptom-rank` | 17/19, 27,733 tok | 15/27, 37,889 tok | 16/20, 30,753 tok |
| `anomalies` | 9/19, 10,341 tok | 13/27, 21,758 tok | 13/20, 14,514 tok |

By split, with a 95 % Wilson interval on the evidence lines:

| Strategy | Development (21 incidents, 46 lines) | Holdout (9 incidents, 20 lines) |
|---|---|---|
| `same-queries` | 60.9 % (46.5 to 73.6) | 75.0 % (53.1 to 88.8) |
| `rank-evidence` | 78.3 % (64.4 to 87.7) | 75.0 % (53.1 to 88.8) |
| `rank-timeline` | 76.1 % (62.1 to 86.1) | 75.0 % (53.1 to 88.8) |
| `symptom-rank` | 69.6 % (55.2 to 80.9) | 80.0 % (58.4 to 91.9) |

Lines of one incident are not independent, so these intervals understate the uncertainty. The other strategies are in the raw data and in the `quality` output.

Holdout, per incident:

| Incident | `same-queries` | `rank-evidence` | `rank-timeline` | `symptom-rank` |
|---|---:|---:|---:|---:|
| h01 native library | 1/2 | 2/2 | 1/2 | 2/2 |
| h02 HDMI audio | 3/3 | 2/3 | 2/3 | 3/3 |
| h03 retry storm | 2/3 | 3/3 | 3/3 | 3/3 |
| h04 empty index | 2/2 | 2/2 | 2/2 | 2/2 |
| h05 disk full | 2/2 | 1/2 | 2/2 | 2/2 |
| h06 NFS backup | 3/3 | 3/3 | 3/3 | 3/3 |
| h07 worker timeout | 2/2 | 1/2 | 2/2 | 1/2 |
| h08 GC restarts | 0/2 | 0/2 | 0/2 | 0/2 |
| h09 missing variable | 0/1 | 1/1 | 0/1 | 0/1 |

**Run comparison** (`compare-eval`, top 15 changes against the healthy run): 16/19 essential lines on M0 (identical to the [M9 data](data/2026-12-01-m9-compare.json)), 18/27 on M10, 11/20 on the holdout. The first new problem is essential evidence on 4 of 6, 7 of 15 and 2 of 9 incidents.

**Interpretation:**

- **No sign of overfitting to the weights:** the holdout scores like the development set (75 % against 76 % for `rank-timeline`).
- **The gap is between M0 and the other formats:** 18/19 on the six incidents the weights were calibrated on, 17/27 on the M10 ones. The headline 18/19 does not carry over to the whole corpus.
- **Ranking against naive queries:** on the holdout, `rank-timeline` finds what the naive queries find (15/20 each), for more output (39,019 against 26,779 estimated tokens). On development it finds more (35/46 against 28/46).

## Regressions against earlier reports

The six M0 incidents, against the latest data of each strategy ([M5](data/2026-11-30-m5-windows-timeline.json), [M7](data/2026-12-01-m7-windows-correlation.json)):

- **Essential evidence:** no strategy finds less. Since M5, `symptom-timeline` finds one more line (i06, 8 to 9 of 19). Against the [M3.5 data](data/2026-11-30-m35-windows-mcp.json), three of its four strategies find more and `same-queries-warn` the same.
- **Bytes returned:** up 0.1 % to 4.1 % per strategy since M7. Examples: `rank-timeline` 97,884 to 98,007; `same-queries` 49,570 to 51,084; `symptom-related` 24,763 to 25,767. The changes behind each increase were not isolated.
- **`tools/list` at session start:** 14,809 bytes at M7, 17,798 now (+20 %), with the default tools. This fixed cost is paid by every session.
- **Run comparison:** the six M0 results are identical to M9.

## Limitations found

- **Outputs without timestamps** (build and test outputs, FFmpeg): a time window is refused with `CLOCK_UNALIGNED`, so the timeline and window calls of `rank-timeline`, `symptom-timeline` and `symptom-window` fail on 7 to 8 incidents. `rank-timeline` finds 0 lines on i12, i13, i19 and h09. `rank-evidence` works there (i12 2/2, i19 1/1, h09 1/1).
- **Defect, fixed below:** `rank_components` with an anchor that has no timestamp failed with `CLOCK_UNALIGNED` (`crates/logscope-core/src/engine/rank.rs`). Spec section 7.3 says a feature that cannot be computed is left out, so it should rank without temporal proximity. `symptom-rank` lost its ranking call on 7 incidents.
- **Container logs carry no component:** in Docker json-file and CRI, the application's logger is inside the message, so ranking has no group to score. h08 is missed by every strategy; i09 finds 1 of 2.
- **Run comparison depends on the annotations:** the healthy run drops only the annotated records. Unannotated records of the incident stay in it (h03's retries, h07's timeouts, h08's full GCs), so `compare-eval` underrates those incidents. A real healthy run would differ.
- **Sample:**
  - The holdout is synthetic and written by the same author as the rest, after the freeze. It guards against tuning the weights to the corpus, not against the author's view of incidents.
  - No incident comes from an anonymised real capture: spec section 15.1 asks for at least 30 %.
  - The strategies are scripted: no live Claude Code run yet.
  - The token estimator is not calibrated.
  - One Windows machine; the Linux reference runs the same check in CI.

## Fix: ranking with an untimed anchor

An anchor without a timestamp now keeps its identifiers for the correlation feature. The ranking leaves time proximity out and says so in a warning ("anchor(s) without a timestamp, time proximity left out"). A time window around such an anchor (`search_events` with `around`, `timeline`) is still refused with `CLOCK_UNALIGNED`: a window has no meaning without a time.

The defect showed on seven incidents, six of them development ones (i12, i17 to i21). The holdout gain on h09 follows from it, but did not motivate it, so h09 stays in the holdout. The rerun changes only the seven `symptom-rank` rows:

| `symptom-rank` | M0 | M10 | Holdout |
|---|---:|---:|---:|
| Before | 17/19 | 15/27 | 16/20 |
| After | 17/19 | **20/27** | **17/20** |

- **By split:** development 80.4 % (66.8 to 89.3), holdout 85.0 % (64.0 to 94.8).
- **Output:** the seven incidents return more bytes, since their ranking and evidence calls now run. For example, i18 went from 3,882 to 11,971 bytes. The check flagged each of them, and the reviewed run became the baseline.
- **Cost:** at most 5,017 estimated tokens per incident.

## Against sections 15.1 and 15.3

| Condition | Result |
|---|---|
| 15.1: at least 25 annotated incidents | 30: met |
| 15.1: at least 30 % from anonymised real captures | 0: **not met** (the loghub real logs have no incident causes) |
| 15.1: separate validation set of at least 30 %, never used to calibrate | 9 of 30: met, with the authorship limit above |
| 15.1: sample size and confidence interval | published above |
| 15.3: essential evidence at least 90 % under 12,000 estimated tokens | **not met**: on the holdout, 75 % with `rank-timeline` and 85 % with `symptom-rank` after the fix; on development, 76 % and 80 %. The token budget holds: at most 6,260 estimated tokens per incident. |

The 15.3 targets stay indicative until real captures are added.

## Reproducing

```bash
bash docs/benchmarks/scripts/quality.sh "<machine description>"
```

The script fails on a regression against `docs/benchmarks/data/quality-baseline.json`:

- an incident and strategy that surfaces fewer essential lines or fewer relevant components;
- more than 10 % more bytes;
- a missing incident or strategy.

Improvements are listed, and only a reviewed `logscope-corpus quality --report <report> --update` writes them into the baseline. CI runs the same check on Linux.
