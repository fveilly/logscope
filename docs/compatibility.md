# Compatibility and validation matrix

What LogScope is built and tested on, what has been validated with Claude Code itself, and how a new Claude Code version or platform gets validated. State on 2026-12-07: binary 0.0.1, plugin 0.1.0, no release yet. Decision record: [ADR-0061](adr/0061-compatibility-matrix-and-capture-guarantees.md).

## Operating systems

| Platform | Built | Tested in CI | Release archive | Notes |
|---|---|---|---|---|
| Linux x86_64 (glibc) | CI, `ubuntu-24.04` | format, lints, every test, corpus check, quality check | yes | reference platform ([ADR-0007](adr/0007-linux-first-platforms.md)) |
| Linux aarch64 (glibc) | release workflow, cross-compiled | **no**: built only | yes | not run anywhere yet |
| Windows x86_64 | CI, `windows-2025` | lints, every test | yes (`.zip`) | the benchmark reports were measured here |
| macOS | no | no | no | not targeted |

The minimum Rust version (1.89) is checked on Linux. Release archives are built from a tag by `.github/workflows/release.yml`.

## Claude Code

No Claude Code version has been validated yet. The plugin declares no minimum version: a version is listed below only after the procedure of the next section has passed on it.

| Plugin part | What it relies on | Tested without the host | Validated live |
|---|---|---|---|
| Marketplace and plugin manifest | `.claude-plugin/marketplace.json`, `plugin/.claude-plugin/plugin.json` | layout (`plugin_layout.rs`) | no |
| MCP server | `logscope mcp` over stdio, eight tools (ten with the opt-ins) | protocol, tools and schemas through the binary (`mcp_smoke.rs`, `mcp_tools.rs`, `api_contract.rs`) | no |
| `investigate` Skill | `plugin/skills/investigate/SKILL.md` | layout | no |
| Hooks, `off` (default) | `PreToolUse`, `PostToolUse`, `PostToolUseFailure` handlers that answer nothing | `hooks.rs`, `capture_guarantees.rs` | no |
| Hooks, `observe` | `PostToolUse` `updatedToolOutput` replaces a Bash (or PowerShell) output | our answers (`hooks.rs`) | no: spike H3, H6, H7, H9 |
| Hooks, `wrap` | `PreToolUse` `updatedInput` rewrites the command; permission rules apply to the rewritten input | our answers and a full round trip through the binaries | no: spike H4, H5 |

**Validated versions:**

| Claude Code | OS | Install | MCP tools | Skill | Hooks off | `observe` | `wrap` | Date |
|---|---|---|---|---|---|---|---|---|
| none yet | | | | | | | | |

## Validation procedure

For one Claude Code version (`claude --version`) on one platform, record a row above with the result of each step:

1. **Install:** from a release archive or `cargo install`, check `logscope --version`. Then `claude plugin marketplace add fveilly/logscope` and `claude plugin install logscope@logscope` ([plugin/README.md](../plugin/README.md)).
2. **MCP tools and Skill:** in a new session, the LogScope tools are listed and an investigation of a corpus log (`logscope-corpus generate`) opens, ranks and cites event ids.
3. **Hooks:** the spike in [spikes/hooks/README.md](../spikes/hooks/README.md), assumptions H1 to H12, with results in `spikes/hooks/RESULTS.md`. `observe` and `wrap` are announced as compatible only with H3 to H7 confirmed.
4. **Token measurements:** the live runs of [benchmarks/agentic-protocol.md](benchmarks/agentic-protocol.md), plus one active scenario: a failing `cargo test` run natively, then through `logscope run`, then through `wrap`, with the usage reported by the transcript.

Steps 2 to 4 consume model usage on the operator's account, and the spike logs every Bash command while it is active.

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

- what Claude Code does when `logscope` is missing from `PATH`: the hooks reference describes a non-blocking error;
- whether it applies `updatedInput` and `updatedToolOutput` as documented;
- managed settings, which `wrap` cannot read: do not enable it under them.

## Token measurements per active scenario

**Available:** bytes, measured on Windows ([M8.1 report](benchmarks/2026-12-01-m81-windows-output-economy.md)). Estimated tokens use the conservative estimator (bytes / 3).

| Scenario | Native output | Through `logscope run` (text) | Estimated tokens through `logscope run` |
|---|---:|---:|---:|
| Short command, exit 0 | 56 B | 122 B | 41 |
| `cargo test`-like failure, exit 101 | 471 B | 539 B | 180 |
| 10,000 interleaved lines | 88,890 B | 581 B | 194 |
| FFmpeg-like progress on stderr | 142,179 B | 1,131 B | 377 |
| 40 MiB on stdout | 41,943,040 B | 753 B | 251 |

**Not available yet:**

- real token counts, which need the `token-samples` outputs counted with a real tokenizer (ADR-0012);
- the usage Claude Code reports for these scenarios, which needs step 4 of the procedure.

This table gets the real figures once they are measured.
