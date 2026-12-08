# LogScope Claude Code plugin

The LogScope MCP server (eight tools: `open_investigation`, `inspect`, `rank_components`,
`search_events`, `timeline`, `read_evidence`, `manage_captures`, `close_investigation`) and the
`investigate` Skill. Commands are captured explicitly with `logscope run -- <program> <args>`
in Bash, under the normal permissions (for example a rule
`Bash(logscope run -- cargo test:*)`). Transparent capture through hooks is opt-in and off by
default (see below).

| Path | Role |
|---|---|
| `.claude-plugin/plugin.json` | Manifest |
| `.mcp.json` | Starts `logscope mcp` on stdio |
| `skills/investigate/SKILL.md` | Investigation policy (`/logscope:investigate`) |
| `hooks/hooks.json` | Bash hooks calling `logscope hook <event>`; inert unless enabled |

## Installation on Linux (release archive)

Release archives `logscope-<version>-<target>.tar.gz` exist for `x86_64-unknown-linux-gnu` and
`aarch64-unknown-linux-gnu` (built on Ubuntu 24.04, so they need glibc 2.39 or later). Each
contains the `logscope` binary, this `plugin/` directory, the README, the license, the
third-party license notices (`THIRD-PARTY-LICENSES.txt`) and an SBOM (`logscope.cdx.json`).

```bash
sha256sum -c logscope-<version>-<target>.tar.gz.sha256
tar -xzf logscope-<version>-<target>.tar.gz
install -Dm755 logscope-<version>-<target>/logscope ~/.local/bin/logscope
logscope --version
```

`~/.local/bin` must be on `PATH` for the shell that starts Claude Code (most distributions add
it when it exists; otherwise add `export PATH="$HOME/.local/bin:$PATH"` to the shell profile).
Any other directory on `PATH` works as well.

Then start Claude Code with the plugin:

```bash
claude --plugin-dir logscope-<version>-<target>/plugin
```

## Installation on Windows (release archive)

`logscope-<version>-x86_64-pc-windows-msvc.zip` contains `logscope.exe`, `plugin\`, the
README, the license, the third-party license notices and the SBOM. The C runtime is linked
into `logscope.exe`, so the Visual C++ Redistributable is not needed. In PowerShell:

```powershell
(Get-FileHash logscope-<version>-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash
Expand-Archive logscope-<version>-x86_64-pc-windows-msvc.zip -DestinationPath .
$bin = "$env:LOCALAPPDATA\Programs\LogScope"
New-Item -ItemType Directory -Force $bin | Out-Null
Copy-Item logscope-<version>-x86_64-pc-windows-msvc\logscope.exe $bin
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
```

Compare the hash with the `.sha256` file, then open a new terminal (so that `Path` is
reloaded), check `logscope --version`, and start Claude Code with
`claude --plugin-dir logscope-<version>-x86_64-pc-windows-msvc\plugin`.

On Windows, `logscope run` resolves programs through `PATH` and `PATHEXT` and starts only
`.exe`, `.com`, `.bat` and `.cmd` (so `npm test` and `gradlew build` work); a PowerShell
script is never run implicitly (`logscope run -- pwsh -File script.ps1`). Batch files get
the standard library's `cmd.exe` escaping: an argument it cannot pass safely (a line break,
for example) is refused with exit code 125, never passed through. The command and its
descendants run in a Job Object: a timeout or Ctrl-C stops the whole tree at once (there is
no graceful stop on Windows), and descendants still running when the command ends are
stopped, unless they broke away from the job on purpose. Crash codes are shown with their
NTSTATUS name (`0xC0000005, STATUS_ACCESS_VIOLATION`).

## Installation from source

From the repository root (Linux or Windows):

```bash
cargo install --path crates/logscope-cli --locked
claude --plugin-dir ./plugin
```

`cargo install` puts the binary in `~/.cargo/bin`, which rustup adds to `PATH`.

## Installation from the marketplace

The repository is also a Claude Code plugin marketplace named `logscope`
(`.claude-plugin/marketplace.json`). The marketplace installs the plugin only: install the
`logscope` binary first, from a release archive or from source, so that `logscope mcp` is on
`PATH`. Then:

```bash
claude plugin marketplace add fveilly/logscope
claude plugin install logscope@logscope
```

In a session, `/plugin marketplace add fveilly/logscope` then
`/plugin install logscope@logscope` do the same. While the repository is private, Claude Code
clones it with the machine's existing Git credentials (a credential helper such as
`gh auth login`, or an SSH key loaded in an agent); it never asks for them. A team can
declare the marketplace in a project's `.claude/settings.json`:

```json
{
  "extraKnownMarketplaces": {
    "logscope": {
      "source": {"source": "github", "repo": "fveilly/logscope"}
    }
  }
}
```

Each member still runs `claude plugin install logscope@logscope`. The plugin's version is
the one in `plugin/.claude-plugin/plugin.json`, which a release tag must match; Claude Code
offers an update when it changes (`claude plugin update logscope@logscope`).

## Release files, updates and support

Each release has, per target, the archive, its `.sha256` file and a CycloneDX 1.5 SBOM
(`logscope-<version>-<target>.cdx.json`: every crate compiled into the binary, with its
version, license and `Cargo.lock` checksum), plus a `SHA256SUMS` file for all of them:

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

Releases are built by the repository's CI from a tag, which must match the version of the
binary and of the plugin. They are not signed: the checksums protect against a damaged
download, not against a compromised release page.

**Updates are manual.** LogScope never checks for updates and never connects to the network. To
update:

1. Stop live sessions (`logscope live stop ID`) and quit Claude Code, which runs
   `logscope mcp`. On Windows a running `logscope.exe` cannot be replaced.
2. Verify and install the new archive as above, over the old binary, and use its `plugin/`
   directory, or update the marketplace plugin (`claude plugin update logscope@logscope`).
3. Check `logscope --version`.

Local data is kept across updates:

- The registry (investigations, captures, budgets) is migrated forward when the new version
  first opens it. An older version refuses a registry written by a newer one ("upgrade
  logscope"): going back means installing the newer version again, or purging the state
  directory.
- Index files are keyed by the LogScope version, so the first query after an update rebuilds
  them. Index files of an older format are removed by the cache sweep; those of the same
  format stay until the retention (30 days unused) or the quota removes them, or at once with
  `logscope cache purge --older-than 0d`.
- Captures and live session files stay where they are; their manifests carry a schema
  version.

**Versions** follow Semantic Versioning. Before 1.0, a minor version may change commands,
outputs, MCP tools or configuration keys; the release notes say what changed. From 1.0, such
incompatible changes need a major version. JSON outputs carry a schema version.

**Support:** only the latest release gets fixes. A security fix is published as a new patch
release of the latest version; dependencies are updated and their licenses checked when a
release is prepared.

## Uninstall and purge

1. Stop live sessions (`logscope live stop ID`), then quit Claude Code, so that no
   `logscope mcp` runs.
2. Look at what LogScope stored, then remove it:

   ```bash
   logscope purge
   logscope purge --yes
   ```

   This removes the registry (investigations, captures, budgets), the captured outputs, the
   live sessions, the index cache, the redaction salt and the list of trusted formats from the
   state directory (`LOGSCOPE_HOME`, otherwise `~/.local/state/logscope` on Linux or
   `%LOCALAPPDATA%\LogScope` on Windows), then the directory itself if nothing else is in
   it. Other files there are kept and listed. It refuses while a live session runs, and works
   even when the configuration is invalid.
3. Remove the plugin: `claude plugin uninstall logscope@logscope` and
   `claude plugin marketplace remove logscope` (removing the marketplace also deletes Claude
   Code's cached copy at once; after an uninstall alone, Claude Code deletes it after 14
   days). With `--plugin-dir`, there is nothing to uninstall.
4. Remove the binary: `~/.local/bin/logscope`, `%LOCALAPPDATA%\Programs\LogScope`, or
   `cargo uninstall logscope-cli`, and the `Path` entry added at installation on Windows.
5. What `purge` leaves, because the user wrote it: the configuration (`config.toml` with
   `formats/` and `profiles/`, in `~/.config/logscope` or `%APPDATA%\LogScope`), each
   project's `.logscope/` directory, and permission rules such as
   `Bash(logscope run -- cargo test:*)` in Claude Code settings. Remove them by hand if
   wanted.

## Tools and permissions

The tools appear to the model as `mcp__plugin_logscope_logscope__<tool>`, for example
`mcp__plugin_logscope_logscope__open_investigation` or
`mcp__plugin_logscope_logscope__inspect`. Claude Code asks for permission on first use, as for
any MCP tool; to allow them for a project, add these names to `permissions.allow` in
`.claude/settings.local.json`. `open_investigation` returns `capabilities`: the tools and the
`inspect` views available in this version (overview, components, patterns, activity,
anomalies, related, compare, source, session).

## Live Android sessions (opt-in)

`adb_live` is listed only when the user configuration sets `[adb] mcp_tool = true`. It lists
the attached devices, starts following one device's logs (`adb -s SERIAL logcat -v threadtime
[-b all]`, after `devices -l` and a few `getprop` reads), records markers, reports the status,
stops the session, and freezes it into segments attached to the investigation as sources. The
adb program comes from `[adb] program` (otherwise `adb` from PATH), never from the model; no
other device command can be run, and buffers are never cleared. A session lasts at most
`[adb] max_duration_secs` and keeps at most `[adb] max_bytes`; one session runs at a time per
server, and it is stopped when the server exits. Log lines reach the model only through query
calls, never continuously. Sessions started with `logscope adb follow` can be read, marked,
stopped and frozen with the same tool.

## Live remote sources (opt-in)

`source_live` is listed only when the user configuration sets `[live] mcp_tool = true`. It
follows the remote files and journals the user declared as `[[live.sources]]` in the user
configuration, through the system `ssh` (key or agent authentication, `BatchMode=yes`). The
model only names a declared source: it lists the names and kinds, starts one, records
markers, reports the status, stops it, and freezes it into segments attached to the
investigation. It never takes a host, a path, a unit or a program. A session lasts at most
`[live] max_duration_secs` and keeps at most `[live] max_bytes`; one session runs at a time
per server, and it is stopped when the server exits.

## Long-running jobs (CLI only)

The MCP server never starts processes. A long-running command (a server, a daemon in the
foreground) is started as a job through Bash, under your permission rules and in the
background: `logscope live run -- ./build/server --port 8080`, allowed for example by
`Bash(logscope live run -- ./build/server:*)`. Its stdout and stderr go to a rotating spool
until it exits or is stopped, and a stop reaches its descendants. The job id printed on its
first stderr line is a session id: `logscope live status|mark|stop|snapshot ID`, or `adb_live`
when it is enabled. The transparent hook never wraps background calls.

## Transparent capture (opt-in, validated live on Windows and Linux)

The plugin declares three Bash hooks (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, 10 s
timeout); `PostToolUse` also matches the PowerShell tool, for `observe` only (PowerShell
commands are never rewritten, and only replaced when the response has the Bash shape). They start `logscope hook <event>` on every Bash call but do nothing until the user
configuration (`config.toml`, not the project) enables them:

```toml
[capture]
transparent_mode = "observe"   # off (default) | observe | wrap

[capture.thresholds]           # observe: import outputs from either size
min_output_bytes = 8192
min_output_lines = 200

[[capture.wrap_candidates]]    # wrap: commands that may be rewritten (not a permission)
program = "cargo"
args_prefix = ["test"]
```

- `observe`: after a Bash command succeeds with a large output, the hook stores the output as
  a capture and replaces what Claude sees with the bounded preview (capture id, severities,
  first errors, last lines). The exit status and the completeness of an imported output are
  reported as unknown: the host may already have truncated it. Small outputs, other tools and
  unknown response shapes are left unchanged. The original output may already be in the
  transcript or the host's logs: hooks are not a privacy guarantee. When Claude Code saves a
  large output to a file of its own, the hook receives only its first 30,000 characters
  (Claude Code 2.1.335) and the path of that file: `observe` then imports the file, if it is
  a regular file of the declared size in a `tool-results` directory of the session's
  project. That file holds stdout and stderr together, recorded as stdout. Otherwise the
  capture keeps what the hook received and is marked partial.
- `wrap`: before a Bash command runs, a simple command matching a candidate (exact program,
  leading arguments; no pipe, redirection, substitution, variable, glob, background job or
  leading assignment) is rewritten to `logscope run -- <command>`, every other input field
  kept. The hook never makes a permission decision: Claude Code evaluates its rules on the
  rewritten command, so add the prefixed allow rules (`logscope config permissions` suggests
  them and writes nothing). A command that a `deny` or `ask` rule of the user or project
  settings could match is never rewritten, since the rule would no longer match. Managed
  settings are not read: do not use `wrap` where an administrator relies on deny rules. Not
  in auto mode (Claude Code may deny a call changed after its review). A failed wrapped
  command gets a note pointing to its capture.

To disable the hooks, set `transparent_mode = "off"` (or remove the line), or disable hooks in
Claude Code. The explicit `logscope run` path and the MCP tools work the same either way.

## What the server can read

Files under the project directory that Claude Code gives the server (`CLAUDE_PROJECT_DIR`,
otherwise its working directory), plus the absolute directories of `[access] allowed_roots` in
the user configuration and of `LOGSCOPE_ALLOWED_ROOTS` (OS path-list syntax), plus the spools of captures made by `logscope run` in this project, plus the frozen segments of live sessions (through `adb_live` only). Any
other path is refused with `PERMISSION_DENIED`, without saying whether it exists.

Domain profiles: the built-in Android profiles, plus user profiles (`*.toml`) from
`LOGSCOPE_PROFILES_DIR`, by default `$XDG_CONFIG_HOME/logscope/profiles` on Linux and
`%APPDATA%\LogScope\profiles` on Windows; a user profile replaces the built-in one with the same
id. Profiles inside the project are never loaded.

Budgets and redaction come from the user configuration (`LOGSCOPE_CONFIG`, by default
`config.toml` in the same configuration directory; see the repository README). Extra redaction
rules in the project's `.logscope/redaction.toml` are always applied: they can only add masking.

State (registry, index cache, capture spools, live sessions, redaction salt) lives under
`LOGSCOPE_HOME`, by default `$XDG_STATE_HOME/logscope` (`~/.local/state/logscope`) on Linux and
`%LOCALAPPDATA%\LogScope` on Windows. It is private to the user: permissions 0700 on Unix, and
on Windows an ACL that grants only the user and `SYSTEM`.

## When the server is unavailable

If `logscope` is not on `PATH`, Claude Code reports the MCP server as failed and the Skill's
tools are missing; Claude then falls back to its normal tools. The hooks then fail as
non-blocking errors on each Bash call, without changing the call. Run `claude mcp list` or `/mcp`
to check the server state.

Claude Code remembers a server that failed to start and can keep reporting it as failed in new
sessions for a while, even once `logscope` is on `PATH`. Put `logscope` on `PATH` before the
first session, then restart Claude Code; if the server is still reported failed, reconnect it
from `/mcp`. `claude mcp list` starts the server afresh and shows whether it can connect.
