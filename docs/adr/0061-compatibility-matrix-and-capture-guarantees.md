# ADR-0061: Compatibility matrix and capture guarantees tested without the host (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 11.5, 15, 16 (M13); ADR-0007, ADR-0012, ADR-0016

## Context

The last M13 item asks to "publish the Claude/hooks/OS version matrix and real token measurements per active scenario when available" and to "test permissions, status preservation, retention, fallback and absence of double execution".

What existed:

- **Platforms:** CI on Linux x86_64 and Windows x86_64. The release workflow also cross-builds Linux aarch64, which nothing runs.
- **Claude Code:** no session has run the plugin. The hooks spike (`spikes/hooks/README.md`, assumptions H1 to H12) was written but never run, so every result is still "to record".
- **Tokens:** the M8.1 report measured bytes for five active scenarios. Real token counts need a tokenizer (ADR-0012), and the usage Claude Code reports needs live runs.
- **Tests:** `hooks.rs` checked each handler's answer, and `run_capture.rs` checked exit codes. Nothing checked:
  - a full `wrap` round trip, counting how many times the command ran;
  - the fallback over every handler, configuration and malformed input;
  - every permission mode;
  - the capture retention of `logscope run`.

## Decision

### Matrix

`docs/compatibility.md` publishes:

- **Operating systems:** what is built, tested in CI and released for each, with Linux aarch64 marked as built only and macOS as not targeted.
- **Claude Code:** each plugin part, what it relies on, what is tested without the host and which spike assumptions it waits for. The table of validated versions is empty.
- **The validation procedure:** install, MCP tools and Skill, the hooks spike, then token measurements. A version enters the table only after it passes.
- **Token measurements:** the measured bytes with estimated tokens (bytes / 3), and the two measurements still missing.

No version is declared before it is validated: a guessed minimum would be an announcement of a feature that is not ready (spec section 16, M13 dependencies).

### Tests without the host

`crates/logscope-cli/tests/capture_guarantees.rs` runs the real binaries. Claude Code is replaced by the hook payloads it sends, and the user's Claude settings by a temporary `CLAUDE_CONFIG_DIR`.

- **No double execution:** `fixture-cmd count` appends one line to a file at each execution. The test calls the `wrap` hook, runs the rewritten command, then the success and failure hooks and `observe` on its output, and checks one line per command. A wrapper whose capture cannot be recorded fails with 125 before the launch, and the file stays empty.
- **Exit status:** the wrapped command exits with 0, 3, 101 and 255, and `logscope run` returns the same code.
- **Fallback:** six malformed inputs, four configurations (an invalid one included) and the three events. Each answer exits with 0 or 1, never 2. Exit 1 comes with empty stdout, and no answer holds a permission decision.
- **Permissions:**
  - In `default`, `acceptEdits`, `plan` and `bypassPermissions`, `wrap` rewrites the command, keeps the other input fields and adds no decision.
  - It leaves `auto`, background runs and commands under a deny or ask rule alone.
- **Retention:** rows of the capture registry are aged in SQLite.
  - At the next `logscope run` of the project, a capture past `retention_days` is deleted with its spool.
  - A recent one and another project's are kept.
  - With `0`, nothing is deleted.

## Consequences

- **The item is done on LogScope's side only.** The matrix is published with no validated version, and real token counts stay pending. M13's acceptance ("plugin validated on the declared client versions") needs the procedure to be run in a Claude Code session, which consumes model usage on the operator's account.
- **`observe` and `wrap` stay opt-in and unannounced** until spike H3 to H7 are confirmed on a version.
- **`fixture-cmd` gains a `count` mode,** and `logscope-cli` gains `rusqlite` as a test dependency, already in the workspace.
- **What the host does is not tested:** a missing `logscope` on `PATH`, whether `updatedInput` and `updatedToolOutput` are applied, managed settings. `docs/compatibility.md` lists them.

## Rejected alternatives

- **Declaring the Claude Code version the hooks reference was read against:** reading the documentation is not validation, and the spike exists because the reference can differ from the behaviour.
- **Driving Claude Code from CI:** it needs an account and model usage, and its answers vary between runs. The host-free tests cover our side deterministically; the live procedure covers the host's.
- **Filling the token table with estimates as if measured:** estimates stay labelled as estimates until a tokenizer or the host's usage gives the real figure.
