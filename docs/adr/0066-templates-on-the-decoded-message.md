# ADR-0066: Message templates are computed on the decoded message (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 6.2, 7.3, 8.6, 16 (M13.1); ADR-0009, ADR-0022, ADR-0063

## Context

A message template (`relevance.rs`: tokens holding a digit become `#`, words are kept, first 256 bytes) groups events in compact timelines, patterns, anomalies, comparison and the diversity of ranked search results. The index stores no message: each of these features re-read the event's raw bytes and computed the template on `raw[message_offset..]`, to the end of the record.

That is the message only for formats whose message is a verbatim tail of the record. Where a format decodes the message apart from the raw bytes (`decoded_message`), it is not:

- OTLP keeps the whole JSON record as its message range and decodes the body separately. Every record of i16 starts with the same resource prefix, so its first 256 bytes, and its template, were the same for every scored order: the `decision deny` scores folded into the `decision allow` group (i16:1007, a parser miss in the M13.1 classification).
- JSON Lines points the message offset at the encoded message string, so the fields after it (request ids, durations) entered the template.
- Windows events took the template of the XML record's first 256 bytes (provider and event id), not of the rendered message.

## Decision

- **Computed once, at indexing:** the index builder computes each event's template from `ParsedEvent::message_bytes()`, the decoded message when the format sets one and the message range otherwise, and stores it in a 14th column, `template` (u64).
- **Every user reads the column:** timelines, patterns, anomalies, comparison, ranking and search relevance key the stored template by component (and severity where they did). `anomalies` no longer reads the source at all.
- **A stable hash:** the stored template uses FNV-1a with a separator after each token, so its value does not depend on the Rust release. Keying by component stays in memory.
- **Index layout v3:** `INDEX_SCHEMA_VERSION` 3, magic `LSIX...\x03`. Cached v2 indexes are not read and are rebuilt on first use.

## Consequences

- The columns take 56 bytes per event instead of 48 (+8 for the template). Mapped columns are paged by the OS (ADR-0022), so resident memory grows only with the rows a command touches.
- Frozen benchmark ([report](../benchmarks/2026-12-07-m13.1-miss-classification.md#fix-templates-on-the-decoded-message)): i16:1007 is found by `rank-timeline`, `symptom-timeline` and `anomalies`; `rank-timeline` goes from 37/46 to 38/46 on development and stays at 16/20 on the holdout. No line is lost.
- i14 (Windows events) returns 12 to 32 % more bytes in four strategies, with the same recall: the 7036 messages of the Service Control Manager now form 13 templates (one per service and state) instead of one. The maintainer accepted this regression (ADR-0063 rule); the baseline records it. The JSON Lines incidents i06, h03 and h04 return fewer bytes.
- loghub grouping accuracy is unchanged on all 16 data sets, and LogChunks shows no regression on its 7,172 scores.
- Search still matches the encoded record: on OTLP, terms such as `stringValue` or `timeUnixNano` match every event. Recorded as a separate M13.1 item.

## Rejected alternatives

- **Pointing OTLP's message offset at the body string:** templates would still see the encoded string and the fields after it, and search would silently lose the fields before it.
- **Re-parsing each event at query time** (as display does): the parser runs once per row of every timeline, pattern and anomaly pass, which the section 15.3 query targets do not allow on large sources.
- **A 32-bit template:** 4 bytes per event saved, but collisions merge unrelated patterns silently, and `new pattern` anomalies and comparison depend on distinct templates.
- **Keeping `DefaultHasher`:** its algorithm may change between Rust releases, and the value is now stored in index files.
