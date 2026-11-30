# ADR-0006 — SQLite inter-process registry

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 9.3, 11.6

## Context

The stdio MCP server, `logscope run`, the hooks and the CLI are independent processes: they share investigations, captures, associations and a budget debited atomically. A stdio MCP server does not receive Claude Code's `session_id` (checked in the hooks reference on 2026-11-30).

## Decision

- SQLite registry (`rusqlite`, `bundled` feature) in the private state directory, WAL mode, `busy_timeout`, short transactions, versioned schema with migrations.
- Content: investigations, captures and manifests, known snapshots and indexes, associations (host session ↔ capture, for audit), budget ledger, `seen` history.
- Captured bytes and indexes stay in files; the database only holds metadata.
- Unpredictable identifiers (at least 64 bits of randomness), prefixed (`inv_`, `cap_`).
- Attaching a capture to an investigation: explicit, by `capture_id`; same project and same user required.

## Consequences

- Introduced in M1 (not M5.1): the investigation is a persistent object, the MCP session a mere handle.
- `libsqlite3-sys` compiles SQLite in C: the Linux cross-check from Windows excludes `logscope-registry` (observed in M1, ADR-0008 amended); Linux CI builds and tests it natively.
- Multi-process concurrency tests are mandatory: done in M1 on Windows; on Linux through CI; on Windows again as a supported platform in M6.2.

## Rejected alternatives

- Atomic JSON manifests and file locks: locking semantics differ per OS, atomic budget reservation is hard.
- A local daemon: an extra process to supervise, and a network or IPC surface to secure.
