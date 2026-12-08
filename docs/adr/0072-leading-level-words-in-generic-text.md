# ADR-0072: Severity from a leading level word in generic text (M13.1)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 5.3, 16 (M13.1); ADR-0013, ADR-0063, ADR-0065, ADR-0071

## Context

The generic text backend gives a line a severity only when it recognises a header that starts with a timestamp (ADR-0013). Build and CI logs have no timestamps, but many of their lines start with a level word: `ERROR:`, `[ERROR]`, `error:`, `warning:`, or Python logging's `WARNING:root:`. These lines got no severity.

On LogChunks (ADR-0065), 909 of 936 development searches of `same-queries-warn` (`severity_min: "warn"`) returned nothing, and that strategy found 1 of 9,012 chunk lines.

## Decision

- **A line without a recognised header takes the severity of a leading level word.** Colour codes (`ESC [ ... m`) before the word are skipped, as Travis CI and many tools print them. Leading spaces are not skipped: an indented `error:` is usually a compiler's context line or part of a quoted output.
- **Accepted forms:**
  - `word:` followed by a space, a tab, a colour code or the end of the line;
  - `[word]` followed by a space, the end of the line or `:` (Maven, sbt);
  - an upper-case word followed by a space (`WARN  disk full`);
  - an upper-case word glued to `:` (`ERROR:root:...`, Python logging).
- **Accepted words:** the level words the headers already know (`severity_word`), 3 letters or more, in lower case, upper case or capitalised.
  - `fine`, `finer`, `finest` and `verbose` are not levels here: they are common English words.
  - Mixed case (`ErRoR`) is not a level word.
  - A capitalised word followed by a space (`Error handling ...`) is not a level word.
- **Only the severity changes.** `native_severity` keeps the word as written. The message stays the whole line and the raw bytes are unchanged, so search, templates and evidence are unchanged. The quality stays `fallback`, because no header was parsed. `header=none` turns the recognition off, as before.
- **Cache:** the text backend moves to version 3, so text indexes built before are rebuilt.
- **Fixture:** `tests/fixtures/text/ci-levels.log`, a synthetic CI log with each accepted form and with lines that only look like one.

## Consequences

- **Frozen corpus:** no change (330 scores identical). No incident uses the generic text format.
- **LogChunks development (rerun):**
  - `same-queries-warn`: 1 to 107 lines, and 1 to 30 incidents with at least one line. Searches returning nothing went from 909 of 936 to 742.
  - `symptom-timeline`: 1,491 to 1,629 lines, and 351 to 361 incidents with a line found.
  - `symptom-window`: 424 to 388 incidents with a line found (1,432 to 1,395 lines).
  - `rank-evidence`: 707 to 652 lines, and 270 to 256 incidents.
  - `symptom-rank`: 872 to 831 lines.
  - `rank-timeline`: 954 to 940 lines.
- **Why some strategies lose.** The losses come from strategies that prefer warnings and errors once they exist. `symptom-window` searches its symptom with `severity_min: "warn"` first. Before this change, that search always returned nothing, and the strategy fell back to the unfiltered search, whose first match was often in the labelled chunk. Now the filtered search finds a real error line that matches the symptom. Of the 36 incidents lost, 29 anchors are errors and 7 are warnings, for example a failed upload of test results after the build had already failed. The ranking strategies likewise show error events of the one `(none)` group before the chunk's plain lines. The new severities are correct; what moved is where these strategies look first.
- **Anomalies are unchanged** (449 of 468 development incidents still have none): activity anomalies need timestamps.
- Nothing is tuned on these results: the forms were fixed before the rerun, and the holdout figures are recorded only.

## Rejected alternatives

- **Skipping leading spaces:** an indented `error:` is usually a compiler's context line or a quoted output. Its level is the enclosing tool's, not the line's.
- **Stripping the level word from the message:** the message would stop matching the raw line, and templates would change for every line that has one.
- **Accepting any capitalised word followed by a space:** `Error handling is enabled` and `Warning lights` would become events with a level.
- **Single letters (`E:`, `W:` from apt, `E/` from logcat-like prints):** too many false matches in ordinary text.
