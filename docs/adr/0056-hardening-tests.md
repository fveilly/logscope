# ADR-0056: Hardening tests before 1.0 (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 14, 15, 16 (M13); ADR-0011, ADR-0022, ADR-0023, ADR-0037, ADR-0049, ADR-0050, ADR-0054

## Context

The second M13 item asks for "in-depth fuzzing, load tests, concurrency, cancellation, snapshot integrity and disk failures". The existing tests covered each area in part:

- the parser contract on every fixture and a few edge inputs (ADR-0037);
- framing and identifiers with property tests;
- one corrupt index file and one cancellation;
- registry budgets debited by concurrent processes;
- sizes up to 1 GiB (M8).

This ADR records what was added, what it found, and what remains.

## Decision

### Method

- **Property tests, not a coverage-guided fuzzer.** `proptest` is already a dependency and runs on the stable toolchain in every test run. `cargo-fuzz` needs a nightly toolchain and new downloads, and its corpus would live outside the test suite. The properties below were also run once with 3000 to 5000 cases, without a finding; the suite keeps 64 to 300 cases per property.
- **Through the binaries where it matters:** concurrency, disk failures and live snapshots are tested on `logscope` and `logscope mcp` themselves, as a user or a client runs them.

### Findings and fixes

1. **A session journal could make a snapshot read outside its session.**
   - Where: `freeze` joined each segment name of `session.json` to the session directory, both to copy it and to name the copy.
   - What it allowed: a journal naming `../x` or an absolute path made `snapshot` copy that file into the snapshot, where the MCP server then opens it as a source, around its allowed roots. A copy onto an absolute destination was also possible. Only a process that can already write the private state directory can forge a journal, but an assistant with file tools is such a process.
   - Fix: `read_journal` refuses a journal whose segment names are not `seg-` and at least 6 digits, then `.log`. Status, snapshots and the MCP tools all read journals through it.
2. **A session that failed on its spool stayed `running`.**
   - Where: an error while writing a segment (a name taken by a directory, a full disk) ended the collector, but the journal kept the state of its last save. `status` showed a live session until it was considered interrupted.
   - Fix: such an error is recorded as `failed`, with the error as the end reason, before it is returned. A session that never started still leaves nothing behind.
3. **A connection given up on an error did not stop its program.**
   - Where: the follow loops return on a spool error without the stop sequence. The `adb` or job process kept running; inside the MCP server, which goes on, it ran until the server exited.
   - Fix: a connection that was not waited for is stopped when it is dropped, with the same sequence as a stop: the job's process tree, or stdin closed then a grace period for `ssh`, then a kill.

### Checked without finding

- **Parsers:** every backend on fixtures damaged and mixed at random (bytes overwritten, inserted, deleted, truncated, ranges spliced from fixtures of other formats). The contract of ADR-0037 holds: no error, ordered events inside the source, no overlap, every byte but terminators covered, the same events whatever the read chunk size, and probe scores in [0, 1].
- **Index files:** a stored index overwritten, cut or extended at random is refused and removed. With the digest recomputed over the damage, the structural checks alone either refuse the file or accept one that can be read in full: every column, string, time domain and attribute set, with no out-of-bounds access.
- **Live journals:** a journal overwritten or cut at random is read or refused, never a panic, and its snapshot stays inside the session directory.
- **Cancellation:** an index build cancelled after 0 to 160 ms returns `CANCELLED` and leaves no temporary or spill file. The next open builds, or reuses, a whole index equal to an uncancelled one.
- **Concurrency:**
  - eight threads building the index of one source in one cache get the same events and leave one index file. A file that could not replace one mapped by another thread (Windows) stays only under its temporary name, for the sweep;
  - six processes running `overview` on one state directory give the same answer, and the next run is a cache hit;
  - 24 MCP calls sent before any answer is read are each answered once, with the same rows for the same request. A row already sent comes back as a reference to the earlier call (ADR-0011).
- **Snapshot integrity:** snapshots taken every 30 ms while a followed file is written fast enough to rotate 4 KiB segments are exact copies of the stream at the positions they name. Rotated ranges are listed as gaps of the right size, and no snapshot file changes afterwards.
- **Disk failures:**
  - a file where the state directory should be: `overview`, `live file` and `captures list` end with `IO_ERROR`, without a panic;
  - a file where the index cache should be: the index is built in memory and the answer is the same;
  - a segment that cannot be created: the session ends `failed` with the reason (finding 2), its first segment stays readable and can be frozen, and over MCP its `ssh` is stopped while the server goes on.

### Not covered

- **Coverage-guided fuzzing** with `cargo-fuzz` or AFL, which would need a nightly toolchain and new downloads.
- **A full disk** (`ENOSPC`) is not simulated: no portable way exists without privileges. Write errors are exercised through a name taken by a directory, which follows the same error paths.
- **Permission errors** are only tested on Windows locally; the Unix permission tests run in Linux CI.
- **Load beyond M8:** sizes are covered by the M8 measurements (1 GiB, 10 GiB documented). The load added here is concurrency, not volume.

## Consequences

- **Tests:**
  - `logscope-core`:
    - `m10_conformance.rs`: every backend on mutated fixtures;
    - `store/persist.rs`: damaged index files, with and without a recomputed digest;
    - `m13_hardening.rs`: cancellation, concurrent builds and an unwritable cache.
  - `logscope-process` (`live.rs`): forged segment names, damaged journals, and a connection given up without a stop.
  - `logscope-cli`:
    - `hardening.rs`: concurrent MCP calls and processes, snapshots during rotation, an unusable state directory, and a segment that cannot be created;
    - `ssh_source.rs`: a session started by the MCP server that fails on its spool.
- `proptest` becomes a dev-dependency of `logscope-process`. It is already in the lock file.

## Rejected alternatives

- **`cargo-fuzz` in the repository:** a nightly toolchain and a separate corpus for the same properties. Coverage guidance can be added later, outside the test suite, with these properties as its targets.
- **Validating segment names only in `freeze`:** status and the MCP tools also read journals. A single check in `read_journal` covers every reader.
- **Killing the program at once when a connection is given up:** `ssh` would leave the remote command running until its next write. The stop sequence closes stdin first.
