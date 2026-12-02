# ADR-0030: Windows event log exports (M10c, part 2)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 16 (M10c); ADR-0017, ADR-0029

## Context

The Windows event log is binary (`.evtx`). Investigations get it as an export:

- **XML:** `wevtutil qe <log> /f:xml`, or `/f:RenderedXml`, which adds the rendered message.
- **JSON:** PowerShell's `Get-WinEvent` piped to `ConvertTo-Json`.

The formats were checked on real exports of this machine (Windows 11, PowerShell 5.1); only their structure was looked at, not the content:

- **wevtutil** writes the `<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>` elements one after the other with no line break at all. A whole export is one line, which the framing cuts into 64 KiB segments.
- **The `<System>` block** holds:
  - `Provider Name`, `EventID`, `Level` (a number), `TimeCreated SystemTime` (UTC, 7 fractional digits);
  - `EventRecordID`, `Execution ProcessID`/`ThreadID`, `Channel`, `Computer`.
- **`EventData`** holds `<Data Name='...'>` values. `RenderingInfo` (rendered exports only) holds `Message` and the level's display name.
- **PowerShell 5.1** writes `TimeCreated` as `/Date(<milliseconds>)/`, `Level` as a number, and `LevelDisplayName` in the system's language.

## Decision

### XML (`winevt`)

- **Splitting:** the parser reassembles the bytes of a line across its segments and emits one event per `<Event>...</Event>` element, at its own byte offset (segment 0), so the events tile the line whatever the cut. This is tested with records cut at 97, 500 and 1 byte.
  - An element larger than 1 MiB, and text outside elements, are kept as unparsed pieces.
  - An element split over several lines is not reassembled; wevtutil never writes one.
- **Fields:**
  - Severity comes from `Level`: 1 critical (fatal), 2 error, 3 warning, 4 information, 5 verbose (debug). 0 ("log always") has none.
  - The native severity is the rendered level name when present, otherwise the number.
  - Time from `TimeCreated SystemTime` (UTC); component from `Provider Name`; process and thread from `Execution`.
  - Attributes: `winevt.event_id`, `winevt.channel`, `winevt.computer`, `winevt.record_id`, and the named `EventData` values as `data.<Name>` (at most 16).
  - XML character references are decoded.
- **Message:** `RenderingInfo/Message` when the export is rendered, otherwise the `EventData` values as `name=value` pairs.
- **Detection:** the share of `<Event ` elements carrying the event schema namespace and a `<System>` block, times 0.98.

### JSON (`winevt-json`)

- **Shape:** one object per line, as written by `Get-WinEvent | ForEach-Object { $_ | ConvertTo-Json -Compress }`.
- **Parsing:** the JSON Lines parser with the event's fields.
  - Time from `TimeCreated`: `/Date(ms)/` (an offset suffix does not change the instant) or RFC 3339 (PowerShell 7).
  - Severity from `Level` on the Windows scale. `LevelDisplayName` is localised and stays an attribute.
  - Component from `ProviderName`, message from `Message`, process and thread from `ProcessId` and `ThreadId`.
- **Detection:** lines with `ProviderName`, `TimeCreated` and `Id`, times 0.99; `jsonl` then scores 0.75.

## Consequences

- An export from a Windows machine can be investigated, compared and merged with the other sources: times are UTC.
- The parsers stay format-local: no change to the framing, which other formats share.
- **Not done:**
  - reading `.evtx` directly (binary, and would need a dependency);
  - the default output of `ConvertTo-Json` (one pretty-printed array over many lines);
  - rendering messages of non-rendered exports (needs the provider's message tables);
  - a corpus incident in these formats.

## Rejected alternatives

- **An XML parsing crate:** the export's structure is fixed and flat; a scanner for the few elements used keeps the dependency list as it is (ADR-0008).
- **A record separator in the framing** (split lines at `</Event>`): every backend would share the change. Reassembling segments in the parser is local, and the FFmpeg backend could use it too.
- **`LevelDisplayName` for the severity:** it is translated ("Informations" on a French system); the number is not.
