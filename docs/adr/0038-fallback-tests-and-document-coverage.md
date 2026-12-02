# ADR-0038: Fallback tests for every backend, and document coverage in probes (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 5.1, 16 (M10); ADR-0030, ADR-0031, ADR-0033

## Context

M10 asks, for each backend, for "at least one realistic capture or fixture, an incident and a fallback test".

- Every backend already has fixtures with golden cases. Only some formats had a fallback case (syslog minority, mostly text).
- Line backends score the share of lines they recognise, so a minority of their lines among other text falls back to generic text (spec section 5.1).
- Three document backends scored the presence of markers only:
  - `junit`: 0.98 when the sample starts with `<` and holds `<testsuite` and `<testcase`;
  - `otlp`: 0.99 when it starts with `{` and holds `resourceLogs` and `logRecords`;
  - `winevt`: 0.98 times the share of `<Event>` elements with the namespace and a `<System>`.
- A text log that quotes one Windows event, or a JUnit report followed by a long build log, was therefore declared that format. A pretty-printed OTLP document with other lines inserted is no longer JSON, yet it was declared `otlp`, and its records were not read.

## Decision

### Probes of document formats

The probes of the document formats score the share of the sample their documents cover:

- **`winevt`:** bytes inside `<Event ...>...</Event>` elements, against non-blank bytes outside them (an element cut by the end of the sample counts as inside). This multiplies the existing namespace share.
- **`otlp`:** bytes of top-level JSON values that are valid JSON naming `resourceLogs`, against other non-blank text and invalid values. A value cut by the end of the sample counts when it names `resourceLogs`, because a large document exceeds the sample.
- **`junit`:** bytes up to the end of the root element (the last `</testsuites>` or `</testsuite>`), against non-blank bytes after it. Text between the elements stays inside: it is character data of the XML document, and the parser still reads every test case.

On the golden fixtures, only `otlp/collector.jsonl` changes, from 0.990 to 0.979, because it holds a deliberate foreign line.

### Fallback tests

`crates/logscope-core/tests/m10_fallback.rs` takes, for each backend, the fixtures its golden cases detect. It mixes them with prose of at least three times their lines and their bytes:

- **Interleaved:** each line of the fixture followed by prose. JUnit is left out, because the result is still one report (a separate test checks that it stays `junit`, and that a report followed by prose does not).
- **Surrounded:** the whole fixture with prose before and after it.

Every sample must fall back to generic text with a warning. At the time of writing, 17 backends were checked: 40 fixtures surrounded, and 38 interleaved (all but the two JUnit reports). A last test checks that every non-text probe scores 0 on prose alone.

## Consequences

- No backend is declared on content where its format is a minority, by lines or by bytes, so a quoted event, record or report in a text log stays generic text.
- A new backend with a detected golden case gets both fallback tests without a new test.
- **Not done:** corpus incidents for the M10 formats (renderers and noise in `tools/logscope-corpus`, which change the corpus checksums and benchmark numbers); the first four are in [ADR-0039](0039-m10-server-container-incidents.md).

## Rejected alternatives

- **Scoring documents by line share:** a Windows export is one line, and pretty-printed JSON and XML put few bytes on each line. Bytes measure how much of the sample the format explains.
- **Fully parsing XML in the JUnit probe:** a probe sample cuts most reports, and text between elements is valid XML anyway.
- **Mixing by lines only in the test:** for formats with long lines (a Windows export, an OTLP batch), a quarter of the lines can be most of the bytes, so the sample was not a minority.
