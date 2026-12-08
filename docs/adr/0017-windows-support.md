# ADR-0017: Windows support (M6.2)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 3.2, 11.4, 11.5, 15.4, 16 (M6.2); ADR-0007, ADR-0008, ADR-0014, ADR-0016

## Context

Until M6.2, Windows built and passed most tests, but `logscope run` killed only the direct child (a descendant could outlive a timeout and keep writing), resolved programs only as the standard library does (`npm`, a `.cmd`, was not found), and had no policy for scripts. Windows CI tests were informative only.

## Decision

### Program resolution and policy

- A name without a path or extension is searched in each `PATH` directory with each `PATHEXT` extension (default `.COM;.EXE;.BAT;.CMD`), first match wins, as `cmd.exe` does; a name with an extension is searched as is; an explicit path or a name not found is left to the standard library (not found gives 127).
- Only `.exe`, `.com`, `.bat` and `.cmd` are started. Anything else found or named (`.ps1`, `.vbs`, ...) is refused with 126 and a message pointing to `pwsh -File <script>`: scripts are never run implicitly.
- Batch files are started by the standard library, which goes through `cmd.exe` with its own escaping (Rust >= 1.77.2, CVE-2024-24576) and refuses arguments it cannot escape. That refusal is reported as a launch failure, exit code 125; LogScope never builds a `cmd.exe` line itself. Tested: `"`, `&` and `%VAR%` arrive literally; a line break is refused.

### Process tree

- Each command runs in its own Job Object with `KILL_ON_JOB_CLOSE` and `BREAKAWAY_OK`. The child is created with `CREATE_SUSPENDED`, assigned to the job, then its thread is resumed (Toolhelp snapshot, `ResumeThread`): no descendant can start outside the job. A failure to create the job is a wrapper failure (125, the command does not run); a failure to assign it kills the suspended child (125).
- Timeout and cancellation terminate the job at once: Windows console programs have no SIGTERM equivalent usable without a shared console, so there is no grace period before the stop. Descendants holding the output after the child exits get the grace period, then the job is terminated (capture marked partial). *Amended 2026-12-08: this happens only while a process of the job is still alive. When none is left, the readers are only slow and get 5 more seconds, so a loaded machine no longer reports a complete capture as partial.* When the run ends, closing the job stops any descendant still alive, except processes that broke away on purpose (`CREATE_BREAKAWAY_FROM_JOB`, used by some daemons). This differs from Unix, where a descendant that released the output survives.
- Exit codes are the 32-bit codes of the process, passed through unchanged (an NTSTATUS crash code is negative as an `i32`). The preview names the known NTSTATUS values (`0xC0000005, STATUS_ACCESS_VIOLATION`; `0xC0000409` for an abort).
- The Win32 calls (`CreateJobObjectW`, `SetInformationJobObject`, `AssignProcessToJobObject`, `TerminateJobObject`, Toolhelp, `OpenThread`, `ResumeThread`, `CloseHandle`) come from `windows-sys` 0.61, already in the lock file through other dependencies. They are the workspace's second local `unsafe` exception (ADR-0008), confined to `logscope-process/src/windows.rs`, each block with its safety argument.

### Hooks

The `PostToolUse` hook also matches the PowerShell tool, for `observe` only: its output is replaced only when the response has the Bash shape. PowerShell commands are never rewritten (`wrap`): permission equivalence is not demonstrated for them (section 11.5).

### Packaging and CI

- The release workflow also builds `x86_64-pc-windows-msvc` (zip with `logscope.exe`, `plugin\` and the README, SHA-256 file) and smoke-tests `--version` and an inert hook call. Installation copies `logscope.exe` to `%LOCALAPPDATA%\Programs\LogScope` and adds it to the user `Path` (plugin README).
- Windows CI tests are blocking.

## Consequences

- `logscope run -- npm test`, `gradlew build` and other batch-based tools work on Windows; PowerShell scripts need an explicit interpreter, under the user's permissions.
- No descendant outlives a run on Windows in the tests (`no_descendant_survives_the_run`, which also runs on Unix); daemons that do not break away are stopped at the end of each run.
- Not verified yet: private ACLs of a `LOGSCOPE_HOME` outside the user profile (the default `%LOCALAPPDATA%` inherits the profile's ACL), long and UNC paths, and Windows benchmarks next to a Linux reference run.

## Rejected alternatives

- Assigning the child to the job after a normal start: a descendant started in between would escape.
- `PROC_THREAD_ATTRIBUTE_JOB_LIST` with a hand-written `CreateProcessW`: it would bypass the standard library's batch-file escaping.
- Sending Ctrl-Break for a graceful stop: it needs `CREATE_NEW_PROCESS_GROUP` and a console shared with the child, which a wrapper started by Claude Code may not have.
- Running `.ps1` through `powershell.exe -File` automatically: it would turn any script on `PATH` into an implicitly executable program.

## Amendment (2026-12-07): private ACLs

The private ACL of a `LOGSCOPE_HOME` outside the user profile, listed above as not verified, is now set: a protected DACL that grants full access to the current user and `SYSTEM` only ([ADR-0054](0054-privacy-audit.md)).
