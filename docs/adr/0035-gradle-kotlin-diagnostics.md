# ADR-0035: Gradle and Kotlin diagnostics (M10e, part 4)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 11.4, 16 (M10e); ADR-0032, ADR-0034

## Context

ADR-0034 left Gradle out until a real output was available. Gradle 9.9.3 (the current release, checksum verified) was run on Windows with Java 26 and `--console=plain`, stdout and stderr together:

- **A Java compile failure** (`gradle build`, `-Xlint:all`):
  - `> Task :app:compileJava FAILED`;
  - then javac's own output, with absolute Windows paths (`C:\work\gj\app\src\main\java\demo\Main.java:10: error: cannot find symbol`), LF line ends while Gradle's lines are CRLF;
  - then the failure report: `FAILURE: Build failed with an exception.`, `* What went wrong:` with the cause chain (`Execution failed for task ':app:compileJava' ...`, `> Compilation failed; see the compiler output below.`) and the whole compiler output again, indented by two spaces, `* Try:` with `> ` hints, `BUILD FAILED in 3s`, `1 actionable task: 1 executed`.
- **Two failed tasks** (`gradle build --continue`): each `> Task :a:compileJava FAILED` with its compiler output, `> Task :a:processResources NO-SOURCE` lines, then `FAILURE: Build completed with 2 failures.` and numbered failures (`1: Task failed with an exception.`, `-----------`, the same sections, a line of `=` after each).
- **A Groovy DSL error**: `* Where:` with `Build file '<path>' line: 6` before `* What went wrong:`.
- **A Kotlin DSL error**: Kotlin's own line first, `e: file:///C:/work/gk/build.gradle.kts:7:17: Unresolved reference 'greeting'.`, then a report with `* Where:` and `Script compilation error:` and the source line.

Test failures were not captured: a JUnit run downloads its libraries from Maven Central, which was not approved.

## Decision

All of this is read by the `diagnostics` backend, since Gradle's lines interleave with the compiler's in one build log.

- **Failed task:** `> Task :path FAILED` is an error with the task path as `diag.code` and `diag.tool` `gradle`. It stands alone: the compiler output after it is read by its own header form. Other `> Task :` lines and the `BUILD SUCCESSFUL` and `BUILD FAILED` lines stay unparsed.
- **Failure report:** `FAILURE: ...` opens an error event that runs to the `BUILD` line.
  - With numbered failures, each `N: ...` line opens the next event, so each failure is its own error; the `FAILURE: Build completed with N failures.` line is an event of its own.
  - The message is the text under `* What went wrong:` up to the next section (`* Try:`), the `=` line or the `BUILD` line; without that section it is the header line.
  - The location is the `* Where:` line: the quoted path is `diag.file` and the component, `line: N` is `diag.line`.
  - Lines inside the report (the repeated compiler output included) belong to it and never open diagnostics of their own, so the compiler errors are not counted twice.
- **Kotlin:** `e: <file>:<line>:<column>: message` is an error and `w:` a warning, `diag.tool` `kotlin`. A `file://` URI is read as its path (`C:/work/...` with a drive letter, `/home/...` otherwise).
- **Detection:** a `FAILURE:` or failed task line counts as a located diagnostic. The report's section lines (`* What went wrong:`, `* Where:`, `* Try:`), its `> ` lines, task lines and `BUILD` lines count as build lines. Each real output above scores 0.9 against 0.1 for text.

### Preview size (M10 acceptance)

`logscope run` on the real `--continue` fixture must print at most 80% of the raw bytes (`run_capture.rs`). Measured: about 940 bytes for 2,112 raw, both javac errors and the first failed task shown as first errors.

## Consequences

- A failed Gradle build gives one error per failed task, per compiler diagnostic and per reported failure, each with its location when Gradle or the compiler gives one.
- The report's message keeps the full cause chain, the repeated compiler output included: it is what Gradle wrote under `* What went wrong:`, and the raw bytes must stay intact.
- **Not done:**
  - Gradle test failures (`> Task :test FAILED`, `FooTest > bar() FAILED`): need a real output first, which means downloading JUnit;
  - Kotlin source (not script) compile output and the older `e: file.kt: (7, 17): message` form: not seen here;
  - javac's `[rawtypes]` lint categories as `diag.code`.

## Rejected alternatives

- **One event for the whole report, numbered failures included:** the second failure's message and location would be lost.
- **Reading the report's indented compiler output as diagnostics:** every compiler error would appear twice.
- **A separate Gradle backend:** like CMake and Ninja (ADR-0034), Gradle's lines interleave with javac's and Kotlin's; one backend reads the whole log.
