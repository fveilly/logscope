# LogScope

A local log and command-output investigation engine built for AI assistants: it finds the relevant evidence in volumes that do not fit in a context window, under a bounded output budget, with every result traceable to the original lines.

**Status: M2 complete.** Canonical model, BLAKE3 snapshots, lossless framing, format registry with detection and non-binding command hints, Android logcat and JSON Lines backends, generic text fallback, a minimal in-memory store and an inter-process SQLite registry. No index or analysis commands yet (M3). Reference specification: [docs/LogScope-Technical-Design-v0.3.md](docs/LogScope-Technical-Design-v0.3.md) (v0.2, the original French draft, is kept for history).

## Layout

```text
crates/
  logscope-model/      ids, time, events, errors, capture manifests
  logscope-core/       ingest (snapshots, framing, pipeline), formats (text, logcat, jsonl), store
  logscope-registry/   SQLite registry: investigations, captures, budget
  logscope-process/    `logscope run`, command capture (M5.1)
  logscope-cli/        `logscope` binary
  logscope-mcp/        stdio MCP server (M0: `ping` tool only)
tools/
  logscope-corpus/     deterministic incident corpus and baselines
  fixture-cmd/         deterministic commands for capture tests
  hook-probe/          probe for the Claude Code hooks spike
tests/fixtures/        hand-written format fixtures (M2)
tests/golden/          expected normalised output of every fixture
corpus/checksums.sha256  digests of the reference corpus
docs/adr/              architecture decision records
docs/benchmarks*       measurement method and reports
spikes/hooks/          hooks spike protocol
```

## Formats

| Format | Id | Detection | Notes |
|---|---|---|---|
| Generic text | `text` | always available as the fallback | option `continuation=indented` groups indented lines |
| Android logcat | `logcat` | per line: threadtime, time, brief, `year`/`usec`/`nsec` modifiers | `variant=raw` on request; buffer separators; multi-line messages and stack traces grouped (`group=stack`, default, or `none`); dates without a year never get one invented |
| JSON Lines | `jsonl` | share of lines that are JSON objects | field mapping options (`time_field`, `severity_field`, `component_field`, `message_field`, `pid_field`, `tid_field`), `time_unit`, `severity_scale=syslog` for journald |

When no format is confident enough, the content is read as generic text and a warning is reported. An explicit format always wins; a command hint (for example `adb logcat`) only breaks ties.

## Platforms

Linux first (reference platform for the MVP), Windows support in M6.2 ([ADR-0007](docs/adr/0007-linux-first-platforms.md)). The code stays portable; CI checks the Windows build on every PR.

## Development

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1); the MSRV is 1.89 ([ADR-0008](docs/adr/0008-toolchain-msrv-dependencies.md)).

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p logscope-corpus -- verify
```

On Windows, if rustup's default host is `windows-gnu` and you build with MSVC, select the toolchain explicitly:

```powershell
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-msvc"
```

### Golden fixtures

`crates/logscope-core/tests/m2_golden.rs` ingests every fixture of `tests/fixtures/` and compares the result with `tests/golden/`. After an intentional change, regenerate and review the diff:

```bash
LOGSCOPE_UPDATE_GOLDEN=1 cargo test -p logscope-core --test m2_golden
```

### Corpus and baselines

```bash
cargo run --release -p logscope-corpus -- generate --noise-mib 100
```

Generated logs go to `corpus/generated/logs/`; annotations, which must never be given to the system under test, go to `corpus/generated/annotations/`. See [docs/benchmarks.md](docs/benchmarks.md).

### MCP server

```bash
cargo run -p logscope-cli -- mcp
```

stdout is reserved for the protocol; diagnostics go to stderr (`LOGSCOPE_LOG=info`).

## License

To be chosen by the project owner (spec section 18). No license is granted for now.
