# ADR-0044: From a log message to its logging statement: templates, tags and wrappers (M11)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 13.3, 16 (M11); ADR-0043

## Context

ADR-0043 finds a literal in the source roots. A log line is not a literal of the code, though:

- its message mixes constant text with values (`Request failed url=https://... after 8000ms retry=1/3`), written by `$url`, `%d`, `{}` or a concatenation;
- its tag comes from a constant (`TAG = "Cronet"`, `#define LOG_TAG "MediaCodec"`);
- it is often written through a project wrapper (`Logs.warn(TAG, msg)`, `#define DRM_LOGE(...)`).

M11 asks for the mapping of messages, tags and logging wrappers in Kotlin, Java and C/C++.

## Decision

### Search (`logscope_core::code::locate`)

- **Fragments:** the message is split into words. A word is variable when it holds a digit, a URL or path, a quote or bracket, or more than 40 bytes. In `key=value`, `key=` is kept as constant.
- **Runs:** consecutive constant words form runs. Up to three runs of 8 bytes or more (with 4 letters or more) are searched, longest first, with the bounds of ADR-0043.
- **Fallback words:** when no run is found, the longest word of each run is searched instead. This covers concatenations: in `"pool " + name + " exhausted"`, the run `pool orders exhausted` is not in the code.

### Statement (`code::statement`)

- **Tokenizer:** a lexical reading of a window of 6 lines before and 12 after each match, for C-like languages:
  - strings, including Kotlin's `"""` and `${...}`;
  - comments, identifiers and punctuation.
- **Not a statement:** a match outside a string literal (a comment, an identifier) is dropped in Kotlin, Java, C and C++. Files of other languages are kept as `other` candidates without analysis.
- **Enclosing calls:** found by walking back from the literal over balanced parentheses. A formatter (`String.format`, `"...".format(x)`, `StringPrintf`, `StrFormat`, `sprintf`) passes the message to the call around it. A C++ stream logger (`LOG(ERROR) << ...`) is recognised from the statement's start.
- **Logging APIs and their levels:**

| API | Calls |
| --- | --- |
| `android.util.Log` | `Log`, `Slog` and `Rlog` `.v/.d/.i/.w/.e/.wtf`; `Log.println(priority, ...)` |
| `Timber` | Including a chained `.tag("...")` |
| `logger` | slf4j, Log4j, java.util.logging and spdlog style: a receiver ending in `log`/`logger`, a level method or `log(Level.X, ...)` |
| `ALOG` | `ALOGx`, `SLOGx`, `RLOGx` |
| `__android_log_print` | Also `__android_log_write` and `__android_log_vprint` |
| `LOG` | `LOG`, `PLOG`, `DLOG`, `VLOG` streams |
| `syslog` | |
| `print` | `printf`, `fprintf`, `println`, `System.out` and `System.err`, `std::cerr`, without a level |

- **Template of the message argument:**
  - string literals become text, with escapes decoded;
  - holes come from printf conversions (including `"%" PRId64`), slf4j `{}`, fmt `{...}` in C++, Kotlin `$name` and `${expr}`, and any other expression.
  - The whole message is matched against the template: `full`, or `partial` with how many of its texts (3 bytes or more) appear in order.

### Tags

- **Sources:** a literal argument, or a constant of the same file:
  - `TAG = "..."` in Java, Kotlin or C (`const char*`, `kTag[]`);
  - `#define NAME "..."`;
  - `Foo::class.java.simpleName`, `Foo.class.getSimpleName()`, and `javaClass.simpleName` (the file's name).
- **Per API:**
  - `ALOG` uses `LOG_TAG`;
  - Timber uses its chained tag, else the file's name (its debug tree uses the calling class);
  - a logger uses the name given to `getLogger` (a string, `Foo.class`, or `javaClass` as the file's name).
- **Comparison:** case-insensitive, and a qualified logger name matches its last part (`db.pool` and `pool`).

### Wrappers

- **Detection:** a call that is neither a known API nor a formatter is looked up as a project function or macro whose body (25 lines, or the macro's continuation lines) calls a logging API. The candidate then takes that API's name and level.
- **Where definitions are looked for:** in the same file first, then with literal searches for `fun name(`, `#define name(` and `void name(`. At most four names are looked up per message.
- **Tag of a wrapper call:**
  - when the inner call's tag is a parameter of the wrapper, the call site's argument in that position gives the tag;
  - otherwise the inner tag is resolved in the wrapper's file, or at the call site for a macro, which expands there.
- **Undefined `LOGV` to `LOGE`:** treated as native macros with `LOG_TAG` when their definition is outside the roots.

### Candidates

- **Fields:** file, line and Git status (ADR-0043); kind (`log_call`, `wrapper`, `other`); callee; API; level; tag; template match; tag and level agreement with the log line; and the wrapper's definition.
- **Order:** template match first, then tag agreement, level agreement, then logging calls before other statements.
- **Limits:** at most 20 candidates, and the time bound covers the whole lookup. Confidence levels and the handling of ambiguous matches are the next M11 item.

## Consequences

- Tests cover the incidents' messages:
  - a Kotlin `Log.w` with a tag constant and a `$` template;
  - a Java wrapper forwarding the call site's tag;
  - `ALOGW` with `PRId64` and `LOG_TAG`;
  - a `#define` wrapper around `__android_log_print`;
  - a Chromium-style `LOG(ERROR) <<` stream.
- A test assertion containing the same text ranks after the logging call, and a comment is ignored.
- **Not covered:**
  - messages built far from the call (a variable assigned lines before);
  - tag constants in other files;
  - wrappers of wrappers;
  - generated code;
  - languages other than Kotlin, Java, C and C++. Their matches stay `other` candidates.
- **Not done:** exposure through the CLI and MCP (the source search view).

## Rejected alternatives

- **Searching the whole message:** values make it absent from the code.
- **A regular expression per API on the matched line:** calls span lines, formats are split by macros and concatenations, and the tag sits in another argument.
- **A tree-sitter parser now:** a large dependency per language. The spec adds an AST index only if tests show the need (next item but one).
