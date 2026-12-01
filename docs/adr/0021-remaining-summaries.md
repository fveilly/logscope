# ADR-0021: Summaries of what a search page leaves out

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 9.1, 9.3, 10.2; ADR-0011, ADR-0012

## Context

A search page is cut by its row limit or by the output budget, and `next_cursor` continues it. Before this decision, the agent only knew how many events matched (`stats.matched`). To decide whether the next page is worth its tokens, it had to fetch it. A count does not say what the cut events are: thirty more warnings of the component already seen, or one error of another component.

The idea comes from the elision markers of the caveman plugin (`engine/compressors/invariants.go`), which state facts computed over the dropped lines instead of a bare count, and never a partial list that reads as complete.

## Decision

- `search` already examines every match to give an exact `matched`. During the same scan it accumulates, for the matches after the page (file order) or after the page's positions (relevance order), a `Rest`: count, count per severity, count per component, and the first and last row in file order. No message is read for it.
- When the page shown is shorter than the query page (cut by the budget), the rows cut from the page are added to it. The summary therefore covers exactly what the cursor would return.
- `search_events` and `logscope search --json` add `remaining` next to `next_cursor` when something remains:
  `{"events": 37, "sev": {"E": 30, "W": 7}, "components": [["MediaCodec", 20], ["AudioTrack", 17]], "distinct_components": 2, "first": [offset, time], "last": [offset, time]}`.
  Text output adds `remaining: 37 event(s); E 30, W 7; 2 component(s): MediaCodec 20, AudioTrack 17; from <time> to <time>`.
- Every figure is exact. Components are listed by count, at most 5, with `distinct_components`, so a list shorter than the distinct count is visibly partial. Severity `none` counts events without a severity. Component names are redacted like rows and cut at 80 bytes.
- `first` and `last` are bounds in file order, also in relevance order; they say where the remaining events lie, not which comes next.

## Consequences

- One component remaining costs about 140 bytes (the MCP test's 32 pool warnings); five components with 80-byte names and every severity stay under about 700 bytes. Pages hold slightly fewer rows.
- The M3 reference test checks, for every query and page size, that each page's `Rest` equals the union of the following pages. The MCP tests check exact counts on limit-cut and budget-cut pages; the CLI test checks the footer.
- Timeline pages, component lists and other paged views are unchanged: their rows are already grouped or ranked summaries.

## Rejected alternatives

- Reading the remaining messages to summarise templates or numeric fields: it would cost a second pass over raw bytes for every page, and the columns already answer the question "is there anything different further on".
- An enumeration of every component: unbounded on noisy logs. A partial list without the distinct count would read as complete.
- A summary only when the budget cuts the page: a limit-cut page leaves the same question open.
