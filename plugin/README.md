# LogScope Claude Code plugin

Minimal plugin: the LogScope MCP server (`open_investigation`, `rank_components`,
`search_events`, `timeline`, `read_evidence`, `manage_captures`) and the `investigate` Skill.
No hooks: commands are captured explicitly with `logscope run -- <program> <args>` in Bash,
under the normal permissions (for example a rule `Bash(logscope run -- cargo test:*)`).

| Path | Role |
|---|---|
| `.claude-plugin/plugin.json` | Manifest |
| `.mcp.json` | Starts `logscope mcp` on stdio |
| `skills/investigate/SKILL.md` | Investigation policy (`/logscope:investigate`) |

## Local installation

1. Put the `logscope` binary on `PATH`, from the repository root:

   ```bash
   cargo install --path crates/logscope-cli --locked
   ```

2. Start Claude Code with the plugin for one session:

   ```bash
   claude --plugin-dir ./plugin
   ```

The tools then appear to the model as `mcp__plugin_logscope_logscope__open_investigation`,
`mcp__plugin_logscope_logscope__rank_components`, `mcp__plugin_logscope_logscope__search_events`,
`mcp__plugin_logscope_logscope__timeline`, `mcp__plugin_logscope_logscope__read_evidence` and
`mcp__plugin_logscope_logscope__manage_captures`.
Claude Code asks for permission on first use, as for any MCP tool; to allow them for a project,
add these names to `permissions.allow` in `.claude/settings.local.json`.

## What the server can read

Files under the project directory that Claude Code gives the server (`CLAUDE_PROJECT_DIR`,
otherwise its working directory), plus the directories listed in `LOGSCOPE_ALLOWED_ROOTS`
(OS path-list syntax) until the configuration file arrives in M6. Any other path is refused
with `PERMISSION_DENIED`, without saying whether it exists.

Domain profiles: the built-in Android profiles, plus user profiles (`*.toml`) from
`LOGSCOPE_PROFILES_DIR`, by default `$XDG_CONFIG_HOME/logscope/profiles` on Linux and
`%APPDATA%\LogScope\profiles` on Windows; a user profile replaces the built-in one with the same
id. Profiles inside the project are never loaded.

Budgets and redaction come from the user configuration (`LOGSCOPE_CONFIG`, by default
`config.toml` in the same configuration directory; see the repository README). Extra redaction
rules in the project's `.logscope/redaction.toml` are always applied: they can only add masking.

State (registry, index cache, redaction salt) lives under `LOGSCOPE_HOME`, by default
`$XDG_STATE_HOME/logscope` (`~/.local/state/logscope`) on Linux and `%LOCALAPPDATA%\LogScope`
on Windows.

## When the server is unavailable

If `logscope` is not on `PATH`, Claude Code reports the MCP server as failed and the Skill's
tools are missing; Claude then falls back to its normal tools. Run `claude mcp list` or `/mcp`
to check the server state.
