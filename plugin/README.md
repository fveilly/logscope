# LogScope Claude Code plugin

The LogScope MCP server (eight tools: `open_investigation`, `inspect`, `rank_components`,
`search_events`, `timeline`, `read_evidence`, `manage_captures`, `close_investigation`) and the
`investigate` Skill. No hooks: commands are captured explicitly with
`logscope run -- <program> <args>` in Bash, under the normal permissions (for example a rule
`Bash(logscope run -- cargo test:*)`).

| Path | Role |
|---|---|
| `.claude-plugin/plugin.json` | Manifest |
| `.mcp.json` | Starts `logscope mcp` on stdio |
| `skills/investigate/SKILL.md` | Investigation policy (`/logscope:investigate`) |

## Installation on Linux (release archive)

Release archives `logscope-<version>-<target>.tar.gz` exist for `x86_64-unknown-linux-gnu` and
`aarch64-unknown-linux-gnu` (built on Ubuntu 24.04, so they need glibc 2.39 or later). Each
contains the `logscope` binary, this `plugin/` directory and the README.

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

## Installation from source

From the repository root (Linux or Windows):

```bash
cargo install --path crates/logscope-cli --locked
claude --plugin-dir ./plugin
```

`cargo install` puts the binary in `~/.cargo/bin`, which rustup adds to `PATH`.

## Tools and permissions

The tools appear to the model as `mcp__plugin_logscope_logscope__<tool>`, for example
`mcp__plugin_logscope_logscope__open_investigation` or
`mcp__plugin_logscope_logscope__inspect`. Claude Code asks for permission on first use, as for
any MCP tool; to allow them for a project, add these names to `permissions.allow` in
`.claude/settings.local.json`. `open_investigation` returns `capabilities`: the tools and the
`inspect` views available in this version (the `anomalies` and `activity` views arrive in M7).

## What the server can read

Files under the project directory that Claude Code gives the server (`CLAUDE_PROJECT_DIR`,
otherwise its working directory), plus the absolute directories of `[access] allowed_roots` in
the user configuration and of `LOGSCOPE_ALLOWED_ROOTS` (OS path-list syntax), plus the spools of captures made by `logscope run` in this project. Any
other path is refused with `PERMISSION_DENIED`, without saying whether it exists.

Domain profiles: the built-in Android profiles, plus user profiles (`*.toml`) from
`LOGSCOPE_PROFILES_DIR`, by default `$XDG_CONFIG_HOME/logscope/profiles` on Linux and
`%APPDATA%\LogScope\profiles` on Windows; a user profile replaces the built-in one with the same
id. Profiles inside the project are never loaded.

Budgets and redaction come from the user configuration (`LOGSCOPE_CONFIG`, by default
`config.toml` in the same configuration directory; see the repository README). Extra redaction
rules in the project's `.logscope/redaction.toml` are always applied: they can only add masking.

State (registry, index cache, capture spools, redaction salt) lives under `LOGSCOPE_HOME`, by
default `$XDG_STATE_HOME/logscope` (`~/.local/state/logscope`) on Linux and
`%LOCALAPPDATA%\LogScope` on Windows.

## When the server is unavailable

If `logscope` is not on `PATH`, Claude Code reports the MCP server as failed and the Skill's
tools are missing; Claude then falls back to its normal tools. Run `claude mcp list` or `/mcp`
to check the server state.
