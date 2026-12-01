# ADR-0022: Mapped index files, spilled builds and bounded analysis memory (M8)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 6.3, 15.3, 16 (M8); ADR-0008, ADR-0009, ADR-0018, ADR-0020

## Context

The M3 index holds 13 columns, 48 bytes per event, entirely in memory: about 460 MiB per GiB of short-line logs, over the 350 MiB target, and 4.6 GiB for 10 GiB. A warm command loaded the whole file into memory before answering. `anomalies` also kept 32 bytes per event (a bucket per row and a template stream per component): 8.6 GiB private at 10 GiB. Section 6.3 asks that memory never grow silently past a limit, and M8 that 10 GiB be handled under documented limits or cleanly refused.

## Decision

### Mapped index files

- **Layout v2** (`INDEX_SCHEMA_VERSION` 2): magic, cache key, metadata, interned strings and attribute sets first, then the row count and the 13 columns as little-endian arrays, each starting at a multiple of 8 bytes, then the BLAKE3 digest. Strings and sets come first so that a single streaming pass can check the ids of the columns.
- **Loading** streams the file once through a buffered reader: digest, structure, event order, and every component, time domain and attribute-set id in range. It then maps **the same open handle** read-only, so the bytes mapped are the bytes checked even if the path is replaced meanwhile. Columns are views (`Col::Mapped`) into the map; strings, attribute sets and domains stay in memory (bounded by distinct values).
- A column reads as a slice whether it is owned or mapped (`Col<T>: Deref<Target = [T]>`): the engine is unchanged.
- **Unsafe code** is confined to `store/mmap.rs` (map, unmap, typed views with bounds and alignment checked once), using `libc` and `windows-sys`, already locked. No mapping crate is added. Big-endian targets do not compile.
- Index files are never modified in place: a rebuild writes a new file and renames it. On Windows a mapped file cannot be replaced; when the rename fails, the new index is used under its temporary name and swept later. The cache directory is private: modifying an index file while it is mapped is out of scope, like modifying the process's memory.

### Spilled builds

- With a cache, the builder writes its columns to 13 temporary files every 1 M events (`SPILL_ROWS`, about 48 MiB), then assembles the index file (copy, digest, fsync, rename) and maps it. Build memory no longer depends on the source size.
- Without a cache (`--no-cache`) or when the cache directory cannot be written, the index is built in memory as before; the store error is reported in the overview.
- **Recovery**: temporary files older than 24 hours (interrupted builds) and index files of an older layout are removed when a build starts. A corrupt, truncated or mismatching file is removed and rebuilt, never partially used (unchanged).

### Bounded analysis memory

- `anomalies` recomputes each row's bucket instead of storing it, and keeps for broken sequences 8 bytes per event (32-bit row, template key folded to 32 bits) for at most `MAX_SEQUENCE_EVENTS` = 32 M events. Beyond, later events are not examined for broken sequences and a warning says so; bursts, rate changes, silences and new patterns still cover every event.
- Other passes were already bounded: relevance ranks at most `MAX_RANKED` matches, timelines and correlation work on windows limited by `max_rows`, templates and components are capped.

### Text index

No text index (Tantivy or another) in M8. A global term search takes 1.2 s end to end at 1 GiB, within the 10 s target; at 10 GiB it takes 11.7 s, about 40 % of which is opening (source fingerprint and index verification). A text index would add disk and build time to every capture for a gain only on searches beyond several GiB; it is reconsidered if real workloads need repeated global searches on such volumes.

## Consequences

Measured on Windows (non-reference), [report](../benchmarks/2026-12-01-m8-windows-index.md):

| | 1 GiB before | 1 GiB after | 10 GiB before | 10 GiB after |
|---|---:|---:|---:|---:|
| Build, private memory | 804 MiB | 65 MiB | 6,415 MiB | 65 MiB |
| Build time | 6.6 s | 6.7 s | 65.9 s | 72.5 s |
| Warm `overview`, private memory | 462 MiB | 3 MiB | 4,598 MiB | 11 MiB |
| Warm global search time | 1.28 s | 1.21 s | 11.7 s | 11.7 s |
| `anomalies`, private memory | 859 MiB | 134 MiB | 8,650 MiB | 470 MiB |

- The working set of a command now counts the mapped pages it touched (55 to 227 MiB at 1 GiB for queries): they are shared between processes, such as the CLI and the MCP server on the same file, and reclaimable by the OS.
- Build time grows by about 10 % at 10 GiB for the copy of the spilled columns.
- Warm opening still re-hashes the source and verifies the whole index file (4.7 s per call at 10 GiB). Making it cheaper without trusting metadata is left for later.
- The 48 bytes per event are unchanged; narrower encodings (block-relative offsets, interned pid/tid) remain possible but are no longer needed for the memory target.

## Rejected alternatives

- **`memmap2`**: a new dependency to download, for about 100 lines of mapping code over crates already locked.
- **Narrower columns without mapping**: about 36 bytes per event, still proportional to the source; 10 GiB would have needed a refusal.
- **Mapping without verification**: a corrupt file would answer wrong results; the spec requires an unreadable or mismatching index to be rebuilt, never partially used.
- **Chunked columns without a final copy**: every column access in the engine would need a chunk lookup; the copy costs 10 % of a build that happens once per snapshot.
