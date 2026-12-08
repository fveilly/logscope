# Claude Code hooks spike (M0)

Goal (spec section 16, M0): check on a real Claude Code version what the documentation states about hooks, before designing the transparent mode (M6.1). Reference platform: Linux, `Bash` tool. Windows and the `PowerShell` tool are recorded for information, for M6.2.

## Assumptions to check

Taken from the hooks reference re-read on 2026-11-30 (spec section 11.5).

| # | Assumption | Method | Result |
|---|---|---|---|
| H1 | Hooks receive `session_id`, `cwd`, `transcript_path`, `permission_mode`, `tool_use_id`, `tool_input` | Read `out/events.jsonl` | to record |
| H2 | The Bash `tool_input` contains `command`, `description`, `timeout`, `run_in_background` | same | to record |
| H3 | The Bash `tool_response` contains `stdout`, `stderr`, `interrupted`, `isImage` (and possibly other fields) | same | to record |
| H4 | `updatedInput` in PreToolUse rewrites the executed command | `echo LOGSCOPE_SPIKE_REWRITE` must print `REWRITTEN_BY_HOOK` | to record |
| H5 | Permission rules are evaluated on the rewritten input | `deny` rule on `echo REWRITTEN_BY_HOOK*`: the rewritten command must be refused | to record |
| H6 | `updatedToolOutput` in PostToolUse replaces the output the model sees, for Bash | `echo LOGSCOPE_SPIKE_REPLACE`: the model must see `[replaced by logscope hook-probe ...]` | to record |
| H7 | A value outside the schema is silently ignored | `hook-probe post-noschema`, which removes `interrupted` | to record |
| H8 | `PostToolUseFailure` receives `error` and can only add context | failing command (`exit 3`) | to record |
| H9 | Large output: size received by the hook vs full output; possible externalisation by the host | `fixture-cmd flood --bytes 41943040` | to record |
| H10 | Interruption: content of `tool_response` after an interrupted command | `fixture-cmd slow --lines 100`, then interrupt | to record |
| H11 | A stdio MCP server receives no `session_id`; `CLAUDE_PROJECT_DIR` is set | log the MCP server's environment (`LOGSCOPE_LOG=info logscope mcp`) | to record |
| H12 | Order and conflicts: two PreToolUse hooks rewriting the same input | `hook-probe pre` and `hook-probe pre-alt` in two matchers; `pre-alt` rewrites to `REWRITTEN_BY_SECOND_HOOK` | to record |

## Setup

1. Build the probe: `cargo build --release -p hook-probe -p fixture-cmd`.
2. Copy `settings.example.json` into `.claude/settings.local.json` (not versioned), replacing `ABSOLUTE_PATH_TO_REPO` with the repository path.
3. Restart the Claude Code session so that the hooks are loaded.
4. Run the test commands of the table, then read `spikes/hooks/out/events.jsonl` (not versioned: it can contain command outputs).
5. Remove the configuration at the end of the spike.

The probe only acts on commands containing `LOGSCOPE_SPIKE_REWRITE` or `LOGSCOPE_SPIKE_REPLACE`, never makes a permission decision and always exits with code 0. It does, however, log **every** Bash/PowerShell command and its output while it is active.

## Results

To be filled in `spikes/hooks/RESULTS.md`: Claude Code version, OS, tool (`Bash`/`PowerShell`), anonymised excerpt of the received inputs, verdict per assumption, consequences for M6.1.
