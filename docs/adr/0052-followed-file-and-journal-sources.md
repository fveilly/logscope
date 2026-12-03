# ADR-0052: Followed files and the local journal as live sources (M12)

- Status: Accepted
- Date: 2026-12-03
- Spec: sections 3, 4.2, 13.4, 16 (M12); ADR-0027, ADR-0049, ADR-0050

## Context

The fifth M12 item asks for a "followed-file source, then local journalctl; remote collection postponed until authentication is specified". The spec lists "followed file" and "journalctl" among the sources and collectors (section 3). For the journal, it says "JSON export, then local collection" and "No binary journal parsing initially".

Live ADB sessions (ADR-0049, ADR-0050) already provide what a growing source needs: segments, quota, markers, stop requests, snapshots and incremental indexing. Only the reading part was specific to `logcat`.

## Decision

### One collector, three sources

The live collector follows one of three sources, chosen when the session starts. Everything else is shared, whatever the source:

- segments, quota and `rotated` gaps;
- markers and stop requests;
- the journal, `freeze` and incremental indexing.

The session's journal records:

- the kind of source (`adb`, `file`, `journal`);
- the followed file's name only, never its directory;
- the format its segments are read as: `logcat` for ADB, `journald` for the journal, and for a file the `--format` given or none (detected).

A frozen segment and its incremental indexing use that format, so a later query hits the same cached index. Journals and snapshots recorded before these fields are read as ADB sessions.

### A followed file

`logscope live file PATH` opens a regular file at its end and reads what is appended from then on: the file itself is already a source for whatever it held before. At the end of the file, at most every 100 ms, the collector checks what happened to it:

- **Truncated in place:** the file is shorter than the position read, or its own first bytes changed (truncated, then written again past that position). The collector records a `truncated` gap and reads the file again from its start. The lines written between the last read and the truncation may be lost, and their size is unknown, so the gap has 0 known bytes.
- **Replaced, for example rotated by rename:** the path names another file, either another inode on Unix or another start (its first 256 bytes) on every platform.
  - The old file is read to its end, so the lines its writer added after the rename are kept.
  - Then the new file is read from its start. No gap is recorded: nothing was lost.
  - A last line of the old file without its end gets one, so it is not glued to the new file's first line.
  - `connections` counts the files read.
- **Missing path:** not a replacement yet. The writer may still be appending to the renamed file, so the collector keeps reading it.

Nothing is run. The file is only read, through a handle that lets other programs rename, truncate or delete it (the standard library's sharing mode on Windows).

### The local journal

`logscope live journal` runs `journalctl --follow --output=json --since=now --quiet`, with fixed arguments. These are documented in journalctl(1) (https://www.freedesktop.org/software/systemd/man/latest/journalctl.html):

- **`--follow`:** prints new entries as they are appended.
- **`--output=json`:** one JSON object per line, the format of the `journald` backend (ADR-0027).
- **`--since=now`:** only entries from the current time.
- **`--quiet`:** suppresses informational messages.

The program is `journalctl` from PATH, or `--journalctl PATH`. Only the local journal is read: the arguments name no other machine, directory or file. Its stderr is kept like `logcat`'s. If `journalctl` ends on its own, the session fails with its exit code. There is no reconnection: unlike a device, the local journal does not come and go.

### Commands

`logscope live` groups the new sources and the commands on any session: `mark`, `stop`, `status`, `snapshot`, `purge`.

- The same subcommands remain under `logscope adb`.
- The session's first stderr line now names the source and `logscope live stop`.

Remote collection stays out of scope until authentication is specified (spec section 16).

## Consequences

- A service's own log file or the system journal can be followed during a reproduction, marked, frozen and queried like a device.
- **Tests:**
  - unit tests:
    - a file rewritten past the position read is a truncation;
    - a renamed file is not a replacement until a new file takes its path;
  - through the binaries:
    - a followed file with appends, a rename with a last line added to the old file, a new file and a truncation:
      - the kept bytes are exactly the expected stream;
      - the snapshot lists a `truncated` gap;
      - a marker resolves to the next line through `evidence`;
    - a missing file starts no session;
    - with `fake-journalctl`:
      - only the fixed arguments are passed;
      - the frozen segment is read as `journald`;
      - a stop ends the session;
      - `journalctl` ending on its own fails it.
- **Not covered:**
  - rotation by copy and truncate loses what was written between the last read and the truncation (recorded as a gap of unknown size);
  - a replacement whose first 256 bytes equal the old file's is not seen on Windows, which has no inode in the standard library;
  - no MCP tool starts file or journal sessions: `adb_live` reads, marks, stops and freezes them like any session, but only starts ADB ones.

## Rejected alternatives

- **Polling the file's size only:** a truncation followed by new writes past the old position would go unnoticed, and the new content would be read from the middle.
- **Platform file change notifications:** they need a dependency or platform code for every system, and a poll at the end of the file every 100 ms is enough for logs.
- **Reading the binary journal files:** excluded by the spec, and the JSON export is the documented stable interface.
- **`--lines=0` instead of `--since=now`:** journalctl(1) documents `--lines` as a positive integer or `all`.
