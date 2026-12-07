#!/usr/bin/env bash
# M13 quality benchmark (ADR-0060): checks the corpus, replays the scripted investigations of
# every incident (development and holdout) through `logscope mcp`, compares every incident
# with its healthy run, and fails on a regression against docs/benchmarks/data/quality-baseline.json.
# Usage, from the repository root: docs/benchmarks/scripts/quality.sh "<machine description>"
set -euo pipefail

machine="${1:?usage: quality.sh \"<machine description>\"}"
bin=target/release

cargo build --release --locked -p logscope-cli -p logscope-corpus
"$bin/logscope-corpus" verify
"$bin/logscope-corpus" bench-mcp --logscope "$bin/logscope" --machine "$machine" --out bench-out/quality-mcp.json > /dev/null
"$bin/logscope-corpus" compare-eval --out bench-out/quality-compare.json > /dev/null
"$bin/logscope-corpus" quality --report bench-out/quality-mcp.json
