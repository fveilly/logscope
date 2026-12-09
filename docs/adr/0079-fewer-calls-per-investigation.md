# ADR-0079: Fewer calls per investigation (M13.3)

- Status: Accepted
- Date: 2026-12-09
- Spec: v0.4 sections 9.4, 10.1, 15.2.3 (M13.3); ADR-0015, ADR-0002

## Context

In the M13.3 full run ([report](../benchmarks/2026-12-09-m13.3-agentic-full.md)), LogScope cost 0.175 USD per correct diagnosis against 0.112 for `grep`, on development incidents. Each turn was cheaper (0.014 USD against 0.020), but a session took a median of 12 turns against 5.5 to 7, and every turn rereads the context. The extra turns came from:

- one query per call, where a `Bash` call chains about 3.4 searches and loops over both files of a pair;
- about 3 setup calls per session (`ToolSearch`, `open_investigation`, sometimes the Skill and `close_investigation`);
- 38 tool-call errors in 24 sessions, 1.6 per session, each one retried;
- 7 searches that matched nothing and were retried with wider filters.

## Decision

- `search_events` takes `queries`: several searches in one call, each item changing only the filters it gives (`source`, `terms`, `components`, `severity_min`, `order`, `limit`; the other filters come from the call). A search without `source` (nor `around`) runs on every source when the investigation has several; `source: "all"` does it explicitly. The result is a `batch` of complete results, one per search and source, at most 6, each with an equal share of the call's output target (at least 500 estimated tokens). A failing search returns its error body in its place. A cursor continues one search, without `queries`.
- `open_investigation` takes `search` (one query or a list) and returns its result as `search`, with an output target of 2,000 estimated tokens for it.
- A search that matches nothing returns `matched_without`: the exact number of matches with each restrictive filter (`around`, `components`, `severity_min`, `all_terms`, `terms`) dropped alone.
- Event ids also accept the source label in place of the snapshot prefix (`s1:1048576`), and a bare offset when the investigation has one source. Labels are not hexadecimal, so they cannot be mistaken for a prefix. `terms` accepts a single string.
- The tool descriptions and the Skill say to combine searches, and that `close_investigation` is optional.

Each search of a batch is debited, recorded and marked as seen as a separate call. Every result keeps the envelope of schema version 2; the changes are additive (a batch is returned only where a call used to fail or asks for one).

## Consequences

- A pair or a first look costs one call instead of two to four. The tool list grows from 18,177 to 20,098 bytes (`queries` and `search`, whose items take only `source`, `terms`, `components`, `severity_min`, `order` and `limit`), about 640 estimated tokens read from the cache in every turn, against about 0.014 USD for each turn saved. The smoke test's bound on the tool list rises from 18,500 to 20,500 bytes.
- A batch shares one call's output target, so each search shows fewer rows than alone; `remaining` and the cursors say what is left.
- `matched_without` runs up to five more counting searches when nothing matched: cheap next to a model turn.
- Measured on a rerun of the `logscope` condition ([report](../benchmarks/2026-12-09-m13.3-fewer-calls.md)): median turns 12 to 6, tool errors 38 to 9, cost per correct diagnosis 0.175 to 0.156 USD, all answers correct. Each remaining turn costs more (larger results), and the condition's fixed startup content is unchanged.

## Rejected alternatives

- A new batch tool: one more tool in every session's listing for what a parameter of `search_events` does.
- Coercing JSON-encoded strings (`"[12]"`) into arrays or numbers: a string parameter such as a regular expression could be misread; those errors came from calls made before the schema was loaded.
- Relaxing a filter automatically when nothing matched: the result would no longer answer the query asked; counts let the model choose.
