# ADR-0029: Docker and Kubernetes CRI container logs (M10c, part 1)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 16 (M10c); ADR-0027

## Context

Containers write their output through the runtime, which wraps every line:

- **Docker's json-file driver** writes one JSON object per line. The documentation's example is `{"log":"Log line is here\n","stream":"stdout","time":"2019-01-01T11:11:11.111111111Z"}`.
- **containerd and CRI-O** (Kubernetes) write the CRI format of the kubelet logging design. A line is `<RFC 3339 nanoseconds> <stdout|stderr> <tags> <content>`.
  - The tags are separated by `:`.
  - The first tag is `P` when "a log entry is split into multiple lines by the runtime", and `F` for a whole entry or its last line.

Before this, Docker files were generic JSON Lines without a message field, and CRI files were text. The Windows event log export is part 2.

## Decision

### Docker (`docker`)

- **Parsing:** the JSON Lines parser with Docker's fields.
  - `time` is UTC with nanoseconds.
  - `log` is the message, without its trailing line terminator.
  - `stream` and any other field are attributes.
  - Docker adds no severity, component or process, and none is guessed.
- **Detection:** the share of JSON lines with string fields `log`, `stream` and `time`, times 0.99. When every JSON line is a Docker entry, `jsonl` scores 0.75, as for journald (ADR-0027).
- **Content:** an application's own format inside `log` (JSON, logcat) is kept as the message and not parsed again.

### CRI (`cri`)

- **Each line:**
  - the timestamp: RFC 3339 with its offset (`Z` for containerd, a numeric offset for CRI-O), as UTC;
  - the stream: attribute `stream`;
  - the first tag (`P` or `F`); any further tags go in attribute `cri.tags`;
  - the content.
- **Partial entries:**
  - A partial entry (`P` lines up to the next line) is one event: its raw bytes cover every line, its time is the first line's, and its message is the contents concatenated without separator, because the runtime cut one long line.
  - A group stops at an `F` line, a line that is not CRI, or 1 MiB.
  - A partial entry left open at the end of the file is still emitted.
- **Other lines:** a line that is not CRI stays an `Unparsed` event.
- **Detection:** the share of CRI lines, times 0.97.

## Consequences

- `logscope overview` on `/var/lib/docker/containers/<id>/<id>-json.log` or `/var/log/pods/.../0.log` gives the times, streams and messages; comparisons and merged timelines (ADR-0025, ADR-0026) work on them, both being UTC.
- **Not done:**
  - parsing the application's own format inside a container line (a JSON log inside `log`, for example);
  - the Windows event log export (part 2);
  - a corpus incident in these formats.

## Rejected alternatives

- **Joining partial CRI lines with a newline:** the runtime splits a long line at a buffer boundary; a newline would insert a character the application never wrote.
- **The stream as component:** `stdout` and `stderr` do not name what logged; ranking by component would put the whole output into two groups. It stays an attribute.
- **Severity from the stream** (`stderr` as warning): many programs log everything to stderr.
