# ADR-0077: Comparison with ripgrep and grep on the same files (M13.3)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 6.4, 15.2.1, 16 (M13.3); ADR-0022, ADR-0073

## Context

M13.3 asks to compare cold, warm and repeated query performance with appropriate alternatives on the same inputs and hardware. It also asks to distinguish resident from private memory and indexing from search and ranking time.

The earlier reports measured LogScope alone:

- the index build and warm commands (M8);
- the ranking in a session (ADR-0073).

The grep baseline (`baseline-grep`) measured recall and the duration of `grep -c` and `rg -c` on noise, never on the same queries as LogScope.

The README gave LogScope's own query times without saying how a text search tool does on the same file.

## Decision

- **A process-level comparison script,** `docs/benchmarks/scripts/tool-compare.ps1`:
  - LogScope, ripgrep and grep run as separate processes, each timed end to end;
  - the cases count the same lines in every tool: a literal, a component and severity filter, and terms that match nothing; ranking is LogScope only;
  - it records the peak working set and peak private bytes, and the output size, including ripgrep printing the matching lines;
  - LogScope is measured cold (index build) and warm (cached index).
- **Query time in a session:** `bench-scale` also times the same searches in-process on an open index. Together with its open phases (fingerprint, index load), this separates the cost of opening a source from the cost of a query.
- **Claims follow the measurement.** The README, the limitations page and this record say what the [report](../benchmarks/2026-12-08-m13.3-tools.md) found:
  - ripgrep is faster than LogScope for text search;
  - LogScope's index helps with structured filters;
  - LogScope's answers are pages of about 5 KB where ripgrep prints every matching line.

  No engine change is made: a text index is not justified by these numbers alone (see Rejected alternatives).

## Consequences

Windows, files in the OS cache, LogScope 0.1.0, ripgrep 14.1.1, GNU grep 3.0:

- **Text searches:**
  - In a session with the source open, a literal or no-match search takes 1.3 to 1.8 times as long as ripgrep: 6.8 s against 3.7 s for a literal at 10 GiB.
  - A CLI command also reopens the source, about 0.5 s per GiB: 12.7 s at 10 GiB.
- **Structured filters:** a component and severity filter takes 0.28 s at 10 GiB in a session, against 3.8 s for ripgrep with a layout-specific regular expression.
- **Index cost:** about 8.3 s and 52 % of the source size per GiB, with 75 MiB of private memory. The README's "45 %" dated from before the template column (ADR-0066) and is corrected.
- **Memory:**
  - Every tool owns little: at most 75 MiB for LogScope and 21 MiB for ripgrep.
  - Working sets reflect mapped pages: ripgrep's equals the file size.
- **Output:** 454 MB of matching lines from ripgrep against a page of about 5 KB, at 10 GiB.
- **Not measured:** Linux, a flushed file cache, other formats and tools, queries chosen by an agent.

## Rejected alternatives

- **A text index (postings or trigrams) to beat ripgrep on text search:** it would make the index larger than its current 52 % of the source and the build slower. Its gain on an agent's few searches per investigation is unmeasured. The economy of LogScope comes from bounded answers and structure, not raw scan speed (spec section 6.4: optimise only confirmed bottlenecks).
- **Dropping the fingerprint of each CLI command:** it is what detects a source that changed since its index (`SOURCE_CHANGED`). MCP sessions already pay it once.
- **Comparing against `rg` output piped into a context:** this report gives the output sizes; the token cost of a session is the subject of the live benchmarks, not of a process timing.
