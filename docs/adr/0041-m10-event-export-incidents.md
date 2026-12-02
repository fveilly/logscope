# ADR-0041: Corpus incidents in Windows event and OpenTelemetry exports (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 15.1, 16 (M10); ADR-0030, ADR-0031, ADR-0039

## Context

The corpus tool renders one record per line (ADR-0039). `wevtutil qe /f:xml` writes every `<Event>` element of an export on a single line. An incident in that format therefore needs records without line breaks, with evidence located inside the line. The benchmarks already match essential evidence by the byte offset where an event starts (`bench-mcp`), so they work with such records.

## Decision

### Corpus tool

- **`Body::Inline`:** like `Body::Line`, but the renderer adds no line terminator, so the next record continues the line. Evidence gives the record's line number, its byte offset inside the line and its length.
- **Placeholders:** `{winevt}` (`SystemTime` with 7 fractional digits), `{epoch_ms}` (PowerShell's `/Date(ms)/`) and `{epoch_ns}` (OTLP `timeUnixNano`).
- **Record numbers:** a `{record}` placeholder is numbered in file order after merging, so `EventRecordID` and `RecordId` increase like a real log's.

### Incidents

| Id | Format | Question | Cause |
| --- | --- | --- | --- |
| `i14-winevt-service-logon` | `winevt` (`wevtutil /f:RenderedXml`, one 250 KB line) | Orders Sync not running after the 10:15 reboot | 7038: the service account's logon is refused with the configured password; 7000: the service fails to start (logon failure) |
| `i15-winevt-json-sql-log-full` | `winevt-json` (PowerShell JSON lines) | Orders writes fail since 14:20 | Log backups fail from 13:00, because the backup share is unreachable (18210, operating system error 53); the Orders transaction log fills up (9002, `LOG_BACKUP`) |
| `i16-otlp-fraud-model` | `otlp` (Collector file exporter) | Checkouts declined since 15:08 | A release-candidate fraud model denies most orders; payments declines on the fraud decision; checkout fails, linked by trace ids |

- **Distractors:**
  - i14: a retried disk I/O, a time source not found at boot, and a DCOM 10016 warning.
  - i15: Perflib 1008 logged all along, and a slow report read.
  - i16: payment provider latency and inventory cache misses, in scopes of their own.
- **Supporting evidence that rules out alternatives:** i14 shows the planned restart (User32 1074) and that the service ran until then; i15 shows that a local log backup of another database succeeds at the same time.
- **Format traits exercised:**
  - A one-line XML export longer than the framing limit, read as 256 events across segments.
  - Classic providers without a GUID, and Service Control Manager insertion strings.
  - PowerShell's `/Date(ms)/`.
  - OTLP resources, scopes as components, and trace and span ids that link three services.
- **Sources:**
  - Message texts follow the Service Control Manager, EventLog, User32, Time-Service, DistributedCOM, Perflib, SQL Server (18210, 3041, 9002, 18265) and SQL Server Agent wording.
  - `Guid` attributes appear only for the providers whose GUID the fixtures already carry (Service Control Manager, Kernel-General, Time-Service). Other events have a provider name alone, as classic sources do.
- **Reference set:** 33 files.

## Consequences

- Sixteen incidents; every M10 backend for logs and event exports has one.
- **Not done:** incidents for the build and test formats (`diagnostics`, `libtest`, `ctest`, `junit`, `cargo-json`), added in [ADR-0042](0042-m10-build-test-incidents.md).

## Rejected alternatives

- **One event per line in the XML incident:** easier to annotate, but wevtutil never writes it that way, and the segmented single line is what the backend must handle.
- **Several log records per OTLP line:** the Collector does batch records, but evidence inside a batch would start inside a line where events of the same document are joined. Single-record lines keep every evidence at an event start.
