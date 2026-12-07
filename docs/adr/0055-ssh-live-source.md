# ADR-0055: Remote live sources through the system OpenSSH client (M12.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 1.3, 3, 16 (M12.1); ADR-0049, ADR-0052, ADR-0053, ADR-0054

## Context

M12 postponed remote collection "until authentication is specified" (ADR-0052). Remote logs can already be followed as a job (ADR-0053):

```text
logscope live run -- ssh -o BatchMode=yes HOST "tail -F -n 0 /var/log/app.log"
```

That form has four gaps:

- a dropped connection ends the session;
- a stop ends the local `ssh` but not always the remote command;
- the remote command line is free text, so it cannot be offered to the MCP server;
- nothing checks what is sent to the remote shell.

The first M12.1 item asks how authentication, the remote command and the stop are handled. The facts below come from the OpenSSH manual pages (`ssh(1)`, `ssh_config(5)`, `sshd_config(5)`, man.openbsd.org):

- the command's arguments "will be appended to the command, separated by spaces, before it is sent to the server";
- a requested command "is invoked by using the user's login shell with the -c option";
- `ssh` "exits with the exit status of the remote command or with 255 if an error occurred";
- `BatchMode=yes` disables "user interaction such as password prompts and host key confirmation requests";
- `ServerAliveInterval` is 0 (off) by default and `ServerAliveCountMax` is 3.

Windows 10 and later ship the OpenSSH client (`C:\Windows\System32\OpenSSH\ssh.exe`; 9.5p2 on the development machine).

## Decision

### Authentication stays with OpenSSH

- **The program:** LogScope runs the system `ssh` program: `[ssh] program` from the user configuration, otherwise `ssh` found through `PATH` as `logscope run` finds programs. It links no SSH library and opens no socket. The "no network code" finding of ADR-0054 stays true: the network access is OpenSSH's, under the user's own keys.
- **Keys, agent and `~/.ssh/config`:** they are OpenSSH's. Ports, users, jump hosts and identities go in `~/.ssh/config`, and LogScope names a host only.
- **No password or passphrase passes through LogScope:**
  - `ssh` gets `-o BatchMode=yes`, and its stdin is a pipe on which LogScope writes nothing;
  - a key that needs a passphrase must be in an agent;
  - a host that asks for a password fails with code 255, reported as an authentication or connection error.
- **Host keys:** an unknown or changed host key fails the connection the same way. LogScope never sets `StrictHostKeyChecking`, `UserKnownHostsFile` or any other option that weakens host key checking. The user connects once interactively to accept a new host.
- **Fixed client options:** `-T` (no terminal), `-o BatchMode=yes`, `-o ConnectTimeout=10`, `-o ServerAliveInterval=15`, `-o ServerAliveCountMax=3`. Command-line options take precedence over `~/.ssh/config`, so a lost connection is noticed by the client within about 45 seconds.

### The remote command is fixed and checked

- **Host:** the host is an alias or `[user@]host`, made only of ASCII letters, digits and `.`, `_`, `-`, `@`, `:`. It must not start with `-`, so it can never be read as an option.
- **Arguments:** LogScope sends one command string. The login shell may be `bash`, `zsh`, `fish` or `csh`, so the string runs a fixed POSIX `sh` script inside single quotes: `sh -c '...'`.
  - The script holds no single quote, backslash or backtick. Its arguments are in double quotes.
  - Remote arguments are refused, never escaped, when they hold a character outside a conservative set:
    - a file path must be absolute and made of ASCII letters, digits, spaces and `/ . _ - + , = @ % :`;
    - a systemd unit must be made of ASCII letters, digits and `@ . _ - :`, and must not start with `-`;
    - a journal cursor must be made of ASCII letters, digits and `= ;`.
  - A refused argument is a usage error (exit code 2) before any connection.
- **The script** (file source; the journal source runs `journalctl --follow --output=json --quiet` with `--since=now` or `--after-cursor="CURSOR"`, and `--unit="UNIT"` when given):

  ```sh
  exec 3<&0
  tail -F -n 0 -- "PATH" & p=$!
  { cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; } 2>/dev/null & w=$!
  exec 3<&-
  wait $p; s=$?
  kill $w 2>/dev/null
  exit $s
  ```

  - The script is sent on one line, with `;` in place of the line ends.
  - `tail -F` is not POSIX, but GNU, BSD and BusyBox `tail` have it. Remote hosts need a POSIX `sh`; Windows hosts are not supported.
  - Checked locally with the `sh` of Git for Windows and GNU `tail`:
    - closing stdin ends the script with 143, after the lines written before;
    - a command that fails at once ends it at once, with the command's code (1);
    - no `tail` is left in either case.

### Stop and lost connections

- **The watchdog:** without a terminal, nothing in the OpenSSH manuals says the remote command is signalled when the session ends. So the stop does not rely on a signal:
  - the script's watchdog reads the session's stdin, which LogScope keeps open as a pipe, unlike jobs (ADR-0053), whose stdin is closed;
  - when that stdin ends, the watchdog kills the remote `tail` or `journalctl`.
- **Stop:** LogScope closes the stdin pipe and waits up to `[capture] grace_ms` for `ssh` to exit. It then terminates the local `ssh` like a job's process tree. The session ends as `stopped`.
- **Commands that end on their own:**
  - the script returns the remote command's code, and the watchdog is killed first, so a reused process id is never signalled;
  - code 255 is a lost or refused connection;
  - any other code ends the session as `exited` with that code, as for jobs.
- **Lost connection:** the local side learns it from `ServerAliveInterval` (exit code 255). The remote side ends the command when `sshd` closes the session, which closes the watchdog's stdin. When that happens depends on the server's `ClientAliveInterval` and TCP keepalive, which LogScope does not control. Until then a remote `tail` keeps running and dies on its next write.
- **Reconnection:** this is the third M12.1 item. The decision here only fixes what the commands allow:
  - **journal:** the last `__CURSOR` of the received JSON lines restarts with `--after-cursor`, so nothing is lost or repeated;
  - **file:** `tail -F -n 0` starts again at the end. The `disconnected` gap records an unknown number of lost bytes, never a guess.

### Recorded in the session

The journal records the source kind `ssh`, the host as typed (`host`), the remote file's name (`file`), the full `ssh` command with the script (`command`), and the code `ssh` ended with (`exit_code`). The host and the command are redacted on output like a job's arguments (ADR-0054). Nothing from the remote host is run locally.

### Implementation (second M12.1 item, 2026-12-07)

- `logscope live ssh HOST --file PATH [--format F]` and `logscope live ssh HOST --journal [--unit UNIT]`, with `--ssh PROGRAM` or `[ssh] program` (an absolute path), otherwise `ssh` from `PATH`. Arguments are checked before a session or a connection exists.
- The remote journal is read as `journald`; a file's format is the user's choice or detected, as for `live file`.
- **End states:**
  - a stop, `--duration` or Ctrl-C closes stdin, waits up to `[capture] grace_ms` for `ssh` to exit, then kills `ssh`. The session is `stopped`, with the code `ssh` returned (143 when the watchdog ended the remote command);
  - code 255 before any output is `failed` (refused, unknown host, authentication);
  - code 255 after some output is `device_lost`, the state of a lost source (since the third item: once reconnection gives up);
  - any other code is `exited`, and the CLI exits with it.
- Checked with the system client (OpenSSH for Windows 9.5p2) against an unresolvable host: the options are accepted and the session ends `failed` with code 255 and `ssh`'s message in `stderr.log`.

### Reconnection (third M12.1 item, 2026-12-07)

- **Connected or not:** an `ssh` that delivered output, or ran at least 15 seconds (past `ConnectTimeout`, which covers the connection and the key exchange), was connected.
  - Code 255 from an `ssh` that never connected, at the first attempt, fails the session (`failed`).
  - Code 255 from a connected `ssh` opens a `disconnected` gap at the current position, drops the partial line, and sets the state to `reconnecting`.
- **Retries:** `ssh` is started again after 1, 2, 4, 8 and then every 15 seconds, while stop requests, markers, the duration and cancellation are still served. After `--reconnect-timeout` (5 minutes by default) without a connection, the session ends as `device_lost`.
- **The gap's end:** an attempt sets the gap's `until_ms` when it starts, and clears it again if it never connected. A gap that never ends keeps `until_ms` empty.
- **Journal:** LogScope keeps the `__CURSOR` of the last whole entry written. `journalctl` prints `__CURSOR` in its JSON output (`--output-fields` in journalctl(1): it is "always printed"), and `--after-cursor` starts "after the location specified by the passed cursor". The next attempt uses `--after-cursor="CURSOR"` in place of `--since=now`, so no entry is repeated and none is lost while the remote journal keeps it.
  - The manual says that "the format of the cursor is private and subject to change". A cursor with characters outside letters, digits, `=` and `;` is never sent: the attempt then starts `--since=now`, and the gap says that entries logged meanwhile are missing.
  - The manual does not describe `--after-cursor` together with `--follow`; this is checked with `fake-ssh` only, and on a real host as part of the M12.1 acceptance.
- **File:** the next attempt runs the same `tail -F -n 0`, from the file's end. The gap says that lines written meanwhile are missing, with an unknown size.
- **Stop:** unchanged from the second item. The stdin watchdog ends the remote command on every stop, without a terminal or a remote process id. The Unix test with the real script checks that no process still follows the file after a stop.

### Host clock (fourth M12.1 item, 2026-12-07)

- **The probe:** once, before the first connection, a second `ssh` with the same fixed options runs `sh -c 'date -u +%s.%N; read x; date -u +%s.%N; date +%z'`.
  - LogScope sends a line after the first answer (`t2`) and reads the second time `r` at `t3`. The offset is `r - (t2 + t3) / 2`, and the uncertainty is half the round trip, at least 1 ms. This is one NTP-style exchange: the connection's own setup is not part of it.
  - `%N` is a GNU extension. When `date` prints it as `%N` or `N`, the time is read to the second, and half a second is added to the uncertainty.
  - The probe has 20 seconds. Its failure never stops the session: the conditions then say `clock_offset_ms=unknown` and `clock_probe` gives the reason.
- **Recorded:** `clock_offset_ms` (the host's clock minus this machine's), `clock_uncertainty_ms` and `clock_utc_offset` (`+0100`) in the session's conditions, so snapshots and status show them. A reconnection does not probe again.
- **Merged timelines:** a frozen segment knows the clock of the machine it came from: an SSH session's probed clock, or this machine for a followed file, the local journal or a job (ADB devices are not known). `merge` and `timeline` with `sources` use a new method, `host_clock` (ADR-0026 amendment), after explicit offsets and event pairs and before `utc`, when both sources have one and at least one was probed.
  - UTC clocks: the offset is the difference of the two host offsets. This corrects a skew that `utc` would assume away.
  - Local times also need both hosts' UTC offsets, which only probed hosts have: LogScope reads no time zone database. Without them, a warning says so, and the next methods apply.
  - A probed source merged with a source of unknown origin (a plain file) gets a warning with the offset that would align it if that file was written on this machine; nothing is assumed.
- **Markers:** they are placed by stream position and recorded with this machine's time; the probed offset converts between that time and the host's.

### Named sources (fifth M12.1 item, 2026-12-07)

- **Declared by the user:** `[[live.sources]]` entries of the user configuration give a `name`, the `ssh` host (an alias of `~/.ssh/config` or `[user@]host`), either `file` (with an optional `format`) or `journal = true` (with an optional `unit`). At most 64 entries; a name is 1 to 64 letters, digits, `.`, `_` or `-`, and unique. A malformed entry makes the whole configuration invalid, as for every other section.
- **Started by name:** `logscope live source NAME` starts the same session as `logscope live ssh` with the declared host and target: same checks of the host, path and unit, same reconnection, clock probe and spool options. `--ssh` and `--reconnect-timeout` stay command-line options. The session's conditions gain `live_source=NAME` unless the user gave one.
- **Never from the project:** the entries are read only from the user configuration (`LOGSCOPE_CONFIG` or the default location). A repository cannot declare a host or a path that LogScope would connect to; no `.logscope/` file is read for them.
- **Unknown names:** the error lists the declared names (or says none is declared) and no `ssh` is started.

### MCP start of named sources (sixth M12.1 item, 2026-12-07)

- **Opt-in:** the `source_live` MCP tool is listed only when the user configuration sets `[live] mcp_tool = true`, as `adb_live` needs `[adb] mcp_tool` (ADR-0051). Declared sources alone do not list it. An assistant cannot enable it: the user configuration is never read from the project.
- **Names only:** the actions are `sources` (the declared names and their kind, `file` or `journal`; no host or path), `start` (a declared name), `status`, `mark`, `stop` and `snapshot`. The parameters are closed: a host, a path, a unit, a format or a program given by the client is refused, and an undeclared name is `NOT_FOUND` before any `ssh` runs. The `ssh` program comes from `[ssh] program` or PATH, as for the CLI.
- **Bounds:** a session lasts at most `[live] max_duration_secs` (3600 by default, 60 to 86400; a longer request is capped with a warning) and keeps at most `[live] max_bytes` (256 MiB, at least 32 MiB). A lost connection is retried for 5 minutes. As for `adb_live`, one session started by the server runs at a time, and it is stopped when the server exits.
- **Shared session actions:** `status`, `mark`, `stop` and `snapshot` are the same code in both tools. The status of an SSH session shows its `host:path` target through the redaction rules, like log text; a snapshot gives a `serial` only for ADB sessions.

### Tests and privacy audit (seventh M12.1 item, 2026-12-07)

- **Fake `ssh`:** besides the fixed options, the host and the exact script, `fake-ssh` follows a remote file by name as `tail -F` does: a truncated file is read again from its start, and a replaced one is read from the start of the new file, with `tail`'s notices on stderr. A test rotates and truncates the remote file: every line arrives once, in order, on one connection and without a gap, and the notices stay in `stderr.log`. Rotation is left to the remote `tail -F`, so a real one is part of the acceptance on a host.
- **Refused authentication:** with `Permission denied (publickey).` and code 255, the session fails at once: one probe, one connection, no retry, and the message in `stderr.log`.
- **Privacy:** the audit is recorded as an amendment of ADR-0054. The host is now redacted in the end reason, the gap details and the first line of a session, as it already was in the status.

## Consequences

- No new dependency and no network code in LogScope.
- **Users:**
  - users with key or agent authentication get remote following without a plugin;
  - hosts that need a password, a passphrase without an agent, or a first host key confirmation need one interactive `ssh` first;
  - file paths with characters outside the set, such as quotes, `$` or non-ASCII characters, are refused. The user can follow a link with a plain name instead, or use `logscope live run`.
- **Tests:**
  - a fake `ssh` checks the fixed options, the host and the exact command string;
  - where a POSIX `sh` exists, the fake runs that string through `sh -c`, so the script itself runs in the tests;
  - remote stop and lost connections against a real `sshd` are part of the M12.1 acceptance.

## Rejected alternatives

- **An SSH library (`russh`, `libssh2`):** it would reimplement keys, agents, `known_hosts`, jump hosts and `~/.ssh/config`. It would also put network code in LogScope and passphrases within its reach.
- **A terminal (`-tt`) so that `sshd` hangs up the command:** line ends become CRLF, stderr is merged into the log, and the terminal settings of the remote host change the output.
- **The remote process id and a second `ssh ... kill PID` on stop:** it needs a second connection, which is exactly what is missing when the connection is lost.
- **Escaping arbitrary remote arguments:** the escaping rules depend on the login shell (`fish` treats backslashes in single quotes differently from `sh`). Refusing is simpler and cannot be wrong.
- **A plugin for remote sources:** spawning a program and reading lines needs no foreign code. Custom protocols stay in M14.
