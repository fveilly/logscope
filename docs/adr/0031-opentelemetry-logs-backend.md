# ADR-0031: OpenTelemetry logs (OTLP JSON) backend (M10d)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 7.4, 16 (M10d); ADR-0019, ADR-0026, ADR-0030

## Context

Services instrumented with OpenTelemetry can serialise their logs locally as OTLP JSON. The Collector's file exporter (`format: json`, the default) writes "newline-delimited OTLP JSON, one line per batch". SDK debug exporters and the specification's examples write pretty-printed documents.

The format was checked against the OTLP specification (JSON encoding), the logs data model, `opentelemetry-proto/examples/logs.json` and the file exporter's README:

- **Layout:** `resourceLogs`, then `scopeLogs`, then `logRecords`, each with its resource and scope.
- **Encoding:** lowerCamelCase keys; 64-bit integers as decimal strings (numbers accepted); enums as integers; `traceId` and `spanId` as hex, not base64.
- **Severity:** `severityNumber` 1-4 trace, 5-8 debug, 9-12 info, 13-16 warn, 17-20 error, 21-24 fatal; 0 is unspecified.
- **Attributes:** `{key, value}` lists of `AnyValue` (`stringValue`, `intValue` as a string, `doubleValue`, `boolValue`, `arrayValue`, `kvlistValue`).

One line, or one document, holds many records, which a line-based reading cannot split.

## Decision

### Records as events (`otlp`)

- **Collecting a document:** the parser collects a whole JSON document across lines and segments, with a string-aware bracket scanner. It then finds the byte range of every element of every `logRecords` array with a second string-aware scan, so `"logRecords"` inside a message is never taken as the key.
- **One event per record:** at the record's byte range.
  - The JSON around the records (the header with resource and scope, commas, closing brackets, trailing whitespace) joins the neighbouring record, so the events tile the document.
  - A pretty-printed record spans several lines.
- **Invalid content:**
  - a document that does not parse, or whose record count does not match the scan, is one unparsed piece;
  - text outside documents is unparsed, kept whole until its line ends;
  - a document beyond 64 MiB is kept unparsed.
- **Segmentation:** the events are the same whatever the cut, tested with records cut at 97, 500 and 1 byte.

### Fields of a record

- **Time:** `timeUnixNano`, or `observedTimeUnixNano` when absent or zero, as UTC.
- **Severity:** `severityNumber`, with `severityText` (otherwise the number) as the native severity.
- **Message:** the `body`: a string as is, other values as compact JSON.
- **Component:** the scope's name, otherwise the resource's `service.name`.
- **Process and thread:** the resource's `process.pid` and the record's `thread.id`.
- **Attributes:**
  - `trace_id` and `span_id` (lowercase hex), `trace_flags`, `event_name`;
  - the record's scalar attributes;
  - the resource's as `resource.<key>` (at most 16 each).
  - Arrays and maps are not attributes; they stay in the raw record.

### Trace and span ids

Correlation (ADR-0019) and the identifier alignment of merged timelines (ADR-0026) read identifiers from the event's raw text. For an OTLP record that text is its JSON, so `traceId` and `spanId` are already identifiers there, with no code specific to OTLP.

- **Filtering:** the lowercase attributes let a query or filter select one trace (`--attr trace_id=<id>`).
- **Case:** a capitalised hex id in the raw text and a lowercase one in another source are different tokens.

## Consequences

- An exported OTLP file reads like any other source: search, ranking, timeline, comparison, and merging with a device log aligned by shared identifiers.
- **Not done:**
  - OTLP protobuf (binary, length-prefixed);
  - traces and metrics;
  - the older `instrumentationLibraryLogs` / `logs` keys of OTLP before 0.15;
  - case-insensitive identifier matching across sources;
  - a corpus incident.

## Rejected alternatives

- **A JSON parser that keeps byte offsets** (a new dependency): the second scan is short, local and shares nothing with the framing.
- **One event per document:** a batch of hundreds of records would be one event, so ranking, timelines and evidence would lose the records.
- **Interning `traceId` as written:** the case varies between producers; lowercase makes one trace one value.
