#!/usr/bin/env bash
# Clean-environment smoke test of a Linux release archive (ADR-0074), the counterpart of
# tools/release-smoke.ps1. Tests an archive and its .sha256 file, for example a release
# workflow artifact.
#
# The archive is installed into a fresh directory, with a PATH holding only that directory,
# /usr/bin and /bin, and HOME, LOGSCOPE_HOME, LOGSCOPE_CONFIG and the XDG directories pointing
# to empty directories. Run from the repository root:
#   tools/release-smoke.sh dist/logscope-0.1.0-x86_64-unknown-linux-gnu.tar.gz [out-dir]
set -u

archive=$(realpath "${1:?give the .tar.gz archive}")
out=$(realpath -m "${2:-${TMPDIR:-/tmp}/logscope-release-smoke}")
repo=$(pwd)
fixture="$repo/tests/fixtures/logcat/threadtime.log"
fail=0

# check <what> <status> [detail]: a status of 0 passes.
check() {
    if [ "$2" -eq 0 ]; then
        echo "PASS $1"
    else
        echo "FAIL $1 ${3:-}"
        fail=$((fail + 1))
    fi
}

# Prints a field of the JSON document on stdin: json_field source format.
json_field() {
    python3 -I -c '
import json, sys
d = json.load(sys.stdin)
for k in sys.argv[1:]:
    d = d[int(k)] if k.isdigit() else d[k]
print(d)' "$@"
}

name=$(basename "$archive" .tar.gz)
version=$(echo "$name" | cut -d- -f2)

rm -rf "${out:?}"
root="$out/clean"
mkdir -p "$root/download" "$root/home" "$root/state" "$root/xdg/config" "$root/xdg/cache" \
    "$root/xdg/data" "$root/xdg/state" "$root/bin" "$root/work"
cp "$archive" "$archive.sha256" "$root/download/"
cd "$root/download" || exit 1
sha256sum --quiet -c "$name.tar.gz.sha256"
check "sha256 matches" $?
tar -xzf "$name.tar.gz"
for f in logscope README.md LICENSE THIRD-PARTY-LICENSES.txt logscope.cdx.json \
    plugin/.claude-plugin/plugin.json plugin/.mcp.json plugin/skills/investigate/SKILL.md \
    plugin/hooks/hooks.json; do
    test -f "$name/$f"
    check "archive has $f" $?
done
test -x "$name/logscope"
check "logscope is executable" $?

cp "$name/logscope" "$root/bin/"
export PATH="$root/bin:/usr/bin:/bin"
export HOME="$root/home"
export LOGSCOPE_HOME="$root/state"
export LOGSCOPE_CONFIG="$root/home/none.toml"
export XDG_CONFIG_HOME="$root/xdg/config" XDG_CACHE_HOME="$root/xdg/cache"
export XDG_DATA_HOME="$root/xdg/data" XDG_STATE_HOME="$root/xdg/state"
unset LOGSCOPE_ALLOWED_ROOTS LOGSCOPE_PROFILES_DIR CLAUDE_PROJECT_DIR
cd "$root/work" || exit 1
cp "$fixture" "$root/work/app.log"
log="$root/work/app.log"

v=$(logscope --version)
[ "$v" = "logscope $version" ]
check "--version is $version" $? "$v"
plugin=$(json_field version <"$root/download/$name/plugin/.claude-plugin/plugin.json")
[ "$plugin" = "$version" ]
check "plugin version is $version" $? "$plugin"
hook=$(echo '{}' | logscope hook post-tool-use)
rc=$?
[ "$rc" -eq 0 ] && [ -z "$(echo "$hook" | tr -d '[:space:]')" ]
check "hook is inert" $? "$rc $hook"

ov=$(logscope overview "$log" --json)
format=$(echo "$ov" | json_field source format)
events=$(echo "$ov" | json_field source events)
[ "$format" = "logcat" ] && [ "$events" = "13" ]
check "overview of a logcat file" $? "$format $events"
logscope rank "$log" --terms timeout --json >/dev/null
check "rank" $?

run=$(logscope run -- sh -c 'echo smoke-out; exit 3')
rc=$?
[ "$rc" -eq 3 ]
check "run keeps the exit code" $? "$rc"
echo "$run" | grep -q smoke-out
check "run prints a preview" $?
logscope captures list >/dev/null
check "captures list" $?

path=$(python3 -I -c 'import json, sys; print(json.dumps(sys.argv[1]))' "$log")
responses=$(printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}' \
    '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
    "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"open_investigation\",\"arguments\":{\"sources\":[{\"path\":$path}]}}}" |
    logscope mcp 2>/dev/null)
mcp=$(echo "$responses" | python3 -I -c '
import json, sys
by_id = {}
for line in sys.stdin:
    if line.strip():
        m = json.loads(line)
        by_id[m.get("id")] = m
print(by_id.get(1, {}).get("result", {}).get("serverInfo", {}).get("version"))
print(len(by_id.get(2, {}).get("result", {}).get("tools", [])))
r = by_id.get(3, {}).get("result")
print("ok" if r and not r.get("isError") else "error")')
[ "$(echo "$mcp" | sed -n 1p)" = "$version" ]
check "mcp initialize reports $version" $? "$(echo "$mcp" | sed -n 1p)"
[ "$(echo "$mcp" | sed -n 2p)" = "8" ]
check "mcp lists 8 tools" $? "$(echo "$mcp" | sed -n 2p)"
[ "$(echo "$mcp" | sed -n 3p)" = "ok" ]
check "mcp open_investigation" $?

logscope purge >/dev/null
check "purge lists the state" $?
logscope purge --yes >/dev/null
check "purge --yes" $?
left=$(find "$root/state" "$root/home" "$root/xdg" -mindepth 1 -not -type d 2>/dev/null)
[ -z "$left" ]
check "nothing left after purge" $? "$left"

cd "$repo" || exit 1
echo "failures: $fail"
[ "$fail" -eq 0 ]
