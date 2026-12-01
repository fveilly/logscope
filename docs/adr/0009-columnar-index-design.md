# ADR-0009 — Columnar index design (M3)

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 4.1, 6.2, 6.3, 7.1, 15.3

## Context

M3 needs an index that answers structured filters and term searches over 1 GiB of logs within the section 15.3 targets (selective query p95 <= 500 ms, global search <= 10 s, about 40–50 bytes per event, extra RSS <= 350 MiB per GiB), that is shared by the CLI, `logscope run` and the MCP server, and that never becomes the only copy of evidence.

## Decision

- **Columns, one row per event**, in increasing `(byte_start, segment)` order: offset (u64), length (u32), segment (u16), first line (u32), message offset inside the raw record (u16), time key (i64), time domain (u16), severity (u8), quality (u8), component (u32), pid (u32), tid (u32), attribute set (u32). About **48 bytes per event**.
- **Messages are not stored.** Search re-reads the raw bytes from the snapshot with a forward 4 MiB block reader; display re-parses the event's own bytes with the backend and configuration that built the index, which recovers decoded messages (JSON escapes, logcat groups) without any format-specific code in the engine.
- **Interning**: components, attribute keys and attribute values share one string table; whole attribute sets and time domains are interned too, so a logcat event pays 4 bytes for its `android.buffer`. Attribute values carry a one-character type tag, so integers, floats, booleans and null keep their type (spec section 4.1). Values longer than 128 bytes are not indexed (still in the raw bytes).
- **No postings and no separate time index.** Filters are column scans: on 10 M events a 4-byte column scans in tens of milliseconds, less than the cost of building and storing postings. Time windows compare `(domain, key)` with rollover-aware ordering.
- **Persistence**: one file per snapshot and cache key (snapshot digest, format request, parser configuration, framing limit, index schema, LogScope version), written to a temporary file and renamed atomically, with a BLAKE3 trailer. A file that fails any check (magic, key, digest, structure) is removed and rebuilt, never partially used. The snapshot digest is always recomputed before reuse (BLAKE3 costs about 0.3 s per GiB).
- **Search** examines every candidate so that `matched` is exact; results are in file order; a cursor (`c1.<query hash>.<row>`) is bound to the snapshot and to the result-defining part of the query, so changing the query yields `STALE_CURSOR` while changing the page size does not.

## Consequences

Measured on Windows (non-reference), release build, see docs/benchmarks/2026-11-30-m3-windows-index.md:

| Size | Events | Cold build | Cached load | Bytes/event | Peak working set | Global term search |
|---|---:|---:|---:|---:|---:|---:|
| 100 MiB | 0.98 M | 0.51 s | 24 ms | 48.0 | 52 MiB | 0.12 s end to end |
| 1 GiB | 10.0 M | 5.1 s | 0.27 s | 48.0 | 465 MiB | 1.0 s end to end |

- Build, query and global search targets are met with a wide margin.
- **The memory target is not met at 1 GiB for short-line logs**: this corpus has about 107 bytes per line, hence 10 M events per GiB instead of the 7–9 M assumed by the spec, and 465 MiB of peak working set instead of 350 MiB. Levers for M8, in order of expected gain: memory-map the persisted index instead of loading it (the columns are already little-endian arrays); derive `line_start` lazily or store it as deltas; delta-encode `byte_start`/`time_key` per block; narrow pid/tid through interning. Until then, the limit is documented rather than hidden. *M8: the first lever is taken, with spilled builds ([ADR-0022](0022-mapped-index-and-bounded-memory.md)); the file layout is now version 2.*
- JSON Lines search on the `message` target matches the whole JSON object (its message is not a slice of the raw bytes); `raw` and `message` therefore behave the same for JSON Lines. Display shows the decoded message.

## Rejected alternatives

- Storing messages in an arena: about 0.7 GiB of RAM per GiB of logs.
- Per-component and per-severity postings: about 4–8 extra bytes per event for queries that column scans already answer in milliseconds.
- Tantivy or another text index in M3: postponed to the M8 decision, as the spec requires a benchmark first; plain scans already meet the global search target.
