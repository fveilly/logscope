# ADR-0067: Search matches the decoded message and attribute values of structured records (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 5.1, 7.2, 16 (M13.1); ADR-0031, ADR-0030, ADR-0066

## Context

Search terms with the default target (`message_or_component`) or `message` matched the raw bytes from the event's message offset. For OTLP and Windows event XML, the message range is the whole record: the message is decoded apart (ADR-0066). So the field names and the encoding were searched too:

- on i16 (OTLP), `stringValue`, `timeUnixNano` and the resource value `production` matched all 1873 events, and `WARN` matched the `severityText` field;
- on i14 (Windows events), the element name `EventRecordID` matched all 256 events.

Re-parsing an event's raw bytes, as display does, cannot fix this for OTLP: a record's bytes start where the previous record ends, so they do not hold its resource and scope, and the parser gives back the raw piece.

## Decision

- **A flag per event:** a parser sets `search_fields` on events whose raw record is a structured document with field names (OTLP and Windows event XML records). The index keeps it as the high bit of the quality column (layout v4).
- **The search text of a flagged event:** its decoded message, then its indexed attribute values, one per line. The message and `message_or_component` targets match that instead of the raw bytes; `raw` still matches the record, and `component` is unchanged.
- **The backend computes the decoded message from the event's own bytes** (`FormatBackend::search_message`): the OTLP body found as the first `"body"` key of the event's bytes and decoded like the parser does; the Windows event's rendered `<Message>`, or its data as `name=value; ...`. The index keeps the backend that built it (`EventIndex::format`, set by `open_index`); an index without it searches the raw bytes as before.
- **Unchanged:** JSON Lines, whose message offset already points at the message string, and every other format.

## Consequences

- On i16 and i14, field names and encodings no longer match: `stringValue`, `timeUnixNano` and `EventRecordID` match 0 events; body words, attribute values (`production`, `psp-eu`) and rendered messages still match.
- Severity text is no longer a term (`WARN` matches 0 events on i16); the severity filter covers it.
- Attribute values longer than the indexed limit, and OTLP attributes beyond the 16 kept per record and resource, are not searched.
- A flagged event costs a decoding per searched row: on a 60 MB OTLP file (93,650 events, warm cache, 3 runs), a term search takes 0.13 s on the decoded text against 0.07 s with `--target raw`.
- Frozen benchmark: no score changes; i14 returns 520 fewer bytes in each of the three naive-query strategies, for the same recall.
- The reference scan of the M3 tests derives the same text from the parsed events (decoded message, indexed attribute values) on the OTLP and Windows event fixtures.

## Rejected alternatives

- **Re-parsing the event with the backend:** an OTLP record's bytes are not a document; the parser returns them as one unparsed event.
- **Pointing the message offset at the encoded body:** templates already use the decoded message (ADR-0066), and the offset feeds identifiers, evidence and values, whose behaviour would change on these formats for no search benefit; the end of the message is not stored either.
- **Storing the decoded messages in the index:** an extra section proportional to the messages, for formats whose message can be decoded from the event's bytes in microseconds.
- **Also matching attribute keys:** keys are the same on every event of a format (`service.name`, `data.TargetUserName`), which is the noise this removes; attribute filters already select by key.
