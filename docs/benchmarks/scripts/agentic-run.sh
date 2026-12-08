#!/usr/bin/env bash
# Live Claude Code runs of the agentic benchmark (docs/benchmarks/agentic-protocol.md):
# every incident under every condition, RUNS times, in random order, one fresh headless
# session each. Consumes model usage on the operator's account.
#
# Usage: INCIDENTS="i01-playback-freeze i06-jsonl-pool-exhaustion" agentic-run.sh <repo>
# Environment:
#   INCIDENTS   incident ids (required); prompts and workdir from `logscope-corpus agentic-prompts`
#   CONDITIONS  default "native grep rtk logscope"
#   RUNS        runs per incident and condition (default 1)
#   MODEL       default claude-sonnet-5-5
#   BUDGET      --max-budget-usd per session (default 1.00)
#   CLAUDE      Claude Code binary (default claude)
#   RTK_PROMPT  instructions file `rtk init` installs (RTK.md), appended in the rtk condition
#   OUT         default <repo>/bench-out/agentic
# `logscope` and `rtk` must be on PATH.
set -euo pipefail
repo=$(cd "${1:?repository path}" && pwd)
claude=${CLAUDE:-claude}
model=${MODEL:-claude-sonnet-5-5}
runs=${RUNS:-1}
budget=${BUDGET:-1.00}
out=${OUT:-$repo/bench-out/agentic}
conditions=${CONDITIONS:-native grep rtk logscope}
incidents=${INCIDENTS:?space-separated incident ids}
state=$out/state
mkdir -p "$out/runs" "$state"
: > "$state/config.toml"
cat > "$state/rtk-settings.json" <<'EOF'
{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"rtk hook claude"}]}]}}
EOF
p=mcp__logscope__
ls_tools="Skill,${p}open_investigation,${p}rank_components,${p}search_events,${p}timeline"
ls_tools+=",${p}read_evidence,${p}inspect,${p}manage_captures,${p}close_investigation"
# User settings, plugins, hooks and MCP servers stay out of every condition.
common=(--model "$model" --setting-sources project,local --strict-mcp-config
    --no-session-persistence --max-budget-usd "$budget" --max-turns 40
    --output-format stream-json --verbose)
rtk_prompt=()
if [ -n "${RTK_PROMPT:-}" ]; then rtk_prompt=(--append-system-prompt-file "$RTK_PROMPT"); fi

plan=$(for i in $incidents; do for c in $conditions; do for r in $(seq 1 "$runs"); do
    echo "$i $c $r"
done; done; done | shuf)
cd "$out/workdir"
while read -r i c r; do
    prompt=$(cat "../prompts/$i.md")
    f=../runs/$i.$c.$r.jsonl
    home=$state/home-$i-$c-$r
    rm -rf "${home:?}"
    mkdir -p "$home"
    status=0
    case $c in
        native) "$claude" -p "$prompt" "${common[@]}" --allowedTools "Read,Grep,Glob,Bash" ;;
        grep) "$claude" -p "$prompt Redirect or search the file with grep/rg from Bash; do not read it whole." \
            "${common[@]}" --allowedTools "Bash,Grep" ;;
        rtk) "$claude" -p "$prompt" "${common[@]}" --settings "$state/rtk-settings.json" \
            "${rtk_prompt[@]}" --allowedTools "Read,Grep,Glob,Bash" ;;
        logscope) LOGSCOPE_HOME=$home LOGSCOPE_CONFIG=$state/config.toml \
            "$claude" -p "$prompt" "${common[@]}" --mcp-config "$repo/plugin/.mcp.json" \
            --plugin-dir "$repo/plugin" --allowedTools "$ls_tools,Read,Grep,Glob,Bash" ;;
        *) echo "unknown condition $c" >&2; exit 2 ;;
    esac </dev/null >"$f" 2>"${f%.jsonl}.err" || status=$?
    echo "$(date +%H:%M:%S) $i $c $r exit=$status"
done <<<"$plan"
