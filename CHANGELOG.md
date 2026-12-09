# Changelog

Notable changes to LogScope. Versions follow Semantic Versioning; incompatible changes to the command line, the JSON outputs, the MCP tools or the configuration are listed under "Changed" or "Removed", with the schema version they bump ([docs/api.md](docs/api.md)). Each entry links to the decision record that explains it.

0.1.0 is the first version: a public alpha, not production-ready ([known limitations](docs/limitations.md)). Its entries cover the development towards it, milestone by milestone (spec section 16).

## Unreleased

### Added

- **Agentic benchmark (M13.3):** an `rtk` condition, a run script that runs every incident under every condition in random order with isolated sessions (`docs/benchmarks/scripts/agentic-run.sh`), and the client's cost, turns and duration in `logscope-corpus agentic-report`. A pilot on three development incidents found every cause in every condition, with LogScope the most expensive ([report](docs/benchmarks/2026-12-08-m13.3-agentic-pilot.md)). `logscope-corpus agentic-variants` writes long-capture (about 21 MB) and healthy/failing pair variants of the development incidents for the full run, `agentic-prompts --incident` keeps the workdir to the chosen logs and `agentic-report --log-name` scores them. The full run (72 sessions on six such variants) found every cause in every condition; LogScope cost 0.175 USD per correct diagnosis against 0.112 to 0.131, from more turns and tool-call errors ([report](docs/benchmarks/2026-12-09-m13.3-agentic-full.md)).

### Changed

- **MCP event ids:** the tools accept an event id with the source label in place of the snapshot prefix (`s1:1048576`), and `terms` accepts a single string as well as a list. In the M13.3 full run, 11 of the 38 tool-call errors of the `logscope` condition were these forms; each cost the model a turn. A bare offset is accepted when the investigation has one source.
- **Fewer MCP calls per investigation** ([ADR-0079](docs/adr/0079-fewer-calls-per-investigation.md)): `search_events` runs several searches in one call (`queries`, at most 6 with the sources) and searches every source when none is given; `open_investigation` runs first searches given as `search`; a search that matches nothing reports `matched_without`, the matches with each filter dropped alone. The Skill and tool descriptions say to combine searches and that `close_investigation` is optional. A rerun of the benchmark's `logscope` condition halved its median turns (12 to 6) and lowered its cost per correct diagnosis from 0.175 to 0.156 USD ([report](docs/benchmarks/2026-12-09-m13.3-fewer-calls.md)).
- **Smaller MCP tool schemas** ([ADR-0080](docs/adr/0080-slim-tool-schemas.md)): the tool list drops integer formats, empty defaults and `null` alternatives (20,098 to 16,614 bytes), and the server instructions name the four core tools to load first. `queries` items take `attributes` and `target`; an event id written `offset:line` is accepted with one source; a `timeline` cursor without anchors says what to repeat. Two more reruns: the schema load after `ToolSearch` fell from about 7,900 to 4,300 tokens and tool errors to 6; cost per correct diagnosis was 0.149 USD over both, a change within run-to-run variation ([report](docs/benchmarks/2026-12-09-m13.3-slim-schemas.md)).
- **Comparison on open** ([ADR-0081](docs/adr/0081-pair-comparison-on-open.md)): `open_investigation` takes `baseline`, a healthy run among the sources, and returns `compare`, the other source against it, in the same call. A `search_events` batch gives `budget` and `columns` once instead of in every item. On a rerun of the three benchmark pairs, a session went from 0.179 to 0.151 USD and from 8.5 to 6 median turns ([report](docs/benchmarks/2026-12-09-m13.3-pairs.md)).

### Fixed

- **MCP source labels out of order:** sources opened in one `open_investigation` call within the same millisecond were labelled in the order of their digests, not of the request; in 28 of 36 benchmark sessions on a healthy/failing pair, the failing log given first was `s2`. Labels now follow the request order; investigations already recorded keep theirs ([ADR-0081](docs/adr/0081-pair-comparison-on-open.md)).

## 0.1.0 - 2026-12-08

First public alpha: the engine, the CLI, the MCP server and the Claude Code plugin, validated live with Claude Code on Windows and on Linux under WSL 2 ([compatibility](docs/compatibility.md)). Release archives for Linux x86_64, Linux aarch64 and Windows x86_64.

### Fixed

- **First use from several processes at once:** when processes started together on a new state directory, one could read the redaction salt file after another had created it but before it was written, call it corrupt and fail with exit code 10. A short salt file is now read again for up to 500 ms before it is called corrupt ([ADR-0012](docs/adr/0012-compression-timelines-budgets.md)).
- **Captures marked partial on a loaded machine:** when the readers of a command's output took longer than the grace period to finish after the command exited, `logscope run` blamed descendant processes, terminated the process tree and marked a complete capture partial. It now does so only while a process of the tree is still alive; otherwise the readers get 5 more seconds ([ADR-0014](docs/adr/0014-command-capture.md)).
- **Exit code of `observe` captures:** `captures list` and MCP `manage_captures` gave exit code 125 for a capture imported by `observe`, whose outcome is unknown. 125 means that the wrapper failed before launch. The exit code is now `null` in JSON and `unknown` in text. Found in the live validation on Windows ([report](docs/benchmarks/2026-12-08-m13.2-windows-live.md)).
- **False value changes in comparisons:** `compare` reported `above_range` or `below_range` whenever a number spread over a wide range reached a new extreme. A latency spread over 100 to 9,900 ms whose minimum fell from 106 to 3 ms counted as a change. A new extreme must now also lie beyond half the baseline's spread from its range. With the noise of another run, false differences in the top 15 changes of the development corpus fall from 75 to 36 ([ADR-0076](docs/adr/0076-first-divergence-and-range-margin.md)).
- **Redaction gaps:** PEM private keys, tokens recognised by their prefix (AWS access key ids, GitHub, Slack, Google API, Stripe live keys) and options followed by their value (`--token X`, `--password X`) reached the model unredacted. Captured command lines were redacted one argument at a time, so `--token X` or `Authorization: Bearer X` kept `X`, and the `run` preview showed the command unredacted. Each argument is now redacted with the two before it, and new rules cover the other forms. Tests check redaction on every format, through the CLI and the MCP server. `SECURITY.md` states what leaves the machine, the redaction limits, the status of each mode in the alpha and the security gates still open for 1.0 ([ADR-0075](docs/adr/0075-redaction-coverage-and-alpha-privacy-scope.md)).
- **Windows release binary:** `logscope.exe` needed `vcruntime140.dll`, which comes with the Visual C++ Redistributable and is missing from a clean Windows installation. The Windows release build now links the C runtime statically, and the release workflow fails if the dependency comes back. `tools/release-smoke.ps1` tests an archive in a clean environment ([ADR-0074](docs/adr/0074-static-c-runtime-and-release-smoke-test.md)).
- **Live session id printed too early:** `logscope adb follow` and `logscope live file|journal|run|ssh` printed the session id before writing its journal, so a `status` or `stop` right away could fail with `NOT_FOUND`. The id is now printed once the session can be found; a source that cannot be opened prints no id. MCP `adb_live` and `source_live` already waited for the journal ([ADR-0049](docs/adr/0049-live-adb-spool.md)).
- **`observe` and large outputs:** Claude Code passes the hook only the first 30,000 characters of an output it saves to a file. The capture held only that part and was called complete. `observe` now imports the saved file, after checking where it is and its size. When the file cannot be used, the capture keeps what the hook received and is marked partial ([ADR-0062](docs/adr/0062-first-live-validation.md)).
- **Ranking with an anchor without timestamp:** `rank` and MCP `rank_components` failed with `CLOCK_UNALIGNED` when an anchor came from an output without timestamps (build and test outputs, FFmpeg). They now keep the anchor's identifiers, leave time proximity out and say so in a warning ([ADR-0060](docs/adr/0060-holdout-corpus-and-quality-baseline.md)).

### Changed

- **Investigation figures in `logscope stats`:** the budget ledger now records, for each MCP call, the tool, its duration, whether it continued a previous page, the items shown and cut for the budget, and how many evidence references were new or sent again. `logscope stats` sums them per tool and per investigation, with follow-up pages apart; `--json` adds `tools`, the new fields of `investigations` and `actual_model_usage: null`. These are LogScope's estimates, never the model's actual usage. The registry moves to schema 2 on first use, and older binaries then refuse it ([ADR-0078](docs/adr/0078-investigation-delivery-metrics-in-the-ledger.md)).
- **First divergence in comparisons:** `compare --json` and MCP `inspect view=compare` add `first_divergence`, the earliest point change among the 15 highest-scored ones, whatever its severity: a new or missing pattern, or a value that reaches zero or leaves its range. The output also adds `divergence_alternatives` (up to three more), and `landmarks`: the number of patterns seen once on each side that align the two runs. Each gives its rank, kind, message and event ids on both sides. A `missing` item says whether the target `covered` the place where the pattern was expected; an uncovered one is not a divergence, and a note says the target capture stops earlier. `first_new_problem` stays. The text output adds a `first divergence:` line. The fields are additions, so no schema version changes ([ADR-0076](docs/adr/0076-first-divergence-and-range-margin.md)).
- **Version 0.1.0:** the binary and the MCP server now report 0.1.0, the plugin's version and that of the planned alpha. They reported 0.0.1 before. Indexes built by 0.0.1 are rebuilt on first use. The tests fail when the plugin and the workspace versions differ ([ADR-0057](docs/adr/0057-release-files-and-update-policy.md)).
- **Faster global ranking:** `rank` and MCP `rank_components` skip the full term set for messages that match no term, and count time buckets per run of events. Ranking 1 GiB is about 2x faster for plain terms and 1.5x for profiles, with identical results. A ranking benchmark with concurrent MCP servers is added (`logscope-corpus bench-scale`) ([ADR-0073](docs/adr/0073-ranking-term-prefilter-and-bucket-runs.md)).
- **Severity of plain-text lines:** generic text lines without a timestamp header had no severity. A line that opens with a level word now takes its severity, so `severity_min` and severity counts work on build and CI logs. The accepted forms are `ERROR: x`, `error: x`, `[WARNING] x`, `WARN x` and `ERROR:root:x`, after any colour codes. The message and raw bytes are unchanged. Cached text indexes are rebuilt ([ADR-0072](docs/adr/0072-leading-level-words-in-generic-text.md)).
- **Timelines without timestamps:** `timeline` (CLI and MCP) refused an anchor without timestamp. A record-order window is now available for build, test and other untimed outputs: `--before-events`/`--after-events` (MCP `before_events`/`after_events`) select the anchors' records with N records before and after them, in file order. Segmented records stay whole, and no interval or gap is inferred. The window states `"axis": "records"` and its bounds. These options cannot be combined with the time options or with a merged timeline. The refusal of an untimed anchor now names the alternative. The changes are compatible, so no schema version changes ([ADR-0071](docs/adr/0071-record-order-timelines.md)).
- **Container and Chromium payloads:** Docker and CRI events used to have no component or severity. When their message is a JSON logger object, a JVM unified logging line or a Spring Boot line, the logger and level now become the event's component and severity, with `payload.format` naming the recogniser. Logcat `chromium` events keep their tag and level, and add Chromium's file and severity as `payload.logger` and `payload.level`. Raw bytes, messages and times are unchanged; cached indexes of these formats are rebuilt ([ADR-0070](docs/adr/0070-payload-enrichment.md)).
- **Ranked components' representative events:** `rank` and MCP `rank_components` chose a group's references only among events matching a term or at least a warning, and fell back to the group's first event. With anchors, events within an anchor's window are now candidates and are scored half by their proximity to it; a repeated template shows its first event; free slots show the group's one-off events, such as a model load or the OOM killer's lines ([ADR-0069](docs/adr/0069-ranking-representatives-near-anchors-and-one-off-events.md)).
- **Time coverage references:** the source summary of MCP `open_investigation` and `inspect view=overview` adds `first_event` and `last_event` to each clock's time coverage: references `[offset, line, time]` to the earliest and latest events, so an agent can read the event that starts or ends a capture. `first` and `last` are unchanged ([ADR-0068](docs/adr/0068-scorer-multi-line-rows-and-coverage-references.md)).
- **Search on OTLP and Windows event XML:** terms used to match the whole JSON or XML record, so field names such as `stringValue` or `EventRecordID` matched every event. The message targets now match the decoded message and the attribute values; `--target raw` still matches the record. Index layout v4: cached indexes are rebuilt on first use ([ADR-0067](docs/adr/0067-search-on-decoded-fields.md)).
- **Message templates:** compact timelines, patterns, anomalies, comparison and ranked search used to compute an event's template on its raw record. On OTLP, whose message is decoded apart from the JSON, every record of a service shared one template. The template is now computed once at indexing on the decoded message and stored in the index (layout v3: cached indexes are rebuilt on first use). Groups can split where the decoded message differs, for example one group per service and state for Windows event 7036 ([ADR-0066](docs/adr/0066-templates-on-the-decoded-message.md)).
- **Timeline first page:** `timeline` (CLI and MCP) used to start its first page at the window start, so on a dense source the page could end before the anchor. The first page now starts a quarter of a page before the earliest anchor and always shows it. The new `earlier_cursor` and `earlier` reach the entries before it, and `complete` is true only when nothing remains on either side. Existing fields keep their meaning, so no schema version changes ([ADR-0064](docs/adr/0064-timeline-first-page-near-the-anchor.md)).
- **Live session JSON:** `logscope adb|live status|mark|stop|purge --json` now name their version field `schema_version`, like every other command. They used `output_schema_version` before. The CLI JSON schema version stays 1, since no release used the old name.

### Added

**Release (M13.2):**
- Live validation on Linux with Claude Code 2.1.339 on Ubuntu under WSL 2: the steps of the Windows run pass with the Linux release archive and the marketplace install ([report](docs/benchmarks/2026-12-08-m13.2-linux-live.md)).
- Live validation of the alpha on Windows with Claude Code 2.1.335: marketplace install, release archive on `PATH`, passive and active workflows, `observe` with the `PowerShell` tool, `auto` mode, a missing `logscope`, and hooks spike H7, H10 and H12. `plugin/README.md` explains how to recover when Claude Code keeps reporting the server failed ([report](docs/benchmarks/2026-12-08-m13.2-windows-live.md)).
- Every release archive is smoke-tested on a fresh runner of its own architecture, Linux x86_64, Linux aarch64 and Windows x86_64, before a tagged release is created. `tools/release-smoke.sh` is the Linux counterpart of `tools/release-smoke.ps1` ([ADR-0074](docs/adr/0074-static-c-runtime-and-release-smoke-test.md)).

**Benchmarks (M13.3):**
- A comparison with ripgrep and grep on the same queries and files, from 100 MiB to 10 GiB (`docs/benchmarks/scripts/tool-compare.ps1`), and in-session search times in `logscope-corpus bench-scale`. ripgrep is faster than LogScope for text search; LogScope's index speeds up component and severity filters. The README's index size is corrected to 52 % of the source ([ADR-0077](docs/adr/0077-comparison-with-ripgrep-and-grep.md)).

**Quality (M13.1):**
- A fresh evaluation set of real logs: 652 failed Travis CI builds from LogChunks with their labelled failure chunk, fetched on demand with a pinned digest and split by repository into development and holdout. The quality table gains a `hit` column, the incidents with at least one essential line found ([ADR-0065](docs/adr/0065-logchunks-fresh-real-log-set.md)).

**Hardening and distribution (M13):**
- `logscope purge`: lists, then with `--yes` removes, everything LogScope stored for the user. Added with an uninstall procedure ([ADR-0058](docs/adr/0058-marketplace-and-purge.md)).
- The repository is a Claude Code plugin marketplace (`claude plugin marketplace add fveilly/logscope`) ([ADR-0058](docs/adr/0058-marketplace-and-purge.md)).
- Release archives now include third-party license notices and a CycloneDX SBOM. Releases list every file in `SHA256SUMS`, and tags must match the plugin version. The update policy is written ([ADR-0057](docs/adr/0057-release-files-and-update-policy.md)).
- User guide, extension guide, API reference generated from the binary and checked by the tests, Android and non-Android examples, and this changelog ([ADR-0059](docs/adr/0059-user-docs-and-versioned-api.md)).
- Nine holdout incidents never used for tuning, a quality check against a committed baseline run in CI, and a report of regressions and limitations ([ADR-0060](docs/adr/0060-holdout-corpus-and-quality-baseline.md)).
- A compatibility matrix with the validation procedure for Claude Code versions, and tests of the capture guarantees: no double execution, exit codes, hook fallback, permissions and retention ([ADR-0061](docs/adr/0061-compatibility-matrix-and-capture-guarantees.md)).
- First live validation, on Claude Code 2.1.335 (Windows):
  - the plugin, the MCP tools, the Skill and `wrap` work;
  - real token counts per command scenario.

  See [ADR-0062](docs/adr/0062-first-live-validation.md) and the [report](docs/benchmarks/2026-12-07-m13-windows-live.md).

**Live sessions (M12, M12.1):**
- `logscope adb devices|dump|follow` for Android devices (read-only) ([ADR-0048](docs/adr/0048-read-only-adb-source.md), [ADR-0049](docs/adr/0049-live-adb-spool.md)).
- `logscope live file|journal|run|ssh|source`: follow a file, the local journal, a long-running command, or a remote file or journal over the system OpenSSH client ([ADR-0053](docs/adr/0053-long-running-jobs.md), [ADR-0055](docs/adr/0055-ssh-live-source.md)).
- Common to every session: rotating segments, markers, snapshots, capture gaps and incremental indexing ([ADR-0050](docs/adr/0050-live-snapshots-and-incremental-indexing.md)).
- Opt-in MCP tools `adb_live` and `source_live`.

**Source code awareness (M11):** `logscope code` and `inspect view=source` find the statements that may have written a message, with a confidence level and the Git revision ([ADR-0043](docs/adr/0043-source-code-literal-search.md) to [ADR-0047](docs/adr/0047-rust-logging-statements.md)).

**Formats (M10):** journald, syslog, Chromium, FFmpeg (with progress), Docker json-file, Kubernetes CRI, Windows event exports, OpenTelemetry logs, compiler diagnostics (GCC, Clang, MSVC, javac, Gradle, Kotlin), Cargo JSON, CMake and Ninja, libtest, CTest and JUnit reports. Also mapping files for line formats without code ([ADR-0027](docs/adr/0027-journald-and-syslog-backends.md) to [ADR-0042](docs/adr/0042-m10-build-test-incidents.md)).

**Several sources (M9):** `logscope compare` (a good run against a failing one) and `logscope merge` (several sources on one timeline, with clock alignment) ([ADR-0025](docs/adr/0025-run-comparison.md), [ADR-0026](docs/adr/0026-merged-timeline-and-clock-alignment.md)).

**Large volumes (M8, M8.1):** mapped index files, builds spilled to disk, an index cache with quota and retention, a bounded wrapper output, `logscope stats` and `logscope hook explain` ([ADR-0022](docs/adr/0022-mapped-index-and-bounded-memory.md) to [ADR-0024](docs/adr/0024-output-economy-and-hook-ergonomics.md)).

**Analytics (M7):** `activity`, `anomalies` and `related`; broken sequences, metrics and critical transitions in timeline summaries ([ADR-0018](docs/adr/0018-activity-anomalies.md) to [ADR-0020](docs/adr/0020-sequences-metrics-transitions.md)).

**Claude Code integration (M3.5 to M6.2):**
- The MCP server with eight tools, and the `investigate` Skill ([ADR-0015](docs/adr/0015-mcp-surface-and-packaging.md)).
- `logscope run` command capture ([ADR-0014](docs/adr/0014-command-capture.md)).
- Opt-in hooks ([ADR-0016](docs/adr/0016-transparent-capture-hooks.md)).
- Windows support ([ADR-0017](docs/adr/0017-windows-support.md)).
- Linux and Windows release archives.

**Engine (M0 to M5):** lossless ingestion, logcat, JSON Lines and text backends, a columnar index, search, relevance ranking with profiles, compact timelines, output budgets and redaction ([ADR-0001](docs/adr/0001-separation-of-concerns.md) to [ADR-0013](docs/adr/0013-real-log-evaluation.md)).

### Fixed

- **Privacy audit (M13):** run conditions and live marker labels are now redacted. A `LOGSCOPE_HOME` outside the profile is made private on Windows, the Unix cache directory is created only after the state directory is private, and live sessions have a retention ([ADR-0054](docs/adr/0054-privacy-audit.md)).
- **Hardening (M13):**
  - a forged session journal can no longer make a snapshot copy files from outside its session;
  - a session that fails on its spool is recorded as failed;
  - a session given up on an error stops its program ([ADR-0056](docs/adr/0056-hardening-tests.md)).
