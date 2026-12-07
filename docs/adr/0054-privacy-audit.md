# ADR-0054: Privacy audit before 1.0 (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 14, 16 (M13); ADR-0005, ADR-0017, ADR-0023, ADR-0037, ADR-0049 to ADR-0053

## Context

The first M13 item asks for a "privacy audit: redaction, permissions, cache, injections, paths, quotas and disabled telemetry". The leak tests of M3 and M5 cover the analysis commands and the MCP tools of their time. Since then, M9 to M12 have added several surfaces:

- comparisons, merged timelines and identifier expansion;
- source views;
- captures with conditions;
- live sessions and jobs.

This ADR records what was checked, what was found and fixed, and what remains.

## Decision

### Findings and fixes

1. **Live sessions printed secrets.**
   - Where: `logscope adb|live status` (text and JSON) and `snapshot` (JSON).
   - What leaked:
     - marker labels, which the user types and may hold a token;
     - conditions such as `--condition password=...`, which were printed as given.
   - The MCP snapshot and the capture summaries (`captures status|list`, `manage_captures`) printed conditions raw too.
   - Fix:
     - conditions are redacted everywhere, each value in the context of its key (`redacted_conditions`, as attributes are);
     - marker labels and a job's arguments are redacted in the CLI as they already were over MCP.
2. **No private ACL on Windows outside the profile.**
   - `ensure_private_dir` set permissions 0700 on Unix only. On Windows, a `LOGSCOPE_HOME` outside `%LOCALAPPDATA%` inherited whatever its parent allowed. ADR-0017 had listed this as not verified.
   - Fix: on Windows, the directory now gets a protected DACL with two entries, both inherited by what it holds:
     - full access for the current user, by the SID of the process token;
     - full access for `SYSTEM`.
   - The current user is named by SID rather than as the owner (`OW`): a directory owned by someone else would otherwise stay open to that owner.
   - The APIs come from `windows-sys` 0.61, feature `Win32_Security_Authorization`:
     - `OpenProcessToken` and `GetTokenInformation(TokenUser)`;
     - `ConvertSidToStringSidW`;
     - `ConvertStringSecurityDescriptorToSecurityDescriptorW` with `D:P(A;OICI;FA;;;<user SID>)(A;OICI;FA;;;SY)`;
     - `SetFileSecurityW` with `DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION`.
   - These are local `unsafe` calls under ADR-0008, each with its justification.
3. **The index cache could be readable by others (Unix).**
   - An analysis command run before any other created `<state>/index` with `create_dir_all`, under the user's umask, and nothing made the state directory private first. Cached indexes hold the log's text.
   - Fix: the CLI makes the state directory private before it builds the cache, and the MCP server does so at startup.
4. **Live sessions had no retention.**
   - A stopped session kept up to its quota (256 MiB by default) until an explicit `purge`.
   - Fix: sessions that are no longer running and were last updated more than `[capture] retention_days` ago (14 by default; 0: never) are deleted when the next session starts. This is the same rule as for captures, applied by the CLI and by `adb_live`.

### Checked without finding

- **Redaction:**
  - every analysis command and output mode (M3 and M5 tests);
  - `related`, `compare`, `merge` and `code` in text and JSON (new tests);
  - the MCP views `compare`, `related` and `source`, already tested with secrets;
  - the `run` preview and the hook outputs, which carry only that preview and fixed sentences.
  - Redaction cannot be turned off at all. Project rules (`.logscope/redaction.toml`) can only add masking.
- **Injections:**
  - the MCP instructions and the Skill state that log text is untrusted data;
  - no tool runs a command from log content. `adb_live` runs only fixed commands, with the program from the user configuration;
  - project mapping files are read only once trusted (ADR-0037).
- **Paths:**
  - MCP paths are checked lexically against the allowed roots before any file system access, then canonicalised;
  - frozen segments are named by a strict pattern: a 16-hex session id, `snap-NNNN` and `seg-NNNNNN.log`, so no component can climb out;
  - source search stays inside its roots (ADR-0043).
- **Quotas:**
  - captures: per-stream cap and retention;
  - the index cache: quota and retention (ADR-0023);
  - live sessions: segment quota, the 16 MiB queue of ADR-0049, `stderr.log` capped at 1 MiB, and now retention;
  - the MCP tool: duration and byte caps, one session at a time;
  - output budgets on every call.
- **Telemetry:** none. No dependency in `Cargo.lock` is an HTTP or TLS client, and no code opens a socket (`std::net` is not used). `logscope stats` reads the local registry only.

### Not covered

- **Hooks are not a privacy boundary** (ADR-0005): the client may record a command's native output before a hook replaces it.
- **Redaction rules are patterns:** a secret in a form they do not know (a bare value without a key, an unknown token format) is not masked. Project rules can add patterns.
- **Live sessions:**
  - `requests.jsonl` and the markers of a session are not capped in number (each label is capped at 200 characters). They are written only by the user's own commands.
  - Any file under `<state>/live` can be opened through the MCP server, not only frozen segments: journals, `requests.jsonl` and `stderr.log` are the user's own data and are redacted like any source.
- **The Windows ACL:**
  - it is set by `SetFileSecurityW`, which does not rewrite what a directory already holds: existing subdirectories keep their own ACL;
  - it is checked by a unit test on Windows, and the Unix permissions by an integration test that runs on Linux.

### Amendment of 2026-12-07: SSH sources (M12.1, ADR-0055)

The SSH surface was audited the same way: `logscope live ssh`, named sources (`logscope live source`), the `source_live` MCP tool and the host clock probe.

- **Finding: the host was printed raw in some outputs.** The `host` field of a live session's status was redacted, but the same host was printed without redaction in four places:
  - the reason a session ended (`could not connect to ...`, `was lost and is not back ...`);
  - the detail of a `disconnected` gap;
  - the first line of `logscope live ssh|source`;
  - over MCP, the `end_reason` of a status and the gap details of a snapshot.
  - A host or path in a named source comes from the user configuration, so the CLI's output, which the model reads through Bash, should not expose it unmasked.
  - Fix: all of these now go through the redaction rules, like the host field and the MCP status target. A test masks `*.corp.example` with a user rule and checks every output of a lost session.
- **Checked without finding:**
  - authentication: every call carries `BatchMode=yes`, so no password or passphrase prompt can appear, and host key checking is never weakened. A refused authentication fails at once without a retry (test);
  - the model never chooses a host, a path, a unit or a program: `source_live` takes a declared name, its parameters are closed, and `sources` lists names and kinds only (test);
  - named sources are never read from a project. The one project file LogScope reads, `.logscope/redaction.toml`, refuses a `live` section (test);
  - MCP error messages are redacted, so a declared host or path in an error is masked by the same rules;
  - the clock probe's failure reason and the other conditions are redacted on output, like every condition;
  - sessions started over SSH get the same retention, quotas and private state directory as other live sessions;
  - telemetry: LogScope still opens no socket. The network access is the `ssh` child process's, under the user's own keys.
- **Not covered:**
  - `stderr.log` keeps OpenSSH's own messages (host names, banners, `Permission denied`), capped at 1 MiB. It is the user's data, like the segments, and is redacted when read as a source;
  - the remote command line, with its path or unit, is visible to the host's process list while the session runs;
  - the names of named sources are listed to the model as the user wrote them: they are identifiers, not redacted.

## Consequences

- **Tests:**
  - `crates/logscope-cli/tests/privacy_audit.rs`:
    - leak checks of `related`, `compare`, `merge` and `code` with secrets in text and JSON;
    - live `status` and `snapshot` with a secret marker label and condition;
    - `run`, `captures status` and `captures list` with a secret condition;
    - live-session retention;
    - on Unix, a private state directory after a first analysis command.
  - `crates/logscope-cli/tests/ssh_source.rs` (amendment): a host masked in every output of a lost SSH session, a refused authentication, closed `source_live` parameters, and named sources refused from the project.
  - `logscope-registry`: on Windows, the DACL of a private directory and of what it holds.
- **Upgrade:** on existing Windows installations, the state directory loses the ACL entries it inherited the next time it is opened. Administrators no longer have implicit access to it, as on Unix with 0700.

## Rejected alternatives

- **`OW` (owner rights) instead of the user's SID:** simpler, but it grants the directory's owner, who is not always the current user.
- **`SetNamedSecurityInfoW`, which also propagates to existing children:** more API surface for a case that only affects directories created before this change. New contents inherit the entries.
- **Redacting conditions when they are recorded:** conditions are the user's own run metadata, used for comparisons. They are masked on output, like log text.
