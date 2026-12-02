# ADR-0050: Live snapshots, capture gaps in analysis, and incremental indexing (M12)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 4.2, 6.1, 13.4, 16 (M12); ADR-0002, ADR-0022, ADR-0049

## Context

The third M12 item asks for "handling of capture gaps, stable live snapshot and incremental indexing". The spec gives the model:

- section 4.2: "a stream is captured into an append-only spool, then frozen by segments";
- section 13.4: "segment snapshots frozen during analysis; explicit capture cleanup".

A live session (ADR-0049) changes while it is read in three ways:

- the open segment grows;
- the quota deletes the oldest segments;
- gaps appear.

The engine indexes one immutable snapshot per source, identified by the BLAKE3 digest of its content (ADR-0002), and persists the index of each snapshot (ADR-0022).

## Decision

### A snapshot is a set of frozen segments

`logscope adb snapshot SESSION` freezes the session as it is, running or not, into `snapshots/snap-NNNN/` in the session directory:

- **Sealed segments** are hard-linked, or copied where links are refused. The quota then deletes only the session's link, and the frozen file keeps its content.
- **The open segment** is copied up to the length the journal records. That length always ends a line, because the collector writes whole lines (ADR-0049).
- **A segment deleted** between reading the journal and linking it is recorded as a `rotated` gap.
- **`snapshot.json`** keeps:
  - the session's state at that moment;
  - the stream position reached;
  - the frozen segments with their stream ranges and receive times;
  - the gaps and the markers.

Each frozen segment is an ordinary, immutable source. It is named `live_<id>/snap-NNNN/seg-NNNNNN.log` in every analysis command (`overview`, `search`, `evidence`, `timeline`, `compare`, ...). The name is checked strictly before it becomes a path, and is resolved under the state directory, never from a user path. A frozen segment is read as `logcat` unless `--format` says otherwise.

The session stays a set of sources, not one: the queries of one segment are those of a file. Segments share the device clock, so `merge` interleaves them with a zero offset (`--offset 2=0`).

### Incremental indexing

- **While the session runs:** the collector announces each segment once it is sealed. A thread of `logscope adb follow` indexes it into the index cache. The command waits for that thread before it exits.
- **At snapshot time:** a frozen sealed segment has the same content, so the same digest, as the session's segment. Its index is a cache hit. Only the open segment's copy is indexed then (at most one segment, 16 MiB by default).
- **Later queries** on a frozen segment use the same format, so they hit the same cached index.

Nothing is indexed twice and nothing is reindexed as the session grows. The cost of a snapshot is bounded by the segment size, not by the session's length.

### Gaps in the analysis

The snapshot summary lists, in stream order:

- **Gaps:**
  - kind (`rotated`, `backpressure`, `disconnected`), position and bytes lost;
  - times: for `rotated`, the receive window of the deleted segment, a change from ADR-0049 where it was the deletion time;
  - for a gap inside a segment, that segment and the byte where it happens.
- **Segments:**
  - their source name, snapshot id, stream range, whether the copy is partial, receive times and cache status;
  - events, severities, first and last event times.
- **Markers:**
  - inside a segment, as the event id of the first event at or after the marker, which `evidence` and `timeline --around` take as is;
  - in a rotated range, by stream position only.
- **Totals:** the bytes missing per kind, and the number of disconnections.

An agent can then tell a silence of the device from a hole in the capture before drawing a conclusion.

### Cleanup

`logscope adb purge SESSION` deletes a session that is not running: its segments, snapshots and journal. A running session is refused with `CONFLICT`. Index cache entries follow the cache's own quota and retention.

## Consequences

- A long reproduction can be analysed while it runs, on stable files, at the cost of one segment per snapshot.
- **Tests:**
  - unit tests:
    - a snapshot of a session whose segments are then all rotated away, with the frozen files unchanged and the tail cut where the journal was saved;
    - a second snapshot recording the deleted segments as gaps;
    - sealed segments announced for indexing;
  - with `fake-adb`, after a follow with rotation:
    - every frozen segment is a cache hit;
    - the rotated ranges come first, then the segments, whose events add up to the kept lines;
    - a frozen segment is searched through its live name, with the same cached index;
    - a malformed name is refused;
    - a stopped session is purged;
  - a snapshot of a running session:
    - the open segment is copied;
    - the marker becomes an event id that `evidence` resolves;
    - purge is refused while it runs;
  - after a reconnection, the disconnection is placed inside the first segment at the byte after the 20th line.
- **Not covered:**
  - a session as a single source for `search` or `rank`: an agent queries the segments, or merges them;
  - activity and anomalies do not yet discount the gaps' time windows: the agent reads the gaps from the snapshot;
  - hard links on file systems without them fall back to copies, which cost disk space until purge;
  - the journal is saved once a second, so a snapshot may miss the last second of a running session.

## Rejected alternatives

- **One concatenated file per snapshot:**
  - it copies the whole session each time;
  - it changes digests at every snapshot, so the session is reindexed from the start each time.
- **An index appended in place as the session grows:**
  - the persisted index is immutable and mapped (ADR-0022);
  - rotation would have to remove events from its start.

  Per-segment snapshots give the same incremental cost with the existing store.
- **Hashing a prefix of the open segment in place:** the file grows under the reader. The quick key (size, time) of a snapshot would no longer match, and evidence reads would fail with `SOURCE_CHANGED`.
- **Asking the collector to freeze:** the snapshot would depend on a running collector. Reading the journal works for running, stopped and interrupted sessions alike.
