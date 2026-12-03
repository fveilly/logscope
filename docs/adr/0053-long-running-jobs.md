# ADR-0053: Long-running commands as live jobs (M12)

- Status: Accepted
- Date: 2026-12-03
- Spec: sections 11.4, 13.4, 16 (M12); ADR-0014, ADR-0017, ADR-0049, ADR-0050, ADR-0052

## Context

The last M12 item asks for "explicitly authorised long-running processes: job identifier, status, stop, incremental snapshots, quotas/rotation and descendant cleanup", with "no transparent support for background jobs or TTY without specific validation".

`logscope run` (ADR-0014) is made for finite commands: it captures everything, then indexes and prints a preview at the end. A server or a daemon run in the foreground does not end, and its output can grow without bound.

Live sessions (ADR-0049, ADR-0050, ADR-0052) already provide most of what such a process needs:

- an identifier;
- `status`, `mark` and `stop` from other processes;
- segments with a quota, and `rotated` gaps;
- snapshots with incremental indexing.

What they lack is a source that starts a command and owns its process tree.

## Decision

### A command as a live source

`logscope live run [--format F] [spool options] -- PROGRAM ARGS...` runs one command as a live session: a job. The session id (`live_<16 hex>`) is the job id, printed on the first stderr line. The other live commands (`status`, `mark`, `stop`, `snapshot`, `purge`) work on it like on any session.

The command is started like `logscope run` starts one (section 11.4):

- from its argument list, without a shell;
- with the inherited working directory and environment, and a closed stdin;
- on Windows, with the same `PATH`/`PATHEXT` resolution and the same refusal of scripts other than `.bat` and `.cmd`.

A program that cannot be started leaves no session behind.

### Stdout and stderr in one stream

Both streams go to the segments, because a command's logs are often on stderr (section 11.4: "never assume stderr = error"). They share the queue of ADR-0049, line by line:

- each stream queues only whole lines, and keeps a partial line until its end arrives;
- a line longer than 64 KiB is queued without waiting for its end, and may then be interleaved with the other stream;
- a last line without its end gets one: that byte is counted as received.

Each stream keeps its own order. Lines from the two streams are kept in the order they were read.

### Process tree and descendant cleanup

The command runs in its own process group on Unix and in a Job Object on Windows, as with `logscope run` (ADR-0017). The session ends in one of these ways:

- **A stop** (a stop request, Ctrl-C, `--duration`):
  - Unix: SIGTERM to the group, then SIGKILL after the grace period (`[capture] grace_ms`, 2 s by default);
  - Windows: the whole job is terminated, because there is no graceful stop for console programs without a console.
  - The state is `stopped`, and the exit code after the stop is recorded.
- **The command exits on its own:**
  - the state is the new `exited`, with its exit code (`128 + N` for signal N on Unix);
  - descendants still alive when its output ends are terminated.
- **Descendants keep the output open after the command exited:** they are given the grace period (at least 500 ms), then terminated. The end reason says so.

`logscope live run` exits with the command's code when it exits on its own, 0 when it was stopped, and 1 when the session failed.

### What is not supported

- **No terminal:** stdin is closed, and no pseudo-terminal is allocated.
- **No background job:** a command that detaches from its group or job is not followed. This includes `setsid`, and `CREATE_BREAKAWAY_FROM_JOB` on Windows.
- **No shell:** pipelines, redirections and `&` are not interpreted.
- **One command per session.**

### Authorisation

The MCP server never launches processes (section 11.4), and `adb_live` does not start jobs.

- **Starting:** Claude starts a job like any command, through Bash under the user's permission rules, for example `Bash(logscope live run -- ./build/server:*)`. It runs in the background (`run_in_background`).
- **Transparent mode:** the `wrap` hook never rewrites a background call, so a job is never started implicitly.
- **Afterwards:** the job is read, marked, stopped and frozen with `logscope live ...` or with `adb_live` when it is enabled.
- **Privacy:** the session's journal keeps the command's arguments locally. `status --json` redacts them, and the program name alone is the session's target.

## Consequences

- A service can be run during a reproduction, marked, frozen and queried while it keeps running, within a disk quota, and stopped with its whole tree.
- **Tests:**
  - unit tests: two streams sharing the queue queue whole lines, and the end comes after both;
  - through the binaries, with `fixture-cmd`:
    - a job stopped by `live stop` takes its descendant with it;
    - 2,000 lines alternating between stdout and stderr are kept whole, each stream in order;
    - an exit code of 3 is the wrapper's;
    - a descendant that keeps the output open is terminated after the grace period, and the end reason says so;
    - a missing program starts no session;
    - on Windows, a collector killed by force takes its job with it, because its Job Object closes.
- **Not covered:**
  - on Unix, a collector killed by force (SIGKILL) leaves the job's process group running. Its session reads as `interrupted`, and `live stop` cannot reach it. Killing a group recorded by a dead collector could hit a reused process id.

## Rejected alternatives

- **Detaching `logscope live run` itself (a daemon):** a hidden background process is what the spec excludes. Claude Code's background Bash calls already keep the collector visible and stoppable.
- **Starting jobs from the MCP server, even from an allowlist:** the spec keeps process launches under Claude Code's permission rules, which apply to the exact command string.
- **Two spools, one per stream:** a snapshot would give two sources whose order between them is lost. One stream of whole lines keeps the order in which they were read.
- **A pseudo-terminal:** it would change the program's behaviour (colours, prompts, buffering), and needs separate validation, as the spec says.
