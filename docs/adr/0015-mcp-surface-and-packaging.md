# ADR-0015: Complete MCP surface, capabilities and Linux packaging (M6)

- Status: Accepted (live Claude Code runs pending)
- Date: 2026-11-30
- Spec: sections 10.1, 10.2, 15.4, 16 (M6); ADR-0010, ADR-0011, ADR-0012, ADR-0014

## Context

M6 extends the M3.5 server to the eight tools of section 10.1 and makes the plugin installable on Linux. Two tools were missing, `inspect` and `close_investigation`; two `inspect` views (`anomalies`, `activity`) depend on the M7 analytics. The tool list is paid for in every Claude Code session, so the surface must stay small.

## Decision

### Tools

- `inspect` takes a `view`:
  - `overview`: the per-source summary of `open_investigation`, on demand.
  - `components`: every component of a source as compact rows `[component, events, warn, error, fatal]`, sorted by events or by errors (`sort: errors`), paginated with a cursor bound to the snapshot and the sort.
  - `patterns`: message templates (the masking of ADR-0012) per severity, `frequent` or `rare` first, optionally filtered by components, `severity_min` and terms. Rows are timeline rows: the first event, the count and the last event (no varying values: `timeline` gives them for a window). Counting streams over the whole index; beyond 200,000 distinct patterns, further events are only counted (`untracked_events`, with a warning). The cursor is bound to the query hash: another query or snapshot gives `STALE_CURSOR`.
  - `session`: goal, status, creation time, calls, budget, sources (and how many are unavailable), attached captures, and the number of events already sent.
  - `anomalies` and `activity` are accepted by the schema but refused with `INVALID_QUERY`, naming the available views.
- `close_investigation` marks the investigation `closed` in the registry and drops its in-memory indexes. Its evidence, budget and `seen` history stay; `open_investigation` with the id resumes it and sets it back to `open`. Another project's investigation is refused with `PERMISSION_DENIED`.
- `open_investigation` returns `capabilities`: the tools, the available `inspect` views, and the unavailable ones with the milestone that brings them. A client never has to probe.
- Extra allowed roots come from the user configuration (`[access] allowed_roots`, absolute paths only) as section 10.1 requires, in addition to `LOGSCOPE_ALLOWED_ROOTS`. The project cannot widen its own access.
- All responses keep the M5 envelope (schema version 2), the budget ledger and redaction. The server instructions and the tool list stay under 18,000 bytes (smoke test).

### Packaging

- A release workflow (`.github/workflows/release.yml`), triggered by a `v*` tag, builds `x86_64-unknown-linux-gnu` natively and `aarch64-unknown-linux-gnu` with the Debian cross linker, on Ubuntu 24.04. The tag must equal the workspace version.
- Each archive `logscope-<version>-<target>.tar.gz` holds the binary, the `plugin/` directory and the README, with a SHA-256 file. The x86_64 binary is smoke-tested (`--version`); the release is created as a draft for review before publication.
- Installation is a copy of the binary into a directory on `PATH` (`~/.local/bin`), then `claude --plugin-dir <archive>/plugin`; documented in `plugin/README.md`. No installer script, no marketplace yet (section 18).

## Consequences

- The plugin exposes the complete section 10.1 surface; M7 only adds views, without breaking clients.
- The archives need glibc 2.39 or later (Ubuntu 24.04 build). A static (musl) build is possible later if older distributions matter.
- The aarch64 binary is not executed in CI (cross build only).
- Acceptance of M6 still needs live Claude Code runs (three Android incidents, one non-Android incident, an active capture loop), which require a Claude Code installation: they are not claimed here.

## Rejected alternatives

- Omitting the M7 views from the schema: clients would learn of them only by a schema change; reporting them as unavailable is explicit.
- A separate `capabilities` tool: one more tool in every session's listing for data that fits in `open_investigation`.
- Deleting an investigation on close: the evidence and the `seen` history must survive for the report and a later resume.
- Building aarch64 on an ARM runner: availability depends on the repository plan; the cross linker works on the standard runner.
