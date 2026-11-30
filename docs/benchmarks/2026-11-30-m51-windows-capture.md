# M5.1 benchmark: `logscope run` against native runs (Windows, non-reference)

- Date: 2026-11-30
- Milestone: M5.1; design: [ADR-0014](../adr/0014-command-capture.md)
- Status: **non-reference** platform (ADR-0007); durations are orders of magnitude.
- Machine and toolchain: as in the [M0 baseline](2026-11-30-m0-windows-baseline.md); `--release` builds.
- Command: `logscope-corpus baseline-commands --fixture target/release/fixture-cmd --logscope target/release/logscope --runs 3 --machine "<description>"`. Raw data: [m51-commands](data/2026-11-30-m51-windows-commands.json). The redirect + `grep -c` column is in the M0 report (grep was not on this shell's path).

## Results (median of 3 runs)

| Case | stdout | stderr | Native exit | Wrapper exit | Native | `logscope run --json` | Preview |
|---|---:|---:|---:|---:|---:|---:|---:|
| small-exit-0 | 36 B | 20 B | 0 | 0 | 4.9 ms | 39.2 ms | 1,363 B |
| exit-3 | 36 B | 20 B | 3 | 3 | 4.7 ms | 44.7 ms | 1,363 B |
| interleave-10k | 44,445 B | 44,445 B | 0 | 0 | 19.4 ms | 51.5 ms | 2,220 B |
| flood-stdout-40mib | 41,943,040 B | 0 | 0 | 0 | 476.9 ms | 650.6 ms | 2,524 B |
| flood-both-8mib | 8,388,608 B | 8,388,608 B | 0 | 0 | 186.1 ms | 186.4 ms | 4,217 B |
| stderr-only-info | 0 | 142,179 B | 0 | 0 | 26.6 ms | 60.7 ms | 2,214 B |
| failing-test | 429 B | 42 B | 101 | 101 | 5.3 ms | 39.8 ms | 1,740 B |
| binary-1mib | 1,048,576 B | 0 | 0 | 0 | 6.6 ms | 36.1 ms | 757 B |

The wrapper's time includes the capture, the BLAKE3 snapshots, the indexing of each text stream (served from the index cache when the same output was seen before), the registry updates and the preview.

## Reading

- Exit codes are identical in every case, failure (3, 101) included. Captured bytes are identical to a native run's (frozen digests, tested in `tools/fixture-cmd/tests/capture.rs` and through the binaries).
- Fixed cost about 35 ms per call; for 40 MiB, 174 ms more than the native run. Both streams flooding at once (8 MiB each) cost no more than natively: they are drained concurrently.
- What reaches the assistant: 0.7 to 4.2 KB of preview, whatever the output size (40 MiB included), with the exit code, the completeness and the capture id to attach.

## Limits

- Windows only so far; the Linux reference measurement and the Unix-only tests (signals, process groups) run in Linux CI.
- The native column uses `Command::output()` (in-memory); a real terminal or the Bash tool would add their own costs.
