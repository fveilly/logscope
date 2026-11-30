# LogScope

A local log and command-output investigation engine built for AI assistants: it finds the relevant evidence in volumes that do not fit in a context window, under a bounded output budget, with every result traceable to the original lines.

**Status: M4 (ranking and profiles) delivered; the live Claude Code runs of M3.5 are pending.** Logcat, JSON Lines and text are indexed into a columnar, persisted index. The `overview`, `search`, `rank`, `evidence` and `profiles` commands and the MCP tools `open_investigation`, `rank_components`, `search_events` and `read_evidence` answer with bounded, redacted pages; search can order by relevance, and components are ranked against symptoms, domain profiles and anchors ([ADR-0011](docs/adr/0011-relevance-ranking-profiles.md)). Compression and timelines (M5) come next; command capture (M5.1) can proceed in parallel. Reference specification: [docs/LogScope-Technical-Design-v0.3.md](docs/LogScope-Technical-Design-v0.3.md) (v0.2, the original French draft, is kept for history).

## Layout

```text
crates/
  logscope-model/      ids, time, events, errors, capture manifests
  logscope-core/       ingest, formats (text, logcat, jsonl), store (columnar index), engine
                       (search, relevance, rank), profiles (built-in TOML in profiles/), render
  logscope-registry/   SQLite registry: investigations, captures, budget
  logscope-process/    `logscope run`, command capture (M5.1)
  logscope-cli/        `logscope` binary: overview, search, evidence, mcp
  logscope-mcp/        stdio MCP server: open_investigation, search_events, read_evidence
plugin/                Claude Code plugin: MCP server + `investigate` Skill (no hooks)
tools/
  logscope-corpus/     deterministic incident corpus, baselines and MCP benchmark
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

## Usage

```bash
# Summary: format, time coverage, severities, top components, parsing quality.
logscope overview android.log

# Search: structured filters (AND) and terms (any by default, --all for every term).
logscope search android.log -t "no key" -t timeout --severity-min warn
logscope search android.log -c MediaCodec --regex -t 'dequeue|timeout'
logscope search android.log --around 9f2c41ab07d3:1048576 --before 10s --after 5s
logscope search android.log -t buffer --sort relevance      # severe, rare, first occurrences first

# Components ranked against symptoms, profiles and anchors; part of the top-k is exploratory.
logscope rank android.log -t "freeze,no key" -p android.playback --anchor 9f2c41ab07d3:1048576
logscope profiles
logscope search service.jsonl --attr status=504 --json

# Exact original lines, with context.
logscope evidence android.log -e 9f2c41ab07d3:1048576 --context-lines 5
```

Every output is bounded (6,000 bytes by default, at most 16 KiB; `--max-bytes`/`--max-tokens` can only lower it) and redacted (Authorization, cookies, JWTs, query-string and `key=value` secrets). Search terms match the message and the component name (`--target` narrows it); results come in file order unless `--sort relevance`; when a page is cut, `next page: --cursor …` (or `next_cursor` in JSON) continues it. The first call on a file builds its index and stores it under `$LOGSCOPE_HOME` (default `~/.local/state/logscope` on Linux, `%LOCALAPPDATA%\LogScope` on Windows); later calls reuse it. Exit codes: 0 success, 1 usage error or invalid query, 2 unreadable or modified source or unsupported format, 3 resource limit, 4 permission denied, 5 cancelled, 10 internal error.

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

### MCP server and Claude Code plugin

```bash
cargo install --path crates/logscope-cli --locked
claude --plugin-dir ./plugin
```

The server reads files under the project directory only (`CLAUDE_PROJECT_DIR`, plus `LOGSCOPE_ALLOWED_ROOTS`); investigations, their budget and the history of evidence already sent live in the registry, so a new server process resumes them. stdout is reserved for the protocol; diagnostics go to stderr (`LOGSCOPE_LOG=info`). See [plugin/README.md](plugin/README.md).

## License

To be chosen by the project owner (spec section 18). No license is granted for now.
