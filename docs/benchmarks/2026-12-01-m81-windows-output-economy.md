# M8.1 output economy and hook overhead - Windows (non-reference)

- Date: 2026-12-01
- Milestone: M8.1 (never-worse output, outcome line, stats, hook ergonomics; ADR-0024)
- Status: **non-reference** (the reference platform is Linux, ADR-0007); orders of magnitude only.
- Machine: AMD Ryzen 7 7800X3D, 63 GiB RAM, Samsung SSD 990 PRO 4 TB, Windows 11 Home (build 26200)
- Toolchain: Rust 1.100.1 (`stable-x86_64-pc-windows-msvc`), `--release`
- Raw data: [commands](data/2026-12-01-m81-windows-commands.json), [hooks](data/2026-12-01-m81-windows-hooks.json)

## Bytes printed: native command against the wrapper

`logscope-corpus baseline-commands --fixture fixture-cmd --logscope logscope`: the fixture commands of M5.1, run natively and through `logscope run -- <fixture>` (text, the form a wrapped Bash command prints) and `logscope run --json`. Times are medians of 3 runs, end to end.

| Case | Native stdout + stderr | Wrapper, text | Wrapper, JSON | Exit code (native / wrapper) | Time native / wrapper |
|---|---:|---:|---:|---|---:|
| small-exit-0 | 56 | 122 | 1,366 | 0 / 0 | 8 / 72 ms |
| exit-3 | 56 | 122 | 1,366 | 3 / 3 | 5 / 70 ms |
| failing-test | 471 | 539 | 1,743 | 101 / 101 | 5 / 69 ms |
| interleave-10k | 88,890 | 581 | 2,223 | 0 / 0 | 20 / 82 ms |
| stderr-only-info | 142,179 | 1,131 | 2,217 | 0 / 0 | 27 / 90 ms |
| binary-1mib | 1,048,576 | 316 | 760 | 0 / 0 | 7 / 70 ms |
| flood-both-8mib | 16,777,216 | 1,178 | 4,220 | 0 / 0 | 185 / 217 ms |
| flood-stdout-40mib | 41,943,040 | 753 | 2,527 | 0 / 0 | 467 / 670 ms |

- **Short outputs:** the three short ones are printed in full. They cost 66 to 68 bytes more than natively: the line `logscope capture <id>: <outcome>` and the `stderr:` label. Before M8.1 the text preview of `small-exit-0` was 180 bytes; the JSON preview stays at 1,366.
- **Long outputs:** they get the preview, 99.3 % to 99.998 % smaller than the native output.
- **Exit codes:** identical in every case.
- **Wrapper cost:** about 65 ms per call (process start, registry, snapshot and index of the streams), plus the copy of large streams.

## Outcome line on real Cargo output

On a scratch crate (one passing, one failing and one ignored test, one unused variable), `logscope run -- cargo test` printed:

```text
outcome: tests 1 passed, 1 failed, 1 ignored; failing: tests::broken; 1 warning(s) in src\lib.rs (1); first warning: warning: unused variable: `unused` at src\lib.rs:1:41
```

With an unknown identifier, `logscope run -- cargo build` printed:

```text
outcome: 1 error(s) in src\lib.rs (1); first error: error[E0425]: cannot find value `c` in this scope at src\lib.rs:1:57
```

Without this line, the preview of that build showed only the last five lines, and the error message was not among them.

## Hook overhead

`logscope-corpus bench-hooks --runs 50`: one `logscope hook <event>` process per call, with its input on stdin, as Claude Code runs it. Claude Code's own settings are not read.

| Case | Event | Mode | Median | p95 | Max | Answer |
|---|---|---|---:|---:|---:|---:|
| off | pre-tool-use | off | 5.7 ms | 6.1 ms | 45.8 ms | 0 |
| pre-not-eligible (`git status`) | pre-tool-use | wrap | 5.8 ms | 7.5 ms | 46.8 ms | 0 |
| pre-wrapped (`cargo test -p core`) | pre-tool-use | wrap | 5.9 ms | 6.6 ms | 46.5 ms | 183 bytes |
| post-small | post-tool-use | observe | 5.6 ms | 6.1 ms | 44.6 ms | 0 |
| post-import (4,000 lines, 290 KB) | post-tool-use | observe | 32.7 ms | 67.2 ms | 75.4 ms | 915 bytes |
| post-import with `LOGSCOPE_HOOKS=off` | post-tool-use | observe | 5.5 ms | 6.1 ms | 45.8 ms | 0 |

- **Target:** the proposed target of p95 <= 50 ms for a command that is not eligible is met (7.5 ms).
- **Import:** importing a large output costs one capture (spool, snapshot, index, registry): 67 ms at p95.
- **Maximum:** the first call of each case is the slowest (about 45 ms, cold process start).

## Limits

- Non-reference platform; one machine.
- Only Cargo's human output is recognised for the outcome line; pytest, go test, jest and vitest need real output fixtures first.
- The byte counts are not tokens; the change reported by `logscope stats` is a raw gain against printing the whole output, not against a realistic baseline (spec section 15.2.1).
- Whether Claude Code applies the hook answers still needed a live host run (M6.1). It does, on 2.1.335 (Windows); the bytes above are larger than what the model reads natively, since the host shows a 2 KB preview of large outputs ([live report](2026-12-07-m13-windows-live.md)).
