# ADR-0028: Chromium and FFmpeg backends (M10b)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 2.1, 5, 16 (M10b); ADR-0003, ADR-0014, ADR-0027

## Context

M10b covers two sources common in media investigations: the native log of Chrome and Chromium-based programs, and what FFmpeg writes on stderr, including carriage returns and progress. Both were read as generic text: no severity, location or process for Chromium, and an FFmpeg encode often became one long line of progress reports separated by `\r`. The formats were checked against their sources:

- **Chromium:** `base/logging.cc` (`LogMessage::Init`), from chromium.googlesource.com.
- **FFmpeg log lines:** `libavutil/log.c` (`format_line`, `get_level_str`).
- **FFmpeg progress:** `fftools/ffmpeg.c` (`print_report`).

## Decision

### Chromium (`chromium`)

- **Prefix:** `[prefix:pid:tid:MMDD/HHMMSS.fff:tickcount:SEVERITY:file:line] message`. Every field but the severity and the location is optional, and only the timestamp is on by default.
  - The timestamp is local time, with milliseconds (Windows) or microseconds (POSIX): a partial time, so no year or zone is invented.
  - Numbers before the timestamp are the process id and then the thread id; a number after it is the tick count.
  - Without a timestamp, numbers are read in the order process id, thread id, tick count.
  - The location is `file:line`. The `file(line)` form is accepted too: it was not seen in the current source.
- **Severities:** `INFO`, `WARNING`, `ERROR`, `FATAL`, and `VERBOSEn` (read as debug).
- **Fields:** the file's base name is the component; `chromium.file` (the path), `chromium.line` and `chromium.tick` are attributes.
- **Other lines:** a line without a prefix (a stack frame, output of other code) is kept as an `Unparsed` event. There is no grouping yet.
- **Detection:** 0.95 times the share of prefixed lines.

### FFmpeg (`ffmpeg`)

- **Log lines:** `libavutil/log.c` writes:
  - an optional time (local; `hh:mm:ss.mmm` or with the date);
  - the parent and the context as `[name @ 0x...] `;
  - an optional level `[error] ` (with `-loglevel +level`);
  - the message.
- **Fields:**
  - the innermost context's class name is the component, and its parent is the `ffmpeg.parent` attribute;
  - the printed level is the severity; without it no severity is guessed;
  - the date-time prefix is a partial time (`time.year` attribute), and the time-only prefix a time of day.
- **Progress reports:** each one ends with `\r` (the last with `\n`).
  - Every report of a complete line becomes its own event, at its own byte offset inside the line, so the events still cover the whole line.
  - The component is `progress` and the severity info.
  - Fields become attributes: `frame`, `fps`, `q`, `size_kib` (`KiB`, or `kB` in older versions; `Lsize` in the last report, corrected in version 2 of the backend, see [ADR-0040](0040-m10-media-incidents.md)), `time_s`, `bitrate_kbits`, `speed`, `dup`, `drop`, `elapsed_s`; `N/A` values are left out.
  - Comparisons (ADR-0025) see them as numbers of a shared pattern: a speed that collapses or drops that appear show as value changes, while `frame`, `time_s` and `size_kib` only grow and are skipped as counters.
- **Long or interrupted lines:** a line longer than the framing limit is kept as its segments, unsplit: they share the line's start offset, so their reports cannot be given offsets of their own. An unterminated last line (an interrupted encode) is split when it is at most 4 KiB.
- **Other lines:** banner, input and output descriptions and every other line are text events.
- **Detection:** the share of FFmpeg-looking lines, boosted by 1.5 (the banner and stream details are free-form) only when the banner or a progress report is present, times 0.9. `ffmpeg` and `ffprobe` commands hint the format.

## Consequences

- A capture of `logscope run -- ffmpeg ...` lists every progress report as an event with numbers, and shows the errors of each decoder or demuxer as their own component.
- The `command-ffmpeg-stderr` golden case changes from text to `ffmpeg`.
- **Not done:**
  - grouping of Chromium stack traces;
  - FFmpeg's `-progress` key=value output;
  - a corpus incident in these formats;
  - splitting the reports of a line longer than 64 KiB.

## Rejected alternatives

- **Splitting on `\r` in the framing for every format:** every backend and the line numbers would change; the split belongs to the format that writes `\r` on purpose.
- **Severity from FFmpeg words** (`Error while decoding`): it would invent a level the output does not carry; `-loglevel +level` gives the real one.
- **The full source path as the Chromium component:** paths are long and differ between builds; the base name groups by file, and the path stays an attribute.
