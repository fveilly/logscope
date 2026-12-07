# ADR-0026: Merged timeline and clock alignment (M9, parts 3 and 4)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 4.2, 16 (M9); ADR-0003, ADR-0019, ADR-0025

## Context

An incident often spans several sources: the device's logcat and a server's JSON logs, two captures, a test runner and the service it drives. Reading them one after the other loses the order of events across sources. Merging them naively is wrong, because ADR-0003 never compares two clocks implicitly:

- logcat has no year and no time zone;
- a server logs in UTC;
- monotonic clocks start anywhere.

M9 asks for a timeline with several clock domains, alignment through anchors or identifiers with an uncertainty, and an explicit unaligned mode.

## Decision

### One clock per source

Each source is placed on the axis by its main clock: the clock domain (kind, clock, date or not, UTC offset) that most of its timed events use. Its other events are counted and left out:

- timed events of other clocks;
- untimed events.

### Alignment, with a stated justification

The first source sets the axis. Each other source gets an offset (aligned time = own time + offset) and an uncertainty from the first method that applies:

| Method | When | Offset and uncertainty |
|---|---|---|
| `explicit` | the user gives an offset; only between clocks of the same kind | as given; 0 |
| `anchors` | the user gives pairs of simultaneous events (one in the first source, one in this source) | median of the pairs' differences; half their interquartile range |
| `host_clock` | both sources are frozen segments of live sessions whose host clocks are known, one of them at least probed over SSH (amendment of 2026-12-07, ADR-0055) | the difference of the host clocks' offsets from this machine, plus the difference of the hosts' UTC offsets for local times; the sum of the probes' uncertainties, at least 1 ms |
| `utc` | both clocks are UTC | 0; the note says synchronisation is assumed, not checked |
| `ids` | at least 3 identifiers (ADR-0019 tokens, from redacted text) occur at most 3 times in each source | median of the differences of their first occurrences; half the interquartile range, at least 1 ms; refused beyond 10 minutes |
| `unaligned` | none of the above | the source is listed with the reason; none of its events is placed |

Identifiers logged on both sides are rarely simultaneous (a request is sent, then received). The offset then includes that latency, and its spread is the uncertainty, never hidden.

### Rows and order

Matching rows of the aligned sources inside the window (around any event of an aligned source, before and after) are sorted by aligned time. Each row gives:

- its source;
- its time in milliseconds from the first row of the window;
- its event id;
- the compact row (its own time stays in its own clock);
- `uncertain_order` when a neighbour of another source is closer than their combined uncertainty.

At most 2,000,000 rows are placed per call, with a warning beyond. Pages go up to 200 rows.

### Interfaces

- **CLI:** `logscope merge <source>...` takes 2 to 8 files or captures (`cap_<id>`, `cap_<id>:stderr`). The text header gives every source's clock and alignment.
  - Options: `--offset 2=+3.2s`, `--pair <id>=<id>`, `--no-ids`, `--around <id> --before --after`, `-t`, `-c`, `--severity-min`, `--limit`, `--start`, `--json`.
  - Per-source filters (part 4): `--filter 2:component=Api`, `--filter 2:severity=warn`, `--filter 2:term=timeout` replace the common filter of that field for that source only.
- **MCP:** `timeline` with `sources` (labels; the first sets the axis), `offsets_ms`, `pairs`, `align_by_ids`, `source_filters` (label -> `components`, `severity_min`, `terms`) and the usual filters. The first anchor, if any, centres the window. The rows are raw (no grouping), paged by cursor and marked as seen. Without `sources`, `timeline` is unchanged; no tool is added.

## Consequences

- A cross-source sequence can be read in order, with the reason two clocks were merged and how far the order can be trusted.
- Two local clocks are never merged without a reason: two logcat files of the same device need `--offset 2=0`, which says so.
- Not done:
  - grouping of repetitions in the merged view;
  - a drift between clocks (one offset per source);
  - aligning by pairs between two sources neither of which is the first.

## Rejected alternatives

- **Merging every source on its displayed time:** a logcat local time and a UTC time would interleave hours apart without notice.
- **Aligning by the first event of each file:** captures rarely start at the same moment (ADR-0025's i05 incident starts after the crash).
- **Least-squares fit of the identifier pairs:** the median and the interquartile range resist the outliers (a retried request, an id reused much later) that a mean would follow.
- **A new MCP tool:** `timeline` already pages events in time order; `sources` makes it merge.
