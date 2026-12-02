# ADR-0032: Compiler diagnostics backend (M10e, part 1)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 2.1, 5, 11.4, 16 (M10e); ADR-0014, ADR-0024

## Context

Build output is what `logscope run` captures most. As generic text, a rustc error is a dozen unrelated lines without severity, and the preview shows the last lines of the build rather than its errors. M10e asks for compiler and test diagnostics that keep the original messages and their cause chains. The formats were checked on real outputs and in the compilers' manuals:

- **rustc 1.100 (through Cargo):**
  - a header `error[E0425]: cannot find value ...`;
  - then ` --> src\lib.rs:3:9`, source excerpts with a `|` gutter, and `help:` sub-diagnostics;
  - a blank line ends the block;
  - Cargo adds `Compiling` lines and summaries.
- **MSVC cl 19.44** (`/diagnostics:column`):
  - `t.cpp(3,16): error C2065: 'missing' : identificateur non déclaré`, then `note:` lines (`t.cpp(1,5): note: ...`);
  - the message is in the system's language (UTF-8, with a non-breaking space before `:` in French), and the code is not.
- **GCC** (manual, "Diagnostic Message Formatting Options"):
  - `../../src/demo.c:25:18: warning: ... [-Wformat=]`;
  - source lines with line numbers in a margin and a `|` gutter, caret lines;
  - context lines such as `demo.c: In function '...':`, and `note:` lines.
- **Clang** (Users Manual, "Formatting of Diagnostics"):
  - `test.c:28:8: warning: extra tokens at end of #endif directive [-Wextra-tokens]`, then the source and caret lines;
  - `-fdiagnostics-format=msvc` gives `t.c(3,11) : warning: ...`.

GCC and Clang were not run (not installed here); their fixture follows the manuals' examples.

## Decision

### One event per diagnostic (`diagnostics`)

- **rustc:** a header (`error`, `warning`, `note`, `help`, with an optional `[CODE]`) opens a block that runs to the blank line. The location comes from its ` --> file:line:col` line.
- **GCC and Clang:** a header `file:line[:col]: kind: message`, with an optional `[-Woption]` code. The source, gutter, caret and indented lines that follow join it.
  - Context lines (`In function`, `At top level`, `In file included from`) open the next diagnostic.
  - A `note:` line joins the diagnostic before it: the cause chain stays with its error.
- **MSVC:** a header `file(line[,col]): kind CODE: message` (or `) : ` from Clang). Following `note:` lines join it.
- **Fields:**
  - severity: fatal error is fatal, error is error, warning is warn, note and help are info; the kind is the native severity;
  - component: the file;
  - attributes: `diag.file`, `diag.line`, `diag.column`, `diag.code`, `diag.tool` (`rustc`, `gcc`, `msvc`);
  - message: the header's message to the end of the group.
- **Other lines:** `Compiling`, explanations, `make` lines, the file name cl echoes, and blank lines are unparsed events.
- **Detection:** only with at least one located diagnostic (a `-->` location or a header with a file), so log lines starting with `error:` never select it. The score is 0.9 times 1.5 times the share of diagnostic lines (headers, excerpts, context), at most 1.

### Preview size (M10 acceptance)

The M10 rule is that a command-output backend ships only if its preview is at least 20% smaller than the raw output.

- **Test:** `logscope run --format diagnostics` on a Cargo build with 40 errors must print at most 80% of the raw bytes (`run_capture.rs`).
- **Measured:** 1,575 bytes for 9,164 raw (17%), with the first errors listed.
- **Comparison:** read as text, the same build gives a 576-byte preview that lists no error at all. A smaller output is not a better one.

## Consequences

- The `logscope run` preview of a failed build lists its errors with file and line; search, ranking and comparison work on diagnostics rather than on lines.
- The `command-cargo-test` golden case (a `cargo test` output without diagnostics) stays text.
- **Not done (M10e part 2):**
  - test reports (Cargo test failures and panics, CTest, JUnit XML);
  - Gradle and CMake/Ninja lines;
  - rustc's JSON messages (`--message-format=json`).

## Rejected alternatives

- **One event per line with the severity of the header** (the text backend's approach): the excerpt, help and notes of an error would be separate events, losing the cause chain in timelines and evidence.
- **Selecting the backend on any `error:` line:** too many logs start lines with `error:`; a location is required.
- **Translating MSVC messages** or matching their text: the code (`C2065`) is the stable key, the message stays as written.
