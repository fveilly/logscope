# ADR-0034: Cargo JSON messages, CMake, Ninja and javac (M10e, part 3)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 11.4, 16 (M10e); ADR-0024, ADR-0031, ADR-0032, ADR-0033

## Context

M10e lists Cargo/Rust, GCC/Clang, MSVC, Gradle and CMake/Ninja diagnostics. ADR-0032 covered rustc's human output, GCC/Clang and MSVC. The rest was checked on real outputs captured on Windows:

- **Cargo 1.100, `cargo build --message-format=json`:**
  - one JSON object per line on stdout, with a `reason`;
  - `compiler-message` carries rustc's diagnostic: `level`, `message`, `code` (with the full explanation text), `spans` (`file_name`, `line_start`, `column_start`, `is_primary`), `children` and `rendered` (the human text);
  - `compiler-artifact`, `build-script-executed` and `build-finished` (`success`);
  - package ids are `path+file:///C:/work/rsw#app@0.1.0`, or `...util#0.2.0` when the name is the last path segment;
  - `cargo::warning=` lines from build scripts and `Compiling` lines go to stderr, not to the JSON stream;
  - lines are long (2 to 3 KB for an error with its explanation).
- **CMake 4.1:**
  - `CMake Warning at CMakeLists.txt:7 (message):` and `CMake Error at CMakeLists.txt:8 (find_package):`;
  - then the message indented by two spaces, blank lines between its paragraphs and two after it;
  - `--` status lines around them.
- **Ninja (Visual Studio 18), building with MSVC:**
  - `[1/4] Building CXX object ...` progress lines;
  - `FAILED: CMakeFiles/core.dir/core.cpp.obj ` (trailing space), then the failed command on one line, then the compiler's output (CRLF, while Ninja's own lines are LF);
  - `ninja: build stopped: subcommand failed.`
- **javac 26:**
  - `Main.java:7: error: cannot find symbol`, then the source line, a caret line and indented `symbol:` and `location:` lines;
  - `Note: ...` lines and an `N errors` count.

Gradle is not installed here, and installing it means a download that was not approved. Its output is not handled yet.

A pure OTLP Collector file (no foreign line) fell back to text: `jsonl` scored 0.97 and `otlp` 0.99, under the 0.15 margin. Cargo JSON messages would have had the same problem.

## Decision

### Cargo and rustc JSON messages (`cargo-json`)

- **One event per line**, the line reassembled when the framing cuts it into segments.
- **Diagnostics** (`compiler-message`, or a bare rustc `--error-format=json` object with `"$message_type":"diagnostic"`):
  - message: `rendered` (the same text as the human output), else `message`;
  - severity from `level`: `error` is an error, `error: internal compiler error` is fatal, `warning` is a warning, `note`, `help` and `failure-note` are info;
  - component: the primary span's file;
  - attributes: `diag.file`, `diag.line`, `diag.column`, `diag.code` (`E0425`, `dead_code`), `diag.tool` (`rustc`), `cargo.target`, `cargo.package`.
- **Other messages:**
  - `compiler-artifact` is `compiled <target> (<kind>)`;
  - `build-script-executed` is `build script of <package> executed`;
  - `build-finished` is `build finished` or, as an error, `build failed`, with `cargo.success`;
  - the target or package is the component.
- **Other lines** (a program's output under `cargo run`) are unparsed.
- **Detection:** 0.99 times the share of lines that are Cargo messages or rustc diagnostics.

### Generic JSON Lines yields to specialised backends

The `jsonl` probe scores 0.75 instead of 0.97 when every JSON object is an OTLP document (`resourceLogs`) or a Cargo message, as it already did for journal, Docker and Windows event entries. A registry test checks that pure OTLP and pure Cargo lines select their backend.

### CMake, Ninja and javac in `diagnostics`

- **javac:** the GCC header form without a column already matches; a `.java` file sets `diag.tool` to `javac`. The source, caret and indented detail lines join the diagnostic.
- **CMake:**
  - header `CMake <label> at <file>:<line> (<command>):`, `CMake <label> in <file>:` or `CMake <label>: message`;
  - a label containing `Error` is an error, one containing `Warning` (also `Warning (dev)`, `Deprecation Warning`) is a warning;
  - the command is `diag.code`, the file and line are the location, `diag.tool` is `cmake`;
  - indented lines and blank lines join the message, which keeps its header line.
- **Ninja:**
  - `FAILED: <outputs>` is an error joined with the command line after it;
  - `ninja: error:`, `ninja: warning:` and `ninja: build stopped:` are errors or warnings;
  - `[n/m]` progress lines stay unparsed but count as build lines in detection;
  - the compiler output that follows is read by its own header form (MSVC here).
- **Messages:** trailing blank lines are left out of a diagnostic's message (they stay in its raw bytes).

### Preview size (M10 acceptance)

- **Cargo JSON:** `logscope run` on the real two-error fixture must print at most 80% of the raw bytes (`run_capture.rs`). Measured: 1,493 bytes for 6,299 raw (24%), both errors shown with their rendered text.
- **CMake and Ninja:** they share the `diagnostics` backend and its 40-error test (ADR-0032); their fixtures are shorter than a preview.

## Consequences

- `cargo build --message-format=json`, the form tools and editors use, is read with locations and codes instead of as opaque JSON.
- A CMake configure failure and a Ninja build failure give located error events; the failed Ninja step keeps its command line.
- OTLP Collector files without foreign lines are detected again.
- **Not done:**
  - Gradle (`> Task :app:compileJava FAILED`, `* What went wrong:`, Kotlin's `e: file:///...` lines): needs a real output first (done in ADR-0035);
  - Make lines (`make: *** [...] Error 1`): no real output here;
  - Cargo's `--message-format=json-render-diagnostics` and test JSON (unstable).

## Rejected alternatives

- **Reading Cargo JSON with the `jsonl` mapping options:** the location is nested in a span array chosen by `is_primary`, and the useful message is `rendered`; a mapping cannot express it.
- **Dropping the `explanation` text of codes:** the raw bytes must stay intact; the message uses `rendered`, so the explanation never reaches a preview.
- **A separate CMake/Ninja backend:** their lines interleave with the compilers' diagnostics in one build log; one backend reads the whole log.
