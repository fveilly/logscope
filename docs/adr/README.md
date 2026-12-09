# Architecture Decision Records

Every structural decision is recorded here. An ADR is never rewritten after acceptance: a new ADR replaces it (`Superseded by ADR-XXXX`). Small factual updates (an amendment section, a corrected reference) are allowed and dated.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-separation-of-concerns.md) | Source / format / profile / index / client separation and crate layout | Accepted |
| [0002](0002-snapshot-and-event-identity.md) | Snapshot and event identity | Accepted |
| [0003](0003-time-representation.md) | Time representation and date library | Accepted |
| [0004](0004-limits-and-output-budgets.md) | Resource limits and output budgets | Accepted |
| [0005](0005-privacy-and-redaction.md) | Privacy, redaction and local data | Accepted |
| [0006](0006-sqlite-registry.md) | SQLite inter-process registry | Accepted |
| [0007](0007-linux-first-platforms.md) | Platforms: Linux first, Windows in M6.2 | Accepted |
| [0008](0008-toolchain-msrv-dependencies.md) | Toolchain, MSRV and dependency policy | Accepted (amended in M1) |
| [0009](0009-columnar-index-design.md) | Columnar index design (M3) | Accepted |
| [0010](0010-m35-decision.md) | M3.5 decision: continue with M4 and M5, refocused | Accepted (live runs pending) |
| [0011](0011-relevance-ranking-profiles.md) | Relevance ordering, component ranking, compact rows and profiles (M4) | Accepted |
| [0012](0012-compression-timelines-budgets.md) | Conservative compression, timelines, configuration and redaction (M5) | Accepted |
| [0013](0013-real-log-evaluation.md) | Evaluation on real logs (loghub) and the fixes it led to | Accepted |
| [0014](0014-command-capture.md) | Explicit command capture (`logscope run`, M5.1) | Accepted |
| [0015](0015-mcp-surface-and-packaging.md) | Complete MCP surface, capabilities and Linux packaging (M6) | Accepted (live runs pending) |
| [0016](0016-transparent-capture-hooks.md) | Transparent capture through Claude Code hooks (M6.1) | Accepted (validated live on Windows and Linux, ADR-0062) |
| [0017](0017-windows-support.md) | Windows support (M6.2) | Accepted |
| [0018](0018-activity-anomalies.md) | Activity histograms and explainable anomalies (M7, first part) | Accepted |
| [0019](0019-correlation-identifiers.md) | Correlation identifiers, bounded expansion and the correlation feature (M7) | Accepted |
| [0020](0020-sequences-metrics-transitions.md) | Broken sequences, richer metrics and critical transitions (M7) | Accepted |
| [0021](0021-remaining-summaries.md) | Summaries of what a search page leaves out | Accepted |
| [0022](0022-mapped-index-and-bounded-memory.md) | Mapped index files, spilled builds and bounded analysis memory (M8) | Accepted |
| [0023](0023-index-cache-quota-and-recovery.md) | Index cache quota, retention, purge and recovery (M8) | Accepted |
| [0024](0024-output-economy-and-hook-ergonomics.md) | Output economy and hook ergonomics (M8.1) | Accepted |
| [0025](0025-run-comparison.md) | Comparison of two runs (M9) | Accepted |
| [0026](0026-merged-timeline-and-clock-alignment.md) | Merged timeline and clock alignment (M9) | Accepted |
| [0027](0027-journald-and-syslog-backends.md) | journald and syslog backends (M10a) | Accepted |
| [0028](0028-chromium-and-ffmpeg-backends.md) | Chromium and FFmpeg backends (M10b) | Accepted |
| [0029](0029-container-log-backends.md) | Docker and Kubernetes CRI container logs (M10c, part 1) | Accepted |
| [0030](0030-windows-event-log-backends.md) | Windows event log exports (M10c, part 2) | Accepted |
| [0031](0031-opentelemetry-logs-backend.md) | OpenTelemetry logs (OTLP JSON) backend (M10d) | Accepted |
| [0032](0032-compiler-diagnostics-backend.md) | Compiler diagnostics backend (M10e, part 1) | Accepted |
| [0033](0033-test-report-backends.md) | Test report backends (M10e, part 2) | Accepted |
| [0034](0034-cargo-json-cmake-ninja-javac.md) | Cargo JSON messages, CMake, Ninja and javac (M10e, part 3) | Accepted |
| [0035](0035-gradle-kotlin-diagnostics.md) | Gradle and Kotlin diagnostics (M10e, part 4) | Accepted |
| [0036](0036-ffmpeg-progress-and-command-profiles.md) | FFmpeg `-progress` output and command profiles (M10f, part 1) | Accepted |
| [0037](0037-declarative-formats-trust-and-conformance.md) | Declarative line formats, trust of project mapping files, and conformance tests (M10) | Accepted |
| [0038](0038-fallback-tests-and-document-coverage.md) | Fallback tests for every backend, and document coverage in probes (M10) | Accepted |
| [0039](0039-m10-server-container-incidents.md) | Corpus incidents in syslog, journald, Docker and CRI formats (M10) | Accepted |
| [0040](0040-m10-media-incidents.md) | Corpus incidents in Chromium and FFmpeg formats, and the last FFmpeg report (M10) | Accepted |
| [0041](0041-m10-event-export-incidents.md) | Corpus incidents in Windows event and OpenTelemetry exports (M10) | Accepted |
| [0042](0042-m10-build-test-incidents.md) | Corpus incidents in build and test formats, and padded CTest numbers (M10) | Accepted |
| [0043](0043-source-code-literal-search.md) | Bounded literal search in source roots, with Git versions read from the Git directory (M11) | Accepted |
| [0044](0044-log-statement-mapping.md) | From a log message to its logging statement: templates, tags and wrappers (M11) | Accepted |
| [0045](0045-source-match-confidence.md) | Confidence levels of source candidates, and ambiguous lookups (M11) | Accepted |
| [0046](0046-source-view.md) | Source view in the CLI and MCP, the binary's revision, and no AST index yet (M11) | Accepted |
| [0047](0047-rust-logging-statements.md) | Rust logging statements (M11) | Accepted |
| [0048](0048-read-only-adb-source.md) | Read-only ADB source with explicit selection and capability detection (M12) | Accepted |
| [0049](0049-live-adb-spool.md) | Live ADB sessions: segmented spool, rotation, markers, backpressure and reconnection (M12) | Accepted (amended for the sixth M12 item) |
| [0050](0050-live-snapshots-and-incremental-indexing.md) | Live snapshots, capture gaps in analysis, and incremental indexing (M12) | Accepted |
| [0051](0051-opt-in-live-adb-mcp-tool.md) | Opt-in `adb_live` MCP tool with fixed commands (M12) | Accepted |
| [0052](0052-followed-file-and-journal-sources.md) | Followed files and the local journal as live sources (M12) | Accepted |
| [0053](0053-long-running-jobs.md) | Long-running commands as live jobs (M12) | Accepted |
| [0054](0054-privacy-audit.md) | Privacy audit before 1.0 (M13) | Accepted |
| [0055](0055-ssh-live-source.md) | Remote live sources through the system OpenSSH client (M12.1) | Accepted |
| [0056](0056-hardening-tests.md) | Hardening tests: fuzzing, concurrency, cancellation, snapshots and disk failures (M13) | Accepted |
| [0057](0057-release-files-and-update-policy.md) | Release files: SBOM, license notices, checksums, and the update policy (M13) | Accepted |
| [0058](0058-marketplace-and-purge.md) | Marketplace distribution, uninstall and `logscope purge` (M13) | Accepted |
| [0059](0059-user-docs-and-versioned-api.md) | User docs, extension guide, versioned API, examples and changelog (M13) | Accepted |
| [0060](0060-holdout-corpus-and-quality-baseline.md) | Holdout corpus, reproducible quality benchmark and regression baseline (M13) | Accepted |
| [0061](0061-compatibility-matrix-and-capture-guarantees.md) | Compatibility matrix and capture guarantees tested without the host (M13) | Accepted |
| [0062](0062-first-live-validation.md) | First live validation on Claude Code 2.1.335 (Windows) (M13) | Accepted |
| [0063](0063-frozen-corpus-and-miss-classification.md) | Frozen regression corpus and classification of every miss (M13.1) | Accepted |
| [0064](0064-timeline-first-page-near-the-anchor.md) | The first timeline page starts near the anchor (M13.1) | Accepted |
| [0065](0065-logchunks-fresh-real-log-set.md) | LogChunks as a fresh real-log evaluation set (M13.1) | Accepted |
| [0066](0066-templates-on-the-decoded-message.md) | Message templates are computed on the decoded message (M13.1) | Accepted |
| [0067](0067-search-on-decoded-fields.md) | Search matches the decoded message and attribute values of structured records (M13.1) | Accepted |
| [0068](0068-scorer-multi-line-rows-and-coverage-references.md) | The quality scorer credits multi-line rows and time coverage references (M13.1) | Accepted |
| [0069](0069-ranking-representatives-near-anchors-and-one-off-events.md) | Ranked components show events near the anchors and their one-off events (M13.1) | Accepted |
| [0070](0070-payload-enrichment.md) | Payload enrichment of container and Chromium-in-logcat messages (M13.1) | Accepted |
| [0071](0071-record-order-timelines.md) | Source-local record-order timelines (M13.1) | Accepted |
| [0072](0072-leading-level-words-in-generic-text.md) | Severity from a leading level word in generic text (M13.1) | Accepted |
| [0073](0073-ranking-term-prefilter-and-bucket-runs.md) | Term prefilter and bucket runs in global ranking (M13.1) | Accepted |
| [0074](0074-static-c-runtime-and-release-smoke-test.md) | Static C runtime on Windows and a release smoke test (M13.2) | Accepted |
| [0075](0075-redaction-coverage-and-alpha-privacy-scope.md) | Redaction coverage and alpha privacy scope (M13.2) | Accepted |
| [0076](0076-first-divergence-and-range-margin.md) | First divergence, landmark alignment and a range margin in comparisons (M13.1) | Accepted |
| [0077](0077-comparison-with-ripgrep-and-grep.md) | Comparison with ripgrep and grep on the same files (M13.3) | Accepted |
| [0078](0078-investigation-delivery-metrics-in-the-ledger.md) | Investigation delivery metrics in the budget ledger (M13.3) | Accepted |
| [0079](0079-fewer-calls-per-investigation.md) | Fewer calls per investigation: batched searches, search on open, empty-result counts (M13.3) | Accepted |
| [0080](0080-slim-tool-schemas.md) | Slim tool schemas and a core tool set (M13.3) | Accepted |
| [0081](0081-pair-comparison-on-open.md) | Source labels in request order, comparison on open, compact batches (M13.3) | Accepted |
| [0082](0082-grep-hard-incidents.md) | Incidents that defeat obvious searches (M13.3) | Accepted |
| [0083](0083-compare-scale-agreement.md) | Comparison scale needs agreement; JSON values come from the message | Accepted |
| [0084](0084-real-log-agentic-benchmark.md) | Agentic benchmark on real failing build logs (M13.3) | Accepted |

## Template

```markdown
# ADR-NNNN — Title

- Status: Proposed | Accepted | Superseded by ADR-XXXX
- Date: YYYY-MM-DD
- Spec: relevant sections of docs/LogScope-Technical-Design-v0.4.md

## Context
## Decision
## Consequences
## Rejected alternatives
```
