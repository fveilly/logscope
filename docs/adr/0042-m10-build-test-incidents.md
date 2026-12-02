# ADR-0042: Corpus incidents in build and test formats, and padded CTest numbers (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 15.1, 16 (M10); ADR-0032, ADR-0033, ADR-0034, ADR-0039

## Context

ADR-0039 to ADR-0041 gave every M10 log and event export backend an incident. The build and test backends (`diagnostics`, `libtest`, `ctest`, `junit`, `cargo-json`) had none.

These outputs have no timestamps, and a JUnit report is an XML document whose test cases span several lines. The corpus tool's line count assumed one line per record.

While the CTest incident was being written, the result line was checked against `cmCTestRunTest::GetTestPrefix` (CMake master). CTest pads the test number on the left to `3 + digits(largest number)`. With ten tests or more, the line reads ` 1/24 Test  #1: unit_buffer ...`, with two spaces before `#`. The `ctest` backend looked for ` Test #` and missed every result line with a one-digit number in such a run.

## Decision

### Backend fix

- `ctest` reads `Test`, any run of spaces, then `#`. Its version is now 2, so cached indexes are rebuilt. A unit test covers ` 1/12 Test  #1:`.

### Corpus tool

- **Line numbers:** the renderer counts the line breaks inside a record. An inline record can then hold a multi-line XML element.
- **Outputs without time:** records are one millisecond apart, in output order. The clock is not printed.

### Incidents

| Id | Format | Question | Cause |
| --- | --- | --- | --- |
| `i17-gcc-missing-include` | `diagnostics` (GCC 12 behind CMake's Makefiles) | The gatewayd build fails since this morning's merge | `include/net/conn.h` uses `uint32_t` without `<stdint.h>`; GCC stops on `unknown type name 'uint32_t'` with its `did you forget to '#include <stdint.h>'?` note; make fails on `conn.c.o` |
| `i18-libtest-port-in-use` | `libtest` (`cargo test`) | Five server tests fail since the move to shared runners | The shared test server binds the fixed address 127.0.0.1:8080, already in use on the runner: `AddrInUse` (os error 98) |
| `i19-ctest-expired-cert` | `ctest` (`--output-on-failure`, 24 tests) | The nightly run fails with no code change | The local test server's certificate expired at `Nov 19 23:59:59 2026 GMT`; both TLS tests fail at the handshake (`certificate has expired`) |
| `i20-junit-default-locale` | `junit` (Maven Surefire report) | Three formatting tests fail since the CI image update | The JVM runs with the fr_FR default locale (`user.language=fr`, `user.country=FR`): decimal comma, French month abbreviations and grouping |
| `i21-cargo-json-patch-break` | `cargo-json` (`cargo build --message-format=json`) | The build fails though nobody pushed | The build resolves `kvshelf` 0.8.4, a patch release that renames a method: E0599 in `src/cache.rs` |

- **Distractors:**
  - i17: a `-Wsign-compare` warning and the OpenSSL 3 deprecation of `SHA256_Init`.
  - i18: an unused import and a migrations test running for over 60 seconds.
  - i19: a disabled test and a 48-second performance test.
  - i20: a disabled test and a slow test.
  - i21: an unused variable and a field never read.
- **Supporting evidence that rules out alternatives:**
  - i17: the library with the deprecation warning links.
  - i18: the one server test that starts no server passes.
  - i19: the same client over plain HTTP passes.
  - i20: the amounts computed as `BigDecimal` are right.
- **Evidence at event starts:**
  - Every annotated record starts where its backend starts an event.
  - A GCC diagnostic starts at its `In file included from` line.
  - A libtest failure starts at its `---- name stdout ----` block.
  - A JUnit test case starts right after the previous `</testcase>`. The report's header joins the first test case, so the header record carries the locale evidence and the first test case carries none.
- **Sources:**
  - The GCC hint follows `known-headers.cc`, and the OpenSSL note gives the real `sha.h` line (73 in OpenSSL 3.0).
  - CTest lines follow `cmCTestRunTest.cxx` (padding, `Start` lines) and the existing fixture (outcome and time columns).
  - The E0599 explanation is rustc's `E0599.md`, and the JSON key order is Cargo's, as in the fixtures.
  - Projects, hosts, paths and the `kvshelf` crate are invented.
- **Reference set:** 43 files.

## Consequences

- Twenty-one incidents. Every built-in format backend has one, except two:
  - `text`, the fallback, which the fallback tests of ADR-0038 exercise;
  - mapping files, which are user-defined formats with fixtures of their own.
- CTest runs with ten tests or more are parsed in full.

## Rejected alternatives

- **Annotating the GCC error line rather than its context line:** benchmarks match evidence by the event's first byte, and the event starts at `In file included from`.
- **A Gradle or pytest JUnit report:** Surefire is the report that carries the JVM's system properties, where the locale shows.
- **A real crate in the cargo-json incident:** a fabricated breaking release would be attributed to real maintainers.
