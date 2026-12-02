# Adding a format

LogScope reads a source through one format backend, chosen by detection, a command hint or `--format` (spec section 5). There are two ways to add a format:

- **A mapping file:** a TOML file describing a line format with one regular expression. No code, no rebuild; enough for most line-oriented logs.
- **A compiled backend:** Rust code in `crates/logscope-core/src/formats/`, for formats a regular expression cannot read (multi-line documents, JSON with nested fields, carriage-return progress, grouping rules).

Either way, the format must keep the parser contract below, and it is checked by the shared conformance test.

## Mapping files

```toml
schema_version = 1
id = "acme"                     # 2 to 40 characters: a lowercase letter, then a-z, 0-9 or -
name = "Acme service log"
line = '^(?P<time>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z) (?P<severity>[A-Z]) (?P<component>[\w.]+)\[(?P<pid>\d+):(?P<tid>\d+)\] (?:req=(?P<request>\S+) )?(?P<message>.*)$'
unmatched = "continuation"      # or "separate" (the default)

[severity]                      # native value = trace, debug, info, warn, error or fatal
E = "error"
W = "warn"
I = "info"
D = "debug"
```

- **`line`:** a Rust regular expression (`regex` crate syntax, at most 2,048 bytes, compiled size bounded) matched against each line without its terminator.
- **Named groups:**
  - `time`: read with the timestamp layouts of generic text (ISO 8601 with or without zone, syslog, Apache, epochs...); a layout without a year or zone stays a partial time, nothing is invented;
  - `severity`: looked up in `[severity]`, then read as a usual level word (`warning`, `ERROR`, `crit`...); the captured text is kept as the native severity either way;
  - `component`, `pid`, `tid`;
  - `message`: from its start to the end of the event (continuation lines included); without it the whole line is the message;
  - any other named group: a text attribute with the group's name (`request` above), searchable like other attributes.
- **`unmatched`:** with `continuation`, a line that does not match is joined to the event before it (stack traces, wrapped messages); with `separate`, and always before the first match, it is an unparsed event of its own. No byte is ever dropped.
- **Detection:** 0.9 times the share of matching lines (with `continuation`, the share is doubled, up to 1). Detection needs 0.5 and a margin of 0.15 over the runner-up, so a mapping too loose to tell its lines from others is not chosen; `--format <id>` always selects it.
- **Fixture:** `tests/fixtures/mapping/acme.toml` and `acme.log`.

### Where mapping files are read, and trust

| Location | Read |
| --- | --- |
| `LOGSCOPE_FORMATS_DIR`, otherwise `formats/` next to `config.toml` | always: the user's own configuration |
| `.logscope/formats/*.toml` in the project | only once the user trusted that file with that content |

A repository can ship mapping files, but cloning it changes nothing: a project file is read only after `logscope formats trust <file>`, which records its BLAKE3 digest in the private state directory (`trusted-formats.json` under `LOGSCOPE_HOME`). Any later change to the file makes it `changed` and unread until it is trusted again. The MCP server reads the trust store and never writes it, so a client cannot trust a file on its own.

```bash
logscope formats                                   # built-in formats and mapping files, with their status
logscope formats trust .logscope/formats/acme.toml # after reviewing it
logscope formats untrust .logscope/formats/acme.toml
```

Statuses: `loaded`, `untrusted`, `changed` (trusted with another digest), `invalid` (with the reason), `duplicate` (its id is a built-in format's or an earlier file's; built-in formats always win, then user files, then project files).

A mapping's version is its digest, and every index cache key includes the id and version of each registered format: editing, adding or removing a mapping never reuses an index built with another one.

## Compiled backends

Implement `FormatBackend` (`id`, `version`, `probe`, `create_parser`) and `EventParser` (`push`, `finish`) in a new module of `crates/logscope-core/src/formats/`, and register it in `FormatRegistry::with_builtin`. Ranking, queries, compression, provenance and the MCP tools need no change.

- **`probe`:** a score in [0, 1] from a sample of complete lines, with a short reason. Score what is specific to the format; generic shapes (`key=value`, JSON) must yield to more specific backends (see how `jsonl` lowers its score for journal, Docker, OTLP and Cargo lines).
- **`create_parser`:** reject unknown options with `ParserConfig::reject_unknown`.
- **`version`:** bump it when the events change for the same input.
- **Command hints:** add the commands whose output it reads to `formats/hints.rs` (non-binding).

## Parser contract

Checked for every registered backend, built-in or mapped, on every fixture and on edge inputs (empty, terminators only, binary, no final terminator, a 200 KiB line) by `crates/logscope-core/tests/m10_conformance.rs`:

- no error and no panic, whatever the input: a line the parser does not recognise is kept as an `Unparsed` event;
- events in increasing `(byte_start, segment)` order, inside the source, with `raw_bytes` equal to the source's bytes and the message range inside them;
- events never overlap and together cover every byte but line terminators (a grouped event keeps its inner terminators);
- the same events whatever the read chunk size;
- probes return a score in [0, 1] on any sample.

A line longer than the framing limit (64 KiB) arrives as numbered segments; a parser that reassembles lines (JUnit, OTLP, Cargo JSON, Windows events) must give the same events whatever the cut (`tests/m10_framing.rs`).

## Tests to add

- Fixtures in `tests/fixtures/<format>/`: real outputs where possible (private paths and data replaced), including CRLF, invalid UTF-8 and malformed lines; say in `tests/fixtures/README.md` how each was obtained.
- A golden case per fixture in `crates/logscope-core/tests/m2_golden.rs` (`LOGSCOPE_UPDATE_GOLDEN=1` to write it, then review the diff), and the fixture in the index cross-check list of `tests/m3_index.rs`.
- Unit tests for the probe (a negative case) and the line or record parsing.
- Nothing more for fallback: `tests/m10_fallback.rs` mixes the fixtures of every detected golden case with prose (three times their lines and bytes, interleaved or around them) and expects generic text. A probe must score the share of the sample its format covers, by lines or by bytes, not the presence of a marker.
- For a command-output format, a CLI test that the `logscope run` preview is at most 80% of the raw bytes (`crates/logscope-cli/tests/run_capture.rs`); otherwise the command stays generic text.
- An ADR in `docs/adr/` with the sources the format was checked against, and a row in the README formats table.
