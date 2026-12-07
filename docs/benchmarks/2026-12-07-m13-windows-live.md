# M13 live validation: Claude Code 2.1.335 on Windows

- Date: 2026-12-07
- Milestone: M13 (spec section 16); decision record: [ADR-0062](../adr/0062-first-live-validation.md)
- **Host:**
  - Claude Code 2.1.335, run headless with `claude -p` and `--output-format stream-json`.
  - Windows 11 Home (build 26300), `Bash` tool, permission mode `default`.
- **Not reference results:** Windows is not the reference platform (ADR-0007), and Linux is not covered.
- **Models:**
  - `claude-sonnet-5-5` for the investigations;
  - `claude-haiku-5-5` for the hooks spike and the command scenarios.
- **Isolation:**
  - each run is a fresh session with `--no-session-persistence`;
  - `--setting-sources project` leaves out the user's plugins and hooks;
  - `LOGSCOPE_HOME` and `LOGSCOPE_CONFIG` are temporary.

  Claude.ai connectors still loaded in the LogScope condition.
- **Raw data:** [m13-windows-live](data/2026-12-07-m13-windows-live.json), with no transcripts: they hold local paths. The hooks spike is in [spikes/hooks/RESULTS.md](../../spikes/hooks/RESULTS.md).
- **Cost:** 0.67 USD in total, as reported by the host, for 30 sessions.

## Installation, MCP and Skill

`--plugin-dir plugin/` loaded the plugin `logscope` 0.1.0:

- the MCP server `plugin:logscope:logscope` connected and listed its eight tools;
- the Skill `logscope:investigate` was offered;
- the hooks loaded and stayed inert with the default configuration.

The marketplace install (`claude plugin marketplace add`) was not run.

## Investigations (M3.5 protocol, two incidents)

[agentic-protocol.md](agentic-protocol.md), conditions `logscope` and `native`, one run each. The `grep` condition was not run.

| Run | Diagnosis | Essential lines cited | Tool calls | Result bytes (largest) | Direct reads of the log | Cost |
|---|---|---:|---|---:|---:|---:|
| i01 Android, `logscope` | correct | 4/5 | Skill 1, `open_investigation` 2, `search_events` 4, `timeline` 1 | 22,129 (5,662) | 0 | 0.172 USD |
| i01 Android, `native` | correct | 5/5 | Grep 3, Bash 3, Read 1 | 33,770 (14,281) | 7 | 0.164 USD |
| i06 JSON Lines, `logscope` | correct | 2/2 | ToolSearch 1, `open_investigation` 1, `search_events` 8, `inspect` 1 (refused) | 12,818 (2,767) | 0 | 0.174 USD |
| i06 JSON Lines, `native` | correct | 2/2 | Bash 4 (Python scripts over the file) | 5,060 (1,859) | 4 | 0.090 USD |

- **No raw access:** both LogScope runs diagnosed without reading the log directly, which meets the M3.5 acceptance on two incidents.
- **Skill:** used in i01. In i06 the model loaded the tools through `ToolSearch` and went on without it.
- **Errors along the way:**
  - In i01, the first `open_investigation` call passed `files` as a string and was refused by the schema; the second call was right.
  - The protocol's tool list leaves out `inspect`, so its call in i06 was refused.
- **Native cost no more on these two incidents.** The model wrote its own `grep`, `awk` and Python filters, and read only 15 lines with `Read`. On i06 it was cheaper. Two incidents with one run each prove nothing either way; the protocol asks for three runs per incident and condition.
- **Usage in `agentic-report`:** it reports fewer output tokens than the host's result totals (1,066 against 2,636 for i01 `logscope`). The raw data keeps the host's totals.

## Command scenarios: what the model receives

Each scenario is one session in which the model runs one command once, under four conditions:

- **`native`:** the command, with the LogScope hooks off;
- **`run`:** `logscope run -- <command>`;
- **`observe`:** the command, with the plugin hooks in `observe`;
- **`wrap`:** the command, with the plugin hooks in `wrap` and `fixture-cmd` as a candidate.

**How the tokens are counted:** "Tokens" is the context growth between the session's first two API calls, that is input plus cache creation plus cache read. It covers the Bash call and its result as the model received them, counted by the API: real tokens, not estimates. About 2,240 of them are a fixed cost of any call, the size of the smallest scenario.

| Scenario | `native` | `run` | `observe` | `wrap` |
|---|---|---|---|---|
| Short command, exit 0 | 55 B, 2,255 tok | 121 B, 2,292 tok | 55 B, 2,255 tok (left alone) | 121 B, 2,292 tok |
| `cargo test`-like failure, exit 101 | 484 B, 2,470 tok | 552 B, 2,500 tok | 484 B, 2,467 tok (left alone) | 552 B, 2,583 tok |
| 10,000 interleaved lines (86.8 KB) | 2,326 B, 3,473 tok | 559 B, 2,510 tok | 845 B, 2,647 tok | 559 B, 2,507 tok |
| FFmpeg-like progress on stderr (138.8 KB) | 2,334 B, 3,678 tok | 1,118 B, 2,875 tok | 1,143 B, 2,832 tok | 1,118 B, 2,868 tok |
| 40 MiB on stdout | 2,287 B, 3,425 tok | 731 B, 2,666 tok | 1,079 B, 2,743 tok | 731 B, 2,567 tok |

- **Native large outputs:** Claude Code does not pass them to the model whole. Above its limit, it saves the output to a file and shows a `<persisted-output>` block with the first 2 KB. Natively, the model sees 1,190 to 1,440 tokens above the fixed cost on each large scenario, whatever the output size.
- **`run` and `wrap`:** both show the same preview. On the large scenarios they cost 270 to 640 tokens above the fixed cost, 760 to 960 fewer than natively. The preview holds the severities, first errors and last lines of the whole output, where the native preview holds the first 2 KB.
- **`wrap` rewrote every command:** the model saw the `logscope run` preview each time. The exit status was kept: 101 is reported as a failed call with "Exit code 101". The 13 captures in the temporary state directory are one per `run`, `wrap` and replaced `observe` call: no command was captured twice.
- **`observe`:**
  - It replaced the three large outputs and left the two small ones alone, as configured.
  - The host had already cut what the hook received to 30,000 characters, so its captures hold only that part (the 40 MiB capture: 29,999 bytes, 394 events).
  - The host still wrapped the replacement in its `<persisted-output>` block and kept the full output in its own file.
- **Durations** (3 to 8 s per session) are in the raw data. They are dominated by the model and are not a measure of LogScope.

## Amendment: `observe` imports the saved output

**The fix:** `observe` now imports the file the host saved for a large output ([ADR-0062](../adr/0062-first-live-validation.md)).

**The rerun:** the five `observe` scenarios were run again with the fix, under the same setup, for 0.013 USD. The small and failing outputs were left alone, as before. For the large ones:

| Scenario | Model received | Tokens | Capture (stdout) |
|---|---:|---:|---|
| 10,000 interleaved lines | 850 B | 2,647 | 88,890 B, 10,000 events, complete |
| FFmpeg-like progress on stderr | 1,542 B | 3,079 | 142,179 B, complete |
| 40 MiB on stdout | 1,151 B | 2,877 | 41,943,040 B, 528,607 events, complete |

- **Before the fix,** the 40 MiB capture held 29,999 bytes and 394 events.
- **The previews are larger:** they now cover the whole output, so they list more severities and later lines.
- **Both streams land in stdout:** the host's file holds stdout and stderr together. The stderr-only scenario is recorded as stdout for this reason.
- **Session time:** the 40 MiB session took 7.4 s, against 8.2 s before; the hook stayed within its 10 s timeout.

## Not covered

- Linux, and the `PowerShell` tool.
- Interruption (spike H10).
- `auto` mode, in which `wrap` stands aside by design.
- A missing `logscope` on `PATH`.
- Managed settings.
- The `grep` condition and repeated runs of the investigations.
- The active end-to-end scenario: attaching a capture, exploring it, then re-running a test after a fix.
