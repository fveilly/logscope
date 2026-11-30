# ADR-0002 — Snapshot and event identity

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 4.1, 4.2, 6.3, 10.2, 10.3

## Context

The evidence cited by the assistant must stay resolvable across stateless CLI invocations, across processes (wrapper, MCP), after a restart and after the parser evolves. A "snapshot + ordinal" identifier changes as soon as multi-line grouping changes; a source-qualified identifier (`s1:e420`) means nothing outside a session.

## Decision

- **Snapshot**: BLAKE3 digest of the decoded content; public identifier = the first 12 hex characters, lengthened on collision in the registry.
- **Event**: `<snapshot>:<byte offset of the start>[.<segment>]`, for example `9f2c41ab07d3:1048576`. The segment only appears for an over-long event that was split.
- The ordinal stays an internal detail of the index.
- A reference whose offset no longer matches the start of an event yields `EVENT_NOT_FOUND`; a snapshot prefix that does not match the file yields `SOURCE_CHANGED`. Never an approximate resolution.
- For an external file, a quick key (size, mtime, inode/file id) avoids recomputing the digest; it is never a proof of identity.

## Consequences

- Identifiers are stable across parser versions and configurations, and human-readable (the offset allows a `dd`/`tail -c`).
- Computing the digest costs a full read (BLAKE3: about a second for 1 GiB); it is cached through the quick key.
- The M1 tests check that ids are equal across two runs and two parser configurations; M2 checks they are equal across backends.

## Rejected alternatives

- Event ordinal: unstable across parser versions.
- Line number: ambiguous with CRLF, empty lines and multi-line messages, and costly to resolve without an index.
- Random UUID: not reproducible, rules out stateless verification.
