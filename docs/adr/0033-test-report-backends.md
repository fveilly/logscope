# ADR-0033: Test report backends (M10e, part 2)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 11.4, 16 (M10e); ADR-0024, ADR-0031, ADR-0032

## Context

After builds, test runs are the commands `logscope run` captures most. Read as text, a `cargo test` failure is a list of unrelated lines: the failing test, its panic message and the summary counts are not linked, and nothing has a severity. M10e asks for Cargo test, CTest and JUnit reports that keep the original messages. The formats were checked on real outputs captured on Windows:

- **Rust test harness (rustc 1.100, `cargo test`):**
  - `test tests::broken ... FAILED` per test (`ok`, `FAILED`, `ignored`, `ignored, <reason>`);
  - a `failures:` section with one `---- tests::broken stdout ----` block per failed test, holding `thread 'tests::broken' (44708) panicked at src\lib.rs:17:9:` and the panic message;
  - the list of failed names, then `test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s`.
- **CTest 4.1:**
  - `2/4 Test #2: integration_fail .................***Failed    0.02 sec`, with `Passed`, `***Failed`, `***Timeout` and `***Not Run (Disabled)` outcomes (with ten tests or more, CTest pads the number: ` 1/12 Test  #1:`, read since [ADR-0042](0042-m10-build-test-incidents.md));
  - `33% tests passed, 2 tests failed out of 3`, then lists of failed and skipped tests.
- **JUnit XML (CTest `--output-junit`):**
  - pretty-printed with CRLF, attributes of `<testsuite>` on separate lines;
  - `<testcase name classname time status="run|fail|disabled">` with `<failure message="Failed"/>`, `<properties/>` and `<system-out>`;
  - the suite's `timestamp` is local time without a zone.

Maven Surefire, Gradle and pytest write the same schema with `<testsuites>` around several suites, `<error>` and `<skipped>` elements and failure text in CDATA sections. None of them is installed here: their fixture is written by hand to that schema.

## Decision

### Rust test harness (`libtest`)

- **Test lines:** one event per `test <name> ... <outcome>` line. The name is the component, the message is the line from the name, `test.outcome` is `passed`, `failed`, `ignored` or `bench`. FAILED is an error, other outcomes are info.
- **Failure blocks:** a `---- <name> stdout ----` (or `stderr`) header opens a block that runs to the next header, `failures:` or `test result:`. The block is one error event: the test name, then the captured output with the panic. The panic location is in `test.panic_file`, `test.panic_line` and `test.panic_column`.
- **Summary:** `test result:` is one event with `tests.passed`, `tests.failed`, `tests.ignored`, `tests.measured`, `tests.filtered_out` and `tests.seconds`; an error when FAILED.
- **Other lines** (`Compiling`, `running 4 tests`, the list of failed names) are unparsed events.
- **Detection:** needs a summary line, or at least two test lines. The score is 0.9 times 1.5 times the share of harness lines (tests, summaries, blocks, panics, `running`, `Running`, `Doc-tests`, `failures:`), at most 1.

### CTest (`ctest`)

- **Result lines:** one event per test. The name is the component; the message is `<name> <outcome> (<seconds> sec)`; `test.outcome`, `test.number` and `test.seconds` are attributes. `Failed`, `Timeout` and `Exception` outcomes are errors; `Passed` and `Not Run` are info.
- **Summary:** `N% tests passed, F tests failed out of T` is one event with `tests.failed` and `tests.total`, an error when a test failed.
- **Other lines** (`Start`, `Test project`, the lists after the summary) are unparsed.
- **Detection:** needs a result or summary line; the score is 0.9 times 1.5 times the share of CTest lines, at most 1.

### JUnit XML (`junit`)

- **Collection:** the whole report is collected (up to 64 MiB), like the Windows event and OTLP backends. Every `<testcase>` element is one event at its byte range. The scan skips comments and CDATA sections, so a `</testcase>` inside a CDATA section does not end the element.
- **Tiling:** the XML before the first test case joins it, the XML between two test cases joins the next one, and the XML after the last one joins it, so that events tile the file. Over-long lines are reassembled across segments: the events do not depend on the framing.
- **Outcome:** `error` and `failure` children are errors; a `skipped` child or CTest's `status="disabled"` or `"notrun"` gives `skipped`; otherwise `passed`. The outcome is the native severity.
- **Fields:**
  - component: `classname`, else the suite's name;
  - message: the test name, the failure's `message` attribute and the failure text (CDATA unwrapped, entities decoded);
  - time: the enclosing suite's `timestamp`, a partial time (no zone), with `time.year`;
  - attributes: `test.name`, `test.outcome`, `test.seconds`, `test.suite`, `test.file`, `test.line`.
- **Detection:** an XML document with both `<testsuite` and `<testcase` elements scores 0.98.

### Preview size (M10 acceptance)

- **Test:** `logscope run --format libtest` on a `cargo test` output with 200 passing tests and two failures must print at most 80% of the raw bytes (`run_capture.rs`).
- **Measured:** 816 bytes for 7,746 raw (11%), the temporary file path included; the first errors are the summary and both failing tests.
- The CTest and JUnit fixtures are smaller than a preview; there the preview is printed in full as for any short output (ADR-0024).

## Consequences

- The `command-cargo-test` golden case, text until ADR-0032, is now read by `libtest`: its failing test, panic location and counts are fields.
- Search, ranking, comparison (ADR-0025) and evidence work on tests: a test that passes in one run and fails in another is a `new` error in the comparison.
- The `cargo test` outcome line of ADR-0024 is unchanged; it reads the same summary lines.
- **Not done:** Gradle and CMake/Ninja lines, rustc's JSON messages (`--message-format=json`), libtest's JSON format (unstable), and pytest, go test, jest and vitest console output (no real output fixtures yet).

## Rejected alternatives

- **One backend for all test runners:** their console formats share nothing but words; one backend per format keeps detection precise and each parser simple.
- **A full XML parser for JUnit:** the backend only needs the test case elements and a few attributes; a bounded scan that skips CDATA and comments handles the reports seen and adds no dependency.
- **Joining each passing test into the summary event:** passing tests stay events so that a comparison can find the test that started failing.
