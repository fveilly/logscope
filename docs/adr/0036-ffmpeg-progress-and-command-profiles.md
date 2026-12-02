# ADR-0036: FFmpeg `-progress` output and command profiles (M10f, part 1)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 5, 11.4, 11.6, 16 (M10f); ADR-0028, ADR-0032 to ADR-0035

## Context

M10f lists per-service Android `dumpsys` output, FFmpeg progress and command profiles; unknown results stay generic text, and Git diffs, code and contractual JSON pass through.

- **FFmpeg `-progress`:** ADR-0028 reads the `\r` progress reports FFmpeg writes on stderr but not the `-progress url` output, which tools use to follow an encode (`-progress pipe:1` puts it on stdout, apart from the logs on stderr). Its format was checked against FFmpeg master, `fftools/ffmpeg.c` (`print_report`) and `fftools/ffmpeg_opt.c` (`opt_progress`, `stats_period`):
  - every `-stats_period` (0.5 s by default), one block of `key=value` lines;
  - `frame`, `fps` (`%.2f`) and `stream_F_S_q` for the first video stream, `stream_F_S_q` for each further video stream;
  - `bitrate` (`%6.1fkbits/s`, so with leading spaces below 1000), `total_size` in bytes, `out_time_us` and `out_time_ms` (both the output time in microseconds), `out_time` (`HH:MM:SS.uuuuuu`), `dup_frames`, `drop_frames`, `speed` (`%4.3gx`, so `   2x` or `4.05e+03x`);
  - `N/A` for unknown values (before the first packet, without a size);
  - `progress=continue`, or `progress=end` on the last report.
  No FFmpeg binary is installed here: the fixture is built from these format strings (a 40-report encode), not captured.
- **Command profiles:** `logscope run` derives a non-binding format hint from the command (spec section 11.4); it only knew `adb logcat`, `journalctl -o json` and `ffmpeg`. M10e added backends for build and test commands that had no profile.
- **`dumpsys`:** its output differs by service, and no device or real output is available here.

## Decision

### FFmpeg `-progress` output (`ffmpeg-progress`)

- **One event per block**, from its first line to its `progress=` line.
- **Fields:** component `progress` and severity info, like the `\r` reports, with the same attribute names so a comparison (ADR-0025) sees one kind of value:
  - `frame`, `fps`, `q` (the first `stream_F_S_q`), `size_kib` (`total_size` / 1024), `time_s` (`out_time_us` / 10^6), `bitrate_kbits`, `speed`, `dup` (`dup_frames`), `drop` (`drop_frames`), `progress`;
  - `out_time_ms` and `out_time` repeat `out_time_us` and are left out; any other key (a second stream's quality, a key of a later version) is a text attribute under its own name;
  - `N/A` values are left out.
- **Message:** `frame`, `out_time`, `speed`, `drop_frames` and `progress` of the block, so a preview line reads as the encode's state.
- **Partial input:** a block that no `progress=` line ends (an interrupted encode) is a partial event. A line that is not `key=value` (stderr mixed in with `-progress pipe:2`) ends the block and is unparsed. A block is capped at 64 KiB.
- **Detection:** at least one `progress=continue` or `progress=end` line; 0.95 times the share of `key=value` lines.

### Command profiles

Hints are added for the commands whose output a backend now reads. They stay non-binding: the content must still score for the hinted format, and a format that matches clearly better wins.

| Command | Hint |
| --- | --- |
| `cargo ... --message-format json*` (also `=json...`), `rustc --error-format=json` | `cargo-json` |
| `cargo test` (or `t`) | `libtest` |
| `cargo build`, `check`, `clippy`, `rustc`, `doc` (and their short forms) | `diagnostics` |
| `rustc`, `gcc`, `g++`, `cc`, `c++`, `clang`, `clang++`, `cl`, `javac`, `cmake`, `ninja`, `gradle`, `gradlew` | `diagnostics` |
| `ctest` | `ctest` |
| `wevtutil ... /f:xml` (or `/format:xml`) | `winevt` |

- The program's file name is compared without case and without `.exe`, `.bat` or `.cmd`, so `CL.EXE` and `gradlew.bat` match.
- Cargo's subcommand is the first argument that is neither an option nor a `+toolchain`.
- `ffmpeg` keeps its `ffmpeg` hint: on stdout, `-progress pipe:1` output scores 0.95 for `ffmpeg-progress` and 0 for `ffmpeg`, so detection picks it whatever the hint.
- Commands without a profile (`adb shell dumpsys`, `git diff`, `cargo run`) get no hint: their output is read by detection alone, generic text when nothing matches.

### Preview size (M10 acceptance)

`logscope run` on the 40-report fixture must print at most 80% of the raw bytes (`run_capture.rs`). Measured: under 900 bytes for 8,056 raw (11%), the last reports shown with frame, time, speed and drops.

## Consequences

- An encode followed through `-progress pipe:1` gives one event per report with numbers; a speed that collapses or drops that appear show in a comparison, as with the stderr reports.
- Build and test commands run through `logscope run` get the right backend when their content is ambiguous.
- **Not done:**
  - per-service `dumpsys` adapters: need real outputs (`adb shell dumpsys <service>` from a device) first;
  - a real `-progress` capture to replace the fixture built from the source;
  - hints for `make`, `msbuild` and `gradle test` runs (no real output here).

## Rejected alternatives

- **Reading `-progress` blocks in the `ffmpeg` backend:** its parser splits lines at `\r`; blocks of `key=value` lines need their own grouping, and the two outputs never share a stream unless `-progress pipe:2` is used, where the mixed lines are still read (as unparsed).
- **One event per `key=value` line:** twelve events per report would bury the reports; the block is the report.
- **Binding hints** (choosing the backend from the command alone): a command's output depends on its arguments and environment; the content must still match.
