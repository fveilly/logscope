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

## Verdicts

| # | Assumption | Verdict | Observed |
|---|---|---|---|
| H1 | Hooks receive `session_id`, `cwd`, `transcript_path`, `permission_mode`, `tool_use_id`, `tool_input` | **confirmed** | All six are present. Also `hook_event_name`, `tool_name`, `prompt_id`, `effort`, `scratchpad_dir`, plus `duration_ms` after the call. |
| H2 | The Bash `tool_input` contains `command`, `description`, `timeout`, `run_in_background` | **partly** | Only `command` and `description` arrived. `timeout` and `run_in_background` are absent when the model does not set them. |
| H3 | The Bash `tool_response` contains `stdout`, `stderr`, `interrupted`, `isImage` | **confirmed, with more fields** | Also `noOutputExpected`. A large output adds `persistedOutputPath` and `persistedOutputSize` (H9). |
| H4 | `updatedInput` in PreToolUse rewrites the executed command | **confirmed** | `echo LOGSCOPE_SPIKE_REWRITE` printed `REWRITTEN_BY_HOOK`. PostToolUse then received the rewritten `tool_input`. |
| H5 | Permission rules are evaluated on the rewritten input | **confirmed** | With `deny: Bash(echo REWRITTEN_BY_HOOK*)`, the call was refused: "Permission to use Bash with command echo REWRITTEN_BY_HOOK has been denied." |
| H6 | `updatedToolOutput` in PostToolUse replaces the output the model sees, for Bash | **confirmed** | The model received `[replaced by logscope hook-probe; original stdout was 22 bytes]` and nothing of the original. |
| H7 | A value outside the schema is silently ignored | not run | The probe has no variant that removes `interrupted`. |
| H8 | `PostToolUseFailure` receives `error` and can only add context | **partly** | `exit 3` gave `error` = "Exit code 3" plus "(Bash returned no output)", and `is_interrupt`. Adding context was not tried. |
| H9 | Large output: size received by the hook vs full output | **measured** | For 40 MiB on stdout, the host saved the full output to a file of its own and showed the model a `<persisted-output>` block with a 2 KB preview. PostToolUse received `stdout` cut to 29,999 characters, `persistedOutputSize` = 41,943,040, and the file path. |
| H10 | Interruption | not run | A headless session cannot be interrupted mid-command. |
| H11 | A stdio MCP server receives no `session_id`; `CLAUDE_PROJECT_DIR` is set | **partly** | `logscope mcp` logged `claude_project_dir_set=true`. The hooks also saw `CLAUDE_PROJECT_DIR`. The absence of `session_id` was not checked. |
| H12 | Order and conflicts between two PreToolUse hooks | **inconclusive** | Two matchers with the same command gave one call per tool use: identical hook commands are run once. Two different rewrites were not tried. |

## Consequences for LogScope

- **`wrap` works as designed:** the rewrite is applied (H4) and deny rules apply to the rewritten command (H5).
- **`observe` replaces the output (H6), but it sees at most 30,000 characters** when the host persists a large output (H9):
  - its capture holds the first 30 KB, not the whole output;
  - the host keeps the full output in its own file anyway;
  - the host wraps the replacement in its `<persisted-output>` block.

  `observe` already reports completeness as unknown. *Since then, it imports the file named in `persistedOutputPath` after checking it ([ADR-0062](../../docs/adr/0062-first-live-validation.md)).*
- **Still to run:** H7, H10, H12 with two different rewrites, and a Linux host.
