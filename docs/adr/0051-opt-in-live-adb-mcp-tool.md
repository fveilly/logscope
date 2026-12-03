# ADR-0051: Opt-in `adb_live` MCP tool with fixed commands (M12)

- Status: Accepted
- Date: 2026-12-03
- Spec: sections 10.1, 13.4, 14, 16 (M12); ADR-0015, ADR-0048, ADR-0049, ADR-0050

## Context

The fourth M12 item asks for "explicitly authorised start/stop/status tools; no arbitrary shell". The spec sets the limits:

- section 10.1: "No arbitrary shell-execution MCP tool. Add the opt-in ADB tools only when live collection is implemented";
- section 13.4: "Opt-in acquisition, explicitly selected device (serial), fixed-argument command", never `logcat -c` or an arbitrary shell command, and "Live data is only sent to Claude on query calls, never continuously";
- section 14: no event can trigger a command, and a setting an assistant could change itself is not an authorisation.

Live collection exists in the CLI (ADR-0049, ADR-0050). The MCP server could only read files under its roots, so the model could not start a session or analyse one without Bash.

## Decision

### One opt-in tool

`adb_live` has six actions: `devices`, `start`, `status`, `mark`, `stop`, `snapshot`.

- **Opt-in:** the tool is removed from the server's router unless the user configuration sets `[adb] mcp_tool = true`. It is then absent from `tools/list`, from `capabilities` and from the server instructions. The body checks the setting again.
- **Who authorises:** the user configuration file only. It is outside the project, and no tool parameter or environment variable of the client can enable the tool or widen its limits.
- **Every action needs an investigation:** each response is debited from its budget like every other tool (ADR-0015).

### No program and no command from the client

- The adb program is `[adb] program` (an absolute path checked when the configuration is loaded), otherwise `adb` from PATH. The parameters have no program, path or argument field, and unknown fields are refused.
- The device commands are those of ADR-0048 and ADR-0049: `devices -l`, `-s SERIAL shell getprop` for five fixed properties, and `-s SERIAL logcat -v threadtime [-b all]`. The serial only selects among the devices `devices -l` listed (ADR-0048).
- `mark` labels (1 to 200 bytes) and `conditions` (at most 10 `KEY=VALUE`, redacted and truncated like `logscope run`'s) are data written to the journal. They are never arguments.

### Bounded sessions owned by the server

- `start` probes the device, then runs the collector of ADR-0049 on a thread of the server. It returns once the session's journal exists, or with the collector's error.
- **Duration:** a session lasts at most `[adb] max_duration_secs` (default 3600 s, 60 to 86400). A longer request is capped with a warning.
- **Size:** it keeps at most `[adb] max_bytes` (default 256 MiB, at least 32 MiB) in 16 MiB segments.
- **One at a time:** a second `start` while the first runs is refused with `CONFLICT`.
- **Shutdown:** the session is stopped when the server exits, however the transport ended, so no collector outlives the client.
- **Indexing:** sealed segments are indexed into the cache as they are sealed, as with `logscope adb follow` (ADR-0050).

### The other actions

- **`status`:** state, counters, segments, gaps and the last ten markers of a session.
- **`mark` and `stop`:** use the request file of ADR-0049, so they also work on sessions started with `logscope adb follow`. Each waits up to 10 s for the journal to show the marker or the end, so a following `snapshot` sees it.
- **`snapshot`:**
  - freezes the session (ADR-0050) and attaches each frozen segment to the investigation as a source of kind `live`;
  - returns the summary of `logscope adb snapshot`, with each segment's source label.
- **Reloading:** a frozen segment is reloaded in later calls like a capture spool. The server accepts it because it lies under the installation's `live/` directory, not because it is under an allowed root. It is displayed as `live_<id>/snap-NNNN/seg-NNNNNN.log`.

Live lines reach the model only through `snapshot` and the query tools on the attached segments, never continuously.

### Shared code

The live session directory, device probing, frozen segment names and snapshot summary move into the `logscope_mcp::live` module, used by the CLI and the tool. The conditions parser moves into `logscope_mcp::captures`.

## Consequences

- An agent can drive a reproduction (start, mark the user's steps, snapshot, query, stop) without Bash and without any way to run another command.
- **Tests, with `fake-adb`, through `logscope mcp`:**
  - without the setting, the tool is not listed;
  - with it:
    - the tool and the instructions are listed;
    - a `program` field is refused;
    - `devices` lists the fake device;
    - a longer duration is capped with a warning;
    - a second `start` is refused;
    - a marker is recorded while lines arrive;
    - the snapshot attaches the segment as `s1` with every line, and the marker's event is read with `read_evidence`;
    - `stop` ends the session, and a second `stop` is refused;
    - a session still running when the server exits is found stopped;
    - every adb call is one of the fixed read-only commands.
- **Not covered:**
  - a session started by the server survives only as long as the server. A long unattended capture is still `logscope adb follow` in a terminal.
  - one session at a time per server.
  - `purge` stays a CLI command: deleting captured data is the user's decision.

## Rejected alternatives

- **Spawning `logscope adb follow` as a detached process:** the session would outlive the client with nobody to stop it. It would also need a hidden command-line option to name the session.
- **Separate tools per action:** six more entries in every client's tool list for one opt-in feature. One tool with typed actions follows `manage_captures`.
- **Letting the client pass the adb path, or enabling the tool by an environment variable of the plugin:** either is a setting the model or the project could change.
- **Streaming new lines to the model:** contrary to section 13.4, and unbounded.
