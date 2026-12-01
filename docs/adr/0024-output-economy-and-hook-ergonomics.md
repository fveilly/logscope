# ADR-0024: Output economy and hook ergonomics (M8.1)

- Status: Accepted
- Date: 2026-12-01
- Spec: section 16 (M8.1), sections 11.4 to 11.6, 15.2.1; ADR-0014, ADR-0016

## Context

A review of RTK (rtk-ai/rtk), a Rust proxy that compresses the shell output of coding agents, showed four gaps in the wrapper and the hooks:

- `logscope run` and `wrap` mode printed a preview even when the output was shorter than the preview.
- The preview of a test or build run did not say how many tests failed or where the errors are: the text backend gives these lines no severity, so "first errors" stayed empty and the error message could fall outside the last lines.
- Nothing reported what the wrapper saved.
- A user could not check what the hooks would do with a command, or turn them off without editing `config.toml`.

LogScope keeps its own constraints: an allowlist with permission equivalence, no network, and transparent mode off by default.

## Decision

### Never worse

In text mode, `logscope run` renders the preview, then the full output (redacted, stderr after stdout under a `stderr:` label). It prints the full output when it is shorter than the preview, and only when every non-empty stream is text. That form has a single header line, `logscope capture <id>: <outcome>`: the capture id stays visible to the hooks and the caller, and the command is not repeated. The capture, its id, its exit code and its manifest are unchanged. JSON mode (`--json`) always gives the structured preview: it is for scripts.

In `observe` mode an imported output whose preview would not be shorter is left as the host has it; the capture is still recorded. Compared with the native command, a short output costs at most this header line and the `stderr:` label (66 bytes in the fixture measurements).

### Outcome line

For `cargo test`, `cargo build`, `cargo check` and `cargo clippy` (recognised from the program name and the first non-flag argument), the wrapper reads Cargo's human output and adds one line:

- test counts summed over every `test result:` line, and up to 5 tests reported `... FAILED`;
- error and warning counts of the located diagnostics (a `error[...]:`/`warning:` line followed by a `-->` location), the 5 files with the most diagnostics, and the first located error, or the first warning when there is no error.

The text preview shows it as `outcome: ...` and the JSON preview as `outcome_summary`. When the full output is printed, it is not repeated. Other runners (pytest, go test, jest, vitest) are not recognised yet: none was installed to record real output, and formats are not guessed. Full parsing of build and test outputs stays in M10e.

### Stats

The capture manifest gains an optional `printed` field (`bytes`, `full_output`), written once the preview is rendered. Older manifests without it are counted but not measured. `logscope stats [--since <age>] [--json]` reports for the project:

- the captures, the bytes captured and printed, and how many were printed in full;
- the same per program;
- the budget debits of each investigation (calls, bytes and estimated tokens delivered).

Estimated tokens use the conservative estimator (bytes / 3). The change is a raw gain against printing everything, not against a realistic baseline such as grep or head (section 15.2.1); the output says so. Nothing leaves the machine.

### Hook ergonomics

- `logscope hook explain -- <command>` prints the transparent mode, whether `pre-tool-use` would rewrite the command and to what, or why not, and what `post-tool-use` would do. The possible reasons are:
  - the mode is not `wrap`;
  - the command is already wrapped;
  - it is not a simple command;
  - no candidate matches;
  - a deny or ask rule could match it, named in the output;
  - the settings cannot be read.

  Auto permission mode and background commands are only known at hook time, so the explanation names them as exceptions. It writes nothing.
- `LOGSCOPE_HOOKS=off` (or `0`) makes every hook handler exit 0 without an answer, whatever the configuration. Hooks are not a security boundary, so an environment switch weakens nothing.

### Measured overhead

`logscope-corpus bench-hooks` times one hook process per call, as the host runs it (Windows, 50 runs):

- p95 is 6 to 8 ms for the mode `off`, a command that is not eligible, a wrapped command and a small output;
- p95 is 67 ms for the import of a 4,000-line (290 KB) output;
- the proposed target of 50 ms for a non-eligible command is met.

See the [M8.1 report](../benchmarks/2026-12-01-m81-windows-output-economy.md), which also compares the bytes printed natively and through the wrapper (`baseline-commands` now records the text form).

## Consequences

- A short command through the wrapper costs about as much as the native command; a long one costs its preview. `logscope stats` shows both.
- The outcome line makes the preview of a Cargo run useful without attaching the capture: counts, failing tests and the first error with its location.
- Recognising another test runner requires a real output fixture first.

## Rejected alternatives

- **No header at all in full-output mode**: the capture id would no longer reach the hooks (session association) or the model, and a failure would lose its outcome.
- **Full output in JSON mode**: JSON is the scripts' form and keeps one shape.
- **Taken from RTK but rejected**:
  - rewriting by default and command denylists (LogScope only wraps an allowlist);
  - a recall store keyed by output hash (captures already have ids, search and evidence);
  - scanning past assistant transcripts for missed savings (section 11.5);
  - filters, pipelines or an API proxy that send content to models (no network);
  - telemetry;
  - compressing outputs that are not logs, such as `git status`, `ls` or diffs.
