# ADR-0068: The quality scorer credits multi-line rows and time coverage references (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 10.1, 16 (M13.1); ADR-0011, ADR-0060, ADR-0063

## Context

The frozen benchmark (ADR-0063) counts an essential line as found when a response covers it. The miss classification left two lines that the responses did show:

- **h01:20504:** the crash is one logcat event, lines 20503 to 20509 (a stack grouped by `group=stack`). Search and timeline show it as a compact row, whose message holds every line of the event, joined with `\n`. A compact row gives only the first line's number (ADR-0011), and the scorer credited only that line.
- **i05:3:** the incident is inconclusive: the capture starts at 10:16:30, after the reported 10:15 crash. Line 3, the first dated line, is the essential fact. `open_investigation` and `inspect view=overview` report the time coverage as times only, with no event reference, so no response could cover line 3 except a page that happened to show it.

The annotations are frozen and stay unchanged.

## Decision

- **Multi-line compact rows:** a compact row (search, timeline) credits its first line as before. Each later line of its message is credited to the following line of the event (first line + k) only when the text of that log line contains the message line. The scorer reads the essential lines' text from the incident's log at their annotated `byte_offset` and `byte_len`. The check keeps a message holding a newline inside a single-line record (a JSON string, for example) from crediting the next line of the file.
- **Time coverage references (product):** each clock's time coverage in the MCP source summary (`open_investigation`, `inspect view=overview`) adds `first_event` and `last_event`, references `[offset, line, time]` to its earliest and latest events. `first` and `last` keep their times, so the schema version is unchanged. An agent can read the event that starts or ends a capture directly.
- **Coverage credit only for inconclusive incidents:** a reference shows a line number and a time, not the text. On an inconclusive incident the capture boundary is the fact, so the scorer credits the coverage references there (`status = "inconclusive"`, i05 and i13). Elsewhere it does not: on i11, crediting `last_event` would have counted the final FATAL line as found by every strategy at open, from a reference that does not show its text.

## Consequences

- Frozen benchmark, every strategy: no line lost. Found now: i05:3 by every strategy, and h01:20504 by `rank-timeline` and the four naive-query strategies. Development: plus 1 line per strategy. Holdout: plus 1 for `rank-timeline` and the four naive-query strategies.
- Each `open_investigation` response grows by 89 to 103 bytes per source with timestamps (2,358 bytes for i05's). The baseline is updated with the new scores and bytes.
- h01 stays in the holdout. ADR-0060's rule forbids using a holdout result to change ranking, profiles, budgets or strategies. This change only corrects how the scorer reads a row the server already returned, and it applies to every incident; the server's behaviour on h01 is unchanged.
- The CLI's `inspect` overview JSON (`time_coverage`) is unchanged.

## Rejected alternatives

- **Adding the line range to compact rows:** it changes ADR-0011's columns and costs bytes on every row, for the scorer's benefit.
- **Crediting every line of the message without the text check:** a decoded message with newlines in a single-line record would credit lines the response did not show.
- **Crediting coverage references on every incident:** it counts the first and last events of every log as seen by every strategy, whatever their text.
- **Editing the annotations** (pointing i05's evidence at another line, or listing h01's range): the corpus is frozen (ADR-0063).
