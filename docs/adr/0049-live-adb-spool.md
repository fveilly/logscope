# ADR-0049: Live ADB sessions: segmented spool, rotation, markers, backpressure and reconnection (M12)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 13.4, 16 (M12); ADR-0014, ADR-0048

## Context

The second M12 item asks for a "segmented spool, rotation, quotas, markers, backpressure and reconnection". Section 13.4 adds:

- a bounded rotating spool;
- session or reproduction markers;
- reconnection and capture gaps;
- live data sent to Claude only on query calls, never continuously.

ADR-0048 reads a device with a dump (`logcat -d`), which ends. A reproduction needs the device followed while it happens, for minutes or hours, possibly across an unplugged cable or a reboot.

The later M12 items build on this one:

- stable snapshots of segments and incremental indexing (item 3);
- start, stop and status tools for Claude (item 4).

## Decision

### Commands

| Command | Effect |
| --- | --- |
| `logscope adb follow` | Selects and probes the device as `adb dump` does (ADR-0048), then follows `adb -s SERIAL logcat -v threadtime [-b all]` until the session ends. It prints the session id on stderr at the start and a summary at the end. |
| `logscope adb mark SESSION LABEL` | Records a marker in a running session. |
| `logscope adb stop SESSION` | Asks a running session to stop. |
| `logscope adb status SESSION` | Prints the session's state, segments, gaps and markers. |

- **The session:** `live_` and 16 random hex characters. It lives in `<state>/live/<session>/`, a private directory like the capture spools. A session id is checked before it is used as a directory name.
- **The end:**

| How the session ends | State | Exit code |
| --- | --- | --- |
| Ctrl-C, `adb stop`, or `--duration` reached | `stopped` | 0 |
| The device is not back within `--reconnect-timeout` (default 5 minutes) | `device_lost` | 1 |
| `logcat` ends three times in a row without output | `failed` | 1 |

- **Device commands:** the follow command above, plus `adb devices -l` to reconnect. There is still no `logcat -c` and no shell.

### Segments and quota

- **Segments:** `seg-000001.log`, `seg-000002.log`, ... hold the stdout of `logcat` as received. A segment is sealed (synced, never written again) once it holds `--segment-size` (default 16 MiB), always at a line end. Lines are kept whole across reads, and a line longer than 64 KiB is written without waiting for its end.
- **Quota:** beyond `--max-size` (default 256 MiB, at least two segments), the oldest sealed segments are deleted. Each deletion is recorded as a `rotated` gap with its byte range in the session's stream. The open segment is never deleted.
- **Positions:** every byte has a position in the session's stream, counted from its start, rotated bytes included. Segments, gaps and markers are placed on it.
- **Stderr:** `stderr.log` keeps the first MiB of `logcat`'s stderr, apart from the segments (section 13.4: "capture stdout/stderr separately").

### Backpressure

The pipe reader never waits for the disk. A reader that stops reading pushes the loss upstream (adb, the device's buffer), where LogScope can neither see nor count it. LogScope's own losses are therefore made visible instead.

- **The queue:** the reader hands 64 KiB chunks to the writer through a queue of 256 chunks (16 MiB).
- **A full queue:**
  - a chunk that does not fit is dropped and counted;
  - the writer records a `backpressure` gap with the bytes lost;
  - it drops the line cut by the loss, and resumes at the next line end.

### Reconnection

- **When `logcat` ends,** whatever the cause (an unplugged cable, a reboot, an adb server restart):
  - a `disconnected` gap is opened at the current position;
  - the partial line is dropped and counted in the gap;
  - the session state becomes `reconnecting`.
- **Waiting:** `adb devices -l` is polled every second until the device is listed in the `device` state. The gap then gets its end time, and `logcat` is started again.
- **No duplicates:** a new `logcat` first replays the device's buffer, which holds lines already captured. Until a line with a later time arrives, the replayed lines are skipped as already captured:
  - lines older than the last captured time;
  - lines at that time that were captured, compared byte for byte, with as many copies skipped as were captured;
  - header lines (`--------- beginning of main`).

  A line at that time that was not captured is kept. The skipped lines are counted in the journal (`replay_skipped_lines`).
- **What the gap means:** lines logged while the device was away come back only if its buffer still holds them, so the gap is an upper bound on what is missing.

### Markers and stop

- **Requests:** another process appends JSON lines to `requests.jsonl` in the session directory: `{"mark": label, "time_ms": ...}` or `{"stop": true}`.
- **Polling:** the collector reads the file every 100 ms, only up to the last complete line.
- **Marker position:** a marker is placed at the stream position the collector has written when it reads the request, with both the requested and the recorded times. Lines still queued at that moment come after it, so the position is accurate to one polling interval.
- **Refusals:** a session that is not running refuses `mark` and `stop` with `CONFLICT`.

### Journal

`session.json` holds:

- the session, serial, command, conditions, state and end reason;
- bytes received, written and kept;
- the connections;
- the segments (file, start, bytes, receive times, sealed);
- the gaps (kind, position, bytes, times, detail);
- the markers.

It is written to a temporary file and renamed. It is saved at least once a second, so a `running` journal older than 5 seconds is reported as `interrupted` (the collector died).

## Consequences

- A reproduction can be followed for hours on a bounded disk budget, and every loss is recorded with its place and size: rotation, backpressure and disconnection.
- **Analysis:** sealed segments are plain `threadtime` logcat files, so `logscope overview` and the other commands read them directly. Freezing them into snapshots of one session, with gaps reported in the analysis and incremental indexing, is item 3.
- **No MCP surface yet:** start, stop and status tools are item 4.
- **Tests:**
  - unit tests:
    - lines cut anywhere across reads, so segments end at line ends;
    - rotated ranges and kept segments that cover the stream;
    - replay skipping, including an identical twin line that is new;
    - resync after a gap inside a line;
    - a full queue that drops and counts;
    - requests read once and only when whole;
    - session id checks;
  - with `fake-adb`, which now follows, disconnects and replays its buffer:
    - rotation within a 20 KiB quota, where the rotated ranges and the kept segments give back the exact stream;
    - a marker and a stop from other processes, then `CONFLICT` once stopped;
    - a disconnection with reconnection, giving 60 lines each exactly once, 21 replayed lines skipped and 2 follow commands;
    - a device that never comes back (`device_lost`, exit 1);
    - malformed and unknown session ids;
    - every `adb` call logged and checked as read-only.
- **Not covered:**
  - backpressure through the binaries, which is only unit-tested because a slow disk cannot be forced deterministically;
  - a device clock set backwards during the disconnection (a reboot before the clock is set): its lines are skipped as "already captured" until its time passes the last captured line, but they are counted;
  - the year change between two lines (`MM-DD` times);
  - a marker inside a line that is still queued.

## Rejected alternatives

- **`logcat -T <time>` to resume after a reconnection:** it appears in AOSP's logcat help text, but not in the current command-line documentation. It also filters by the same device time, so skipping the replayed lines on LogScope's side gives the same result with documented options only.
- **Inserting markers as lines in the spool:** the spool would no longer be what the device wrote, and an evidence line could be a LogScope line. Markers are positions in the journal.
- **Blocking the reader when the disk is slow:** the losses would move upstream and become invisible.
- **Stopping with a signal from `adb stop`:** Windows has no portable graceful signal between unrelated console processes. A request file works the same on every platform and also carries markers.
- **Rotating files written by `logcat` itself (`-f`):** they would be written on the device, which is not read-only.

## Amendment (2026-12-03): a queue bounded in bytes

The tests of the sixth M12 item (a large output) showed that the queue did not hold 16 MiB. It held 256 chunks, and a chunk was whatever one read of the pipe returned: a stream written line by line made chunks of one line, so the queue held about 256 lines. With `logcat` lines produced as fast as possible, 3.5 MB of 5.4 MB were dropped, in 17,000 gaps. The drop count was also read by the writer apart from the chunks, so a gap could be placed before chunks that were read earlier but were still queued.

The queue is now bounded in bytes (256 chunks of 64 KiB, 16 MiB), as this ADR states:

- **Gathering:** a read is appended to the last queued chunk while that chunk holds less than 64 KiB. An idle writer takes each read at once, and a busy one takes up to 64 KiB at a time.
- **A read that does not fit** is dropped and counted.
- **The count travels in the queue,** with the next chunk or with the end of the pipe. The writer records the gap exactly where the bytes were lost.

The same 5.4 MB stream is now written whole: nothing is dropped, and only the quota's `rotated` gaps remain.
