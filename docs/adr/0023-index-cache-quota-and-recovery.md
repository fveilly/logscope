# ADR-0023: Index cache quota, retention, purge and recovery (M8)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 6.3, 11.6, 16 (M8); ADR-0009, ADR-0014, ADR-0022

## Context

Index files are about 45 % of the size of the logs they index (4.5 GiB for 10 GiB of short-line logcat) and live in one cache directory shared by every project, the CLI, `logscope run` and the MCP server. Until now nothing removed them: neither the purge of captures, nor a quota. Section 6.3 asks for quotas, purge and retention managed together with the spool, and M8 for recovery after interruptions, modified files, corrupted indexes and disk errors.

## Decision

### Quota and retention

- New `[index]` section of `config.toml`: `max_cache_bytes` (default 8 GiB, at least 64 MiB) and `retention_days` (default 30, 0 for never).
- The modification time of an index file is its last use: a cache hit refreshes it (best effort).
- After each store, index files unused for longer than the retention are removed, then the least recently used until the cache fits under the quota. The file just written is never removed, even when it alone exceeds the quota: removing it would rebuild it at every call.
- A file that cannot be removed (mapped by another process on Windows) is kept and retried at the next store. On Linux the removal unlinks it and the other process keeps its mapping.
- Index files are derived data: eviction only costs a rebuild. Captures, their spool and the registry are never touched by the index cache.

### Purge command

`logscope cache status` reports the number of index files, their size, the quota and the retention; `logscope cache purge --older-than <age>` removes the files unused for that long (`0d` for all). The JSON form (`--json`) gives the same figures. Over MCP nothing is exposed: the cache is a property of the machine, not of an investigation.

### Recovery

Tested behaviours:

- **Interrupted build**: a builder dropped before it finishes (cancellation, parse or disk error) removes its spill files. A process killed during a build leaves temporary files: they are removed by the next build once older than 24 hours (ADR-0022).
- **Unwritable cache** (directory impossible to create): the index is built in memory, the request succeeds, and the overview reports `stored: false` with the error.
- **Modified source**: another digest, so another cache key; the old index is never used, and references to the old snapshot are refused (`SOURCE_CHANGED`).
- **Corrupt, truncated or foreign index file**: rejected, removed and rebuilt (M3, extended by ADR-0022 to every column id).
- **Old layout**: removed by the sweep before a build.

Not tested by injection: a disk that fills up or fails while spilling or during the final write. Either error fails the request with an I/O error (the spilled columns cannot be read back into memory), and the temporary files are removed; the previous index, if any, is left intact by the atomic rename. A retry after freeing space rebuilds.

## Consequences

- With the defaults, the cache holds the indexes of about 18 GiB of short-line logs used within the last 30 days.
- The quota is enforced when an index is stored, not continuously: other processes' files are only removed when a new index is written, and the cache can exceed its quota while a large file is the only one.
- Benchmarks on other distributions (JSON Lines, long text lines) are in the [M8 report](../benchmarks/2026-12-01-m8-windows-index.md).

## Rejected alternatives

- **Removing an index when its capture is purged**: the registry does not record which index files a capture produced (one per parser configuration); LRU and retention remove them anyway.
- **A last-use record in the registry**: the CLI's stateless commands do not open the registry for analysis; the file's own modification time needs no extra state.
- **Rejecting files larger than the quota**: a 10 GiB log would be re-indexed at every call; keeping the file just written is cheaper and the overrun is visible in `logscope cache status`.
