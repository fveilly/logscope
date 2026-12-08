# Commands and configuration

Every command with typical options, the output rules, and the configuration file. The complete list of options is in [api/cli.txt](api/cli.txt); the concepts are in the [user guide](user-guide.md).

## Commands

```bash
# Summary: format, time coverage, severities, top components, parsing quality.
logscope overview android.log

# Search: structured filters (AND) and terms (any by default, --all for every term).
logscope search android.log -t "no key" -t timeout --severity-min warn
logscope search android.log -c MediaCodec --regex -t 'dequeue|timeout'
logscope search android.log --around 9f2c41ab07d3:1048576 --before 10s --after 5s
logscope search android.log -t buffer --sort relevance      # severe, rare, first occurrences first

# Components ranked against symptoms, profiles and anchors; part of the top-k is exploratory.
logscope rank android.log -t "freeze,no key" -p android.playback --anchor 9f2c41ab07d3:1048576
logscope profiles

# Formats: built-in ones and mapping files with their status; trust a reviewed project file.
logscope formats
logscope formats trust .logscope/formats/acme.toml

# Time window around anchors: compact (repetitions grouped), raw, or summary (metrics,
# state transitions, first errors, gaps).
logscope timeline android.log --anchor 9f2c41ab07d3:1048576 --before 60s --after 10s
logscope timeline android.log --anchor 9f2c41ab07d3:1048576 --mode summary -p android.playback
# A source without timestamps (build or test output): records before and after the anchor,
# in file order, with no time inferred.
logscope timeline build.txt --anchor 4c1d0e8a92f7:20311 --before-events 30 --after-events 20
logscope search service.jsonl --attr status=504 --json

# Time histogram (ASCII bars), and activity anomalies with their evidence events.
logscope activity android.log --buckets 40
logscope activity android.log -c MediaCodec
logscope anomalies android.log
logscope related android.log --anchor 9f2c41ab07d3:1048576 --depth 2

# A good run against a failing one: new, missing, more and fewer patterns, and the first
# divergence with its event ids on both sides (files or captures).
logscope compare good.log bad.log
logscope compare cap_1f0c2a9d7e3b4c55 cap_8d2e71f0a3c94b15 --severity-min warn

# One timeline of several sources; clocks aligned by offset, event pairs, UTC or shared ids.
logscope merge device.log server.jsonl --around 9f2c41ab07d3:1048576 --after 5s
logscope merge main.log system.log --offset 2=0   # two logcat files of the same device
logscope merge device.log server.jsonl --filter 2:severity=warn

# The code statement that may have written a message (project sources, Git revision checked).
logscope code "dequeueOutputBuffer timed out after 1000ms (no input queued)" --tag MediaCodec --level warn
logscope code --literal "dequeueOutputBuffer" --root native --revision 721aad4

# Exact original lines, with context.
logscope evidence android.log -e 9f2c41ab07d3:1048576 --context-lines 5

# Run a command and capture its output: bounded preview, the command's own exit code.
logscope run -- cargo test
logscope run --condition version=1.3 --condition device=pixel8 -- adb logcat -d
logscope run --timeout 5m -- adb logcat -d -v threadtime

# Android devices, read-only: one device's log buffers, with its properties as conditions.
logscope adb devices
logscope adb dump --serial emulator-5554 --condition build=1.3.0

# Follow a device during a reproduction: rotating segments, markers, reconnection.
logscope adb follow --serial emulator-5554 --max-size 512m
logscope adb mark live_3f9c0a1b2c4d5e6f "tap play"
logscope adb status live_3f9c0a1b2c4d5e6f
logscope adb stop live_3f9c0a1b2c4d5e6f

# Freeze a session (running or not) and query its segments; gaps and markers included.
logscope adb snapshot live_3f9c0a1b2c4d5e6f
logscope search live_3f9c0a1b2c4d5e6f/snap-0001/seg-000004.log --term "dequeueOutputBuffer"
logscope adb purge live_3f9c0a1b2c4d5e6f

# Follow a growing file (through rotation and truncation) or the local systemd journal;
# mark, stop, status, snapshot and purge work on any session under `live` as under `adb`.
logscope live file /var/log/myservice/app.log --format syslog
logscope live journal --duration 30m
logscope live snapshot live_8a1d44e0c2b9f731

# Run a long-running command as a job: stdout and stderr, line by line, into the same
# rotating spool until it exits or is stopped; a stop reaches its descendants too.
logscope live run --duration 2h -- ./build/server --port 8080
logscope live mark live_5b0e9d2c7a134f86 "load test start"
logscope live stop live_5b0e9d2c7a134f86

# Follow a file or the journal of a remote host through the system ssh (key or agent
# authentication, host already known; fixed remote commands, a stop ends them too). A lost
# connection is retried for --reconnect-timeout (5m); the journal resumes after its last entry.
logscope live ssh web-1 --file /var/log/nginx/error.log
logscope live ssh admin@db-1 --journal --unit postgresql.service
logscope live source api                       # a [[live.sources]] entry of the user configuration
logscope captures list
logscope captures status cap_8d2e71f0a3c94b15
logscope captures purge --older-than 7d
logscope cache status                          # index cache size, quota, retention
logscope cache purge --older-than 30d          # index files are rebuilt on demand
logscope stats --since 7d                      # bytes captured, printed and delivered (estimates)
                                               # per tool and investigation: follow-up pages, cut
                                               # items, new and repeated evidence, elapsed time

# Claude Code hook handler (reads the event on stdin), a dry run, and the rules for wrap mode.
logscope hook pre-tool-use < event.json
logscope hook explain -- cargo test -p core     # would it be wrapped, and why (writes nothing)
logscope config permissions                    # LOGSCOPE_HOOKS=off turns every hook handler off
```

`logscope run` starts the program from its argument list (no shell), captures stdout and stderr into a private spool, indexes them and prints a preview: outcome, completeness, severities, first errors, last lines and the capture id. An output shorter than its preview is printed in full instead, after one `logscope capture <id>: <outcome>` line; for `cargo test|build|check|clippy` the preview adds an `outcome:` line with the test counts, failing tests, diagnostics per file and the first error ([ADR-0024](adr/0024-output-economy-and-hook-ergonomics.md)). It exits with the command's code (`128 + N` for signal N, 124 on timeout, 130 when cancelled); 125, 126 and 127 mean the wrapper failed before the launch, the program is not executable, or it was not found. Over MCP, `manage_captures` attaches a capture to an investigation so that its streams can be searched.

Every output is bounded (6,000 bytes by default, at most 16 KiB; `--max-bytes`/`--max-tokens` can only lower it) and redacted (Authorization, cookies, JWTs, query-string and `key=value` secrets such as `password=` or `token=`). Search terms match the message and the component name (`--target` narrows it; on OTLP and Windows event XML, the message is the decoded one with the attribute values, not the JSON or XML record, which `--target raw` matches); results come in file order unless `--sort relevance`; when a page is cut, `next page: --cursor …` (or `next_cursor` in JSON) continues it, and `remaining` gives the exact counts per severity and component of what it would return ([ADR-0021](adr/0021-remaining-summaries.md)). The first call on a file builds its index (columns spilled to disk as they are built, `--no-cache` keeps it in memory) and stores it under `$LOGSCOPE_HOME` (default `~/.local/state/logscope` on Linux, `%LOCALAPPDATA%\LogScope` on Windows); later calls verify it and map it read-only. Exit codes: 0 success, 1 usage error or invalid query, 2 unreadable or modified source or unsupported format, 3 resource limit, 4 permission denied, 5 cancelled, 10 internal error.

## Configuration

Optional `config.toml` (`LOGSCOPE_CONFIG`, otherwise `$XDG_CONFIG_HOME/logscope/` on Linux, `%APPDATA%\LogScope\` on Windows). An invalid file is an error, never ignored.

```toml
[budget]
investigation_soft_tokens = 40000   # warnings at 50/80/100 %, smaller pages beyond
investigation_hard_tokens = 120000  # optional: BUDGET_EXHAUSTED beyond; clients cannot raise it
call_target_tokens = 2000           # default output of one call (500 to 4000)

[redaction]
stable_substitutions = true         # [REDACTED:kind#tag]: same value, same tag (salted)

[capture]
max_stream_bytes = 1073741824       # per stream; beyond, drained and discarded (partial)
timeout_secs = 600                  # optional default timeout of `logscope run`
retention_days = 14                 # older captures of the project purged at the next run,
                                    # and ended live sessions at the next session
transparent_mode = "off"            # Claude Code hooks: off | observe | wrap (plugin/README.md)

[index]
max_cache_bytes = 8589934592        # index cache quota; least recently used files removed beyond
retention_days = 30                 # index files unused for longer are removed (0: never)

[access]
allowed_roots = ["/srv/logs"]       # absolute directories the MCP server may read besides the project

[adb]
mcp_tool = false                    # true lists the `adb_live` MCP tool (live Android sessions)
program = "/opt/android-sdk/platform-tools/adb"  # optional absolute path; `adb` from PATH otherwise
max_duration_secs = 3600            # longest session `adb_live` may start (60 to 86400)
max_bytes = 268435456               # bytes kept in the segments of such a session (at least 32 MiB)

[ssh]
program = "/usr/bin/ssh"            # optional absolute path for `logscope live ssh`; `ssh` from PATH otherwise

[live]
mcp_tool = false                    # true lists the `source_live` MCP tool (starts the sources below by name)
max_duration_secs = 3600            # longest session `source_live` may start (60 to 86400)
max_bytes = 268435456               # bytes kept in the segments of such a session (at least 32 MiB)

[[live.sources]]                    # started with `logscope live source api`; never read from a project
name = "api"
ssh = "web-1"                       # an alias of ~/.ssh/config or [user@]host
file = "/var/log/api/api.log"       # or `journal = true`, with an optional `unit`
format = "syslog"                   # optional; detected otherwise

[[redaction.rules]]
name = "internal_host"
pattern = '\b[a-z0-9-]+\.corp\.example\b'
```

A project can add redaction rules in `.logscope/redaction.toml` (`[[rules]]`, same fields); they can only add masking. User mapping files go in `formats/` next to `config.toml` (or `LOGSCOPE_FORMATS_DIR`); project ones in `.logscope/formats/` are read only once trusted ([docs/backend-authoring.md](backend-authoring.md)). User profiles go in `profiles/` next to `config.toml` (or `LOGSCOPE_PROFILES_DIR`); their format is in [docs/extending.md](extending.md#profiles). A `[[metrics]]` entry may declare `critical_below`/`critical_above`, and a `[[transitions]]` entry a `critical` list of states.

## Platforms

Linux (reference platform for the MVP) and Windows x86_64 (M6.2, [ADR-0017](adr/0017-windows-support.md)): the full test suite runs on both in CI. On Windows, `logscope run` resolves programs through `PATH`/`PATHEXT`, starts only `.exe`, `.com`, `.bat` and `.cmd` (batch arguments through the standard library's `cmd.exe` escaping, unescapable ones refused), and runs each command in a Job Object so that no descendant outlives a timeout, a cancellation or the end of the run. See [plugin/README.md](../plugin/README.md) for installation.
