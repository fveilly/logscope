# ADR-0060: Holdout corpus, reproducible quality benchmark and regression baseline (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 15.1, 15.3, 16 (M13); ADR-0007, ADR-0011, ADR-0039 to ADR-0042

## Context

The M13 item asks for "reproducible benchmarks, holdout corpus, report of regressions and limitations". What existed:

- **Corpus:** 21 annotated incidents: six from M0 and fifteen in the M10 formats. The ranking weights (ADR-0011) were calibrated on the six M0 incidents, and the M10 profiles were written alongside their incidents. No incident was kept apart.
- **Benchmarks:** `logscope-corpus bench-mcp` replays scripted strategies through `logscope mcp`. The reports compared runs by hand. Every report since M3.5 covered only the six M0 incidents.
  - `bench-mcp` stopped at the first refused call, so it could not run on outputs without timestamps.
  - Nothing detected a regression between two runs.

Spec section 15.1 asks for:

- at least 25 incidents;
- at least 30 % from anonymised real captures;
- a separate validation set of at least 30 %, never used to calibrate profiles and weights;
- results published with the sample size and a confidence interval.

## Decision

### Holdout set

- **Nine new incidents**, `h01` to `h09`, in `tools/logscope-corpus/src/incidents/holdout.rs`:
  - two logcat, two JSON Lines;
  - syslog, journald, Docker json-file, Kubernetes CRI and libtest.

  Together with the 21 development incidents, they make 30, of which 30 % are holdout.
- **Written after the freeze:** profiles, weights, budgets and strategies were frozen first. Each incident was then run once, and its results are recorded as they came.
- **Marked in the annotations:** each annotation carries `split = "development"` or `"holdout"`; holdout ids start with `h`. The development logs are unchanged.
- **Rule:** a holdout result may not motivate a change of ranking, profiles, budgets or strategies. If one is used that way, the incident moves to the development set and a new holdout incident replaces it.

### Reproducible run and baseline

- **`bench-mcp` covers untimed sources:** a time window refused with `CLOCK_UNALIGNED` is recorded on the call, and the strategy goes on without it. Any other refused call still stops the run.
- **`logscope-corpus quality`** reads a `bench-mcp` report and prints, per split and strategy:
  - the incidents, the essential lines found and the recall;
  - the 95 % Wilson interval;
  - calls, bytes and estimated tokens.
- **It then compares each incident and strategy with `docs/benchmarks/data/quality-baseline.json`.** A regression is:
  - fewer essential lines or fewer relevant components in the top 10;
  - more than 10 % more bytes, a tolerance for path lengths between machines;
  - a missing row.

  Regressions fail the command. Improvements are listed, and only `--update`, after review, writes them into the baseline.
- **One script:** `docs/benchmarks/scripts/quality.sh` builds the binaries, then runs the corpus check, `bench-mcp`, `compare-eval` and `quality`.
- **CI:** the Linux job runs the same check, so a change that loses evidence fails CI.

### Report

[docs/benchmarks/2026-12-07-m13-windows-quality.md](../benchmarks/2026-12-07-m13-windows-quality.md) gives:

- the results by group and split;
- the regressions against the M3.5, M4, M5, M7 and M9 data;
- the limitations found;
- the state of the section 15.1 and 15.3 conditions.

## Consequences

- **Results:**
  - The holdout scores like the development set: `rank-timeline` 75 % against 76 %.
  - Both are far below the 18/19 of the six M0 incidents. The README and the spec now state both figures.
  - The 15.3 target (90 % under 12,000 tokens) is not met on the 30 incidents.
- **Regressions on M0:** none in evidence. Bytes are up 0.1 to 4.1 % since M7, and `tools/list` is up 20 %.
- **Limitations, recorded with their figures:**
  - **Defect, fixed in the same item:** ranking with an untimed anchor failed, where spec 7.3 says to leave the feature out. It now keeps the anchor's identifiers, drops time proximity with a warning, and `symptom-rank` reaches 80 % on development and 85 % on the holdout.
  - **Untimed outputs** defeat timeline strategies.
  - **Container logs** carry no component.
  - **The comparison harness** keeps unannotated incident records in the healthy run.
- **15.1 is met except for real captures (0 % of 30 %).** The targets stay indicative until anonymised real incidents are added.
- **The baseline is part of the repository:** an intended change of results updates it in the same commit, and the diff shows what moved.

## Rejected alternatives

- **Declaring some M10 incidents holdout:** their profiles were written with them, so they are not "never used to calibrate".
- **A holdout kept outside the repository:** reproducibility and CI need it public. Synthetic data has nothing to protect, and the rule above guards against tuning.
- **Gating on recall totals only:** a total hides an incident that loses a line while another gains one. The check is per incident and strategy.
- **Exact byte equality:** path lengths and future envelope fields change bytes without changing what is found. A 10 % tolerance catches real growth.
