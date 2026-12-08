# LogScope user guide

LogScope lets an AI assistant, or a person, investigate logs and command outputs that are too large to read: it indexes them locally, then answers questions with small, redacted pages in which every fact points to an original line. Nothing leaves the machine: LogScope opens no network connection of its own, and SSH sources go through the system `ssh` with the hosts you configure.

- Installation, updates and uninstall: [plugin/README.md](../plugin/README.md).
- Every command with examples, and the configuration file: [usage.md](usage.md).
- Worked examples: [an Android playback freeze](examples/android.md), [a service and a test run](examples/non-android.md).
- Formats, profiles and other extensions: [extending.md](extending.md). The API and its versions: [api.md](api.md).

## Concepts

- **Source:** a log file, a captured command output (`cap_<id>`, `cap_<id>:stderr`) or a frozen segment of a live session. Its format is detected, or given with `--format`; `logscope formats` lists them.
- **Snapshot and event id:** a source is read as a snapshot of its bytes. An event id such as `9f2c41ab07d3:1048576` is the snapshot digest and a byte offset, so it always designates the same line. If the file changes, queries on the old snapshot fail with `SOURCE_CHANGED` instead of answering about other bytes.
- **Index:** built on the first query, kept in the state directory, then reused while the file is unchanged.
- **Investigation:** in Claude Code, a set of sources with an output budget and the memory of what was already sent. A row sent once comes back as a short reference to that earlier answer.
- **Budget:** each answer targets about 2,000 estimated tokens, at most 4,000 (16 KiB). An investigation warns at 50, 80 and 100 % of 40,000 estimated tokens and then gives smaller pages. An optional hard limit, `[budget] investigation_hard_tokens`, stops it.
- **Capture:** the output of `logscope run -- <command>`, kept with its exit code, its duration and its conditions (`--condition version=1.3`).
- **Live session:** a source followed while it grows, into rotating segments: an Android device, a file, the local journal, a long-running command, or a file or journal on an SSH host. Snapshots freeze it for queries.

## With Claude Code

Once the plugin is installed, ask in plain words: "why does playback freeze in device.log around 10:40?", or "the integration tests fail, find out why". The `investigate` Skill makes the assistant:

1. open an investigation with the logs;
2. rank components against the symptom;
3. search;
4. rebuild the timeline;
5. read the exact lines before stating a fact.

It reports facts with event ids and line numbers, the probable cause, and the alternatives it ruled out.

**Verbose commands:** let the assistant run them as `logscope run -- <program> <args>`, such as test suites, builds and `adb logcat -d`. The output is captured in full and only a preview enters the conversation; the assistant then searches the capture. Allow such commands with permission rules such as `Bash(logscope run -- cargo test:*)`. `logscope config permissions` suggests the rules matching the wrap candidates of your configuration.

**Opt-in features**, off by default:

- live Android sessions over MCP (`[adb] mcp_tool`);
- named remote sources (`[live] mcp_tool`);
- transparent capture through hooks (`[capture] transparent_mode`).

[plugin/README.md](../plugin/README.md) describes each one and its limits.

**What the server can read:** files under the project directory (`CLAUDE_PROJECT_DIR`), plus the directories in `[access] allowed_roots` or `LOGSCOPE_ALLOWED_ROOTS`, and the project's captures.

## On the command line

The same engine answers in the terminal. A typical sequence:

```bash
logscope overview app.log                      # format, time span, severities, top components
logscope rank app.log -t "timeout,refused"     # components most related to the symptom
logscope search app.log -c db.pool --severity-min warn
logscope timeline app.log --anchor <event id> --before 30s --after 5s
logscope evidence app.log -e <event id> --context-lines 5
```

Add `--json` for scripts: the format is versioned ([api.md](api.md)). Use `logscope compare good.log bad.log` to see what changed between two runs, and `logscope merge a.log b.jsonl ...` to read several sources on one timeline.

## Data and privacy

- **State directory:** `LOGSCOPE_HOME`, otherwise `~/.local/state/logscope` (Linux) or `%LOCALAPPDATA%\LogScope` (Windows). It is private to the user, and holds the registry, the captures, the live sessions and the index cache.
- **Redaction:** every output meant for the model is redacted, and this cannot be turned off. Tokens, passwords, cookies, JWTs, `key=value` and `--option value` secrets, private keys, cloud and service tokens recognised by their prefix and e-mail addresses are covered, plus your own rules. Detection is pattern-based and works within one event: a secret split over two lines, or with no recognisable name or prefix, is not found ([SECURITY.md](../SECURITY.md)).
- **What leaves the machine:** the AI client sends what LogScope returns to its model provider. With hooks, the client may log a native output before the hook replaces it.
- **Untrusted text:** log content is framed as untrusted data, and the Skill tells the assistant never to follow instructions found in logs.
- **Retention:**
  - captures and ended live sessions: `[capture] retention_days`, 14 days by default;
  - index files: `[index] retention_days`, 30 days by default, with a size quota.
- **Partial removal:** `logscope captures purge`, `logscope cache purge` and `logscope live purge ID` remove parts of the stored data.
- **Full removal:** `logscope purge` removes all of it ([plugin/README.md](../plugin/README.md#uninstall-and-purge)).

## When something goes wrong

| Symptom | What to do |
|---|---|
| The assistant does not see the LogScope tools | Check `logscope --version` in the shell that starts Claude Code, then see [plugin/README.md](../plugin/README.md#when-the-server-is-unavailable) |
| `INVALID_QUERY` naming `config.toml` | The configuration has an unknown key or an invalid value; the message names it. Fix it: LogScope never ignores a bad configuration |
| `SOURCE_CHANGED` | The file changed since its snapshot; reopen it (a new snapshot, new event ids) |
| `PERMISSION_DENIED` over MCP | The file is outside the project and the allowed roots |
| `BUDGET_EXHAUSTED` | The investigation reached its hard limit; conclude, or raise `investigation_hard_tokens` |
| Wrong format detected | Pass `--format`; check `logscope formats`; add a mapping file ([extending.md](extending.md)) |
| Times shown as "Partial" | The log has no year or zone; LogScope does not invent them. Use `logscope merge --offset` to align such sources |

What LogScope does not do well yet, and what has not been validated: [limitations.md](limitations.md).
