# Format fixtures

Small, hand-written inputs for the format backends (M2). Each one is ingested by
`crates/logscope-core/tests/m2_golden.rs`, and the normalised result is compared with
`tests/golden/<case>.json`.

- `logcat/`: threadtime, time, brief, the `year`/`usec`/`nsec` modifiers, mixed variants,
  year rollover with local disorder, vendor/kernel lines, empty tags, header-less
  continuations, stack traces and a truncated last line.
- `jsonl/`: field mapping, RFC 3339 with and without offsets, epochs, digit-string epochs
  (journald), bunyan and syslog levels, nested values, escapes, invalid and empty lines.
- `commands/`: outputs of commands Claude typically runs (`cargo test`, `adb logcat -d`,
  FFmpeg stderr), including a capture that needs the command hint to be read as logcat.
- `ambiguous/`: inputs that must fall back to generic text, or where one format wins
  despite foreign lines.

Line endings are LF in the repository (`.gitattributes` keeps these bytes untouched). CRLF
and invalid UTF-8 variants are derived from these files inside the test, so every byte of
the input stays reviewable here.

To regenerate the golden files after an intentional change:

```bash
LOGSCOPE_UPDATE_GOLDEN=1 cargo test -p logscope-core --test m2_golden
```

Review the diff of `tests/golden/` before committing it.
