# Hooks spike results

- Date: 2026-12-07
- Claude Code: 2.1.335, headless (`claude -p`, `--output-format stream-json`), permission mode `default`
- OS: Windows 11 Home 10.0.26300; tool: `Bash` (the `PowerShell` tool was not exercised)
- Model: `claude-haiku-5-5`
- Setup:
  - two sessions with the probe of this directory configured through `--settings`, and `LOGSCOPE_SPIKE_OUT` set to a file outside the repository;
  - user settings left out with `--setting-sources project`;
  - session A loaded `plugin/` with the LogScope hooks off, which gave H11.
- Cost: 0.0084 USD for both sessions.
- H10 was run on 2026-12-08 in an interactive desktop app session (Claude Code 2.1.335, permission mode `auto`), with the LogScope hooks in `observe` mode and the probe logging `PostToolUse` and `PostToolUseFailure`. The command was `fixture-cmd slow --lines 3000`, stopped by the operator.
- H7 and H12 were run on 2026-12-08 in the same way, in one session with `claude-haiku-5-5` and the probe phases `pre`, `pre-alt` and `post-noschema` ([live report](../../docs/benchmarks/2026-12-08-m13.2-windows-live.md)).

## Verdicts

| # | Assumption | Verdict | Observed |
|---|---|---|---|
| H1 | Hooks receive `session_id`, `cwd`, `transcript_path`, `permission_mode`, `tool_use_id`, `tool_input` | **confirmed** | All six are present. Also `hook_event_name`, `tool_name`, `prompt_id`, `effort`, `scratchpad_dir`, plus `duration_ms` after the call. |
| H2 | The Bash `tool_input` contains `command`, `description`, `timeout`, `run_in_background` | **partly** | Only `command` and `description` arrived. `timeout` and `run_in_background` are absent when the model does not set them. |
| H3 | The Bash `tool_response` contains `stdout`, `stderr`, `interrupted`, `isImage` | **confirmed, with more fields** | Also `noOutputExpected`. A large output adds `persistedOutputPath` and `persistedOutputSize` (H9). |
| H4 | `updatedInput` in PreToolUse rewrites the executed command | **confirmed** | `echo LOGSCOPE_SPIKE_REWRITE` printed `REWRITTEN_BY_HOOK`. PostToolUse then received the rewritten `tool_input`. |
| H5 | Permission rules are evaluated on the rewritten input | **confirmed** | With `deny: Bash(echo REWRITTEN_BY_HOOK*)`, the call was refused: "Permission to use Bash with command echo REWRITTEN_BY_HOOK has been denied." |
| H6 | `updatedToolOutput` in PostToolUse replaces the output the model sees, for Bash | **confirmed** | The model received `[replaced by logscope hook-probe; original stdout was 22 bytes]` and nothing of the original. |
| H7 | A value outside the schema is silently ignored | **confirmed** (2026-12-08) | With the `post-noschema` probe, whose `updatedToolOutput` lacks `interrupted`, the model saw the original output and no error. |
| H8 | `PostToolUseFailure` receives `error` and can only add context | **partly** | `exit 3` gave `error` = "Exit code 3" plus "(Bash returned no output)", and `is_interrupt`. Adding context was not tried. |
| H9 | Large output: size received by the hook vs full output | **measured** | For 40 MiB on stdout, the host saved the full output to a file of its own and showed the model a `<persisted-output>` block with a 2 KB preview. PostToolUse received `stdout` cut to 29,999 characters, `persistedOutputSize` = 41,943,040, and the file path. |
| H10 | Interruption | **measured** (2026-12-08) | Stopping a running Bash call about 22 s in ended the process. Neither `PostToolUse` nor `PostToolUseFailure` was called. The model received only a rejection ("User rejected tool use"), with none of the output. |
| H11 | A stdio MCP server receives no `session_id`; `CLAUDE_PROJECT_DIR` is set | **partly** | `logscope mcp` logged `claude_project_dir_set=true`. The hooks also saw `CLAUDE_PROJECT_DIR`. The absence of `session_id` was not checked. |
| H12 | Order and conflicts between two PreToolUse hooks | **measured once** (2026-12-08) | Two matchers with the same command gave one call per tool use: identical hook commands are run once. With two different rewrites (`pre`, then `pre-alt`), both hooks ran in parallel and the command ran as rewritten by the second one declared. One run: the order is not shown to be stable. |

## Consequences for LogScope

- **`wrap` works as designed:** the rewrite is applied (H4) and deny rules apply to the rewritten command (H5).
- **`observe` replaces the output (H6), but it sees at most 30,000 characters** when the host persists a large output (H9):
  - its capture holds the first 30 KB, not the whole output;
  - the host keeps the full output in its own file anyway;
  - the host wraps the replacement in its `<persisted-output>` block.

  `observe` already reports completeness as unknown. *Since then, it imports the file named in `persistedOutputPath` after checking it ([ADR-0062](../../docs/adr/0062-first-live-validation.md)).*
- **`observe` answers must keep the full schema:** an answer without `interrupted` is dropped silently (H7), and LogScope's answers keep every field of the response.
- **Do not combine `wrap` with another rewriting `PreToolUse` hook:** only one rewrite is applied, and which one is not documented (H12).
- **An interrupted command leaves no capture under `observe`:** no hook runs after the stop (H10), so there is nothing to import or mark partial. The output is lost to LogScope as it is to the model. Under `wrap`, the wrapper is stopped with the command; a capture without its final manifest is listed as `interrupted` (not run live).
- **Still to run:** the probe on a Linux host.
