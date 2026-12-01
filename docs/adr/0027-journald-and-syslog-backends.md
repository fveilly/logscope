# ADR-0027: journald and syslog backends (M10a)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 2.1, 5, 16 (M10a); ADR-0003, ADR-0013

## Context

M10a adds the two most common Linux log sources: the systemd journal exported by `journalctl -o json`, and syslog. Syslog comes in three forms:

- RFC 5424 messages;
- RFC 3164 messages and the traditional files of syslog daemons;
- the high-precision file format of rsyslog.

Until now a journal export needed five JSON Lines options. Syslog files were generic text, whose header recognition finds a time but no tag, pid or hostname. The formats were checked against their sources:

- **journalctl** (`-o json`) and the systemd.journal-fields page:
  - one object per line;
  - values are strings;
  - non-UTF-8 values are arrays of byte values;
  - values over 4096 bytes are `null`;
  - several values of one field form an array;
  - timestamps are decimal microseconds.
- **RFC 5424**, sections 6 and 6.2.3 (ABNF and timestamps).
- **RFC 3164**, sections 4.1 and 5.4 (PRI, `Mmm dd hh:mm:ss` with a space before a single-digit day, `TAG[pid]:`).

## Decision

### journald (`journald`)

- **Parsing:** the JSON Lines parser with the journal's field names.
  - Time: `_SOURCE_REALTIME_TIMESTAMP` (the source's own time) when present, otherwise `__REALTIME_TIMESTAMP`, in microseconds, as UTC.
  - Severity: `PRIORITY`, read on the syslog scale.
  - Component: `SYSLOG_IDENTIFIER`, otherwise `_COMM`, otherwise `_SYSTEMD_UNIT`.
  - Message: `MESSAGE`.
  - Process: `_PID` (otherwise `SYSLOG_PID`); thread: `TID`.
- **Messages:** a byte-array `MESSAGE` is decoded lossily. This also applies to the `jsonl` backend, which used to mark such lines partial. A `null` message (too large) makes the event partial.
- **Left out:** `__CURSOR`, `__SEQNUM`, `__SEQNUM_ID` and `__MONOTONIC_TIMESTAMP` are unique per entry: as attributes they would only grow the index's string table. Every other field is an attribute, multi-valued ones as compact JSON.
- **Options:** none.
- **Detection:**
  - the journald backend scores 0.99 for the share of lines that are JSON objects with `__REALTIME_TIMESTAMP` and `MESSAGE`;
  - when every JSON line of a sample is a journal entry, the `jsonl` backend scores 0.75 instead of 0.97, so the 0.15 margin picks journald;
  - the command hint of `journalctl -o json` now names `journald`.
  - Choosing `--format jsonl` with options keeps the old reading.

### syslog (`syslog`)

Each line is read by the first variant that matches it, so mixed files are accepted:

| Variant | Form | Time |
|---|---|---|
| `rfc5424` | `<PRI>VERSION TIMESTAMP HOSTNAME APP-NAME PROCID MSGID STRUCTURED-DATA [MSG]`, `-` for absent fields, the MSG byte order mark removed | RFC 3339 with its offset: UTC; `-`: unknown |
| `rfc3164` | `[<PRI>]Mmm dd hh:mm:ss HOSTNAME TAG[pid]: MSG` | partial date and time, no year or zone, year rollovers tracked (ADR-0003) |
| `iso` | `YYYY-MM-DDThh:mm:ss[.frac](Z/+hh:mm) HOSTNAME TAG[pid]: MSG` | UTC |

- **Severity:** read only from the PRI (`PRI % 8`), named `emerg` to `debug`. A file without PRI has no severity; none is guessed from words.
- **Fields:**
  - the tag (or APP-NAME) is the component;
  - the pid comes from `[pid]` or a numeric PROCID;
  - attributes: `syslog.hostname`, `syslog.facility` (`PRI / 8`), `syslog.msgid`, and the structured-data parameters as `sd.<SD-ID>.<name>` (escapes removed, at most 16).
- **Tags:** a tag is any run of characters other than space, `[` and `:`, because real tags contain `-`, `_`, `.` and `/` (`systemd-logind`, `postfix/smtpd`).
- **Lines without PRI:** they must have a tag. Otherwise an application log such as `2026-11-20T10:00:01Z INFO Server started` would pass for syslog with the hostname `INFO`. Only a message with a PRI may lack a tag, as a relayed message can.
- **Unparsed lines:** a line matching no variant is an `Unparsed` event; nothing is dropped. There is no multi-line grouping: syslog daemons escape newlines.
- **Detection:** the score is 0.95 times the share of syslog lines, and the most frequent variant is reported. A text file with a few syslog lines falls back to text.

## Consequences

- `logscope overview /var/log/syslog`, a journal export, or a capture of `logscope run -- journalctl -o json` get components, pids, hosts and, where the source has one, severity.
- Every golden file lists the two new candidates.
- **Not done:**
  - a corpus incident in these formats (M10 acceptance asks for one per backend);
  - the plain `journalctl` short output (it is RFC 3164-like and read by `syslog` when its lines carry a tag);
  - `journalctl -o export` (binary-safe, multi-line records).

## Rejected alternatives

- **Severity from words in syslog messages** (`error`, `failed`): it would invent a field the source does not have; ranking already weighs words.
- **Keeping journal cursors as attributes**: one unique string per entry for no investigative value.
- **One backend for every JSON variant**: journald's fields, time units and priorities would need five options on every call; a dedicated id makes detection and the command hint enough.
