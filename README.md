# LogScope

A local log and command-output investigation engine built for AI assistants: it finds the relevant evidence in volumes that do not fit in a context window, under a bounded output budget, with every result traceable to the original lines.

**Status: M7 (advanced analytics: anomalies, sequences, correlation, metrics and critical transitions) delivered; the live Claude Code runs (M3.5, M6 and M6.1 acceptance, hooks spike) and the token estimator calibration are pending.** Logcat, JSON Lines and text are indexed into a columnar, persisted index. The `overview`, `search`, `rank`, `timeline`, `evidence`, `profiles`, `run` and `captures` commands and the eight MCP tools (`open_investigation`, `inspect`, `rank_components`, `search_events`, `timeline`, `read_evidence`, `manage_captures`, `close_investigation`; [ADR-0015](docs/adr/0015-mcp-surface-and-packaging.md)) answer with bounded, redacted pages: relevance search, component ranking ([ADR-0011](docs/adr/0011-relevance-ranking-profiles.md)), timelines that group repetitions without losing counts, extremes or error codes ([ADR-0012](docs/adr/0012-compression-timelines-budgets.md)), and `logscope run -- <command>` captures a command's output and keeps its exit code ([ADR-0014](docs/adr/0014-command-capture.md)); opt-in Bash hooks can import large outputs or rewrite allowlisted commands to the wrapper ([ADR-0016](docs/adr/0016-transparent-capture-hooks.md), off by default). Linux and Windows are supported (M6.2). `activity` and `anomalies` show time histograms and bursts, rate changes, silences and new patterns with their evidence ([ADR-0018](docs/adr/0018-activity-anomalies.md)); `related` follows identifiers shared with an anchor event, in up to two hops ([ADR-0019](docs/adr/0019-correlation-identifiers.md)); anomalies include broken sequences, and timeline summaries report metric breaks, sign changes, profile thresholds and critical state transitions ([ADR-0020](docs/adr/0020-sequences-metrics-transitions.md)). Large volumes (M8) are in progress: index files are mapped read-only and builds spill to disk, so 10 GiB is indexed and queried with tens of MiB of private memory ([ADR-0022](docs/adr/0022-mapped-index-and-bounded-memory.md)). M8.1 makes the wrapper never print more than its preview, adds an outcome line for Cargo runs, `logscope stats`, `logscope hook explain` and the `LOGSCOPE_HOOKS=off` switch ([ADR-0024](docs/adr/0024-output-economy-and-hook-ergonomics.md)). M9 has started: `logscope compare` and `inspect view=compare` compare a good run with a failing one, or a capture before a fix with the one after, by message patterns and the numbers in them (a level reaching zero, a latency out of range), with evidence ids on both sides ([ADR-0025](docs/adr/0025-run-comparison.md)); `logscope merge` and `timeline` with `sources` interleave several sources once their clocks are aligned with a stated method and uncertainty, and list the others as unaligned ([ADR-0026](docs/adr/0026-merged-timeline-and-clock-alignment.md)). M11 links log lines to the code: `logscope code` and `inspect view=source` find the statements that may have written a message (Kotlin, Java, C, C++ and Rust logging calls, tags and wrappers) with a confidence level, report the Git revision of the code, and warn when it is not the binary's ([ADR-0043](docs/adr/0043-source-code-literal-search.md) to [ADR-0047](docs/adr/0047-rust-logging-statements.md)). Reference specification: [docs/LogScope-Technical-Design-v0.3.md](docs/LogScope-Technical-Design-v0.3.md) (v0.2, the original French draft, is kept for history).

## Documentation

[User guide](docs/user-guide.md), [examples](docs/examples/android.md) (Android, and [outside Android](docs/examples/non-android.md)), [extending LogScope](docs/extending.md) (formats, profiles, redaction rules, live sources), [API and versions](docs/api.md), [changelog](CHANGELOG.md); installation, updates and uninstall in [plugin/README.md](plugin/README.md).

## Layout

```text
crates/
  logscope-model/      ids, time, events, errors, capture manifests
  logscope-core/       ingest, formats (text, logcat, jsonl), store (columnar index), engine
                       (search, relevance, rank), profiles (built-in TOML in profiles/), render
  logscope-registry/   SQLite registry: investigations, captures, budget
  logscope-process/    command execution and capture for `logscope run` (M5.1)
  logscope-cli/        `logscope` binary: analysis commands, run, captures, mcp
  logscope-mcp/        stdio MCP server (eight tools, plus opt-in `adb_live` and `source_live`) and capture attachment
plugin/                Claude Code plugin: MCP server, `investigate` Skill, opt-in Bash hooks
tools/
  logscope-corpus/     deterministic incident corpus, baselines and MCP benchmark
  logscope-release/    release files: CycloneDX SBOM and third-party license notices
  fixture-cmd/         deterministic commands for capture tests
  hook-probe/          probe for the Claude Code hooks spike
tests/fixtures/        hand-written format fixtures (M2)
tests/golden/          expected normalised output of every fixture
corpus/checksums.sha256  digests of the reference corpus
docs/adr/              architecture decision records
docs/api/              CLI and MCP references generated from the binary (checked by tests)
docs/benchmarks*       measurement method and reports
spikes/hooks/          hooks spike protocol
```

## Formats

| Format | Id | Detection | Notes |
|---|---|---|---|
| Generic text | `text` | always available as the fallback | common line headers recognised (ISO 8601, syslog, Hadoop/Spark/HDFS, Apache, Windows CBS, BGL epochs...): time, level, pid, component (`header=auto`, default, or `none`); option `continuation=indented` groups indented lines |
| Android logcat | `logcat` | per line: threadtime, time, brief, `year`/`usec`/`nsec` modifiers | `variant=raw` on request; buffer separators; multi-line messages and stack traces grouped (`group=stack`, default: identical header and a continuation-looking line; `header`: identical header only; `none`); dates without a year never get one invented |
| JSON Lines | `jsonl` | share of lines that are JSON objects | field mapping options (`time_field`, `severity_field`, `component_field`, `message_field`, `pid_field`, `tid_field`), `time_unit`, `severity_scale=syslog` |
| systemd journal | `journald` | JSON lines with `__REALTIME_TIMESTAMP` and `MESSAGE` (`journalctl -o json`) | time from `_SOURCE_REALTIME_TIMESTAMP` or `__REALTIME_TIMESTAMP`, `PRIORITY`, `SYSLOG_IDENTIFIER`, `_PID`, `TID`; byte-array messages decoded; cursors left out ([ADR-0027](docs/adr/0027-journald-and-syslog-backends.md)) |
| syslog | `syslog` | per line: RFC 5424, RFC 3164 (with or without `<PRI>`), rsyslog ISO file format | severity from the PRI only; tag, pid, hostname, facility, MSGID and structured data; no year or zone invented for RFC 3164 dates |
| Chromium | `chromium` | `[...:SEVERITY:file:line] ` prefixes (`chrome_debug.log`, `--enable-logging`) | optional pid, tid, `MMDD/HHMMSS` local time and tick count; file base name as component ([ADR-0028](docs/adr/0028-chromium-and-ffmpeg-backends.md)) |
| Docker | `docker` | JSON lines with `log`, `stream`, `time` (json-file driver) | UTC time, message without its line terminator, `stream` attribute ([ADR-0029](docs/adr/0029-container-log-backends.md)) |
| Kubernetes CRI | `cri` | `<RFC 3339> <stdout/stderr> <P/F> <content>` (containerd, CRI-O) | partial (`P`) lines joined into one event; `stream` and extra tags as attributes |
| Windows events (XML) | `winevt` | `<Event>` elements of the event schema (`wevtutil qe <log> /f:xml` or `/f:RenderedXml`) | one event per element even when the export is a single line; `Level`, provider, event id, channel, computer, `EventData`; rendered message when present ([ADR-0030](docs/adr/0030-windows-event-log-backends.md)) |
| Windows events (JSON) | `winevt-json` | JSON lines with `ProviderName`, `TimeCreated`, `Id` (`Get-WinEvent \| ForEach-Object { $_ \| ConvertTo-Json -Compress }`) | `/Date(ms)/` or RFC 3339 times, `Level` on the Windows scale |
| OpenTelemetry logs | `otlp` | OTLP JSON documents (`resourceLogs`/`logRecords`): Collector file exporter lines or pretty-printed files | one event per log record; `severityNumber`, body, scope or `service.name` as component, `trace_id`/`span_id` attributes ([ADR-0031](docs/adr/0031-opentelemetry-logs-backend.md)) |
| Compiler diagnostics | `diagnostics` | at least one located rustc/Cargo, GCC/Clang, MSVC, javac, CMake or Kotlin diagnostic, or a Gradle failure | one event per diagnostic with its excerpt, `help:` and `note:` lines; severity from the kind, file as component, `diag.line`, `diag.column`, `diag.code` (`E0425`, `C2065`, `-Wformat=`, the CMake command); Ninja `FAILED:` steps with their command; Gradle failed tasks (task path as code) and one event per reported failure with its `* What went wrong:` text and `* Where:` location ([ADR-0032](docs/adr/0032-compiler-diagnostics-backend.md), [ADR-0034](docs/adr/0034-cargo-json-cmake-ninja-javac.md), [ADR-0035](docs/adr/0035-gradle-kotlin-diagnostics.md)) |
| Cargo JSON messages | `cargo-json` | `cargo build --message-format=json` lines or rustc `--error-format=json` diagnostics | one event per message; diagnostics with their rendered text, level, primary span and code; artifacts, build scripts and the build result as info or error ([ADR-0034](docs/adr/0034-cargo-json-cmake-ninja-javac.md)) |
| Rust test harness | `libtest` | `test <name> ... <outcome>` lines and `test result:` summaries (`cargo test`) | one event per test (name as component, `test.outcome`), one error event per failure block with the panic location (`test.panic_file`, `test.panic_line`), counts on the summary ([ADR-0033](docs/adr/0033-test-report-backends.md)) |
| CTest | `ctest` | `N/M Test #k: name .... outcome  x sec` lines and the `% tests passed` summary | one event per test; failures, timeouts and exceptions are errors; `test.outcome`, `test.number`, `test.seconds` |
| JUnit XML | `junit` | XML with `<testsuite>` and `<testcase>` elements (CTest, Surefire, Gradle, pytest) | one event per test case; failure and error elements are errors, their message and text (CDATA) in the message; suite timestamp as a partial time |
| FFmpeg | `ffmpeg` | banner, `[name @ 0x...]` contexts, progress reports | each `\r` progress report is an event with `frame`, `fps`, `q`, `size_kib`, `time_s`, `bitrate_kbits`, `speed`, `dup`, `drop`; context as component; `[level]` and time prefixes when enabled |
| FFmpeg `-progress` | `ffmpeg-progress` | `key=value` blocks ending in `progress=continue` or `progress=end` (`-progress pipe:1`) | one event per block with the same numeric fields as the `\r` reports and `progress`; an unfinished block is partial ([ADR-0036](docs/adr/0036-ffmpeg-progress-and-command-profiles.md)) |

When no format is confident enough, the content is read as generic text and a warning is reported. An explicit format always wins; a command hint (for example `adb logcat`, `cargo test`, `gcc`, `gradle`, `ctest`, see [ADR-0036](docs/adr/0036-ffmpeg-progress-and-command-profiles.md)) only breaks ties.

Other line formats can be declared in a TOML mapping file (one regular expression with named groups for time, severity, component, ids and message), read from the user's `formats/` directory, or from the project's `.logscope/formats/` once the user trusts each file with `logscope formats trust` (pinned to its digest); see [docs/backend-authoring.md](docs/backend-authoring.md) and [ADR-0037](docs/adr/0037-declarative-formats-trust-and-conformance.md).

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

# Formats: built-in ones and mapping files with their status; trust a reviewed project file.
logscope formats
logscope formats trust .logscope/formats/acme.toml

# Time window around anchors: compact (repetitions grouped), raw, or summary (metrics,
# state transitions, first errors, gaps).
logscope timeline android.log --anchor 9f2c41ab07d3:1048576 --before 60s --after 10s
logscope timeline android.log --anchor 9f2c41ab07d3:1048576 --mode summary -p android.playback
logscope search service.jsonl --attr status=504 --json

# Time histogram (ASCII bars), and activity anomalies with their evidence events.
logscope activity android.log --buckets 40
logscope activity android.log -c MediaCodec
logscope anomalies android.log
logscope related android.log --anchor 9f2c41ab07d3:1048576 --depth 2

# A good run against a failing one: new, missing, more and fewer patterns (files or captures).
logscope compare good.log bad.log
logscope compare cap_1f0c2a9d7e3b4c55 cap_8d2e71f0a3c94b15 --severity-min warn

# One timeline of several sources; clocks aligned by offset, event pairs, UTC or shared ids.
logscope merge device.log server.jsonl --around 9f2c41ab07d3:1048576 --after 5s
logscope merge main.log system.log --offset 2=0   # two logcat files of the same device
logscope merge device.log server.jsonl --filter 2:severity=warn

# The code statement that may have written a message (project sources, Git revision checked).
logscope code "dequeueOutputBuffer timed out after 1000ms (no input queued)" --tag MediaCodec --level warn
logscope code --literal "dequeueOutputBuffer" --root native --revision 721aad4

# Exact original lines, with context.
logscope evidence android.log -e 9f2c41ab07d3:1048576 --context-lines 5

# Run a command and capture its output: bounded preview, the command's own exit code.
logscope run -- cargo test
logscope run --condition version=1.3 --condition device=pixel8 -- adb logcat -d
logscope run --timeout 5m -- adb logcat -d -v threadtime

# Android devices, read-only: one device's log buffers, with its properties as conditions.
logscope adb devices
logscope adb dump --serial emulator-5554 --condition build=1.3.0

# Follow a device during a reproduction: rotating segments, markers, reconnection.
logscope adb follow --serial emulator-5554 --max-size 512m
logscope adb mark live_3f9c0a1b2c4d5e6f "tap play"
logscope adb status live_3f9c0a1b2c4d5e6f
logscope adb stop live_3f9c0a1b2c4d5e6f

# Freeze a session (running or not) and query its segments; gaps and markers included.
logscope adb snapshot live_3f9c0a1b2c4d5e6f
logscope search live_3f9c0a1b2c4d5e6f/snap-0001/seg-000004.log --term "dequeueOutputBuffer"
logscope adb purge live_3f9c0a1b2c4d5e6f

# Follow a growing file (through rotation and truncation) or the local systemd journal;
# mark, stop, status, snapshot and purge work on any session under `live` as under `adb`.
logscope live file /var/log/myservice/app.log --format syslog
logscope live journal --duration 30m
logscope live snapshot live_8a1d44e0c2b9f731

# Run a long-running command as a job: stdout and stderr, line by line, into the same
# rotating spool until it exits or is stopped; a stop reaches its descendants too.
logscope live run --duration 2h -- ./build/server --port 8080
logscope live mark live_5b0e9d2c7a134f86 "load test start"
logscope live stop live_5b0e9d2c7a134f86

# Follow a file or the journal of a remote host through the system ssh (key or agent
# authentication, host already known; fixed remote commands, a stop ends them too). A lost
# connection is retried for --reconnect-timeout (5m); the journal resumes after its last entry.
logscope live ssh web-1 --file /var/log/nginx/error.log
logscope live ssh admin@db-1 --journal --unit postgresql.service
logscope live source api                       # a [[live.sources]] entry of the user configuration
logscope captures list
logscope captures status cap_8d2e71f0a3c94b15
logscope captures purge --older-than 7d
logscope cache status                          # index cache size, quota, retention
logscope cache purge --older-than 30d          # index files are rebuilt on demand
logscope stats --since 7d                      # bytes captured, printed and delivered (estimates)

# Claude Code hook handler (reads the event on stdin), a dry run, and the rules for wrap mode.
logscope hook pre-tool-use < event.json
logscope hook explain -- cargo test -p core     # would it be wrapped, and why (writes nothing)
logscope config permissions                    # LOGSCOPE_HOOKS=off turns every hook handler off
```

`logscope run` starts the program from its argument list (no shell), captures stdout and stderr into a private spool, indexes them and prints a preview: outcome, completeness, severities, first errors, last lines and the capture id. An output shorter than its preview is printed in full instead, after one `logscope capture <id>: <outcome>` line; for `cargo test|build|check|clippy` the preview adds an `outcome:` line with the test counts, failing tests, diagnostics per file and the first error ([ADR-0024](docs/adr/0024-output-economy-and-hook-ergonomics.md)). It exits with the command's code (`128 + N` for signal N, 124 on timeout, 130 when cancelled); 125, 126 and 127 mean the wrapper failed before the launch, the program is not executable, or it was not found. Over MCP, `manage_captures` attaches a capture to an investigation so that its streams can be searched.

Every output is bounded (6,000 bytes by default, at most 16 KiB; `--max-bytes`/`--max-tokens` can only lower it) and redacted (Authorization, cookies, JWTs, query-string and `key=value` secrets such as `password=` or `token=`). Search terms match the message and the component name (`--target` narrows it); results come in file order unless `--sort relevance`; when a page is cut, `next page: --cursor …` (or `next_cursor` in JSON) continues it, and `remaining` gives the exact counts per severity and component of what it would return ([ADR-0021](docs/adr/0021-remaining-summaries.md)). The first call on a file builds its index (columns spilled to disk as they are built, `--no-cache` keeps it in memory) and stores it under `$LOGSCOPE_HOME` (default `~/.local/state/logscope` on Linux, `%LOCALAPPDATA%\LogScope` on Windows); later calls verify it and map it read-only. Exit codes: 0 success, 1 usage error or invalid query, 2 unreadable or modified source or unsupported format, 3 resource limit, 4 permission denied, 5 cancelled, 10 internal error.

## Configuration

Optional `config.toml` (`LOGSCOPE_CONFIG`, otherwise `$XDG_CONFIG_HOME/logscope/` on Linux, `%APPDATA%\LogScope\` on Windows). An invalid file is an error, never ignored.

```toml
[budget]
investigation_soft_tokens = 40000   # warnings at 50/80/100 %, smaller pages beyond
investigation_hard_tokens = 120000  # optional: BUDGET_EXHAUSTED beyond; clients cannot raise it
call_target_tokens = 2000           # default output of one call (500 to 4000)

[redaction]
stable_substitutions = true         # [REDACTED:kind#tag]: same value, same tag (salted)

[capture]
max_stream_bytes = 1073741824       # per stream; beyond, drained and discarded (partial)
timeout_secs = 600                  # optional default timeout of `logscope run`
retention_days = 14                 # older captures of the project purged at the next run,
                                    # and ended live sessions at the next session
transparent_mode = "off"            # Claude Code hooks: off | observe | wrap (plugin/README.md)

[index]
max_cache_bytes = 8589934592        # index cache quota; least recently used files removed beyond
retention_days = 30                 # index files unused for longer are removed (0: never)

[access]
allowed_roots = ["/srv/logs"]       # absolute directories the MCP server may read besides the project

[adb]
mcp_tool = false                    # true lists the `adb_live` MCP tool (live Android sessions)
program = "/opt/android-sdk/platform-tools/adb"  # optional absolute path; `adb` from PATH otherwise
max_duration_secs = 3600            # longest session `adb_live` may start (60 to 86400)
max_bytes = 268435456               # bytes kept in the segments of such a session (at least 32 MiB)

[ssh]
program = "/usr/bin/ssh"            # optional absolute path for `logscope live ssh`; `ssh` from PATH otherwise

[live]
mcp_tool = false                    # true lists the `source_live` MCP tool (starts the sources below by name)
max_duration_secs = 3600            # longest session `source_live` may start (60 to 86400)
max_bytes = 268435456               # bytes kept in the segments of such a session (at least 32 MiB)

[[live.sources]]                    # started with `logscope live source api`; never read from a project
name = "api"
ssh = "web-1"                       # an alias of ~/.ssh/config or [user@]host
file = "/var/log/api/api.log"       # or `journal = true`, with an optional `unit`
format = "syslog"                   # optional; detected otherwise

[[redaction.rules]]
name = "internal_host"
pattern = '\b[a-z0-9-]+\.corp\.example\b'
```

A project can add redaction rules in `.logscope/redaction.toml` (`[[rules]]`, same fields); they can only add masking. User mapping files go in `formats/` next to `config.toml` (or `LOGSCOPE_FORMATS_DIR`); project ones in `.logscope/formats/` are read only once trusted ([docs/backend-authoring.md](docs/backend-authoring.md)). User profiles go in `profiles/` next to `config.toml` (or `LOGSCOPE_PROFILES_DIR`); their format is in [docs/extending.md](docs/extending.md#profiles). A `[[metrics]]` entry may declare `critical_below`/`critical_above`, and a `[[transitions]]` entry a `critical` list of states.

## Platforms

Linux (reference platform for the MVP) and Windows x86_64 (M6.2, [ADR-0017](docs/adr/0017-windows-support.md)): the full test suite runs on both in CI. On Windows, `logscope run` resolves programs through `PATH`/`PATHEXT`, starts only `.exe`, `.com`, `.bat` and `.cmd` (batch arguments through the standard library's `cmd.exe` escaping, unescapable ones refused), and runs each command in a Job Object so that no descendant outlives a timeout, a cancellation or the end of the run. See [plugin/README.md](plugin/README.md) for installation.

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

Real logs: `sh corpus/fetch-loghub.sh` (or `corpus/fetch-loghub.ps1`) downloads the loghub 2k samples of 16 systems into `corpus/external/loghub` (not committed; research use, see the fetched `LICENSE`), then `cargo run --release -p logscope-corpus -- loghub-eval` measures parsing and grouping against their ground truth ([ADR-0013](docs/adr/0013-real-log-evaluation.md)).

### MCP server and Claude Code plugin

```bash
cargo install --path crates/logscope-cli --locked
claude --plugin-dir ./plugin
```

Release archives (Linux x86_64 and aarch64, Windows x86_64), with third-party license notices, a CycloneDX SBOM and `SHA256SUMS`, are built by `.github/workflows/release.yml` on a `v*` tag ([ADR-0057](docs/adr/0057-release-files-and-update-policy.md)); installation, update and support policy are in [plugin/README.md](plugin/README.md). The server reads files under the project directory only (`CLAUDE_PROJECT_DIR`, plus `[access] allowed_roots` and `LOGSCOPE_ALLOWED_ROOTS`); the repository is also a plugin marketplace (`claude plugin marketplace add thehiddenworkshop/logscope`), and `logscope purge` removes the local state before an uninstall ([ADR-0058](docs/adr/0058-marketplace-and-purge.md)); investigations, their budget and the history of evidence already sent live in the registry, so a new server process resumes them. stdout is reserved for the protocol; diagnostics go to stderr (`LOGSCOPE_LOG=info`). See [plugin/README.md](plugin/README.md).

## License

Apache License 2.0: see [LICENSE](LICENSE).
