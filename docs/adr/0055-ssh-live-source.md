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
  - code 255 after some output is `device_lost`, the state of a lost source; reconnection is the next item;
  - any other code is `exited`, and the CLI exits with it.
- Checked with the system client (OpenSSH for Windows 9.5p2) against an unresolvable host: the options are accepted and the session ends `failed` with code 255 and `ssh`'s message in `stderr.log`.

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
