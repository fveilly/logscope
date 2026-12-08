# Live Claude Code runs (M3.5 agentic benchmark)

Protocol for the part of the M3.5 benchmark that only a real client can measure (spec section 15.2.1): diagnosis quality, number of calls, tokens actually observed and evidence cited, for the same incidents under several conditions. M13.3 adds RTK, a generic command-output compressor, as a fourth condition (spec section 15.2.3). The scripted part is in the [M3.5 report](2026-11-30-m35-windows-mcp.md).

These runs consume model usage on the operator's account; run them deliberately.

## Conditions

| Condition | Claude Code setup | Tools allowed |
|---|---|---|
| `native` | no plugin, no MCP server | `Read`, `Grep`, `Glob`, `Bash` |
| `grep` | no plugin, no MCP server; the prompt adds: *"Redirect or search the file with grep/rg from Bash; do not read it whole."* | `Bash`, `Grep` |
| `rtk` | no plugin, no MCP server; RTK's `PreToolUse` hook (`rtk hook claude`) through `--settings`, and the `RTK.md` instructions that `rtk init` installs through `--append-system-prompt-file` | `Read`, `Grep`, `Glob`, `Bash` (RTK rewrites `Bash` commands only) |
| `logscope` | `--plugin-dir` on this repository's `plugin/` | the LogScope tools, `Skill`, plus `Read`, `Grep`, `Glob`, `Bash` (to observe whether the model still reads the raw file) |

Same model, same prompt (`prompts/<incident>.md`), one fresh session per run, at least one run per incident and condition (three if the budget allows; report the median).

## Preparation

```bash
cargo install --path crates/logscope-cli --locked     # puts `logscope` on PATH
cargo build --release -p logscope-corpus
./target/release/logscope-corpus generate
./target/release/logscope-corpus agentic-prompts      # writes bench-out/agentic/{prompts,workdir,runs}
```

`workdir/` contains the incident logs under neutral names (`logs/incident-01.log`...) and nothing else: the annotations and the corpus file names would give the answers away. Every run starts in that directory.

### Variants for the full run (M13.3)

The [pilot](2026-12-08-m13.3-agentic-pilot.md) showed that the corpus logs, 3 MB at most, are small enough for a few `grep` calls. `logscope-corpus agentic-variants` writes two kinds of variants of the conclusive development incidents to `bench-out/agentic-variants`, with their own annotations, and leaves the frozen corpus unchanged:

- `<id>-long`: a logcat incident behind 60 minutes of logcat noise (`--lead-minutes`), about 21 MB, too large to read whole. The incident's lines and timestamps are unchanged; only their line numbers move. i05 has none: its capture must start after the crash.
- `<id>-pair`: the incident with a healthy run of the same scenario (`logs/incident-NN-healthy.<ext>`), on other noise, as `compare-eval`'s `other` baseline. The prompt names the healthy run. `agentic-report` counts direct accesses to the failing log only.

The full run uses one variant per incident, so no log of the same incident sits in the workdir twice. The set favours the cases section 15.2.3 lists where `grep` is weak: a cause visible only at INFO, an unknown vendor tag, a missing consumer, and distributed traces.

```bash
./target/release/logscope-corpus agentic-variants
./target/release/logscope-corpus agentic-prompts --corpus bench-out/agentic-variants --out bench-out/agentic-full \
  --incident i01-playback-freeze-long --incident i02-drm-renewal-long --incident i04-hbbtv-info-only-long \
  --incident i03-vendor-hdcp-pair --incident i08-journald-restart-loop-pair --incident i16-otlp-fraud-model-pair
INCIDENTS="i01-playback-freeze-long i02-drm-renewal-long i04-hbbtv-info-only-long i03-vendor-hdcp-pair i08-journald-restart-loop-pair i16-otlp-fraud-model-pair" \
  RUNS=3 OUT=bench-out/agentic-full docs/benchmarks/scripts/agentic-run.sh .
```

Six incidents, four conditions and three runs make 72 sessions ([results](2026-12-09-m13.3-agentic-full.md)). Score them with `agentic-report --corpus bench-out/agentic-variants --log-name incident-NN.<ext>`, the name the run's prompt gives: `--incident` numbers the selected logs from 01.

## Commands

Since M13.3, `docs/benchmarks/scripts/agentic-run.sh` runs every incident under every condition in random order, `RUNS` times, with the flags of the next paragraph; its header lists the parameters. Each session also gets `--setting-sources project,local --strict-mcp-config --no-session-persistence --max-budget-usd`, so the operator's user settings, plugins, hooks and MCP servers stay out of every condition; the `logscope` condition declares its server with `--mcp-config plugin/.mcp.json`, since strict mode also drops a plugin's server, and gets a fresh `LOGSCOPE_HOME` per run. The user `CLAUDE.md` is still loaded: `--bare`, which skips it, requires an API key.

The original commands (Linux reference; same flags elsewhere):

```bash
cd bench-out/agentic/workdir
LS='mcp__plugin_logscope_logscope__open_investigation,mcp__plugin_logscope_logscope__rank_components,mcp__plugin_logscope_logscope__search_events,mcp__plugin_logscope_logscope__timeline,mcp__plugin_logscope_logscope__read_evidence'
for i in i01-playback-freeze i02-drm-renewal i03-vendor-hdcp i04-hbbtv-info-only i05-inconclusive-truncated i06-jsonl-pool-exhaustion \
         i07-syslog-oom-kill i08-journald-restart-loop i09-docker-heap-crash i10-cri-staging-dns \
         i11-chromium-gpu-crash i12-ffmpeg-disk-full i13-ffmpeg-progress-live \
         i14-winevt-service-logon i15-winevt-json-sql-log-full i16-otlp-fraud-model \
         i17-gcc-missing-include i18-libtest-port-in-use i19-ctest-expired-cert \
         i20-junit-default-locale i21-cargo-json-patch-break; do
  p="$(cat ../prompts/$i.md)"
  claude -p "$p" --output-format stream-json --verbose --max-turns 40 \
    --strict-mcp-config --allowedTools "Read,Grep,Glob,Bash" > ../runs/$i.native.jsonl
  claude -p "$p Redirect or search the file with grep/rg from Bash; do not read it whole." \
    --output-format stream-json --verbose --max-turns 40 \
    --strict-mcp-config --allowedTools "Bash,Grep" > ../runs/$i.grep.jsonl
  claude -p "$p" --output-format stream-json --verbose --max-turns 40 \
    --plugin-dir ../../../plugin --allowedTools "Skill,$LS,Read,Grep,Glob,Bash" > ../runs/$i.logscope.jsonl
done
```

`--strict-mcp-config` keeps the operator's own MCP servers out of the two baseline conditions. Other user-level plugins and skills should be disabled for the duration of the runs, or listed in the report.

## Scoring

```bash
./target/release/logscope-corpus agentic-report --incident i06-jsonl-pool-exhaustion --condition logscope \
  --transcript bench-out/agentic/runs/i06-jsonl-pool-exhaustion.logscope.jsonl \
  --keyword pool --keyword max_size --keyword "50" \
  --out bench-out/agentic/scores/i06.logscope.json
```

The score records, per run: the cost, turns and duration the client reports; tool calls by name; bytes of tool results returned to the model and the largest one; model usage summed over assistant messages (input, cache creation, cache read, output); direct accesses to the log outside LogScope (tool inputs naming the file); the essential evidence lines cited in the final answer; the cause keywords it contains. The diagnosis itself is then graded by hand against the annotation (`expected_cause`, `alternatives`): correct, partial, wrong or inconclusive (i05 expects *inconclusive*).

## Acceptance (spec section 16, M3.5)

- At least two incidents diagnosed in the `logscope` condition with no direct access to the raw log.
- Report published under `docs/benchmarks/` with the raw scores (JSON) and the hand grading.
- ADR-0010 amended if the live results contradict the scripted ones.
