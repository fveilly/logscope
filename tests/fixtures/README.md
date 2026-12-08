# Format fixtures

Small, hand-written inputs for the format backends (M2). Each one is ingested by
`crates/logscope-core/tests/m2_golden.rs`, and the normalised result is compared with
`tests/golden/<case>.json`.

- `logcat/`: threadtime, time, brief, the `year`/`usec`/`nsec` modifiers, mixed variants,
  year rollover with local disorder, vendor/kernel lines, empty tags, header-less
  continuations, stack traces and a truncated last line.
- `jsonl/`: field mapping, RFC 3339 with and without offsets, epochs, digit-string epochs
  (journald), bunyan and syslog levels, nested values, escapes, invalid and empty lines.
- `syslog/`: RFC 3164 files (padded days, tags with `/`, a year rollover, a relayed message without tag, a foreign line), RFC 5424 messages (the RFC's examples, escaped structured data, nil values) and the rsyslog ISO file format. `jsonl/journalctl.jsonl` is read both as `jsonl` with options and by the `journald` backend.
- `chromium/`: a Chromium debug log with the default prefix, pid and tid, tick count, a log prefix, `file(line)`, `VERBOSE1` and an unprefixed stack frame.
- `mapping/`: an example mapping file (`acme.toml`) and a hand-written log in its format (a banner before the first match, a stack trace, an optional group, an unknown level letter).
- `ffmpeg/`: an encode with banner, streams, contexts with levels, progress reports separated by `\r` (CRLF at the end of one), the last report and an unterminated last line with a time prefix; `progress-pipe.txt`, a 40-report `-progress pipe:1` stream built from the format strings of FFmpeg's `print_report` (no FFmpeg binary was available for a real capture).
- `containers/`: Docker json-file lines (nanoseconds, CRLF inside `log`, a line without terminator, JSON inside `log`) and CRI lines (the design proposal's example with a partial entry, a numeric offset, extra tags, an empty entry, a foreign line and a partial entry left open). `cri-payloads.log` and `docker-payloads.log` carry payloads for enrichment (ADR-0070): Spring Boot and JVM GC lines, JSON logger objects (one split over partial lines, one with numeric pino levels), JSON that is not a logger record, malformed JSON, a plain `info:` line and an unknown vendor line.
- `winevt/`: a wevtutil export on one line without line break (a rendered event with an escaped message, an event with `EventData` only, a level 0 event with unnamed data) and the same events as PowerShell JSON lines (`/Date(ms)/`, with an offset, and RFC 3339). Synthetic: the structure of real exports, none of their content.
- `otlp/`: Collector file exporter lines (a batch of two records with trace context, a key name inside a message, a zero time with an observed time, a map body, an event name, a foreign line) and a pretty-printed document modelled on the specification's example.
- `diagnostics/`: a real Cargo build with two rustc errors (path replaced), a real MSVC compile in French (UTF-8, non-breaking spaces, notes), GCC/Clang output built from their manuals' examples (context lines, gutters, a fatal error, a note, `make` lines), and real CMake (a warning and a `find_package` error), Ninja with MSVC (paths replaced, mixed LF and CRLF) and javac (CRLF) outputs, and real Gradle 9.9.3 outputs (paths replaced, CRLF with LF compiler lines): a Java compile failure, two failed tasks under `--continue`, a Groovy DSL error and a Kotlin DSL error.
- `cargo-json/`: real `cargo build --message-format=json` outputs (paths replaced): a failed build with two errors and failure notes, and a workspace build with warnings, artifacts and a build script.
- `tests/`: a real `cargo test` run with a passing, an ignored and two failing tests (path replaced), a real CTest run (passed, failed, timeout, disabled; paths replaced) and its `--output-junit` report (CRLF), and a JUnit report in the Surefire style written to the schema (two suites, CDATA with `</testcase>` inside, a comment, `error` and `skipped` elements).
- `commands/`: outputs of commands Claude typically runs (`cargo test`, `adb logcat -d`,
  FFmpeg stderr), including a capture that needs the command hint to be read as logcat.
- `text/`: a synthetic CI log without timestamps (written for the tests, not copied from a service): leading level words (`[ERROR]`, `WARNING:root:`, `fatal:`, an `ERROR:` in colour codes) and lines that only look like one (`Error handling`, `Errors: 0`, an indented `error:`).
- `ambiguous/`: inputs that must fall back to generic text (including a few syslog lines in
  a build log), or where one format wins despite foreign lines.

Line endings are LF in the repository (`.gitattributes` keeps these bytes untouched). CRLF
and invalid UTF-8 variants are derived from these files inside the test, so every byte of
the input stays reviewable here.

To regenerate the golden files after an intentional change:

```bash
LOGSCOPE_UPDATE_GOLDEN=1 cargo test -p logscope-core --test m2_golden
```

Review the diff of `tests/golden/` before committing it.
