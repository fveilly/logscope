# ADR-0040: Corpus incidents in Chromium and FFmpeg formats, and the last FFmpeg report (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 15.1, 16 (M10); ADR-0028, ADR-0036, ADR-0039

## Context

ADR-0039 added line records and noise for any format to the corpus tool, and incidents in four server and container formats. The media backends (`chromium`, `ffmpeg`, `ffmpeg-progress`) had no incident.

While the FFmpeg incident was being written, its last progress report was checked against `print_report` in `fftools/ffmpeg.c` (release 7.1 and master). The source writes `frame=... fps=... q=-1.0 ` then `L` then `size=...`, so the last report reads `q=-1.0 Lsize=    5120KiB`. FFmpeg 5.1 writes the same with `kB`. The `ffmpeg` backend and its fixture assumed `fps= 20 L q=-1.0 size=`. As a result, the backend read the key as `Lsize` and dropped the size of every real last report.

## Decision

### Backend fix

- `ffmpeg` reads `size` and `Lsize` alike, and no longer strips an `L` from `fps`. Its version is now 2, so cached indexes are rebuilt.
- The fixture's last report now has the real form. Its golden case changes by one byte and the backend version.

### Corpus

- **`{chrome}` placeholder:** `MMDD/HHMMSS.ffffff`, the POSIX timestamp of Chromium's log prefix.
- **Incidents:**

| Id | Format | Question | Cause |
| --- | --- | --- | --- |
| `i11-chromium-gpu-crash` | `chromium` (`chrome_debug.log`) | Kiosk browser closed at 10:41 | The dashboard rotates to a WebGL2 view; the GPU process crashes (`exit_code=139`) three times in 11 seconds; the browser stops with `GPU process isn't usable. Goodbye.` |
| `i12-ffmpeg-disk-full` | `ffmpeg` (5.1 stderr) | Transcode stopped at a third of the video | A lossless encode (x264 `rc=cqp qp=0`, profile High 4:4:4 Predictive) writes about 60 Mbit/s and fills the disk: `av_interleaved_write_frame(): No space left on device`, `Conversion failed!` |
| `i13-ffmpeg-progress-live` | `ffmpeg-progress` (`-progress pipe:1`) | Did the encoder fall behind at 4 minutes? | Inconclusive: the encoder keeps real time (speed 1x, no dropped frame); the buffering comes from elsewhere |

- **Distractors:**
  - i11: a D-Bus failure and a VA-API failure logged at every start, a page fetch error, and rare SSL and UPower errors.
  - i12: damaged input frames (concealed), non-monotonous DTS and AAC warnings.
  - i13: a 3-second source hiccup three minutes after the complaint.
- **Format traits exercised:**
  - Chromium: multi-process lines (browser, I/O thread, successive GPU processes), console messages in the `CONSOLE(line)` form, and a fatal followed by unparsed stack frames.
  - FFmpeg: progress reports joined by `\r` and broken by warnings, contexts as components, no timestamps, and the `Lsize` last report.
  - `-progress`: twelve-line blocks without any time but `out_time`, and an inconclusive answer to score.
- **Evidence on reports:** in i12, essential evidence is never a progress report in the middle of a line, because benchmarks match evidence by the event's starting byte. The bitrate is annotated as supporting evidence on a line that starts with a report.
- **Size:** the reference set grows to 27 files. Messages follow FFmpeg 5.1 (`kB`, `Error writing trailer of ...`), x264 and Chromium. Hosts and paths are invented.

## Consequences

- The last report of a real FFmpeg encode keeps its output size, which comparisons and timelines use.
- Thirteen incidents, one of them inconclusive in an M10 format.
- **Not done:** incidents for `winevt`, `winevt-json` and `otlp` (added in [ADR-0041](0041-m10-event-export-incidents.md)), `diagnostics`, `libtest`, `ctest`, `junit` and `cargo-json`.

## Rejected alternatives

- **Keeping both forms of the last report in the backend:** the `fps= 20 L` form exists in no FFmpeg version checked, so supporting it would only preserve a fixture error.
- **A timestamped FFmpeg log (`-loglevel +time`):** the incident would be easier than the default output that users paste.
