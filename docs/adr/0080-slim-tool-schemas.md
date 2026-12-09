# ADR-0080: Slim tool schemas and a core tool set (M13.3)

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 10.1, 15.2.3 (M13.3); ADR-0015, ADR-0079

## Context

After ADR-0079 the `logscope` condition of the agentic benchmark took a median of 6 turns, but each session still wrote about 24,000 tokens to the prompt cache, against about 16,000 for `native` and `grep`. The transcripts show where: the first request costs about 480 tokens more than `grep` (server instructions and deferred tool names), and the request after `ToolSearch` writes about 7,000 tokens, the schemas of the tools it loaded. In 16 of 18 sessions the model loaded six or seven tools, mostly with `rank_components` and `close_investigation`, though no session called either. Those schemas are then read from the cache in every later turn.

## Decision

- The server rewrites each tool's input schema once, at start, dropping what tells a client nothing: `$schema`, integer `format`s, `minimum: 0`, null or empty defaults, and the `null` alternative of optional fields (leaving a field out means the same). Types, enums, required fields, `additionalProperties` and descriptions stay. The server does not validate calls against the schema (parameters are deserialized), so the change cannot refuse a call that was accepted.
- The server instructions name the four tools most investigations need (`open_investigation`, `search_events`, `timeline`, `read_evidence`) and ask a client that defers tool schemas to load these four together before the first call; the others are described as needed only for some questions, and `close_investigation` as optional.
- `queries` items also take `attributes` and `target`, which the model used in them.
- A `timeline` call with a cursor but no anchors is refused with a message saying to repeat the first call's anchors, source and filters (the cursor continues that call).
- Shorter `inspect` description (its `view` parameter lists the views) and `max_tokens` description.
- An event id written `offset:line`, as read from a row, designates the event when the investigation has one source: a prefix shorter than 12 characters cannot be a snapshot prefix.

The tool list goes from 20,098 to 16,614 bytes; the four core tools take 10,377. Besides two optional fields of `queries` items, these are descriptions and schema metadata: compatible under [api.md](../api.md).

## Consequences

- The smoke test's bound on the tool list goes down from 20,500 to 17,000 bytes.
- Measured in two reruns of the `logscope` condition, before and after the loading sentence, the `queries` fields and the cursor message ([report](../benchmarks/2026-12-09-m13.3-slim-schemas.md)); all 36 answers correct. The request after `ToolSearch` wrote about 4,200 to 4,300 tokens instead of about 7,900 in both. Cost per correct diagnosis was 0.142 and 0.156 USD (0.149 together, against 0.156 before): the saving has the expected size but is within run-to-run variation. Without the loading sentence four sessions skipped `ToolSearch` and guessed parameter names (15 errors); with it every session loaded the schemas first (6 errors).
- `docs/api/mcp-tools.json` no longer shows integer formats or empty defaults; the descriptions keep the meaningful defaults and ranges.

## Rejected alternatives

- Moving the merged-timeline parameters into a nested object: smaller, but it renames parameters, an incompatible change.
- Splitting rarely used views into separate tools: more names in every session's deferred list and more `ToolSearch` choices for the same content.
- Trimming the Skill: it was not invoked in the benchmark sessions, so its size did not count there.
