# Compatibility and validation matrix

What LogScope is built and tested on, what has been validated with Claude Code itself, and how a new Claude Code version or platform gets validated. State on 2026-12-08: binary and plugin 0.1.0, the first alpha. Decision records: [ADR-0061](adr/0061-compatibility-matrix-and-capture-guarantees.md) and, for the first live validation, [ADR-0062](adr/0062-first-live-validation.md).

## Operating systems

| Platform | Built | Tested in CI | Release archive | Notes |
|---|---|---|---|---|
| Linux x86_64 (glibc) | CI, `ubuntu-24.04` | format, lints, every test, corpus check, quality check | yes | reference platform ([ADR-0007](adr/0007-linux-first-platforms.md)) |
| Linux aarch64 (glibc) | release workflow, cross-compiled | archive smoke test only, on an `ubuntu-24.04-arm` runner (`tools/release-smoke.sh`) | yes | the test suite does not run on aarch64 |
| Windows x86_64 | CI, `windows-2025` | lints, every test | yes (`.zip`, C runtime linked in) | the benchmark reports were measured here; archive smoke-tested in a clean environment (`tools/release-smoke.ps1`) |
| macOS | no | no | no | not targeted |

Live SSH sources are tested against a simulated `ssh` only, never against a real host; live Android sessions against a simulated `adb`, with no run on a real device recorded. The status of each mode in the alpha and the security gates still open for 1.0 are in [SECURITY.md](../SECURITY.md#alpha-scope).

The minimum Rust version (1.89) is checked on Linux. Release archives are built from a tag by `.github/workflows/release.yml`.

## Claude Code

Two Claude Code versions have been validated: 2.1.335 on Windows and 2.1.339 on Linux (Ubuntu under WSL 2). The plugin declares no minimum version: a version is listed below only after the procedure of the next section has run on it.

| Plugin part | What it relies on | Tested without the host | Validated live |
|---|---|---|---|
| Marketplace and plugin manifest | `.claude-plugin/marketplace.json`, `plugin/.claude-plugin/plugin.json` | layout (`plugin_layout.rs`) | yes, 2.1.335 (Windows) and 2.1.339 (Linux): marketplace install at `local` scope, release archive on `PATH` |
| MCP server | `logscope mcp` over stdio, eight tools (ten with the opt-ins) | protocol, tools and schemas through the binary (`mcp_smoke.rs`, `mcp_tools.rs`, `api_contract.rs`) | yes, 2.1.335 (Windows): eight tools, four passive investigations, one active loop (capture, attach, compare); 2.1.339 (Linux): the same with two passive investigations |
| `investigate` Skill | `plugin/skills/investigate/SKILL.md` | layout | offered and used, 2.1.335 (Windows), 2.1.339 (Linux) |
| Hooks, `off` (default) | `PreToolUse`, `PostToolUse`, `PostToolUseFailure` handlers that answer nothing | `hooks.rs`, `capture_guarantees.rs` | yes, 2.1.335 (Windows), 2.1.339 (Linux) |
| Hooks, `observe` | `PostToolUse` `updatedToolOutput` replaces a Bash (or PowerShell) output; a large output is imported from the file the host saved | our answers (`hooks.rs`), the saved-file checks (`capture_guarantees.rs`) | yes, 2.1.335 (Windows): replacement applied (H6), whole outputs imported from the host's file (H9), `PowerShell` tool included; 2.1.339 (Linux): whole output imported |
| Hooks, `wrap` | `PreToolUse` `updatedInput` rewrites the command; permission rules apply to the rewritten input | our answers and a full round trip through the binaries | yes, 2.1.335 (Windows): H4, H5, exit status kept, no rewrite in `auto` mode; 2.1.339 (Linux): exit status kept, no rewrite in `auto` mode |

**Validated versions:**

| Claude Code | OS | Install | MCP tools | Skill | Hooks off | `observe` | `wrap` | Date |
|---|---|---|---|---|---|---|---|---|
| 2.1.335 | Windows 11 | `--plugin-dir`, marketplace | yes | yes | yes | yes (after the saved-output import) | yes | 2026-12-07, 2026-12-08 |
| 2.1.339 | Ubuntu 26.04 (WSL 2) | marketplace | yes | yes | yes | yes | yes | 2026-12-08 |

Not run: a Windows host without the Visual C++ runtime, a Linux host outside WSL, Linux aarch64, and spike H7, H10 and H12 on Linux. A Bash call stopped by the user runs no hook (H10, Windows), so `observe` makes no capture of it. A missing `logscope` leaves the session usable on both systems: the server is reported failed and the hooks block nothing. Results: live reports of [2026-12-07](benchmarks/2026-12-07-m13-windows-live.md), [2026-12-08 Windows](benchmarks/2026-12-08-m13.2-windows-live.md) and [2026-12-08 Linux](benchmarks/2026-12-08-m13.2-linux-live.md), [spike results](../spikes/hooks/RESULTS.md).

## Validation procedure

For one Claude Code version (`claude --version`) on one platform, record a row above with the result of each step:

1. **Install:** from a release archive or `cargo install`, check `logscope --version`. Then `claude plugin marketplace add fveilly/logscope` and `claude plugin install logscope@logscope` ([plugin/README.md](../plugin/README.md)).
2. **MCP tools and Skill:** in a new session, the LogScope tools are listed and an investigation of a corpus log (`logscope-corpus generate`) opens, ranks and cites event ids.
3. **Hooks:** the spike in [spikes/hooks/README.md](../spikes/hooks/README.md), assumptions H1 to H12, with results in `spikes/hooks/RESULTS.md`. `observe` and `wrap` are announced as compatible only with H3 to H7 confirmed.
4. **Token measurements:** the live runs of [benchmarks/agentic-protocol.md](benchmarks/agentic-protocol.md), plus the command scenarios: each `fixture-cmd` scenario run natively, through `logscope run`, under `observe` and under `wrap`, with the usage reported by the host.

Steps 2 to 4 consume model usage on the operator's account, and the spike logs every Bash command while it is active. They can run from headless sessions (`claude -p --plugin-dir plugin --setting-sources project --max-budget-usd <cap> --output-format stream-json --verbose`), which leave the operator's own settings alone. The 2.1.335 run cost 0.67 USD ([ADR-0062](adr/0062-first-live-validation.md)).

## Guarantees tested without the host

These hold for LogScope's side of each exchange, on Linux and Windows in CI:

| Guarantee | What is checked | Tests |
|---|---|---|
| **Permissions** | `wrap` never takes a permission decision. It leaves a call alone in `auto` mode, for background runs, under any deny or ask rule that could match (bare `Bash`, prefixes, globs), and when a settings file cannot be read. `config permissions` writes nothing. | `capture_guarantees.rs`: `wrap_defers_to_the_permission_system`; `hooks.rs`: `wrap_rewrites_and_respects_deny_rules`, `config_permissions_suggests_without_writing` |
| **Exit status** | `logscope run` exits with the command's own code (0, 3, 101, 255 through `wrap`); 124 on timeout, 127 for a missing program. The bytes of both streams are kept. | `capture_guarantees.rs`: `wrapped_commands_run_once_and_keep_their_exit_code`; `run_capture.rs`: `run_keeps_bytes_and_exit_codes_and_is_visible_to_other_processes` |
| **Retention** | Captures older than `[capture] retention_days` are deleted with their spool at the next capture of the project; recent ones and other projects' are kept; `0` keeps everything. Live sessions follow the same setting; index files have their own quota and retention. | `capture_guarantees.rs`: `old_captures_are_purged_at_the_next_run`; `privacy_audit.rs`: `ended_live_sessions_are_purged_after_the_retention`; `persist.rs`: `quota_retention_and_purge` |
| **Fallback** | Hooks never exit with 2 (blocking). On malformed input, an invalid configuration or an unusable state directory they fail with exit 1 and print nothing, so the host keeps the original command and output. They are inert by default and with `LOGSCOPE_HOOKS=off`. | `capture_guarantees.rs`: `hooks_never_block_and_fall_back_to_the_original`; `hooks.rs`: `off_by_default_changes_nothing`, `explain_and_environment_switch` |
| **No double execution** | A wrapped command runs once; neither the success nor the failure handler nor `observe` runs it again. A wrapper that cannot record its capture fails before the launch, so the command has not run when the assistant runs it natively. | `capture_guarantees.rs`: `wrapped_commands_run_once_and_keep_their_exit_code`, `a_wrapper_that_cannot_capture_does_not_run_the_command` |

Not covered without the host:

- what Claude Code does when `logscope` is missing from `PATH`: a non-blocking error, confirmed live on 2.1.335 (Windows) and 2.1.339 (Linux);
- whether it applies `updatedInput` and `updatedToolOutput` as documented: confirmed live on 2.1.335 (Windows);
- managed settings, which `wrap` cannot read: do not enable it under them.

## Token measurements per active scenario

Measured on Claude Code 2.1.335, Windows, `claude-haiku-5-5` ([live report](benchmarks/2026-12-07-m13-windows-live.md)). Each cell gives:

- the bytes the model received;
- the context growth of the call, in real tokens counted by the API: the Bash call plus its result.

About 2,240 tokens of each cell are the fixed cost of a call.

| Scenario | Native | `logscope run` | `observe` | `wrap` |
|---|---|---|---|---|
| Short command, exit 0 | 55 B, 2,255 tok | 121 B, 2,292 tok | 55 B, 2,255 tok | 121 B, 2,292 tok |
| `cargo test`-like failure, exit 101 | 484 B, 2,470 tok | 552 B, 2,500 tok | 484 B, 2,467 tok | 552 B, 2,583 tok |
| 10,000 interleaved lines | 2,326 B, 3,473 tok | 559 B, 2,510 tok | 845 B, 2,647 tok | 559 B, 2,507 tok |
| FFmpeg-like progress on stderr | 2,334 B, 3,678 tok | 1,118 B, 2,875 tok | 1,143 B, 2,832 tok | 1,118 B, 2,868 tok |
| 40 MiB on stdout | 2,287 B, 3,425 tok | 731 B, 2,666 tok | 1,079 B, 2,743 tok | 731 B, 2,567 tok |

- **`observe` after the saved-output import:** 850 B and 2,647 tok, 1,542 B and 3,079 tok, 1,151 B and 2,877 tok on the three large scenarios. The preview now covers the whole output, so it lists more severities and later lines.
- **Native outputs above the host's limit are not passed whole:** the host saves them to a file and shows a 2 KB preview. The native bytes measured without the host ([M8.1](benchmarks/2026-12-01-m81-windows-output-economy.md)), up to 41,943,040 B, are not what the model reads.
- **Still not measured:**
  - the `token-samples` outputs counted with a real tokenizer (ADR-0012);
  - Linux.
