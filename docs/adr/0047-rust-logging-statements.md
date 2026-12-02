# ADR-0047: Rust logging statements (M11)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 13.3, 16 (M11); ADR-0044, ADR-0045, ADR-0046

## Context

Spec section 13.3 lists Rust among the language adapters of the source code awareness. Before this ADR, Rust files were kept as plain `other` candidates (ADR-0044).

LogScope itself is written in Rust, which makes it the natural "authorised repository" for the M11 acceptance. Its own log lines also show the main difficulty: `tracing` prints the event's fields after the message.

```text
2026-12-02T21:09:48.117108Z  INFO logscope_mcp: logscope MCP server starting on stdio claude_project_dir_set=false roots=1
```

## Decision

### Tokens (`code::statement`, `.rs` files)

- **Strings:**
  - `b"..."` and `c"..."`;
  - raw strings `r"..."`, `r#"..."#` and `br"..."`, whose backslashes stay text;
  - strings spanning several lines.
- **Escapes:** `\u{...}`, `\x..`, and `\` at a line end, which drops the next line's indentation.
- **Quotes:** a quote starts a char literal (`'x'`, `'\n'`, `'"'`) only when it closes one character later or holds an escape. Otherwise it is a lifetime or a label (`'a`, `'static`). Without this, `fn f<'a>(...)` would swallow parentheses and hide the calls.
- **Macros:** an identifier followed by `!(` is a macro call. `if !(...)` and the other keywords followed by `!(` are not.

### Logging macros

| API | Macros | Level |
| --- | --- | --- |
| `log` | `trace!` to `error!`, bare or as `log::...!`; `log!(Level::X, ...)` | The macro's name, or the `Level` argument |
| `tracing` | `tracing::trace!` to `tracing::error!`; `event!(Level::X, ...)` | The same |
| `print` | `println!`, `eprintln!`, `print!`, `eprint!` | None |
| `panic` | `panic!` | None |

- **Bare level macros:** `info!` and the others are counted as `log`, since the imports are not read. Both crates print the same way.
- **Formatters:** `format!` and `format_args!` pass their format string to the enclosing call.
- **Other macros:** `write!` and the like are `other` statements.

### Message templates

- **Format strings:** `{}`, `{name}`, `{0}`, `{:?}`, `{x:#06x}` and `{:>1$}` are holes, and `{{` and `}}` are braces. A `%` is plain text, since there are no printf conversions in Rust.
- **Fields after the message:** for `log` and `tracing`, the template ends with a hole, so the fields printed after the message still give a full match.
- **Searching:** a run of constant words holding `key=value` words is searched as is, and also cut before the first of them (its head). The run alone would find nothing in the code, because the fields are not in the format string. This applies to every language; it changes nothing for runs without such words.

### Tags

- **Explicit target:** `target: "..."` (a literal) in the macro's arguments.
- **Default target:** otherwise the module path, which is what `log` and `tracing` use by default and print as the component (`logscope_mcp`, `logscope_core::code::locate`).
  - **Crate name:** the `name` of the `[package]` table of the `Cargo.toml` above `src/`, with `-` as `_`. Without a manifest, the crate's directory name.
  - **Binaries:** `src/bin/x.rs` and `src/bin/x/main.rs` are crate `x`.
  - **Module:** the file's path under `src/`. `lib.rs`, `main.rs` and `mod.rs` name their directory's module.
  - **Outside `src/`:** files outside a `src/` directory under the root (integration tests, examples) get no tag.
- **Comparison:** a tag compares as before, and a `::` path matches its last part as a `.` name does (`logscope_mcp::state` and `state`).

### Wrappers

Rust wrappers (functions or `macro_rules!` that call a logging macro) are not looked up. Rust calls that are not logging calls stay `other` statements, without the wrapper searches of ADR-0044.

## Consequences

- **The repository's own start-up line** is located:
  - statement: `tracing::info!` in `crates/logscope-mcp/src/lib.rs`;
  - confidence `high`, tag `logscope_mcp` agreeing, resolution `unique`;
  - checked by a test on the workspace's sources, the M11 acceptance on an authorised repository.
- **Tests:**
  - tokens: raw strings, lifetimes and char literals, multi-line strings;
  - macros: levels, the `log` and `tracing` forms, `if !(...)`, `format!` inside a macro;
  - format strings: holes, braces, escapes, `%` as text;
  - module paths from manifests;
  - a fixture crate with a `tracing` event with fields, and a `log` event with an explicit target and a raw string. A `write!` with the same words is not a logging call.
- **Not covered:**
  - wrapper functions and `macro_rules!`;
  - `#[path]` modules and inline `mod x { ... }` blocks (their module path is the file's);
  - crate renames through `[lib] name`;
  - `tracing` spans, whose names prefix the message in some formats;
  - `#[instrument]`.

## Rejected alternatives

- **A Rust parser (`syn`):** it needs whole, valid files, and the lookup reads a window of lines. It would also add a dependency for what lexical reading already does on the tests (ADR-0046 keeps the AST index optional).
- **Telling `log` from `tracing` for bare macros by reading the imports:** both print the same way, and the API name is only informative.
- **Searching only the full run of a message with fields:** the fields are never in the code. A long run would only find copies of the log line (fixtures, documentation).
