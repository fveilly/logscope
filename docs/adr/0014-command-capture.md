# ADR-0014: Explicit command capture (`logscope run`, M5.1)

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 4.2.1, 10.1 (`manage_captures`), 11.4, 16 (M5.1); ADR-0007, ADR-0008

## Context

Verbose commands (`cargo test`, `adb logcat -d`, build tools) flood the assistant's context when run through Bash. Section 11.4 specifies an explicit wrapper, `logscope run -- <program> <args>`, that captures the output, keeps the command's exit code, and prints a bounded preview, with captures attached to investigations through MCP. The MCP server itself never launches processes.

## Decision

### Execution (`logscope-process`)

- The program starts from its native argv (`std::process::Command`: `execvp`-like `PATH` resolution on Unix; on Windows the standard library's escaping, which refuses unescapable `.bat`/`.cmd` arguments), with the inherited working directory and environment and a closed stdin: interactive programs are out of scope.
- Two reader threads drain stdout and stderr in 64 KiB chunks into append-only spool files (`<state>/captures/<capture id>/{stdout,stderr}.log`, private directory), with one global receive sequence. Beyond the per-stream quota (`[capture] max_stream_bytes`, 1 GiB by default) bytes are still drained but discarded and the stream is marked partial with the missing range. A disk error marks the stream partial; draining goes on. The spool files exist before the launch: no command runs without its capture.
- Unix: the child leads its own process group (`process_group(0)`). A timeout or a cancellation (Ctrl-C or SIGTERM on the wrapper) sends SIGTERM to the group, then SIGKILL after `grace_ms`. Descendants that keep the pipes open after the child exits get the grace period, then their group is killed and the stream marked partial. *Amended 2026-12-08: this happens only while a process of the group or job is still alive. When none is left, the readers are only slow and get 5 more seconds, so a loaded machine no longer reports a complete capture as partial.* This is the only `unsafe` code of the workspace (`libc::killpg`), allowed by ADR-0008.
- Windows (until M6.2): only the child is killed; a descendant holding a pipe makes the capture partial after the grace period instead of blocking. Job Objects come in M6.2. *Amended 2026-12-01: replaced by a Job Object per command, see ADR-0017.*

### Exit code and outcome

The wrapper exits with the command's code; signal N gives `128 + N`, timeout 124 (as `timeout(1)`), cancellation 130. Reserved: 125 for a wrapper failure before the launch (configuration, registry, spool; the command does not run), 126 not executable, 127 not found. A failure after the command ran (indexing, registry update) never replaces its code: it is reported in the preview and the manifest. The manifest's `outcome.kind` is authoritative when a command itself returns 124 to 130.

### Manifest, registry, indexing

- A manifest with outcome `unknown` is recorded in the registry before the launch, the final one after: a crashed wrapper leaves a capture reported as `interrupted`. The final manifest is also written next to the spool.
- Manifest schema 1 gains optional fields (backward compatible): per stream `classification` (`text`, `binary`, `empty`), `backend`, `events`, `index_status`; per capture `format_hint`.
- Each stream is snapshotted (BLAKE3) and, if text, indexed with the command hint (`adb logcat` gives logcat) or `--format`. Binary streams are kept but not indexed.
- Captures belong to the project (`CLAUDE_PROJECT_DIR`, else the working directory, same key as the MCP server). Another project can neither see nor attach them.

### Preview

Bounded by the call target (configurable), redacted: capture id, command (redacted), outcome and exit code, completeness with its reasons, duration, and per stream bytes, classification, format, events, severities, main components, the first error events (relevance order) and the last lines. Text by default, `--json` for scripts. It is a presentation, never a byte-compatible copy of the command's stdout: not for pipelines.

### Attachment and budget

- MCP `manage_captures` (sixth tool): `list` (recent captures of the project), `status`, `attach`. Attaching registers each indexed stream as a source of the investigation; spool files are readable by the server only through this path (they are outside the allowed roots).
- `logscope run --investigation <id>` attaches directly and debits the preview from that investigation's budget. Unattached captures cost no investigation budget.

### Retention

`[capture] retention_days` (14 by default; 0 never) purges the project's older captures at the next run; `logscope captures purge --older-than <age>` purges on demand; `logscope captures list|status` inspect them (the CLI shows spool paths, MCP never does).

## Consequences

- The fixtures of M0 are reproduced byte for byte with the native exit codes (tests in `tools/fixture-cmd/tests/capture.rs`, through the binaries in `crates/logscope-cli/tests/run_capture.rs`). Overhead measured on Windows: about 35 ms per call for small outputs, 650 ms against 477 ms native for 40 MiB, previews of 0.7 to 4.2 KB ([report](../benchmarks/2026-11-30-m51-windows-capture.md)).
- The Unix-only paths (group signals, `128 + N`, descendant kill) compile in the Linux cross-check; their tests (`cfg(unix)`) run in Linux CI only. They have not been run on a Linux machine yet.
- Automatic wrapping (hooks) is M6.1; TTY, pipelines and shell builtins are not supported by `run` (closed stdin, no shell).

## Rejected alternatives

- Running through `sh -c`: shell parsing, injection, and permission rules that no longer match the command.
- An MCP tool that runs commands: the server never executes processes (section 10.1).
- Killing only the child on Unix: descendants (test runners, build daemons) would survive a timeout and keep the pipes open.
- The `nix` crate for signals: a larger dependency for one call.
