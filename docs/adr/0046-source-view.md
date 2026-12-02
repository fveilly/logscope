# ADR-0046: Source view in the CLI and MCP, the binary's revision, and no AST index yet (M11)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 10.1, 10.3, 13.3, 14, 16 (M11); ADR-0043, ADR-0044, ADR-0045

## Context

ADR-0043 to ADR-0045 find the statements that may have written a log line, but only as a library. The last M11 items ask to:

- "expose a source search view and references without returning whole files";
- "add an optional AST index if tests show the need".

The M11 acceptance also asks to "report when the code does not match the binary's version". Spec section 13.3 warns that the workspace code may differ from the binary that produced the log.

## Decision

### Where the view lives

- **MCP:** a `source` view of `inspect`, not a ninth tool. Section 10.1 keeps the tool list short and gives `inspect` typed options per view.
- **CLI:** a `logscope code` command, so the feature does not depend on Claude (section 16, Definition of Done).
- **Shared items:** both use `logscope_core::code::view`, like the other views. The same query gives the same items, the same redaction and the same byte cap.

### Inputs

Exactly one question per call:

| Input | Meaning |
| --- | --- |
| One event in `anchors` (MCP) | Locate its message, with its component as the tag and its severity as the level |
| `message`, with optional `tag` and `level` | Locate a message given by the client (MCP) or as the CLI argument |
| `literal` | Search a text as is (ADR-0043) |

- **Message:** only its first line is located. A stack trace or continuation lines follow it.
- **Roots:**
  - MCP: the project by default, or `paths`, which are directories under the allowed roots. A path outside them is refused with `PERMISSION_DENIED` before any file system access, as for log sources.
  - CLI: the current directory by default, or `--root` (repeatable).
- **Revision:** `revision` is the commit id or prefix of the binary that wrote the log, as 4 to 64 hexadecimal characters. Branch names and expressions such as `HEAD~1` are refused: resolving them would mean running or reimplementing Git.

### Output

- **Items:** references only:
  - locate: root, path, line, column, confidence, reasons, kind, call, API, level, tag, Git status, short blob id, a one-line excerpt of at most 240 bytes (ADR-0043) and the wrapper's definition;
  - literal: one item per file, with `[line, column, excerpt]` rows.
- **Never whole files**, nor full paths:
  - roots are named relative to the project (MCP) or the current directory (CLI), else by their own name;
  - files are named relative to their root.
- **Envelope:** `mode`, `roots` (name, short commit, branch), the resolution and the fragments searched (locate), counts and the bound reached.
- **Redaction:** paths, excerpts, calls, tags, branches and fragments go through the shared redaction. A secret in a source line is masked like one in a log line.
- **Budget:** the page goes through the per-call byte cap and is debited from the investigation (MCP).
  - At most 20 candidates (ADR-0044), or `limit` matching lines (literal).
  - There is no cursor; a narrower `paths` asks for less.

### The binary's version

Given `revision`, each root reports one of three states:

| State | When | Warning |
| --- | --- | --- |
| `matches` | Its `HEAD` commit starts with the revision | None |
| `differs` | Its `HEAD` commit is another one | "its code may differ from the binary" |
| `unknown` | It has no Git revision (not a working tree, or a working tree above the root, which is not read) | "cannot be compared with the binary's" |

- **Without `revision`:** each root still states its commit and branch.
- **Changed files:** in every case, a warning counts the candidates (or files) that are modified or untracked since their commit. The binary may have been built from other code, or from these edits.

### AST index: not added

- **The tests do not show the need.** The incidents' statements are mapped with lexical reading:
  - Kotlin templates;
  - Java concatenations and wrappers;
  - `ALOGx` with `PRId64`;
  - macro wrappers;
  - C++ streams.
- **The known gaps are not syntax problems:**
  - a message built in a variable lines before the call;
  - a tag constant in another file;
  - wrappers of wrappers.

  They need data flow or cross-file resolution, which a syntax tree alone does not give.
- **The cost is large:** a tree-sitter grammar per language is a large dependency to download and keep. The item stays open as an option, to be reconsidered when a failing case needs syntax.

## Consequences

- An agent goes from an event to the line of code in one `inspect` call. It is told when the lookup is ambiguous, and when the code read is not the code that ran.
- **Tests:**
  - MCP, end to end:
    - from an anchor event: `unique`, high confidence, tag and level from the event;
    - from a message with a contradicting tag: `weak`, `tag_differs`;
    - a literal under `paths`, with a secret in the excerpt that comes back redacted;
    - a revision on a directory without Git (`unknown`, with a warning);
    - no full path and no whole file in the response;
    - `PERMISSION_DENIED` outside the roots;
    - `INVALID_QUERY` for no question, two questions, a branch name, or a file given as a path.
  - CLI: a C++ `ALOGW` located from the current directory (text output), a literal in a named root (JSON), and the exit codes.
  - Core: revision states and syntax.
- **Not covered:**
  - roots inside a working tree whose `.git` is above them report no revision, since nothing above a root is read;
  - Python and other languages keep plain `other` candidates (Rust is mapped since [ADR-0047](0047-rust-logging-statements.md));
  - a binary's revision must come from the caller, because LogScope does not read it from the log.

## Rejected alternatives

- **A ninth MCP tool:** more tool context in every session, for a feature that is one view.
- **Returning the enclosing function or file:** the agent can read the few lines it needs with its own tools, under its own permissions. Whole files would cost budget and could carry secrets past the per-line redaction.
- **Resolving branch names or `HEAD~n` for `revision`:** it would need packed objects and history walking (or running `git`), and a branch name says nothing certain about the build.
- **Reading the binary's revision from the log automatically:** formats differ by product (build fingerprints, version strings). It is left to the agent, which can search the log for it.
