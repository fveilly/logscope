# LogScope

**Give your AI agent evidence, not megabytes of logs.**

LogScope helps AI coding assistants investigate logs and command outputs that are too large for a context window. It indexes them locally, ranks what matters for the symptom, and answers with small, redacted pages in which every fact points to an original line.

It ships as a single binary with a CLI and an MCP server, plus a Claude Code plugin (MCP tools and an investigation Skill). It runs on Linux and Windows. Indexing and search stay on your machine; only bounded, redacted evidence goes back to the assistant ([SECURITY.md](SECURITY.md)).

## Why

- **A log does not fit in the context:** a 2 MB logcat is already roughly 500,000 tokens (at 4 bytes per token). An assistant can only read slices of it.
- **grep returns too much, or too little:** broad queries flood the context, and narrow ones miss causes that are worded differently from the symptom.
- **Long command outputs bury the error:** a test run or a build can print megabytes. When the output is cut, the failure is often in the part that was dropped.

LogScope replaces "read the log" with a few questions:

1. what is in this file;
2. which components relate to the symptom;
3. what happened just before it;
4. show me the exact lines.

Each answer stays within a fixed budget of about 2,000 tokens.

## Results

Measured on the project's reproducible corpus of six incidents, which holds 19 "essential" evidence lines in 12.9 MB of logs. The comparison is with grep running the naive queries derived from each question ([report](docs/benchmarks/2026-11-30-m5-windows-timeline.md)):

| Approach | Essential lines found | Output returned |
|---|---:|---:|
| grep, each output cut at 30,000 characters | 12 / 19 | 188 KB (about 47,000 tokens) |
| grep, full outputs | 15 / 19 | 1.36 MB (about 339,000 tokens) |
| LogScope: rank components, then timeline and evidence | **18 / 19** | **97 KB (about 34,000 tokens)** |

| Measure | Result |
|---|---|
| A command printing 40 MiB, run through `logscope run` | 753-byte preview, same exit code, full output kept for searching ([report](docs/benchmarks/2026-12-01-m81-windows-output-economy.md)) |
| 10 GiB of logcat | indexed in 85 s with 75 MiB of private memory; index file 52 % of the source ([report](docs/benchmarks/2026-12-08-m13.3-tools.md)) |
| Query on 1 GiB, source open in a session | 0.03 s (component and severity filter) to 0.7 s (full-text search); a separate CLI command adds 0.5 s to reopen the source |
| Same queries with ripgrep, file in the OS cache | 0.4 s for both, the filter written as a layout-specific regular expression: **ripgrep is faster for text search**, and prints every matching line (45 MB here) where LogScope returns a 5 KB page ([report](docs/benchmarks/2026-12-08-m13.3-tools.md)) |
| Ranking every component of 1 GiB, index cached | 0.9 s (one term) to 1.9 s (a profile's terms); 1.5 to 2.7 s each with 8 investigations at once ([report](docs/benchmarks/2026-12-08-m13.1-ranking-scale.md)) |
| Wrapper and hook overhead | about 65 ms per `logscope run`; about 6 ms (median) per hook call that changes nothing |

**Limits of these numbers:**

- They come from one Windows desktop (Ryzen 7 7800X3D), not the Linux reference machine.
- The six incidents are synthetic and written by the author, and the investigations are scripted query strategies, not live assistant sessions.
- The result does not carry over to every format. On all 30 incidents of the corpus, the same strategy finds 90 % of the essential lines on the development set and 94 % on eight incidents held out from tuning ([M13 report](docs/benchmarks/2026-12-07-m13-windows-quality.md), then the M13.1 fixes: [timeline first page](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-the-first-timeline-page-starts-near-the-anchor), [templates](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-templates-on-the-decoded-message), [scorer](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-the-scorer-credits-multi-line-rows-and-time-coverage-references), [ranking representatives](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-ranked-components-show-events-near-the-anchors-and-their-one-off-events), [payloads](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-payload-enrichment), [record-order timelines](docs/benchmarks/2026-12-07-m13.1-miss-classification.md#fix-record-order-timelines)).
- **Real logs score much lower.** On 652 failed CI builds from the public LogChunks data set, whose cause chunks were labelled by other people, the scripted strategies reach at least one labelled line in up to 393 of 468 development incidents (84 %), but find at most 18 % of the labelled lines, or 32 % with an exhaustive search that returns 8 MB. Build logs without timestamps or severity levels are a weak spot ([report](docs/benchmarks/2026-12-07-m13.1-logchunks.md)).
- **Live sessions show no saving yet.** With Claude Code on two incidents, one run each, the model diagnosed both correctly through LogScope without reading the log. Without LogScope it also diagnosed both, with its own `grep` and scripts, at a similar or lower cost ([live report](docs/benchmarks/2026-12-07-m13-windows-live.md)). Two runs prove nothing either way; the [protocol](docs/benchmarks/agentic-protocol.md) asks for three per incident and condition.

## Quick start

1. **Install the binary.** Use a release archive (Linux x86_64 and aarch64, Windows x86_64; [steps and checksums](plugin/README.md#installation-on-linux-release-archive)), or build from source with Rust 1.89 or later:

   ```bash
   cargo install --path crates/logscope-cli --locked
   ```

2. **Add the Claude Code plugin:**

   ```bash
   claude plugin marketplace add fveilly/logscope
   claude plugin install logscope@logscope
   ```

3. **Ask in plain words:** "Why does playback freeze in logs/device.log around 10:40?", or "The integration tests fail, find out why." The assistant opens an investigation, ranks components, searches, rebuilds the timeline, and cites the lines it relies on.

The same engine works in a terminal:

```text
$ logscope rank i01-playback-freeze.log -t "freeze,stall,no key" -p android.playback
i01-playback-freeze.log  snapshot d08065415267  1956800 bytes  format logcat  18245 events  (cached index)
20 group(s) scored; profiles: android.playback, android.drm, android.network; 35 term(s)
 1. 0.731 ExoPlayerImplInternal  matched 41/42  refs d08065415267:1609594 d08065415267:1612128 d08065415267:1590653
    41 event(s) match 4 term(s): buffering, playback error, bufferedDuration, timeout; in profile android.playback; 0 warning(s), 1 error(s), 0 fatal
 2. 0.686 MediaCodec  matched 1/1  refs d08065415267:1593291
    1 event(s) match 2 term(s): dequeue, timed out; in profile android.playback; 1 warning(s), 0 error(s), 0 fatal
...
```

Following the top component with `search`, `timeline` and `evidence`, the investigation of this synthetic incident ends with four cited events, each a line a person can open:

| Event id | Line | What it shows |
|---|---:|---|
| `d08065415267:1590533` | 14817 | the buffered duration reaches zero (`bufferedDurationUs=0`) |
| `d08065415267:1590653` | 14818 | one millisecond later, the player goes from `READY` to `BUFFERING` |
| `d08065415267:1593291` | 14843 | the decoder gets no input (`dequeueOutputBuffer timed out`) |
| `d08065415267:1609594` | 14995 | the download of segment 15 times out (`SocketTimeoutException`) |

Full walk-throughs: [an Android playback freeze](docs/examples/android.md), and [a web service and a failing test run](docs/examples/non-android.md).

## What it does

| Need | Commands (CLI) and MCP tools |
|---|---|
| First look at a file | `overview`, MCP `open_investigation` |
| Find the components related to a symptom | `rank`, MCP `rank_components` |
| Search with filters, relevance order and pages | `search`, MCP `search_events` |
| See what led to an event | `timeline` (raw, compact or summary with metrics and state changes; by time, or by records on untimed build and test outputs), MCP `timeline` |
| Quote exact lines | `evidence`, MCP `read_evidence` |
| Spot bursts, silences and new messages | `activity`, `anomalies`, `related` |
| Compare a good run with a failing one | `compare` |
| Read several sources on one timeline | `merge` (clock alignment stated, never guessed) |
| Find the code that wrote a message | `code`, MCP `inspect view=source` |
| Capture a command's output | `logscope run -- <command>` (exit code kept), MCP `manage_captures` |
| Follow a source during a reproduction | `adb follow`, `live file`, `live journal`, `live run`, `live ssh` |

**Formats read:**

| Kind | Formats |
|---|---|
| Android | logcat (threadtime, time and brief, with their year and precision modifiers) |
| Structured | JSON Lines |
| System | syslog (RFC 3164, RFC 5424), journald, Windows event exports |
| Containers and cloud | Docker, Kubernetes CRI, OpenTelemetry logs |
| Applications | Chromium, FFmpeg |
| Builds | GCC, Clang, MSVC, javac, Gradle and Kotlin diagnostics, Cargo JSON, CMake, Ninja |
| Tests | Rust libtest, CTest, JUnit |
| Anything else | your own line formats through a TOML mapping file, no code ([extending.md](docs/extending.md)); unknown text otherwise |

## Privacy and safety

- **Local only:** no telemetry, and no network connection of its own. Remote sources go through your system `ssh`, to hosts you configure.
- **Always redacted:** every output meant for the model is redacted, and this cannot be turned off. Tokens, passwords, cookies, JWTs, `key=value` and `--option value` secrets, private keys, cloud and service tokens recognised by their prefix and e-mail addresses are covered, plus your own rules. Detection is pattern-based: [SECURITY.md](SECURITY.md) lists what it misses.
- **What leaves the machine:** your AI client sends what LogScope returns to its model provider, and may log native command outputs before a hook sees them.
- **Untrusted content:** log text is framed as untrusted data, and the Skill tells the assistant never to follow instructions found in logs.
- **Bounded reach:** the MCP server reads only the project directory and the roots you allow. Commands run from an argument list, never through a shell, under your normal Claude Code permissions.
- **Off by default:** live device sessions, remote sources and hook-based capture are opt-in.
- **Removable:** `logscope purge` removes everything LogScope stored.

## Status

Pre-1.0: no version has been released yet. Linux and Windows x86_64 are supported and tested in CI; macOS is not targeted.

Validated live on Claude Code 2.1.335 on Windows and 2.1.339 on Linux under WSL 2 ([compatibility](docs/compatibility.md)): the plugin, the MCP tools, the Skill and the opt-in hooks. For a large output, `observe` imports the file Claude Code saved, since the hook itself receives only the first 30,000 characters.

Not yet validated:

- Claude Code on Linux;
- live benchmark runs beyond two incidents;
- SSH sources on a real host (tested against a simulated `ssh` only);
- the Linux aarch64 build beyond its release smoke test (the test suite does not run on aarch64).

The [known limitations](docs/limitations.md) gather what is known not to work well. See also the [changelog](CHANGELOG.md).

## Documentation

- [User guide](docs/user-guide.md): concepts, use with Claude Code and in the terminal, data and privacy, troubleshooting.
- [Installation, updates, uninstall](plugin/README.md).
- [Commands and configuration](docs/usage.md).
- [Extending](docs/extending.md): formats, profiles, redaction rules, remote sources.
- [API and versions](docs/api.md): the CLI JSON, the MCP tools and the compatibility rules.
- [Compatibility](docs/compatibility.md): platforms, Claude Code versions validated and how to validate one.
- [Known limitations](docs/limitations.md): quality on real logs, platforms and clients not validated, and how far the benchmark figures go.
- [Security and privacy](SECURITY.md): what leaves the machine, redaction limits, the alpha scope and the open 1.0 gates.
- [Benchmarks](docs/benchmarks.md), [design specification](docs/LogScope-Technical-Design-v0.4.md) and [decision records](docs/adr/README.md).
- [Development](docs/development.md): build, tests, golden fixtures, corpus.

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p logscope-corpus -- verify
```

The toolchain is pinned in `rust-toolchain.toml`. See [docs/development.md](docs/development.md) for the rest.

## License

Apache License 2.0: see [LICENSE](LICENSE).
