# ADR-0016: Transparent capture through Claude Code hooks (M6.1)

- Status: Accepted (validated live on Claude Code 2.1.335 on Windows, [ADR-0062](0062-first-live-validation.md), and 2.1.339 on Linux under WSL 2, [report](../benchmarks/2026-12-08-m13.2-linux-live.md))
- Date: 2026-12-01
- Spec: sections 11.5, 11.6, 16 (M6.1); ADR-0005, ADR-0014, ADR-0015

## Context

Explicit capture (`logscope run`, ADR-0014) needs Claude to choose the wrapper. Section 11.5 adds an opt-in transparent mode through Claude Code hooks: `observe` (replace a large Bash output after the fact) and `wrap` (rewrite an allowlisted command before it runs). The M0 hooks spike has not been run on a live host, so the design relies on the hooks reference as re-read on 2026-12-01: `updatedInput` replaces the whole tool input; deny and ask rules are evaluated on the input the hook returns; `updatedToolOutput` applies to built-in tools and an off-schema value is silently ignored; the Bash response has `stdout`, `stderr`, `interrupted`, `isImage`; `PostToolUseFailure` receives `error` and only adds context; exit 0 with one JSON object is parsed, exit 2 blocks, any other code is a non-blocking error; plugin hooks live in `hooks/hooks.json`.

## Decision

- **Handler**: `logscope hook pre-tool-use|post-tool-use|post-tool-use-failure`, declared in `plugin/hooks/hooks.json` for the `Bash` matcher with a 10 s timeout. It reads at most 64 MiB of input. It never exits with 2 and never returns a `permissionDecision`: it answers with one JSON object (exit 0), nothing (exit 0), or a non-blocking error (exit 1, reason on stderr). It never runs or re-runs the command.
- **Configuration** (user `config.toml` only; a project cannot enable it): `[capture] transparent_mode = "off" | "observe" | "wrap"`, default `off`, in which every handler returns nothing, even for malformed input. `[capture.thresholds]` (8 KiB or 200 lines) and `[[capture.wrap_candidates]]` (`program`, `args_prefix`; plain words, no path, never `logscope`), empty by default.
- **wrap** (`PreToolUse`): rewrites to `logscope run -- <command>` only when all hold: Bash tool; not `run_in_background`; not `permission_mode = auto` (the host may deny a call whose input changed after its review); the command parses as a simple command (plain words, single quotes, double quotes without `$`, backquote, backslash or `!`; no pipe, list, redirection, glob, `~`, comment, leading assignment or path in the program); its first words match a candidate; no deny or ask rule of the readable settings (user `~/.claude` or `CLAUDE_CONFIG_DIR`, project `.claude/settings.json` and `settings.local.json`) could match the original command, under a matcher that errs towards a match (bare `Bash`, globs, `:*` and trailing ` *`). A settings file that cannot be parsed is an error, never a rewrite. All other input fields are copied. Since the rewritten command is a simple command after a fixed prefix, the shell splits it exactly as the original.
- **observe** (`PostToolUse`): only for the documented response shape with `isImage: false`, and only above a threshold. The output is stored as a capture through the same path as `logscope run` (spool, manifest, index, preview), with outcome `unknown` and completeness `unknown` (or `partial` when interrupted), since the host may have truncated it. The response is copied and only `stdout` (the preview) and `stderr` (emptied, its content is in the capture and the preview) change; unknown fields are kept.
- **Wrapped commands**: `PostToolUse` never replaces their (already compact) output; it records the host session of the announced capture (`logscope capture cap_...`) in `host_associations`, for audit only and only for a capture of the same project. `PostToolUseFailure` adds a context note naming the capture and asking not to re-run the command to see its output.
- **Not implemented**: `SessionStart`, `SessionEnd` (retention already runs at each capture; 1.5 s is too short for a purge) and `UserPromptSubmit` (the Skill passes the goal to `open_investigation`; no prompt is stored). `PowerShell` is M6.2.
- **`logscope config permissions`** prints the prefixed allow rules matching the candidates (`Bash(logscope run -- cargo test:*)` for `Bash(cargo test:*)`) and the deny or ask rules that keep commands from being wrapped. It writes nothing.

## Consequences

- With the default configuration the plugin's hooks cost one short process start per Bash call and change nothing. Without `logscope` on `PATH` they fail as non-blocking errors.
- Whether the host applies `updatedInput` and `updatedToolOutput` as documented, and what the model then sees, is not proven: the hook tests (`crates/logscope-cli/tests/hooks.rs`) check our answers and a full wrap/run/failure round trip through the binaries, not the host. The M0 spike (`spikes/hooks/`) and the native Claude tests of M6.1 remain to be run before the mode is announced as compatible.
- Managed settings are not read, so `wrap` cannot honour an administrator's deny rules it cannot see; the documentation says not to use it there.
- An imported output may already be in the transcript or host telemetry: transparent mode is a context saving, not a confidentiality measure.

## Rejected alternatives

- `permissionDecision: allow` for wrapped commands: it would bypass the user's rules.
- Wrapping with a shell (`logscope run -- sh -c '<command>'`): every shell construct would become wrappable and the permission rules would see an opaque string.
- Importing outputs in `PostToolUseFailure`: the host does not let the hook replace them, so it would cost a capture without saving context.
- Searching the transcript for externalised outputs: section 11.5 forbids it.
