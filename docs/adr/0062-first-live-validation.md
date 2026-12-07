# ADR-0062: First live validation on Claude Code 2.1.335 (Windows) (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 11.5, 15.2.1, 16 (M0, M3.5, M6, M6.1, M13); ADR-0010, ADR-0016, ADR-0061

## Context

ADR-0061 published a compatibility matrix with no validated Claude Code version, and the procedure to validate one. Every assumption of the hooks spike was still "to record", and no live investigation had run.

The `claude` executable that ships with the desktop app runs headless sessions (`claude -p`). These sessions accept:

- a plugin directory (`--plugin-dir`);
- extra settings (`--settings`);
- a choice of setting sources (`--setting-sources`);
- a spending cap (`--max-budget-usd`);
- a JSON event stream (`--output-format stream-json`), which shows every tool result the model received and the usage of every API call.

## Decision

- **How:** validate through headless child sessions on the operator's machine, under a total budget of 5 USD, isolated from the operator's own setup:
  - `--setting-sources project`, so the user's plugins and hooks are left out;
  - temporary `LOGSCOPE_HOME` and `LOGSCOPE_CONFIG`;
  - `--no-session-persistence`.
- **What ran** (report: [2026-12-07-m13-windows-live.md](../benchmarks/2026-12-07-m13-windows-live.md)):
  - plugin load;
  - the hooks spike, two sessions ([spikes/hooks/RESULTS.md](../../spikes/hooks/RESULTS.md));
  - two investigations from the M3.5 protocol, i01 Android and i06 JSON Lines, in the `logscope` and `native` conditions;
  - five command scenarios under `native`, `logscope run`, `observe` and `wrap`, with the tokens measured from the API usage.
- **What is published:**
  - only derived figures, since transcripts hold local paths;
  - a row for 2.1.335 on Windows in the compatibility matrix, with each part marked as it was validated, partly validated or not run.

## Consequences

- **Confirmed live:**
  - The plugin loads its MCP server, its eight tools, its Skill and its hooks.
  - `wrap` rewrites a command (spike H4), and deny rules apply to the rewritten command (H5).
  - `updatedToolOutput` replaces what the model sees (H6).
  - `CLAUDE_PROJECT_DIR` reaches the MCP server (H11).
  - `wrap` keeps the exit status, and no command was captured twice.
  - Both LogScope investigations reached the right cause without reading the log directly.
- **`observe` is limited by the host.**
  - When the host persists a large output, the hook receives at most 30,000 characters. The capture is therefore partial.
  - The host still wraps the replacement in its own `<persisted-output>` block.
  - `wrap` is the mode that captures whole outputs. The plugin README now says so.
  - Importing the file the host names in `persistedOutputPath` is left as a possible change, not done here. *Amended the same day: done, see below.*
- **Real tokens per active scenario:**
  - natively, a large output costs the model 1,190 to 1,440 tokens above the fixed cost of a call, because the host shows a 2 KB preview;
  - through `logscope run` or `wrap`, the same outputs cost 270 to 640 tokens.

  The saving is smaller than the byte ratios of M8.1 suggest, because the host already bounds native outputs.
- **ADR-0010 stands.** On the two incidents, the native condition found the same causes for the same or a lower cost: the model wrote its own filters. That neither contradicts nor confirms the scripted results. The protocol's three runs per incident, the `grep` condition and more incidents are still needed before any claim.
- **M13's acceptance is still not met:**
  - Linux is not covered;
  - the marketplace install was not run;
  - H7, H10 and H12 are open.
- **The procedure can be repeated** for each Claude Code version from the operator's machine, at a cost below 1 USD.

## Amendment (2026-12-07): `observe` imports the host's saved output

- **The change:** when a `PostToolUse` input carries `persistedOutputPath` and `persistedOutputSize`, `observe` imports that file as the capture's stdout, up to `max_stream_bytes`. The hook's 30,000 characters are used only when the file is rejected.
- **The checks:** the file is imported only if all of these hold:
  - it is a regular file, not a link or a directory;
  - its size is the declared size;
  - once resolved, it sits in a `tool-results` directory one level below the directory of the session's `transcript_path`.

  The directory between the two is not the session id: on 2.1.335 it is another identifier. A hook input naming any other file never makes LogScope read it.
- **When the file is rejected:** the capture keeps what the hook received. It is marked partial, with the missing byte range and the reason.
- **Before the fix:** the capture of a 40 MiB output held 29,999 bytes and was called complete.
- **Measured live** on the same three scenarios ([report](../benchmarks/2026-12-07-m13-windows-live.md#amendment-observe-imports-the-saved-output)):
  - every capture holds the whole output, 41,943,040 bytes and 528,607 events for the largest;
  - the hook finished within its 10 s timeout.
- **Stdout only:** the host's file holds stdout and stderr together, and it is recorded as stdout.
- **Difference with `wrap`:** `wrap` still keeps the two streams apart and records the exit status.

## Rejected alternatives

- **Testing inside the operator's own session:** hooks and MCP servers load at session start, so testing there means editing the operator's settings and restarting the session. A headless child changes nothing of the operator's setup.
- **Publishing the transcripts:** they hold absolute paths of the operator's machine. Scores and usage figures are enough to check the conclusions.
- **Estimating tokens from bytes:** the API usage gives real counts. The context growth between two calls isolates one tool call and its result.
